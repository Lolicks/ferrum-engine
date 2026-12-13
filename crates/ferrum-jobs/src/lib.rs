//! Work-stealing job system for ferrum-engine (Phase 2 upgrade).
//!
//! Long-lived worker threads steal from three priority injectors
//! (High/Normal/Low) and from each other's deques (crossbeam-deque).
//! Work is submitted inside [`JobSystem::scope`], which blocks until
//! every spawned job — including nested and dependent jobs — has
//! finished, then re-raises the first job panic on the calling thread.
//!
//! Phase 2 additions over the original scope API:
//! - **Priorities**: `spawn_priority` (workers always drain High first).
//! - **Cancellation**: `CancellationToken` + `spawn_cancellable`
//!   (cooperative: checked before the job body runs, and by the job
//!   itself while running).
//! - **Dependencies**: `spawn_with_handle` returns a [`JobHandle`];
//!   `spawn_after` runs a job only once its dependency completed
//!   (promotion happens in the scope's helping loop).
//! - **Statistics**: cumulative [`JobStats`] (spawned/completed/
//!   panicked/cancelled/stolen) on the system.
//! - `JobSystem::current_thread_only()` — zero workers, the calling
//!   thread executes everything (deterministic tests, tiny devices).

use std::any::Any;
use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crossbeam_deque::{Injector, Steal, Stealer, Worker};

type Task = Box<dyn FnOnce() + Send + 'static>;

/// Cumulative counters snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct JobStats {
    /// Jobs submitted (all spawn variants).
    pub spawned: usize,
    /// Jobs whose body ran to completion without panic.
    pub completed: usize,
    /// Jobs whose body panicked.
    pub panicked: usize,
    /// Jobs skipped due to cancellation before running.
    pub cancelled: usize,
    /// Tasks taken via steal (injector batch or peer deque), excluding own-deque pops.
    pub stolen: usize,
}

#[derive(Default)]
struct JobCounters {
    spawned: AtomicUsize,
    completed: AtomicUsize,
    panicked: AtomicUsize,
    cancelled: AtomicUsize,
    stolen: AtomicUsize,
}

/// Submission priority. Workers drain High before Normal before Low.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum JobPriority {
    High = 0,
    Normal = 1,
    Low = 2,
}

impl JobPriority {
    fn index(self) -> usize {
        self as usize
    }
}

/// Cooperative cancellation flag shared with a job.
#[derive(Debug, Clone)]
pub struct CancellationToken {
    cancelled: Arc<AtomicBool>,
}

