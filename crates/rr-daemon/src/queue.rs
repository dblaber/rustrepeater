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
    /// The `hop_limit` this queued frame carries — for a Meshtastic relay, the
    /// heard copy's limit **minus one**, because the relay copy is the frame
    /// with the hop decremented (`fw:src/mesh/NextHopRouter.cpp:67`,
    /// `relay->hop_limit--` before the send that enqueues it). `None` for a
    /// frame with no hop field to compare (MeshCore, an operator send).
    ///
    /// It is what lets an upgraded copy replace this one: firmware drops the
    /// queued packet when a copy arrives with *more* hops left
    /// (`removePendingTXPacket(from, id, p->hop_limit)`,
    /// `fw:src/mesh/FloodingRouter.cpp:79-85` + `MeshPacketQueue.cpp:133-134`),
    /// so the comparison is between two hop limits, never a guess.
    pub hops: Option<u8>,

    /// Whether `not_before` may be drawn **again** when the radio could not send
    /// the item at its deadline, or has to be kept.
    ///
    /// Firmware re-times the front of the TX queue with a fresh draw of the same
    /// distribution it was first given (`fw:src/mesh/RadioLibInterface.cpp:710-735`,
    /// see `rustmesh_meshtastic::role::redraw_delay_ms`), so the answer travels with
    /// the packet instead of being guessed from the bytes: the delays this
    /// daemon queues are not one distribution.
    ///
    /// - `true` — a relay queued on the Meshtastic role model's contention
    ///   window. That is the distribution firmware re-draws, and re-drawing it
    ///   is what stops two relays waiting behind one transmit from both leaving
    ///   inside the next poll tick (`role = client` at SF11/250 spreads copies
    ///   over a ~12 s window; firing them together storms the air the window
    ///   exists to space them on).
    /// - `false` — a MeshCore forward, whose delay is a multiple of the frame's
    ///   own airtime. MeshCore's own core has no transmit-delay field at all
    ///   (`txAfter`/`tx_after` appear nowhere in `mc:src/`); its re-roll lives in
    ///   the radio wrapper that is not vendored, so a forward stays on the delay
    ///   that was read rather than being re-drawn on a model that was not.
    /// - `false` — a pinned `[relay] backoff_ms` (fact 33's lab escape hatch):
    ///   re-drawing it would silently retune a config whose whole point is a
    ///   deterministic delay.
    pub redraw: bool,

    /// The retry/overhear tracker's tag for this item, `0` when it is not
    /// tracked (every plain relay, every originated frame, every bridge
    /// shift). A tracked item's tag lets an echo heard later, or a copy
    /// further along, pull **this exact queued copy** out of the queue
    /// (`cancel_relays` on the tag) without touching any other packet's
    /// relay — the same job `mt_from`/`mt_id` do for the Meshtastic dupe
    /// path, but keyed to one tracked frame rather than to a packet identity.
    pub tag: u16,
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

    /// The next item to leave, without popping it.
    ///
    /// Firmware's `setTransmitDelay` reads `txQueue.getFront()` and re-times
    /// exactly that one packet (`fw:src/mesh/RadioLibInterface.cpp:711`), so a
    /// caller that has to re-roll a backoff needs the front, not a scan.
    pub fn front(&self) -> Option<&TxItem> {
        self.items.front()
    }

    /// Move the front item's earliest-TX instant to `at`, re-sorting if that
    /// made it later than its successor; returns the instant it had before.
    ///
    /// `None` when the queue is empty. This is the write half of
    /// [`TxQueue::front`]: a packet the radio could not send at its deadline
    /// waits a fresh window instead of leaving the moment the air frees.
    pub fn reschedule_front(&mut self, at: Instant) -> Option<Instant> {
        let old = {
            let f = self.items.front_mut()?;
            let old = f.not_before;
            f.not_before = at;
            old
        };
        self.resort();
        Some(old)
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Queued items in transmit order, for reporting and tests.
    pub fn iter(&self) -> std::collections::vec_deque::Iter<'_, TxItem> {
        self.items.iter()
    }

    #[allow(dead_code)] // public API of the library crate this module moved out of; the scan loop has no caller for it yet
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

    /// Remove the first queued Meshtastic relay of `(from, id)` whose hop limit
    /// is **below** `hops`; returns it, or `None` when nothing qualified.
    ///
    /// Firmware's hop-limit upgrade path
    /// (`fw:src/mesh/FloodingRouter.cpp:79-85` →
    /// `MeshPacketQueue::remove(from, id, true, true, hop_limit_lt)`): a copy
    /// overheard with more hops left than the one waiting to go out is worth
    /// more than ours, so ours is pulled from the queue and the better copy is
    /// relayed in its place. One packet is removed — firmware's `remove` returns
    /// the first match and stops.
    ///
    /// An item with no recorded hop limit (`TxItem::hops == None`) is never
    /// removed: there is nothing to compare, and dropping a queued relay on an
    /// assumption is worse than relaying a copy that did not need replacing.
    pub fn remove_relay_below(&mut self, from: u32, id: u32, hops: u8) -> Option<TxItem> {
        let at = self.items.iter().position(|i| {
            i.mt_from == Some(from) && i.mt_id == Some(id) && i.hops.is_some_and(|h| h < hops)
        })?;
        self.items.remove(at)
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
            self.resort();
        }
        n
    }

    /// Re-establish transmit order (priority, then earliest `not_before`) after
    /// an item's instant moved. Ties keep insertion order.
    fn resort(&mut self) {
        // An item pushed to the end of a window must not sit ahead of relays
        // that are ready sooner.
        let mut v: Vec<TxItem> = self.items.drain(..).collect();
        v.sort_by(|a, b| {
            b.priority
                .cmp(&a.priority)
                .then(a.not_before.cmp(&b.not_before))
        });
        self.items = v.into();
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
            hops: None,
            redraw: true,
            tag: 0,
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
            hops: None,
            redraw: true,
            tag: 0,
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

    /// The hop-limit upgrade primitive: a queued relay is pulled only by a copy
    /// with strictly more hops left, and never one whose hop limit is unknown.
    #[test]
    fn remove_relay_below_needs_a_strictly_higher_hop_limit() {
        let mut q = TxQueue::new(4);
        let mut relay = item_on(Priority::Relay, 1, 0);
        relay.mt_from = Some(0xAA);
        relay.mt_id = Some(7);
        relay.hops = Some(2); // the heard copy's 3, decremented (NextHopRouter.cpp:67)
        q.push(relay);

        // Equal is not an upgrade, and lower certainly is not.
        assert!(q.remove_relay_below(0xAA, 7, 2).is_none());
        assert!(q.remove_relay_below(0xAA, 7, 1).is_none());
        // Nor is a different packet or sender.
        assert!(q.remove_relay_below(0xAA, 8, 9).is_none());
        assert!(q.remove_relay_below(0xBB, 7, 9).is_none());
        assert_eq!(q.len(), 1, "none of those may touch the queue");

        // More hops left does.
        let pulled = q.remove_relay_below(0xAA, 7, 3).expect("3 > 2 replaces");
        assert_eq!((pulled.frame[0], pulled.hops), (1, Some(2)));
        assert!(q.is_empty());
    }

    /// A relay with no recorded hop limit cannot be compared, so an upgrade must
    /// not silently drop it — the alternative is losing a queued transmit on an
    /// assumption (MeshCore forwards and bridge shifts are `None`).
    #[test]
    fn a_relay_with_unknown_hop_limit_is_never_pulled() {
        let mut q = TxQueue::new(4);
        let mut relay = item_on(Priority::Relay, 1, 0);
        relay.mt_from = Some(0xAA);
        relay.mt_id = Some(7);
        relay.hops = None;
        q.push(relay);
        assert!(q.remove_relay_below(0xAA, 7, 255).is_none());
        assert_eq!(q.len(), 1);
    }

    /// The re-timed relay must yield the front to a relay that is ready sooner,
    /// and must not be popped early. This is the whole point of the pair: a
    /// packet the radio could not send at its deadline waits a fresh window
    /// instead of leaving the moment the air frees.
    #[test]
    fn reschedule_front_yields_to_a_relay_that_is_ready_sooner() {
        let now = Instant::now();
        let mut q = TxQueue::new(4);
        let mut late = item_on(Priority::Relay, 1, 0);
        late.not_before = now;
        let mut early = item_on(Priority::Relay, 2, 0);
        early.not_before = now + std::time::Duration::from_millis(10);
        q.push(late);
        q.push(early);
        // `front` is a peek: the queue is unchanged by looking at it.
        assert_eq!(q.front().map(|i| i.frame[0]), Some(1));
        assert_eq!(q.len(), 2);

        let push = std::time::Duration::from_millis(500);
        let old = q
            .reschedule_front(now + push)
            .expect("a non-empty queue has a front");
        assert_eq!(old, now, "the caller gets the instant it is replacing");
        // The re-timed relay is no longer next; the 10 ms one is.
        assert_eq!(q.front().map(|i| i.frame[0]), Some(2));
        let soon = now + std::time::Duration::from_millis(10);
        assert!(
            q.pop_ready(now).is_none(),
            "the new head is not due yet either — the queue never jumps ahead"
        );
        assert!(
            q.pop_ready(soon).is_some_and(|i| i.frame[0] == 2),
            "the earlier-relay goes first once it is due"
        );
        assert!(
            q.pop_ready(soon).is_none(),
            "the re-timed relay is still held back"
        );
        assert!(
            q.pop_ready(now + push).is_some_and(|i| i.frame[0] == 1),
            "and leaves once its fresh window closes"
        );
    }

    /// A direct-priority item is never overtaken by a re-timed relay, and only
    /// the front item's deadline moves — a scan that re-timed every pending
    /// relay would push the whole backlog past a packet that was already due.
    #[test]
    fn reschedule_front_moves_one_item_and_keeps_priority_order() {
        let now = Instant::now();
        let mut q = TxQueue::new(4);
        let mut a = item_on(Priority::Relay, 1, 0);
        a.not_before = now;
        let mut b = item_on(Priority::Relay, 2, 0);
        b.not_before = now + std::time::Duration::from_millis(20);
        q.push(a);
        q.push(b);
        // A relay is in front only because nothing else is queued.
        q.push(item_on(Priority::Direct, 9, 0));
        assert_eq!(q.front().map(|i| i.frame[0]), Some(9), "Direct leads");

        q.reschedule_front(now + std::time::Duration::from_millis(900));
        // The Direct item was the front, so it is the one that moved; the two
        // relays keep the deadlines they were queued with.
        let after: Vec<(u8, u64)> = q
            .iter()
            .map(|i| {
                (
                    i.frame[0],
                    i.not_before
                        .saturating_duration_since(now)
                        .as_millis()
                        .try_into()
                        .unwrap_or(u64::MAX),
                )
            })
            .collect();
        assert!(after[0].0 == 9 && after[0].1 >= 900, "{after:?}");
        assert_eq!(
            after[1..],
            [(1, 0), (2, 20)],
            "the queued relays are untouched"
        );
        assert!(q.reschedule_front(now).is_some());
    }

    /// An empty queue answers `None` to both halves, so the engine's re-draw
    /// hook cannot invent a transmit out of nothing.
    #[test]
    fn an_empty_queue_has_no_front_to_retime() {
        let mut q = TxQueue::new(4);
        assert!(q.front().is_none());
        assert!(q.reschedule_front(Instant::now()).is_none());
    }
}
