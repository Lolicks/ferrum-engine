//! Test/bench utilities: allocation counting for hot-path verification.
//!
//! A library cannot install a global allocator effectively by itself —
//! the final test/bench binary does it in its own crate root:
//!
//! ```ignore
//! #[global_allocator]
//! static GLOBAL: ferrum_test_utils::TrackingAllocator =
//!     ferrum_test_utils::TrackingAllocator::new();
//! ```
//!
//! Tests using that pattern must live in a dedicated integration-test
//! binary where the harness itself stays idle during the measured section.

pub use ferrum_alloc::TrackingAllocator;

/// Point-in-time copy of allocator counters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AllocationSnapshot {
    pub allocations: usize,
    pub deallocations: usize,
    pub total_bytes: usize,
    pub live_bytes: i64,
}

impl AllocationSnapshot {
    /// Allocations since `before` (wrapping, counter resets included).
    pub fn allocations_since(&self, before: &Self) -> usize {
        self.allocations.wrapping_sub(before.allocations)
    }

    pub fn bytes_since(&self, before: &Self) -> usize {
        self.total_bytes.wrapping_sub(before.total_bytes)
    }
}

pub fn snapshot(allocator: &TrackingAllocator) -> AllocationSnapshot {
    AllocationSnapshot {
        allocations: allocator.allocations(),
        deallocations: allocator.deallocations(),
        total_bytes: allocator.total_bytes_allocated(),
        live_bytes: allocator.live_bytes(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::alloc::{GlobalAlloc, Layout};

    #[test]
    fn snapshot_deltas_track_direct_calls() {
        let alloc = TrackingAllocator::new();
        let before = snapshot(&alloc);
        let layout = Layout::array::<u64>(4).unwrap();
        // SAFETY: layout валиден, dealloc с тем же layout ниже.
        let ptr = unsafe { alloc.alloc(layout) };
        assert!(!ptr.is_null());
        let mid = snapshot(&alloc);
        assert_eq!(mid.allocations_since(&before), 1);
        assert_eq!(mid.bytes_since(&before), layout.size());
        // SAFETY: ptr из alloc выше с тем же layout.
        unsafe { alloc.dealloc(ptr, layout) };
        assert_eq!(snapshot(&alloc).live_bytes, 0);
    }
}
