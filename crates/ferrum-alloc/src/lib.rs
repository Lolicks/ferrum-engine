//! Arena allocators for ferrum-engine.
//!
//! Own allocators (bump / pool / slab) layered on top of the system allocator.
//! The engine never installs a `#[global_allocator]` (ADR-0004): that is the
//! final application's choice. Everything here is optimization-verified by
//! benchmarks on stage 1; hot paths must not touch the system allocator in
//! steady state.

use std::alloc::Layout;
use std::ptr::NonNull;

const DEFAULT_BLOCK_SIZE: usize = 64 * 1024;
/// Базовое выравнивание блоков: покрывает align всех обычных типов.
/// Для layout с align > 64 выделяется отдельный блок с точным layout.
const BLOCK_ALIGN: usize = 64;

// ---------------------------------------------------------------------------
// BumpArena
// ---------------------------------------------------------------------------

struct Block {
    ptr: NonNull<u8>,
    layout: Layout,
}

impl Block {
    fn len(&self) -> usize {
        self.layout.size()
    }
}

impl Drop for Block {
    fn drop(&mut self) {
        // SAFETY: блок выделен через alloc с этим же layout и ещё не освобождён.
        unsafe { std::alloc::dealloc(self.ptr.as_ptr(), self.layout) };
    }
}

/// Chunked bump allocator for per-frame data.
///
/// `reset()` is O(1) (cursor rewind): previously handed-out blocks are kept
/// and reused, so in steady state `alloc` performs zero system allocations.
/// References into the arena must not outlive the frame they were allocated
/// in, and must not be used after `reset()` — same contract as classic arena
/// allocators. Blocks themselves never move, so a reference stays valid
/// across further allocations within the same frame.
pub struct BumpArena {
    blocks: Vec<Block>,
    block_size: usize,
    cur_block: usize,
    cur_offset: usize,
}

impl BumpArena {
    /// Empty arena with 64 KiB blocks (created lazily on first allocation).
    pub fn new() -> Self {
        Self::with_block_size(DEFAULT_BLOCK_SIZE)
    }

    pub fn with_block_size(block_size: usize) -> Self {
        // Минимум блока — BLOCK_ALIGN, иначе align_up остатка не сойдётся.
        let block_size = block_size.max(BLOCK_ALIGN);
        Self {
            blocks: Vec::new(),
            block_size,
            cur_block: 0,
            cur_offset: 0,
        }
    }

    /// Number of blocks currently held (grows during warm-up, then stable).
    pub fn block_count(&self) -> usize {
        self.blocks.len()
    }

    /// Total bytes covered by all blocks.
    pub fn capacity_bytes(&self) -> usize {
        self.blocks.iter().map(Block::len).sum()
    }

    /// O(1) rewind to the first block. Does not free memory.
    pub fn reset(&mut self) {
        self.cur_block = 0;
        self.cur_offset = 0;
    }

    fn align_up(offset: usize, align: usize) -> usize {
        // align — степень двойки (гарантируется Layout).
        offset.next_multiple_of(align)
    }

    fn push_block(&mut self, min_len: usize, align: usize) -> usize {
        let align = if align > BLOCK_ALIGN {
            align
        } else {
            BLOCK_ALIGN
        };
        let len = min_len.max(self.block_size).next_multiple_of(align);
        let layout = Layout::from_size_align(len, align).expect("arena block layout must be valid");
        // SAFETY: layout валиден; проверяем нуль-указатель ниже.
        let ptr = unsafe { std::alloc::alloc(layout) };
        let ptr = NonNull::new(ptr).expect("arena block allocation failed");
        self.blocks.push(Block { ptr, layout });
        self.blocks.len() - 1
    }

