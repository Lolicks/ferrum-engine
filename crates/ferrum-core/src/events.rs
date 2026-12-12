//! Typed event queues (Level 1 extension point).
//!
//! Extensions and games communicate through typed events instead of
//! reaching into each other's types: a producer `send`s into the queue
//! for event type `E`, a consumer `drain`s it in its system. Queues are
//! plain in-memory FIFO buffers (single-threaded game loop); systems
//! that run in parallel should use their own synchronization upstream.

use std::collections::VecDeque;

/// FIFO queue of events of one type.
#[derive(Debug, Default)]
pub struct EventQueue<E> {
    queue: VecDeque<E>,
}

impl<E> EventQueue<E> {
    pub fn new() -> Self {
        Self {
            queue: VecDeque::new(),
        }
    }

    pub fn send(&mut self, event: E) {
        self.queue.push_back(event);
    }

    pub fn len(&self) -> usize {
        self.queue.len()
    }

    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    pub fn clear(&mut self) {
        self.queue.clear();
    }

    /// Peek at queued events without consuming them.
    pub fn iter(&self) -> impl Iterator<Item = &E> {
        self.queue.iter()
    }

    /// Consume all queued events in FIFO order (typical system drain).
    pub fn drain(&mut self) -> impl Iterator<Item = E> + '_ {
        self.queue.drain(..)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fifo_send_and_drain() {
        let mut q: EventQueue<u32> = EventQueue::new();
        assert!(q.is_empty());
        q.send(1);
        q.send(2);
        q.send(3);
        assert_eq!(q.len(), 3);
        assert_eq!(q.iter().copied().collect::<Vec<_>>(), vec![1, 2, 3]);
        let drained: Vec<u32> = q.drain().collect();
        assert_eq!(drained, vec![1, 2, 3]);
        assert!(q.is_empty());
        q.send(4);
        q.clear();
        assert!(q.is_empty());
    }
}