impl CancellationToken {
    pub fn new() -> Self {
        Self {
            cancelled: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

impl Default for CancellationToken {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Default)]
struct JobState {
    done: AtomicBool,
}

/// Handle to a submitted job (completion query only; waiting is done by scopes).
#[derive(Debug, Clone)]
pub struct JobHandle {
    state: Arc<JobState>,
}

impl JobHandle {
    pub fn is_done(&self) -> bool {
        self.state.done.load(Ordering::SeqCst)
    }
}

struct ScopeState {
    pending: AtomicUsize,
    panic: Mutex<Option<Box<dyn Any + Send>>>,
    waiting: Mutex<Vec<(JobHandle, Task)>>,
    counters: Arc<JobCounters>,
}

/// Handle passed to the scope closure; `spawn` jobs onto the system.
pub struct Scope<'env> {
    injectors: Arc<[Injector<Task>; 3]>,
    state: Arc<ScopeState>,
    _env: std::marker::PhantomData<&'env ()>,
}

impl<'env> Scope<'env> {
    fn wrap<F>(&self, token: Option<CancellationToken>, job_state: Arc<JobState>, job: F) -> Task
    where
        F: FnOnce() + Send + 'env,
    {
        let state = Arc::clone(&self.state);
        let wrapped = move || {
            if let Some(token) = &token {
                if token.is_cancelled() {
                    state.counters.cancelled.fetch_add(1, Ordering::Relaxed);
                    job_state.done.store(true, Ordering::SeqCst);
                    state.pending.fetch_sub(1, Ordering::SeqCst);
                    return;
                }
            }
            let result = panic::catch_unwind(AssertUnwindSafe(job));
            match result {
                Ok(()) => {
                    state.counters.completed.fetch_add(1, Ordering::Relaxed);
                }
                Err(payload) => {
                    state.counters.panicked.fetch_add(1, Ordering::Relaxed);
                    let mut slot = state
                        .panic
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if slot.is_none() {
                        *slot = Some(payload);
                    }
                }
            }
            job_state.done.store(true, Ordering::SeqCst);
            state.pending.fetch_sub(1, Ordering::SeqCst);
        };
        let boxed: Box<dyn FnOnce() + Send + 'env> = Box::new(wrapped);
        // SAFETY: lifetime erasure to 'static. Sound because `JobSystem::scope`
        // waits for `pending` to reach zero — with SeqCst ordering — before
        // returning, and the 'env frame outlives that wait. Dependent jobs
        // are promoted only while the scope is alive (see promote_waiting),
        // and nested spawns increment the counter before their parent job
        // decrements it, so the counter cannot hit zero while borrows are
        // still reachable from a running job.
        unsafe { std::mem::transmute::<Box<dyn FnOnce() + Send + 'env>, Task>(boxed) }
    }

    fn submit<F>(
        &self,
        priority: JobPriority,
        token: Option<CancellationToken>,
        job: F,
    ) -> JobHandle
    where
        F: FnOnce() + Send + 'env,
    {
        self.state.pending.fetch_add(1, Ordering::SeqCst);
        self.state.counters.spawned.fetch_add(1, Ordering::Relaxed);
        let job_state = Arc::new(JobState::default());
        let task = self.wrap(token, Arc::clone(&job_state), job);
        self.injectors[priority.index()].push(task);
        JobHandle { state: job_state }
    }

    /// Spawn a job at normal priority. Jobs may borrow data valid for
    /// `'env` (the scope's enclosing frame); the scope will not return
    /// until the job completes.
    pub fn spawn<F>(&self, job: F)
    where
        F: FnOnce() + Send + 'env,
    {
        self.submit(JobPriority::Normal, None, job);
    }

    /// Spawn a job at the given priority (High drains first).
    pub fn spawn_priority<F>(&self, priority: JobPriority, job: F)
    where
        F: FnOnce() + Send + 'env,
    {
        self.submit(priority, None, job);
    }

    /// Spawn a job that is skipped entirely if `token` is cancelled
    /// before it starts running.
    pub fn spawn_cancellable<F>(&self, token: CancellationToken, job: F)
    where
        F: FnOnce() + Send + 'env,
    {
        self.submit(JobPriority::Normal, Some(token), job);
    }

    /// Spawn and return a completion handle for dependency wiring.
    pub fn spawn_with_handle<F>(&self, job: F) -> JobHandle
    where
        F: FnOnce() + Send + 'env,
    {
        self.submit(JobPriority::Normal, None, job)
    }

    /// Spawn a job that runs only after `dependency` completed.
    /// Promotion happens in the scope helping loop; the job is counted
    /// as spawned immediately and completes once promoted and run.
    pub fn spawn_after<F>(&self, dependency: &JobHandle, job: F) -> JobHandle
    where
        F: FnOnce() + Send + 'env,
    {
        self.state.pending.fetch_add(1, Ordering::SeqCst);
        self.state.counters.spawned.fetch_add(1, Ordering::Relaxed);
        let job_state = Arc::new(JobState::default());
        let task = self.wrap(None, Arc::clone(&job_state), job);
        if dependency.is_done() {
            self.injectors[JobPriority::Normal.index()].push(task);
        } else {
            self.state
                .waiting
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push((dependency.clone(), task));
        }
        JobHandle { state: job_state }
    }
}

fn promote_waiting(state: &ScopeState, injectors: &[Injector<Task>; 3]) {
    // A panic while the lock was held must not poison every later scope:
    // the list is plain data, so recovering it is safe.
    let mut waiting = state
        .waiting
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if waiting.is_empty() {
        return;
    }
    let mut ready: Vec<Task> = Vec::new();
    let mut remaining: Vec<(JobHandle, Task)> = Vec::new();
    for (dep, task) in waiting.drain(..) {
        if dep.is_done() {
            ready.push(task);
        } else {
            remaining.push((dep, task));
        }
    }
    *waiting = remaining;
    drop(waiting);
    for task in ready {
        injectors[JobPriority::Normal.index()].push(task);
    }
}

/// Long-lived work-stealing pool.
pub struct JobSystem {
    injectors: Arc<[Injector<Task>; 3]>,
    stealers: Arc<[Stealer<Task>]>,
    shutdown: Arc<AtomicBool>,
    handles: Mutex<Vec<std::thread::JoinHandle<()>>>,
    num_threads: usize,
    counters: Arc<JobCounters>,
}

impl JobSystem {
    /// Pool with `available_parallelism` workers (main thread also helps
    /// inside scopes).
    pub fn new() -> Self {
        let n = std::thread::available_parallelism()
            .map(|v| v.get())
            .unwrap_or(1);
        Self::build(n)
    }

