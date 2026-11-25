//! Small priority TX queue: relays wait behind direct/local traffic and
//! drop when the slot's airtime budget is spent.

use std::collections::VecDeque;
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Priority {
    /// Flood relay (we overheard someone else).
    Relay,
    /// Locally originated or explicitly injected.
    Direct,
}

#[derive(Debug, Clone)]
pub struct TxItem {
    pub priority: Priority,
    /// Full frame: 16-byte airframe header + payload, ready for the FIFO.
    pub frame: Vec<u8>,
    /// Estimated time-on-air, ms.
    pub airtime: std::time::Duration,
    /// Earliest TX time (relay backoff).
    pub not_before: Instant,
    /// Scan-plan slot index this frame must go out on. A multi-slot radio
    /// switches air parameters between dwells, so a queued relay that is
    /// transmitted after a slot switch would otherwise be sent on the
    /// wrong frequency/protocol.
    pub slot: usize,
}

#[derive(Debug)]
pub struct TxQueue {
    depth: usize,
    items: VecDeque<TxItem>,
}

impl TxQueue {
    pub fn new(depth: usize) -> Self {
        Self {
            depth,
            items: VecDeque::with_capacity(depth),
        }
    }

    /// Insert by priority (Direct first); drops the oldest Relay item when full.
    pub fn push(&mut self, item: TxItem) -> bool {
        if self.items.len() >= self.depth {
            // Relays are expendable: drop the oldest relay to make room.
            if let Some(pos) = self
                .items
                .iter()
                .position(|i| i.priority == Priority::Relay)
            {
                self.items.remove(pos);
            } else {
                return false; // all direct: reject new (relay) item
            }
        }
        let pos = self
            .items
            .iter()
            .position(|i| i.priority < item.priority)
            .unwrap_or(self.items.len());
        self.items.insert(pos, item);
        true
    }

    /// Next item whose backoff has elapsed (peek + pop), if any.
    pub fn pop_ready(&mut self, now: Instant) -> Option<TxItem> {
        if self.front_ready(now) {
            self.items.pop_front()
        } else {
            None
        }
    }

    pub fn front_ready(&self, now: Instant) -> bool {
        self.items.front().is_some_and(|i| i.not_before <= now)
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Queued items in transmit order, for reporting and tests.
    pub fn iter(&self) -> std::collections::vec_deque::Iter<'_, TxItem> {
        self.items.iter()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(p: Priority, marker: u8) -> TxItem {
        item_on(p, marker, 0)
    }

    fn item_on(p: Priority, marker: u8, slot: usize) -> TxItem {
        TxItem {
            priority: p,
            frame: vec![marker],
            airtime: std::time::Duration::from_millis(50),
            not_before: Instant::now(),
            slot,
        }
    }

    #[test]
    fn slot_survives_the_queue_and_ordering_is_preserved() {
        // The engine retunes to `item.slot` before TX, so the queue must not
        // lose or reorder the slot tag it carries.
        let mut q = TxQueue::new(4);
        q.push(item_on(Priority::Relay, 1, 1));
        q.push(item_on(Priority::Relay, 2, 2));
        assert_eq!(
            q.pop_ready(Instant::now()).map(|i| (i.frame[0], i.slot)),
            Some((1, 1))
        );
        assert_eq!(
            q.pop_ready(Instant::now()).map(|i| (i.frame[0], i.slot)),
            Some((2, 2))
        );
    }

    #[test]
    fn direct_precedes_relay() {
        let mut q = TxQueue::new(4);
        q.push(item(Priority::Relay, 1));
        q.push(item(Priority::Direct, 2));
        let first = q.pop_ready(Instant::now()).unwrap();
        assert_eq!(first.priority, Priority::Direct);
    }

    #[test]
    fn full_queue_evicts_oldest_relay() {
        let mut q = TxQueue::new(2);
        q.push(item(Priority::Relay, 1));
        q.push(item(Priority::Relay, 2));
        assert!(q.push(item(Priority::Relay, 3)));
        assert_eq!(q.len(), 2);
        assert_eq!(q.items[0].frame[0], 2); // oldest relay (1) evicted
        let mut q = TxQueue::new(2);
        q.push(item(Priority::Direct, 1));
        q.push(item(Priority::Direct, 2));
        assert!(!q.push(item(Priority::Relay, 3))); // no expendable slot
    }

    #[test]
    fn backoff_respected() {
        let mut q = TxQueue::new(2);
        let later = Instant::now() + std::time::Duration::from_secs(5);
        q.push(TxItem {
            priority: Priority::Relay,
            frame: vec![9],
            airtime: std::time::Duration::from_millis(50),
            not_before: later,
            slot: 0,
        });
        assert!(q.pop_ready(Instant::now()).is_none());
        assert!(q.pop_ready(later).is_some());
    }
}
