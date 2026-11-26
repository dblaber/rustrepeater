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
    /// Meshtastic identity this relay was queued from (duplicate detection and
    /// dupe-handling keys). `None` for direct traffic and bridge shifts.
    pub mt_from: Option<u32>,
    /// Packet id of that relay, alongside `mt_from`.
    pub mt_id: Option<u32>,
    /// Receiver SNR (quarter-dB) of the frame that queued this relay, if the
    /// receiver measured one. Firmware reads it back out of the queued packet
    /// when clamping a pending relay to the late window (ROUTER_LATE), so the
    /// same field travels with the item here.
    pub snr4: Option<i8>,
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

    /// Insert by priority (Direct first) and, within a priority, by backoff
    /// time (earliest `not_before` first); drops the oldest Relay item when
    /// full.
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
        // Lower rank first: Direct before Relay; same priority — the item
        // whose `not_before` is earliest. Ties keep insertion order.
        let pos = self
            .items
            .iter()
            .position(|i| {
                item.priority > i.priority
                    || (item.priority == i.priority && item.not_before < i.not_before)
            })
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

    /// Remove queued items matching `pred`; returns how many were removed.
    ///
    /// This is the dupe-handling cancel path: the packet was already heard
    /// (or already rebroadcast) once by another node, so keeping our copy
    /// would put it on the air twice.
    pub fn cancel_relays(&mut self, mut pred: impl FnMut(&TxItem) -> bool) -> usize {
        let before = self.items.len();
        self.items.retain(|i| !pred(i));
        before - self.items.len()
    }

    /// Push each queued item matching `pred` out to `at(&item)`; returns how
    /// many were retargeted.
    ///
    /// The way the firmware's ROUTER_LATE path waits out a late window when a
    /// dupe copy arrives — the pending relay is moved to the end of the late
    /// window rather than transmitted at its original instant. The target is
    /// computed per item, because the clamp depends on the queued item's own
    /// SNR, not on the dupe's.
    pub fn retarget_relays(
        &mut self,
        mut pred: impl FnMut(&TxItem) -> bool,
        mut at: impl FnMut(&TxItem) -> Instant,
    ) -> usize {
        let mut n = 0;
        for i in self.items.iter_mut() {
            if pred(i) {
                i.not_before = at(i);
                n += 1;
            }
        }
        if n > 0 {
            // Re-sort after the move: an item pushed to the end of the late
            // window must not sit ahead of relays that are ready sooner.
            let mut v: Vec<TxItem> = self.items.drain(..).collect();
            v.sort_by(|a, b| {
                b.priority
                    .cmp(&a.priority)
                    .then(a.not_before.cmp(&b.not_before))
            });
            self.items = v.into();
        }
        n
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
            mt_from: None,
            mt_id: None,
            snr4: None,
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
            mt_from: None,
            mt_id: None,
            snr4: None,
        });
        assert!(q.pop_ready(Instant::now()).is_none());
        assert!(q.pop_ready(later).is_some());
    }

    #[test]
    fn cancel_relays_removes_only_matching_items() {
        let mut q = TxQueue::new(4);
        let mut relay = item_on(Priority::Relay, 1, 0);
        relay.mt_from = Some(0xAA);
        relay.mt_id = Some(7);
        let mut other = item_on(Priority::Relay, 2, 0);
        other.mt_from = Some(0xAA);
        other.mt_id = Some(8);
        q.push(relay);
        q.push(other);
        q.push(item_on(Priority::Direct, 3, 0));
        let n = q.cancel_relays(|i| i.mt_id == Some(7));
        assert_eq!(n, 1);
        assert_eq!(q.len(), 2);
        // The surviving relay and the direct item are unchanged.
        let frames: Vec<u8> = q.iter().map(|i| i.frame[0]).collect();
        // The direct item keeps the front; the surviving relay follows it.
        assert_eq!(frames, vec![3, 2]);
    }

    #[test]
    fn retarget_relays_pushes_not_before_out() {
        let mut q = TxQueue::new(4);
        let mut relay = item_on(Priority::Relay, 1, 0);
        relay.mt_from = Some(0xAA);
        relay.mt_id = Some(7);
        relay.not_before = Instant::now();
        q.push(relay);
        let at = Instant::now() + std::time::Duration::from_secs(3);
        let n = q.retarget_relays(|i| i.mt_id == Some(7), |_| at);
        assert_eq!(n, 1);
        assert!(q.iter().next().unwrap().not_before >= at);
        assert!(q.pop_ready(Instant::now()).is_none());
        assert!(q.pop_ready(at).is_some());
    }
}