    /// Pool with exactly `num_threads` worker threads (0 falls back to
    /// `available_parallelism`, at least 1).
    pub fn with_threads(num_threads: usize) -> Self {
        let num_threads = if num_threads == 0 {
            std::thread::available_parallelism()
                .map(|v| v.get())
                .unwrap_or(1)
        } else {
            num_threads
        };
        Self::build(num_threads)
    }

    /// Zero worker threads: the calling thread executes everything inside
    /// scopes. Deterministic (priority/dependency tests) and suitable for
    /// tiny devices; `parallel_for_each` degrades to sequential splits run
    /// by the caller.
    pub fn current_thread_only() -> Self {
        Self::build(0)
    }

    fn build(num_threads: usize) -> Self {
        let injectors = Arc::new([Injector::new(), Injector::new(), Injector::new()]);
        let shutdown = Arc::new(AtomicBool::new(false));
        let counters = Arc::new(JobCounters::default());
        // Создаём все Worker до запуска потоков, чтобы список Stealer был
        // неизменяемым Arc<[Stealer]> без мьютексных снимков в горячем цикле.
        let workers: Vec<Worker<Task>> = (0..num_threads).map(|_| Worker::new_fifo()).collect();
        let stealers: Arc<[Stealer<Task>]> =
            Arc::from(workers.iter().map(|w| w.stealer()).collect::<Vec<_>>());
        let mut handles = Vec::with_capacity(num_threads);
        for (idx, worker) in workers.into_iter().enumerate() {
            let injectors_c = Arc::clone(&injectors);
            let stealers_c = Arc::clone(&stealers);
            let shutdown_c = Arc::clone(&shutdown);
            let counters_c = Arc::clone(&counters);
            let handle = std::thread::Builder::new()
                .name(format!("ferrum-jobs-{idx}"))
                .spawn(move || {
                    worker_loop(
                        worker,
                        idx,
                        &injectors_c,
                        &stealers_c,
                        &shutdown_c,
                        &counters_c.stolen,
                    )
                })
                .expect("failed to spawn job worker thread");
            handles.push(handle);
        }
        Self {
            injectors,
            stealers,
            shutdown,
            handles: Mutex::new(handles),
            num_threads,
            counters,
        }
    }

    pub fn num_threads(&self) -> usize {
        self.num_threads
    }

    /// Cumulative counters snapshot.
    pub fn stats(&self) -> JobStats {
        JobStats {
            spawned: self.counters.spawned.load(Ordering::Relaxed),
            completed: self.counters.completed.load(Ordering::Relaxed),
            panicked: self.counters.panicked.load(Ordering::Relaxed),
            cancelled: self.counters.cancelled.load(Ordering::Relaxed),
            stolen: self.counters.stolen.load(Ordering::Relaxed),
        }
    }

