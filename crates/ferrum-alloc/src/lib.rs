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

    /// Allocate and zero-initialize a slice of `n` elements of type `T`.
    pub fn alloc_zeroed<T: Default>(&mut self, n: usize) -> Option<&mut [T]> {
        let slice = self.alloc_slice::<T>(n)?;
        for slot in slice.iter_mut() {
            slot.write(T::default());
        }
        // SAFETY: только что инициализировали каждый элемент; трансмутация
        // MaybeUninit<T> -> T для полностью инициализированных слотов валидна.
        Some(unsafe { &mut *(slice as *mut [std::mem::MaybeUninit<T>] as *mut [T]) })
    }
}

impl Default for BumpArena {
    fn default() -> Self {
        Self::new()
    }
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
pub use tracking::TrackingAllocator;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bump_respects_alignment() {
        let mut arena = BumpArena::with_block_size(4096);
        let s = arena.alloc_zeroed::<u128>(16).expect("alloc");
        assert_eq!(s.as_ptr() as usize % align_of::<u128>(), 0);
        assert!(s.iter().all(|v| *v == 0));
        let t = arena.alloc_zeroed::<u64>(7).expect("alloc");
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
        let small = arena.alloc_zeroed::<u8>(16).unwrap();
        assert_eq!(small.len(), 16);
        let big = arena.alloc_zeroed::<u8>(100_000).unwrap();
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
}
