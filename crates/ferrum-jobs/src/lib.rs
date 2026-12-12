//! Work-stealing job system for ferrum-engine.
//!
//! Long-lived worker threads steal from a global injector and from each
//! other's deques (crossbeam-deque). Work is submitted inside
//! [`JobSystem::scope`], which blocks until every spawned job — including
//! nested jobs spawned by jobs — has finished, then re-raises the first
//! job panic (if any) on the calling thread. Scoped jobs may borrow data
//! that outlives the scope; the scope guarantees completion before return.

use std::any::Any;
use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crossbeam_deque::{Injector, Steal, Stealer, Worker};

type Task = Box<dyn FnOnce() + Send + 'static>;

struct ScopeState {
    pending: std::sync::atomic::AtomicUsize,
    panic: Mutex<Option<Box<dyn Any + Send>>>,
}

/// Handle passed to the scope closure; `spawn` jobs onto the system.
pub struct Scope<'env> {
    injector: Arc<Injector<Task>>,
    state: Arc<ScopeState>,
    _env: std::marker::PhantomData<&'env ()>,
}

impl<'env> Scope<'env> {
    /// Spawn a job. Jobs may borrow data valid for `'env` (the scope's
    /// enclosing frame); the scope will not return until the job completes.
    pub fn spawn<F>(&self, job: F)
    where
        F: FnOnce() + Send + 'env,
    {
        self.state.pending.fetch_add(1, Ordering::SeqCst);
        let state = Arc::clone(&self.state);
        let wrapped = move || {
            let result = panic::catch_unwind(AssertUnwindSafe(job));
            if let Err(payload) = result {
                let mut slot = state.panic.lock().unwrap();
                if slot.is_none() {
                    *slot = Some(payload);
                }
            }
            state.pending.fetch_sub(1, Ordering::SeqCst);
        };
        let boxed: Box<dyn FnOnce() + Send + 'env> = Box::new(wrapped);
        // SAFETY: lifetime erasure to 'static. Sound because `JobSystem::scope`
        // above (and below) waits for `pending` to reach zero — with SeqCst
        // ordering — before returning, and the 'env frame outlives that wait.
        // The same guarantee scoped threads provide, enforced by the counter
        // rather than by the type system. Nested spawns increment the counter
        // before their parent job decrements it, so the counter cannot hit
        // zero while borrows are still reachable from a running job.
        let erased: Box<dyn FnOnce() + Send + 'static> = unsafe { std::mem::transmute(boxed) };
        self.injector.push(erased);
    }
}

/// Long-lived work-stealing pool.
pub struct JobSystem {
    injector: Arc<Injector<Task>>,
    stealers: Arc<[Stealer<Task>]>,
    shutdown: Arc<AtomicBool>,
    handles: Mutex<Vec<std::thread::JoinHandle<()>>>,
    num_threads: usize,
}

impl JobSystem {
    /// Pool with `available_parallelism` workers (main thread also helps
    /// inside scopes).
    pub fn new() -> Self {
        let n = std::thread::available_parallelism()
            .map(|v| v.get())
            .unwrap_or(1);
        Self::with_threads(n)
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
        let injector = Arc::new(Injector::new());
        let shutdown = Arc::new(AtomicBool::new(false));
        // Создаём все Worker до запуска потоков, чтобы список Stealer был
        // неизменяемым Arc<[Stealer]> без мьютексных снимков в горячем цикле.
        let workers: Vec<Worker<Task>> = (0..num_threads).map(|_| Worker::new_fifo()).collect();
        let stealers: Arc<[Stealer<Task>]> =
            Arc::from(workers.iter().map(|w| w.stealer()).collect::<Vec<_>>());
        let mut handles = Vec::with_capacity(num_threads);
        for (idx, worker) in workers.into_iter().enumerate() {
            let injector_c = Arc::clone(&injector);
            let stealers_c = Arc::clone(&stealers);
            let shutdown_c = Arc::clone(&shutdown);
            let handle = std::thread::Builder::new()
                .name(format!("ferrum-jobs-{idx}"))
                .spawn(move || worker_loop(worker, idx, &injector_c, &stealers_c, &shutdown_c))
                .expect("failed to spawn job worker thread");
            handles.push(handle);
        }
        Self {
            injector,
            stealers,
            shutdown,
            handles: Mutex::new(handles),
            num_threads,
        }
    }

    pub fn num_threads(&self) -> usize {
        self.num_threads
    }

    /// Run `f` with a [`Scope`]; blocks until all spawned jobs finish.
    /// The calling thread participates in execution while waiting.
    /// Re-raises the first job panic after all jobs complete.
    pub fn scope<'env, F, R>(&self, f: F) -> R
    where
        F: FnOnce(&Scope<'env>) -> R,
    {
        let state = Arc::new(ScopeState {
            pending: std::sync::atomic::AtomicUsize::new(0),
            panic: Mutex::new(None),
        });
        let scope = Scope {
            injector: Arc::clone(&self.injector),
            state: Arc::clone(&state),
            _env: std::marker::PhantomData,
        };
        let result = f(&scope);
        // Помогаем выполнять задачи, пока счётчик не упадёт до нуля,
        // включая вложенные задачи, порождённые во время ожидания.
        let helper = Worker::new_fifo();
        while state.pending.load(Ordering::SeqCst) > 0 {
            if !try_run_one(&helper, 0, &self.injector, &self.stealers) {
                std::hint::spin_loop();
                std::thread::yield_now();
            }
        }
        drop(scope);
        if let Some(payload) = state.panic.lock().unwrap().take() {
            panic::resume_unwind(payload);
        }
        result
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
                let _ = h.join();
            }
        }
    }
}

/// Попробовать выполнить одну задачу: своя очередь → injector → чужие очереди.
fn try_run_one(
    worker: &Worker<Task>,
    self_idx: usize,
    injector: &Injector<Task>,
    stealers: &[Stealer<Task>],
) -> bool {
    // Сначала своя очередь (глубина, локальность).
    if let Some(task) = worker.pop() {
        task();
        return true;
    }
    // Затем батч из глобального инжектора.
    match injector.steal_batch_and_pop(worker) {
        Steal::Success(task) => {
            task();
            return true;
        }
        Steal::Empty | Steal::Retry => {}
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
    injector: &Injector<Task>,
    stealers: &[Stealer<Task>],
    shutdown: &AtomicBool,
) {
    let mut idle_spins = 0u32;
    loop {
        if try_run_one(&worker, idx, injector, stealers) {
            idle_spins = 0;
            continue;
        }
        if shutdown.load(Ordering::SeqCst) {
            // Если в injector ещё что-то осталось — не выходим с задачами.
            if injector.is_empty() {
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
                // Вложенный спавн изнутри задачи: Scope сюда не пробрасываем —
                // проверяем через отдельную задачу ниже.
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
}