    /// Run `f` with a [`Scope`]; blocks until all spawned jobs finish.
    /// The calling thread participates in execution while waiting.
    /// Re-raises the first job panic after all jobs complete.
    pub fn scope<'env, F, R>(&self, f: F) -> R
    where
        F: FnOnce(&Scope<'env>) -> R,
    {
        let state = Arc::new(ScopeState {
            pending: AtomicUsize::new(0),
            panic: Mutex::new(None),
            waiting: Mutex::new(Vec::new()),
            counters: Arc::clone(&self.counters),
        });
        let scope = Scope {
            injectors: Arc::clone(&self.injectors),
            state: Arc::clone(&state),
            _env: std::marker::PhantomData,
        };
        // Аудит-фикс (P0): паника замыкания scope обязана перехватываться
        // здесь, а не разматывать стек мимо ожидания: задачи scope с
        // transmute-стёртым lifetime'ом заимствуют данные кадра 'env и
        // обязаны завершиться ДО того, как кадр будет отпущен.
        let result = panic::catch_unwind(AssertUnwindSafe(|| f(&scope)));
        // Помогаем выполнять задачи, пока счётчик не упадёт до нуля,
        // включая вложенные и зависимые задачи, порождённые во время ожидания.
        let helper = Worker::new_fifo();
        while state.pending.load(Ordering::SeqCst) > 0 {
            promote_waiting(&state, &self.injectors);
            if !try_run_one(
                &helper,
                0,
                &self.injectors,
                &self.stealers,
                &self.counters.stolen,
            ) {
                std::hint::spin_loop();
                std::thread::yield_now();
            }
        }
        drop(scope);
        // Все задачи завершены — теперь безопасно возобновлять паники:
        // сначала панику самого замыкания, иначе первую панику задачи.
        match result {
            Err(payload) => panic::resume_unwind(payload),
            Ok(value) => {
                if let Some(payload) = state
                    .panic
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .take()
                {
                    panic::resume_unwind(payload);
                }
                value
            }
        }
    }

    /// Parallel mutable iteration over a slice: recursively splits the slice
    /// and runs segments as scoped jobs.
    pub fn parallel_for_each<T, F>(&self, data: &mut [T], f: F)
    where
        T: Send,
        F: Fn(&mut T) + Sync + Send,
    {
        let threads = self.num_threads.max(1);
        let min_len = (data.len() / (threads * 8)).max(1);
        self.scope(|scope| {
            fn rec<'a, T, F>(slice: &'a mut [T], f: &'a F, scope: &Scope<'a>, min_len: usize)
            where
                T: Send,
                F: Fn(&mut T) + Sync + Send,
            {
                if slice.len() <= min_len {
                    for item in slice.iter_mut() {
                        f(item);
                    }
                    return;
                }
                let mid = slice.len() / 2;
                let (left, right) = slice.split_at_mut(mid);
                scope.spawn(move || rec(right, f, scope, min_len));
                rec(left, f, scope, min_len);
            }
            rec(data, &f, scope, min_len);
        });
    }
}

impl Default for JobSystem {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for JobSystem {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        if let Ok(mut handles) = self.handles.lock() {
            for h in handles.drain(..) {
                // Паника воркера не должна теряться молча при завершении.
                if h.join().is_err() {
                    eprintln!("ferrum-jobs: a worker thread panicked during shutdown");
                }
            }
        }
    }
}

/// Попробовать выполнить одну задачу: своя очередь → приоритетные инжекторы
/// (High→Normal→Low) → чужие очереди.
fn try_run_one(
    worker: &Worker<Task>,
    self_idx: usize,
    injectors: &[Injector<Task>; 3],
    stealers: &[Stealer<Task>],
    stolen: &AtomicUsize,
) -> bool {
    // Сначала своя очередь (глубина, локальность).
    if let Some(task) = worker.pop() {
        task();
        return true;
    }
    // Затем батчи из инжекторов по приоритету.
    for injector in injectors.iter() {
        match injector.steal_batch_and_pop(worker) {
            Steal::Success(task) => {
                stolen.fetch_add(1, Ordering::Relaxed);
                task();
                return true;
            }
            Steal::Empty | Steal::Retry => {}
        }
    }
    // Затем крадём у соседей по кругу.
    let n = stealers.len();
    for k in 1..n {
        let idx = (self_idx + k) % n;
        if idx == self_idx {
            continue;
        }
        match stealers[idx].steal() {
            Steal::Success(task) => {
                stolen.fetch_add(1, Ordering::Relaxed);
                task();
                return true;
            }
            Steal::Empty => {}
            Steal::Retry => return false,
        }
    }
    false
}

fn worker_loop(
    worker: Worker<Task>,
    idx: usize,
    injectors: &[Injector<Task>; 3],
    stealers: &[Stealer<Task>],
    shutdown: &AtomicBool,
    stolen: &AtomicUsize,
) {
    let mut idle_spins = 0u32;
    loop {
        if try_run_one(&worker, idx, injectors, stealers, stolen) {
            idle_spins = 0;
            continue;
        }
        if shutdown.load(Ordering::SeqCst) {
            // Если в инжекторах ещё что-то осталось — не выходим с задачами.
            if injectors.iter().all(|i| i.is_empty()) {
                break;
            }
            continue;
        }
        idle_spins += 1;
        if idle_spins < 512 {
            std::hint::spin_loop();
        } else {
            // После короткого спина уступаем ядро вместо сжигания CPU вхолостую.
            std::thread::yield_now();
            if idle_spins % 64 == 0 {
                std::thread::sleep(std::time::Duration::from_micros(50));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn scope_runs_many_jobs() {
        let jobs = JobSystem::with_threads(4);
        let counter = AtomicUsize::new(0);
        jobs.scope(|s| {
            for _ in 0..10_000 {
                s.spawn(|| {
                    counter.fetch_add(1, Ordering::Relaxed);
                });
            }
        });
        assert_eq!(counter.load(Ordering::Relaxed), 10_000);
    }

    #[test]
    fn nested_spawns_complete_before_scope_returns() {
        let jobs = JobSystem::with_threads(2);
        let counter = AtomicUsize::new(0);
        jobs.scope(|s| {
            s.spawn(|| {
                counter.fetch_add(1, Ordering::Relaxed);
            });
            for _ in 0..100 {
                s.spawn(|| {
                    counter.fetch_add(1, Ordering::Relaxed);
                });
            }
        });
        assert_eq!(counter.load(Ordering::Relaxed), 101);
    }

    #[test]
    fn nested_spawn_from_within_task() {
        // Прямой вложенный спавн: задача захватывает &Scope и спавнит детей.
        // Scope не должен завершиться, пока дети не отработают (pending-счётчик).
        let jobs = JobSystem::with_threads(4);
        let counter = AtomicUsize::new(0);
        jobs.scope(|s| {
            let counter = &counter;
            for _ in 0..50 {
                s.spawn(move || {
                    counter.fetch_add(1, Ordering::Relaxed);
                    for _ in 0..20 {
                        s.spawn(move || {
                            counter.fetch_add(1, Ordering::Relaxed);
                        });
                    }
                });
            }
        });
        assert_eq!(counter.load(Ordering::Relaxed), 50 + 50 * 20);
    }

    #[test]
    fn panic_in_job_propagates_after_others_finish() {
        let jobs = JobSystem::with_threads(2);
        let counter = AtomicUsize::new(0);
        let result = panic::catch_unwind(AssertUnwindSafe(|| {
            jobs.scope(|s| {
                s.spawn(|| panic!("job boom"));
                for _ in 0..100 {
                    s.spawn(|| {
                        counter.fetch_add(1, Ordering::Relaxed);
                    });
                }
            });
        }));
        assert!(result.is_err(), "first job panic must propagate");
        assert_eq!(counter.load(Ordering::Relaxed), 100);
        // Система остаётся работоспособной после паники задачи.
        let c2 = AtomicUsize::new(0);
        jobs.scope(|s| {
            s.spawn(|| {
                c2.fetch_add(1, Ordering::Relaxed);
            });
        });
        assert_eq!(c2.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn scope_closure_panic_waits_for_spawned_jobs() {
        // Регрессия аудита (P0): паника замыкания scope НЕ должна
        // разматывать стек мимо ожидания — задачи с заимствованиями
        // кадра 'env обязаны завершиться до возобновления паники.
        let jobs = JobSystem::with_threads(2);
        let finished = AtomicUsize::new(0);
        let result = panic::catch_unwind(AssertUnwindSafe(|| {
            jobs.scope(|s| {
                let finished = &finished;
                s.spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    finished.store(1, Ordering::SeqCst);
                });
                panic!("closure boom");
            });
        }));
        assert!(result.is_err(), "closure panic must propagate");
        assert_eq!(
            finished.load(Ordering::SeqCst),
            1,
            "scope must drain spawned jobs before unwinding the closure panic"
        );
        // Система остаётся работоспособной после паники замыкания.
        let c2 = AtomicUsize::new(0);
        jobs.scope(|s| {
            let c2 = &c2;
            s.spawn(move || {
                c2.fetch_add(1, Ordering::Relaxed);
            });
        });
        assert_eq!(c2.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn scope_closure_panic_waits_for_dependent_jobs() {
        // Зависимая задача лежит в waiting-очереди: дренирование после
        // паники замыкания обязано её продвигать и выполнять.
        let jobs = JobSystem::with_threads(2);
        let counter = AtomicUsize::new(0);
        let result = panic::catch_unwind(AssertUnwindSafe(|| {
            jobs.scope(|s| {
                let counter = &counter;
                let parent = s.spawn_with_handle(move || {
                    std::thread::sleep(std::time::Duration::from_millis(30));
                    counter.fetch_add(1, Ordering::Relaxed);
                });
                s.spawn_after(&parent, move || {
                    counter.fetch_add(10, Ordering::Relaxed);
                });
                panic!("closure boom after spawn_after");
            });
        }));
        assert!(result.is_err());
        assert_eq!(
            counter.load(Ordering::Relaxed),
            11,
            "parent (+1) and dependent (+10) must both complete before unwind"
        );
    }

    #[test]
    fn panicked_job_does_not_poison_later_scopes() {
        let jobs = JobSystem::with_threads(2);
        let result = panic::catch_unwind(AssertUnwindSafe(|| {
            jobs.scope(|s| {
                s.spawn(|| panic!("job boom"));
            });
        }));
        assert!(result.is_err());
        // The waiting-list lock must not stay poisoned for the next scope.
        let ran = AtomicUsize::new(0);
        let ran_ref = &ran;
        jobs.scope(|s| {
            let parent = s.spawn_with_handle(|| {});
            s.spawn_after(&parent, move || {
                ran_ref.fetch_add(1, Ordering::Relaxed);
            });
        });
        assert_eq!(ran.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn parallel_for_each_mutates_all_items() {
        let jobs = JobSystem::with_threads(4);
        let mut data: Vec<u64> = (0..100_000).collect();
        jobs.parallel_for_each(&mut data, |x| *x = *x * 2 + 1);
        for (i, v) in data.iter().enumerate() {
            assert_eq!(*v, i as u64 * 2 + 1);
        }
        let mut empty: Vec<u32> = Vec::new();
        jobs.parallel_for_each(&mut empty, |x| *x += 1);
        let mut single = vec![41u32];
        jobs.parallel_for_each(&mut single, |x| *x += 1);
        assert_eq!(single, vec![42]);
    }

    #[test]
    fn single_thread_system_works() {
        let jobs = JobSystem::with_threads(1);
        let mut data: Vec<u32> = (0..1000).collect();
        jobs.parallel_for_each(&mut data, |x| *x += 5);
        assert_eq!(data[999], 1004);
    }

    #[test]
    fn priority_order_is_high_first_on_current_thread() {
        let jobs = JobSystem::current_thread_only();
        let order = Mutex::new(Vec::new());
        jobs.scope(|s| {
            s.spawn_priority(JobPriority::Low, || order.lock().unwrap().push("low"));
            s.spawn_priority(JobPriority::High, || order.lock().unwrap().push("high"));
            s.spawn_priority(JobPriority::Normal, || order.lock().unwrap().push("normal"));
        });
        assert_eq!(*order.lock().unwrap(), vec!["high", "normal", "low"]);
    }

    #[test]
    fn cancellation_skips_job_and_counts() {
        let jobs = JobSystem::current_thread_only();
        let before = jobs.stats();
        let token = CancellationToken::new();
        let ran = AtomicUsize::new(0);
        jobs.scope(|s| {
            s.spawn_cancellable(token.clone(), || {
                ran.fetch_add(1, Ordering::Relaxed);
            });
            token.cancel();
        });
        assert_eq!(ran.load(Ordering::Relaxed), 0);
        let after = jobs.stats();
        assert_eq!(after.spawned - before.spawned, 1);
        assert_eq!(after.cancelled - before.cancelled, 1);
        assert_eq!(after.completed - before.completed, 0);
    }

    #[test]
    fn dependency_runs_after_parent_on_current_thread() {
        let jobs = JobSystem::current_thread_only();
        let counter = AtomicUsize::new(0);
        jobs.scope(|s| {
            let parent = s.spawn_with_handle(|| {
                counter.fetch_add(1, Ordering::Relaxed);
            });
            let _child = s.spawn_after(&parent, || {
                counter.fetch_add(10, Ordering::Relaxed);
            });
        });
        assert_eq!(counter.load(Ordering::Relaxed), 11);
    }

    #[test]
    fn stats_count_completed_and_panicked() {
        let jobs = JobSystem::current_thread_only();
        let before = jobs.stats();
        let _ = panic::catch_unwind(AssertUnwindSafe(|| {
            jobs.scope(|s| {
                s.spawn(|| {});
                s.spawn(|| {});
                s.spawn(|| panic!("stats boom"));
            });
        }));
        let after = jobs.stats();
        assert_eq!(after.spawned - before.spawned, 3);
        assert_eq!(after.completed - before.completed, 2);
        assert_eq!(after.panicked - before.panicked, 1);
    }
}