    /// Allocate `layout` bytes. Returns `None` only if `layout.size() == 0`
    /// is not the case and alignment arithmetic overflows (defensive).
    ///
    /// # Safety-caller contract
    /// The caller must treat the memory as frame-scoped: it stays valid until
    /// the next `reset()` that rewinds past it, and must be fully consumed
    /// (initialized) by the caller — this returns uninitialized memory.
    pub fn alloc_layout(&mut self, layout: Layout) -> Option<NonNull<u8>> {
        let size = layout.size();
        let align = layout.align();
        // Ищем место в текущем блоке, затем в последующих (переиспользование
        // после reset), иначе создаём новый блок.
        loop {
            if self.cur_block >= self.blocks.len() {
                let idx = self.push_block(size + align, align);
                self.cur_block = idx;
                self.cur_offset = 0;
            }
            let start = Self::align_up(self.cur_offset, align);
            let end = start.checked_add(size)?;
            if end <= self.blocks[self.cur_block].len() {
                self.cur_offset = end;
                let base = self.blocks[self.cur_block].ptr.as_ptr();
                // SAFETY: start выровнен относительно базы блока (база выровнена
                // не хуже align по построению в push_block), память внутри блока.
                return NonNull::new(unsafe { base.add(start) });
            }
            // Блок не помещается: переходим к следующему существующему,
            // если есть; push_block в начале цикла создаст новый при исчерпании.
            self.cur_block += 1;
            self.cur_offset = 0;
        }
    }

    /// Allocate an uninitialized slice of `n` elements of type `T`.
    pub fn alloc_slice<T>(&mut self, n: usize) -> Option<&mut [std::mem::MaybeUninit<T>]> {
        let layout = Layout::array::<T>(n).ok()?;
        let raw = self.alloc_layout(layout)?;
        let ptr = raw.as_ptr().cast::<std::mem::MaybeUninit<T>>();
        // SAFETY: память выделена под layout массива T, выровнена; ссылка
        // живёт до reset(), что является контрактом арены (см. документацию).
        Some(unsafe { std::slice::from_raw_parts_mut(ptr, n) })
    }

    /// Allocate a slice of `n` elements of type `T`, initialized with
    /// `T::default()` (not necessarily all-zero bytes for arbitrary `T`).
    pub fn alloc_default<T: Default>(&mut self, n: usize) -> Option<&mut [T]> {
        let slice = self.alloc_slice::<T>(n)?;
        for slot in slice.iter_mut() {
            slot.write(T::default());
        }
        // SAFETY: только что инициализировали каждый элемент; трансмутация
        // MaybeUninit<T> -> T для полностью инициализированных слотов валидна.
        Some(unsafe { &mut *(slice as *mut [std::mem::MaybeUninit<T>] as *mut [T]) })
    }

    /// Deprecated alias: the method initializes with `T::default()`, not
    /// zero bytes, so the name promised more than it did.
    #[deprecated(note = "use alloc_default: this initializes with T::default(), not zero bytes")]
    pub fn alloc_zeroed<T: Default>(&mut self, n: usize) -> Option<&mut [T]> {
        self.alloc_default(n)
    }
}

impl Default for BumpArena {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Linear / Frame aliases (bump semantics with distinct usage contracts)
// ---------------------------------------------------------------------------

/// Linear allocator: bump allocation, freed wholesale by `reset()`.
/// Alias of [`BumpArena`] — the allocation strategy is identical; the name
/// documents the intended usage discipline (allocate-only, bulk reset).
pub type LinearAllocator = BumpArena;

/// Per-frame allocator: bump allocation during a frame, `reset()` at frame
/// end. Alias of [`BumpArena`] (blocks are retained and reused across frames,
/// so steady state performs zero system allocations).
pub type FrameAllocator = BumpArena;

// ---------------------------------------------------------------------------
// StackAllocator
// ---------------------------------------------------------------------------

/// Fixed-capacity LIFO stack allocator with mark/pop discipline.
///
/// Unlike the bump arena, memory is released incrementally by popping to a
/// previously taken [`StackAllocator::mark`]. The buffer never grows after
/// construction, so handed-out references stay valid until popped past.
/// `alloc_*` returns `None` when the request does not fit — bounds are
/// always checked. Not thread-safe by design (single stack per thread/task);
/// use [`acquire_scratch`] for thread-local scratch space.
pub struct StackAllocator {
    buf: Vec<u8>,
    offset: usize,
}

impl StackAllocator {
    /// Fixed capacity in bytes (buffer allocated once, zeroed).
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            buf: vec![0u8; capacity],
            offset: 0,
        }
    }

    pub fn capacity(&self) -> usize {
        self.buf.len()
    }

    pub fn used(&self) -> usize {
        self.offset
    }

    pub fn mark(&self) -> usize {
        self.offset
    }

    /// Pop back to `mark`. Returns false (no-op) if `mark` is beyond the
    /// current offset (programming error, kept non-panicking in release).
    pub fn pop_to_mark(&mut self, mark: usize) -> bool {
        if mark > self.offset {
            return false;
        }
        self.offset = mark;
        true
    }

    pub fn reset(&mut self) {
        self.offset = 0;
    }

    pub fn alloc_layout(&mut self, layout: Layout) -> Option<NonNull<u8>> {
        let start = self.offset.next_multiple_of(layout.align());
        let end = start.checked_add(layout.size())?;
        if end > self.buf.len() {
            return None;
        }
        self.offset = end;
        NonNull::new(unsafe { self.buf.as_mut_ptr().add(start) })
    }

    pub fn alloc_slice<T>(&mut self, n: usize) -> Option<&mut [std::mem::MaybeUninit<T>]> {
        let layout = Layout::array::<T>(n).ok()?;
        let raw = self.alloc_layout(layout)?;
        let ptr = raw.as_ptr().cast::<std::mem::MaybeUninit<T>>();
        // SAFETY: диапазон внутри фиксированного буфера, пометки стека
        // гарантируют вызывающему дисциплину LIFO (как у всех arena-аллокаторов движка).
        Some(unsafe { std::slice::from_raw_parts_mut(ptr, n) })
    }
}

// ---------------------------------------------------------------------------
// ScratchAllocator (thread-local pool of bump arenas)
// ---------------------------------------------------------------------------

thread_local! {
    static SCRATCH_POOL: std::cell::RefCell<Vec<BumpArena>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// RAII handle to a thread-local scratch arena; returned to the pool on drop.
pub struct ScratchGuard {
    arena: Option<BumpArena>,
}

impl std::ops::Deref for ScratchGuard {
    type Target = BumpArena;
    fn deref(&self) -> &BumpArena {
        self.arena.as_ref().expect("scratch guard already returned")
    }
}

impl std::ops::DerefMut for ScratchGuard {
    fn deref_mut(&mut self) -> &mut BumpArena {
        self.arena.as_mut().expect("scratch guard already returned")
    }
}

impl Drop for ScratchGuard {
    fn drop(&mut self) {
        if let Some(mut arena) = self.arena.take() {
            arena.reset();
            SCRATCH_POOL.with(|pool| {
                let mut pool = pool.borrow_mut();
                if pool.len() < 4 {
                    pool.push(arena);
                }
            });
        }
    }
}

/// Acquire a thread-local scratch arena (reset on return to the pool).
pub fn acquire_scratch() -> ScratchGuard {
    let arena = SCRATCH_POOL
        .with(|pool| pool.borrow_mut().pop())
        .unwrap_or_default();
    ScratchGuard { arena: Some(arena) }
}

/// Convenience: run `f` with a scratch arena borrowed for the call.
pub fn scratch_with<R>(f: impl FnOnce(&mut BumpArena) -> R) -> R {
    let mut guard = acquire_scratch();
    f(&mut guard)
}

// ---------------------------------------------------------------------------
// Pool
// ---------------------------------------------------------------------------

/// Free-list pool of reusable values (e.g. buffers, command lists).
/// `obtain` returns a recycled value when available, else `T::default()`.
pub struct Pool<T: Default> {
    free: Vec<T>,
}

impl<T: Default> Pool<T> {
    pub fn new() -> Self {
        Self { free: Vec::new() }
    }

    /// Number of values currently parked in the pool.
    pub fn available(&self) -> usize {
        self.free.len()
    }

    pub fn obtain(&mut self) -> T {
        self.free.pop().unwrap_or_default()
    }

    pub fn release(&mut self, value: T) {
        self.free.push(value);
    }
}

impl<T: Default> Default for Pool<T> {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Slab
// ---------------------------------------------------------------------------

/// Slab allocator: dense slots with LIFO reuse of freed indices.
/// Indices are stable; iteration skips empty slots.
pub struct Slab<T> {
    slots: Vec<Option<T>>,
    free: Vec<u32>,
    alive: usize,
}

impl<T> Slab<T> {
    pub fn new() -> Self {
        Self {
            slots: Vec::new(),
            free: Vec::new(),
            alive: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.alive
    }

    pub fn is_empty(&self) -> bool {
        self.alive == 0
    }

    /// Insert and return the slot index (reuses the most recently freed slot).
    pub fn insert(&mut self, value: T) -> u32 {
        self.alive += 1;
        if let Some(idx) = self.free.pop() {
            self.slots[idx as usize] = Some(value);
            idx
        } else {
            let idx = u32::try_from(self.slots.len()).expect("slab index overflow");
            self.slots.push(Some(value));
            idx
        }
    }

    pub fn get(&self, idx: u32) -> Option<&T> {
        self.slots.get(idx as usize).and_then(|s| s.as_ref())
    }

    pub fn get_mut(&mut self, idx: u32) -> Option<&mut T> {
        self.slots.get_mut(idx as usize).and_then(|s| s.as_mut())
    }

    pub fn contains(&self, idx: u32) -> bool {
        self.get(idx).is_some()
    }

    /// Remove the value at `idx`, freeing the slot for reuse.
    pub fn remove(&mut self, idx: u32) -> Option<T> {
        let slot = self.slots.get_mut(idx as usize)?;
        let value = slot.take()?;
        self.free.push(idx);
        self.alive -= 1;
        Some(value)
    }

    /// Iterate live values in slot order (deterministic for a given op history).
    pub fn iter(&self) -> impl Iterator<Item = &T> {
        self.slots.iter().filter_map(|s| s.as_ref())
    }
}

impl<T> Default for Slab<T> {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// TrackingAllocator (feature = "track-alloc")
// ---------------------------------------------------------------------------

#[cfg(feature = "track-alloc")]
pub mod tracking {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};

    /// Counting wrapper over the system allocator.
    ///
    /// Only effective when installed by the final binary/test harness via
    /// `#[global_allocator]` — a library alone cannot install it (ADR-0004).
    /// Cheap enough for debug/bench builds; not part of release builds.
    pub struct TrackingAllocator {
        inner: System,
        allocations: AtomicUsize,
        deallocations: AtomicUsize,
        total_bytes: AtomicUsize,
        live_bytes: AtomicI64,
    }

    /// Point-in-time allocator counters snapshot.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub struct AllocStats {
        pub allocations: usize,
        pub deallocations: usize,
        pub total_bytes: usize,
        pub live_bytes: i64,
    }

    impl TrackingAllocator {
        pub const fn new() -> Self {
            Self {
                inner: System,
                allocations: AtomicUsize::new(0),
                deallocations: AtomicUsize::new(0),
                total_bytes: AtomicUsize::new(0),
                live_bytes: AtomicI64::new(0),
            }
        }

        pub fn allocations(&self) -> usize {
            self.allocations.load(Ordering::Relaxed)
        }

        pub fn deallocations(&self) -> usize {
            self.deallocations.load(Ordering::Relaxed)
        }

        /// Cumulative bytes ever allocated (monotonic).
        pub fn total_bytes_allocated(&self) -> usize {
            self.total_bytes.load(Ordering::Relaxed)
        }

        pub fn live_bytes(&self) -> i64 {
            self.live_bytes.load(Ordering::Relaxed)
        }

        pub fn stats(&self) -> AllocStats {
            AllocStats {
                allocations: self.allocations(),
                deallocations: self.deallocations(),
                total_bytes: self.total_bytes_allocated(),
                live_bytes: self.live_bytes(),
            }
        }

        /// Leak check for quiescent debug/test processes: Ok iff no live
        /// allocations remain. Racy if other threads still allocate —
        /// call only when the process is stopped/quiesced.
        pub fn check_no_leaks(&self) -> Result<(), i64> {
            let live = self.live_bytes();
            if live == 0 { Ok(()) } else { Err(live) }
        }

        pub fn reset_counters(&self) {
            self.allocations.store(0, Ordering::Relaxed);
            self.deallocations.store(0, Ordering::Relaxed);
            self.total_bytes.store(0, Ordering::Relaxed);
            // live_bytes не сбрасываем: он отражает баланс живых аллокаций,
            // сброс дал бы ложный ноль при живых объектах.
        }

        fn on_alloc(&self, layout: Layout) {
            self.allocations.fetch_add(1, Ordering::Relaxed);
            self.total_bytes.fetch_add(layout.size(), Ordering::Relaxed);
            self.live_bytes
                .fetch_add(layout.size() as i64, Ordering::Relaxed);
        }

        fn on_dealloc(&self, layout: Layout) {
            self.deallocations.fetch_add(1, Ordering::Relaxed);
            self.live_bytes
                .fetch_sub(layout.size() as i64, Ordering::Relaxed);
        }
    }

    impl Default for TrackingAllocator {
        fn default() -> Self {
            Self::new()
        }
    }

    // SAFETY: делегируем System, счётчики — атомики; инварианты GlobalAlloc сохранены.
    unsafe impl GlobalAlloc for TrackingAllocator {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            let ptr = unsafe { self.inner.alloc(layout) };
            if !ptr.is_null() {
                self.on_alloc(layout);
            }
            ptr
        }

        unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
            let ptr = unsafe { self.inner.alloc_zeroed(layout) };
            if !ptr.is_null() {
                self.on_alloc(layout);
            }
            ptr
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            if !ptr.is_null() {
                self.on_dealloc(layout);
            }
            unsafe { self.inner.dealloc(ptr, layout) }
        }

        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            let new_ptr = unsafe { self.inner.realloc(ptr, layout, new_size) };
            if !new_ptr.is_null() {
                // Успешный realloc трактуем как dealloc(old) + alloc(new),
                // при ptr==null — чистый alloc (контракт GlobalAlloc).
                if ptr.is_null() {
                    let new_layout =
                        Layout::from_size_align(new_size, layout.align()).unwrap_or(layout);
                    self.on_alloc(new_layout);
                } else {
                    self.on_dealloc(layout);
                    let new_layout =
                        Layout::from_size_align(new_size, layout.align()).unwrap_or(layout);
                    self.on_alloc(new_layout);
                }
            }
            new_ptr
        }
    }

    // ptr::eq не нужен; TrackingAllocator не требует ничего сверх Send/Sync-атомиков.
    // (System уже Send+Sync.)
    const _: fn() = || {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<TrackingAllocator>();
    };
}

#[cfg(feature = "track-alloc")]
pub use tracking::{AllocStats, TrackingAllocator};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bump_respects_alignment() {
        let mut arena = BumpArena::with_block_size(4096);
        let s = arena.alloc_default::<u128>(16).expect("alloc");
        assert_eq!(s.as_ptr() as usize % align_of::<u128>(), 0);
        assert!(s.iter().all(|v| *v == 0));
        let t = arena.alloc_default::<u64>(7).expect("alloc");
        assert_eq!(t.as_ptr() as usize % align_of::<u64>(), 0);
    }

    #[test]
    fn bump_reset_reuses_memory_without_growth() {
        let mut arena = BumpArena::with_block_size(4096);
        let first = arena
            .alloc_layout(Layout::array::<u64>(128).unwrap())
            .unwrap();
        let blocks_after_first = arena.block_count();
        arena.reset();
        let second = arena
            .alloc_layout(Layout::array::<u64>(128).unwrap())
            .unwrap();
        assert_eq!(first, second, "reset must rewind to the same address");
        assert_eq!(arena.block_count(), blocks_after_first);
    }

    #[test]
    fn bump_oversize_allocation_gets_own_block() {
        let mut arena = BumpArena::with_block_size(1024);
        let small = arena.alloc_default::<u8>(16).unwrap();
        assert_eq!(small.len(), 16);
        let big = arena.alloc_default::<u8>(100_000).unwrap();
        assert_eq!(big.len(), 100_000);
        assert!(arena.block_count() >= 2);
    }

    #[test]
    fn pool_recycles_values() {
        let mut pool: Pool<Vec<u32>> = Pool::new();
        let mut v = pool.obtain();
        v.push(42);
        pool.release(v);
        assert_eq!(pool.available(), 1);
        let v2 = pool.obtain();
        assert_eq!(v2, vec![42]);
        assert_eq!(pool.available(), 0);
        // Пустой pool создаёт default.
        assert!(pool.obtain().is_empty());
    }

    #[test]
    fn slab_reuses_freed_slots_lifo() {
        let mut slab = Slab::new();
        let a = slab.insert("a");
        let b = slab.insert("b");
        assert_eq!(slab.len(), 2);
        assert_eq!(slab.remove(a), Some("a"));
        assert!(!slab.contains(a));
        let c = slab.insert("c");
        assert_eq!(c, a, "freed slot must be reused first");
        assert_eq!(slab.get(b), Some(&"b"));
        assert_eq!(slab.get(c), Some(&"c"));
        let values: Vec<_> = slab.iter().copied().collect();
        assert_eq!(values, vec!["c", "b"]);
    }

    #[cfg(feature = "track-alloc")]
    #[test]
    fn tracking_counts_direct_calls() {
        use std::alloc::GlobalAlloc;
        let alloc = TrackingAllocator::new();
        let layout = Layout::array::<u32>(8).unwrap();
        // SAFETY: layout валиден, dealloc с тем же layout ниже.
        let ptr = unsafe { alloc.alloc(layout) };
        assert!(!ptr.is_null());
        assert_eq!(alloc.allocations(), 1);
        assert_eq!(alloc.live_bytes(), layout.size() as i64);
        // SAFETY: ptr из alloc выше с тем же layout.
        unsafe { alloc.dealloc(ptr, layout) };
        assert_eq!(alloc.deallocations(), 1);
        assert_eq!(alloc.live_bytes(), 0);
    }
    #[test]
    fn stack_mark_pop_reuses_memory() {
        let mut stack = StackAllocator::with_capacity(1024);
        let base_ptr = {
            let base = stack.alloc_slice::<u32>(4).unwrap();
            base.as_mut_ptr()
        };
        let mark = stack.mark();
        let inner = stack.alloc_slice::<u64>(8).unwrap();
        assert!(!inner.is_empty());
        assert!(stack.used() > mark);
        assert!(stack.pop_to_mark(mark));
        let again = stack.alloc_slice::<u64>(8).unwrap();
        // Тот же регион отдаётся повторно после pop.
        assert_eq!(again.as_mut_ptr() as *mut u8, unsafe {
            (base_ptr as *mut u8).add(16)
        });
        // Вне ёмкости — None, не паника и не UB.
        assert!(stack.alloc_slice::<u8>(10_000).is_none());
        assert!(!stack.pop_to_mark(usize::MAX));
    }

    #[test]
    fn scratch_guard_returns_arena_to_pool() {
        let ptr1 = {
            let mut guard = acquire_scratch();
            let slice = guard.alloc_default::<u32>(4).unwrap();
            slice[0] = 42;
            slice.as_ptr()
        };
        let ptr2 = {
            let mut guard = acquire_scratch();
            let slice = guard.alloc_default::<u32>(4).unwrap();
            slice.as_ptr()
        };
        assert_eq!(ptr1, ptr2, "scratch arena must be recycled per thread");
        let value = scratch_with(|arena| {
            arena.alloc_default::<u8>(3).unwrap()[0] = 7;
            123u32
        });
        assert_eq!(value, 123);
    }

    #[cfg(feature = "track-alloc")]
    #[test]
    fn tracking_stats_and_leak_check() {
        use std::alloc::GlobalAlloc;
        let alloc = TrackingAllocator::new();
        assert_eq!(alloc.check_no_leaks(), Ok(()));
        let layout = Layout::array::<u64>(4).unwrap();
        // SAFETY: layout валиден, dealloc с тем же layout ниже.
        let ptr = unsafe { alloc.alloc(layout) };
        assert!(!ptr.is_null());
        let stats = alloc.stats();
        assert_eq!(stats.allocations, 1);
        assert_eq!(stats.live_bytes, layout.size() as i64);
        assert_eq!(alloc.check_no_leaks(), Err(layout.size() as i64));
        // SAFETY: ptr из alloc выше с тем же layout.
        unsafe { alloc.dealloc(ptr, layout) };
        assert_eq!(alloc.check_no_leaks(), Ok(()));
        assert_eq!(alloc.stats().deallocations, 1);
    }
}
