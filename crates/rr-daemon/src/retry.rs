//! Relay retries: send a relayed flood frame again until a downstream relay
//! is heard repeating it (an echo).
//!
//! Ported from the reference firmware's `yayrf-core/src/retry.rs` — the
//! flood-retry half. **Not** part of this port (deliberately absent): directed
//! retries (`direct`, a MeshCore path or a Meshtastic `next_hop`), unicast
//! retries (`unicast`), `defer`/`defer_n`, `detour`, the named-relay `until`
//! set, `last`/`alt`, and the answer rule. Those all hang off machinery this
//! daemon does not have (a next-hop table, per-packet directed sends); the
//! flood echo — the rule a real repeater's retries follow — is what lands
//! here, and [`RetryMode::parse`] refuses the rest.
//!
//! A frame is tracked when it is queued for relay ([`Retries::track`]). After
//! each send ([`Retries::on_sent`]) the next attempt is queued with a delay;
//! hearing the same packet with a smaller remaining hop budget than ours
//! ([`Retries::heard`]) means a relay further on has it, and the retries
//! stop. A frame whose budget is already zero is never tracked: no relay can
//! repeat it, so there is no echo to wait for.
//!
//! Modes:
//!
//! - `keymind`: KeymindCascade's flood retry (`Mesh::getFloodRetryAttemptDelay`):
//!   the airtime of a full frame plus 20 times the frame's airtime plus 0-200 %
//!   of the frame's airtime as jitter, the same for every attempt.
//! - The echo window, used by every other mode: wait about as long as a
//!   downstream relay takes to repeat the frame (its airtime twice, a full
//!   ROUTER contention window, 250 ms of margin), doubling per attempt, plus
//!   up to one window of jitter.
//! - `heard`: echo timing, but any copy heard after our first send stops the
//!   retries, a sibling relay's included: in a dense mesh the neighbours
//!   usually have the packet by then, and the downstream echo is often lost in
//!   the same congestion (MS48 simulation, 2026-11-22). A neighbour is a relay
//!   byte heard on a relayed frame within [`NEIGHBOUR_MS`]; a packet's holders
//!   are the relay bytes heard on its copies, before or after ours.
//! - `backbone`: echo timing, but only a copy from one of our backbone
//!   neighbours stops it: up to three relaying neighbours heard within
//!   [`BACKBONE_MS`] that score highest, on MeshCore by how many distinct
//!   nodes stand next to them in the flood paths we hear, on Meshtastic by how
//!   many relayed copies we hear from them (halved each hour). Until a
//!   neighbour scores 2 it behaves as the echo rule.
//! - `auto`: `backbone`, at any distance for packets that carry a hop budget
//!   (Meshtastic), only near their origin for floods that do not (MeshCore), a
//!   little farther where few relays hear us ([`RetryConfig::resolved`]).
//!
//! On Meshtastic a downstream relay may not decrement the hop limit, so after
//! our first send a copy with an equal hop limit also counts as the echo,
//! unless it came from the relay we got the packet from or carries our own
//! relay byte ([`Retries::set_upstream`]).
//!
//! `path` limits retries to frames that have taken at most that many hops,
//! counting our relay (KeymindCascade `flood.retry.path`), so only relays near
//! the origin retry.
//!
//! The edge rule (`edge`): a frame every relaying neighbour has already been
//! heard with (a leaf, or a packet the neighbours relayed first) has no relay
//! left to echo it, so `count` retries would all run out. It gets `edge`
//! attempts instead, and only when a client (a node heard originating a packet
//! directly, never relaying) was heard within `client` minutes: such a client
//! may hear only us. `edge off` gives every frame `count`, as KeymindCascade
//! does.
//!
//! `duct` stops retries during a ducting event, when far relays are heard
//! directly for hours and every retry reaches many more receivers. The
//! distinct relaying neighbours heard in each 10-minute bucket are compared
//! with a slow baseline (about six hours, learned only outside events): an
//! event is on while the last complete bucket is at or above `duct` percent of
//! the baseline and at least [`DUCT_MIN_RISE`] neighbours above it.
//!
//! Every counter here is a **transmit attempt**, never a delivery: an echo is
//! evidence a neighbour has the packet, and running out of attempts is not
//! evidence nobody does.

use std::sync::OnceLock;
use std::time::Instant;

/// Frames tracked at once (KeymindCascade: 6 flood slots per radio profile).
pub const SLOTS: usize = 6;
/// Most attempts after the first send.
pub const MAX_COUNT: u8 = 15;
/// `path` value that disables the hop gate.
pub const PATH_ANY: u8 = 0xFF;
/// `edge` value that disables the edge rule.
pub const EDGE_OFF: u8 = 0xFF;
/// Clients remembered.
const CLIENTS: usize = 16;
/// An entry with no activity this long is dropped (its frame was lost from
/// the transmit queue, or a slot was reused).
const STALE_MS: u64 = 300_000;
/// `CWmax` of the Meshtastic contention window.
const CW_MAX_SLOTS: u64 = 2 * 8;
/// A relay byte counts as a neighbour this long after it was last heard.
pub const NEIGHBOUR_MS: u64 = 15 * 60_000;
/// Relaying neighbours remembered.
const NEIGHBOURS: usize = 24;
/// A neighbour counts for `backbone` this long after it was last heard.
pub const BACKBONE_MS: u64 = 60 * 60_000;
/// Lowest score for a backbone neighbour.
const BACKBONE_MIN: u16 = 2;
/// Relayed-copy counts halve this often.
const COPIES_HALF_MS: u64 = 60 * 60_000;
/// Path adjacency is kept for between one and two of these.
const ADJ_AGE_MS: u64 = 3 * 60 * 60_000;
/// `auto`'s path limit for floods with no hop budget of their own.
const AUTO_UNBOUNDED_PATH: u8 = 2;
/// The same on a sparse node ([`Retries::sparse`]).
const AUTO_SPARSE_PATH: u8 = 4;
/// Relaying neighbours at most for a sparse node: the relay we got a flood
/// from does not count as having covered our side
/// ([`Retries::track_from`]), and `auto` lifts its path limit
/// ([`RetryConfig::resolved`]).
const SPARSE_MAX: usize = 3;
/// Holders of recent packets not tracked yet.
const RECENT: usize = 8;
/// Ducting watch bucket, ms.
const DUCT_BUCKET_MS: u64 = 600_000;
/// Buckets of baseline before the ducting watch gives a verdict.
pub const DUCT_MIN_BUCKETS: u16 = 6;
/// An event needs at least this many more neighbours than the baseline.
pub const DUCT_MIN_RISE: u16 = 3;
/// Baseline smoothing: each bucket moves it 1/this of the way.
const DUCT_EWMA: u32 = 36;

/// Monotonic milliseconds since this process first asked — the clock every
/// `now` parameter in this module is measured against. The daemon's queue and
/// its `Instant`s are independent of it; only the retry state reads this one,
/// and consistently.
pub fn now_ms() -> u64 {
    static BASE: OnceLock<Instant> = OnceLock::new();
    BASE.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// The jitter source the delays draw from: a uniform integer in `[0, n)`,
/// matching MeshCore's `RNG::nextInt(0, n)` (the reference's own rule). The
/// engine draws from the OS; tests draw from a seeded counter, so every delay
/// a test sees is reproducible.
pub trait Jitter {
    fn next_below(&mut self, n: u32) -> u32;
}

/// Delay policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetryMode {
    /// No retries.
    Off,
    /// KeymindCascade's fixed delay.
    Keymind,
    /// Echo timing; any copy heard after our first send stops it.
    Heard,
    /// Echo timing; stops once a backbone neighbour has the packet.
    Backbone,
    /// [`RetryConfig::resolved`]: `Backbone`, with `path` any for a protocol
    /// whose packets carry a hop budget, tightened for floods that do not.
    Auto,
}

impl RetryMode {
    /// Config name. `echo` is deliberately absent: the reference could not
    /// select it either — alone it gained nothing in simulation for more
    /// airtime — so [`RetryMode::parse`] refuses it.
    pub fn name(self) -> &'static str {
        match self {
            RetryMode::Off => "off",
            RetryMode::Keymind => "keymind",
            RetryMode::Heard => "heard",
            RetryMode::Backbone => "backbone",
            RetryMode::Auto => "auto",
        }
    }

    /// From the config name.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "off" => Some(RetryMode::Off),
            "keymind" => Some(RetryMode::Keymind),
            "heard" => Some(RetryMode::Heard),
            "backbone" => Some(RetryMode::Backbone),
            "auto" => Some(RetryMode::Auto),
            _ => None,
        }
    }
}

/// Retry settings — the pure half of `[retry]`. The serde table in
/// `config::Retry` resolves into this (an absent `count` means 2 when the mode
/// is on, 0 when it is off).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetryConfig {
    /// Delay policy; [`RetryMode::Off`] disables retries.
    pub mode: RetryMode,
    /// Attempts after the first send.
    pub count: u8,
    /// Most hops taken (ours included) for a frame to be retried;
    /// [`PATH_ANY`] for no limit.
    pub path: u8,
    /// Attempts for a frame no relaying neighbour still lacks; [`EDGE_OFF`]
    /// for `count`.
    pub edge: u8,
    /// Edge attempts only while a client was heard within this many minutes;
    /// 0 for always.
    pub client: u16,
    /// No retries while the relaying neighbours heard are at or above this
    /// percent of their baseline (a ducting event); 0 for no limit.
    pub duct: u8,
    /// MeshCore: stand in at once for overheard directed packets that do not
    /// name us, by a way known to work forward. Consumed by the engine's
    /// overhear path; nothing in this module reads it.
    pub overhear: bool,
}

impl Default for RetryConfig {
    /// The off shape: no retries, and nothing to configure. A run whose file
    /// says nothing about `[retry]` gets exactly this, which is what keeps
    /// every existing run's air behaviour byte-identical.
    fn default() -> Self {
        Self {
            mode: RetryMode::Off,
            count: 0,
            path: PATH_ANY,
            edge: EDGE_OFF,
            client: 360,
            duct: 0,
            overhear: false,
        }
    }
}

impl RetryConfig {
    /// The settings `auto` stands for: `backbone`, with `path` any for a
    /// protocol whose packets carry a hop budget (`hop_limited`, Meshtastic),
    /// at most 2 for one whose floods do not (MeshCore), or at most 4 when
    /// `sparse` (few relays hear us). Simulation (reference
    /// `docs/plans/2026-11-22-retry-evaluation.md` 13, 16, 18): on MS48
    /// retrying at any distance is best; on the New York MeshCore mesh only
    /// path-limited retries survive load and ducting.
    pub fn resolved(self, hop_limited: bool, sparse: bool) -> Self {
        if self.mode != RetryMode::Auto {
            return self;
        }
        let path = if hop_limited {
            PATH_ANY
        } else if sparse && self.path >= AUTO_UNBOUNDED_PATH {
            AUTO_SPARSE_PATH
        } else {
            self.path.min(AUTO_UNBOUNDED_PATH)
        };
        Self {
            mode: RetryMode::Backbone,
            path,
            ..self
        }
    }

    /// Whether a frame that has taken `hops` hops (ours included) and has
    /// `budget` hops left may be retried. A frame with no budget left is never
    /// retried: no relay can repeat it, so there is no echo to wait for.
    pub fn eligible(&self, hops: u8, budget: u8) -> bool {
        self.mode != RetryMode::Off
            && self.count > 0
            && budget > 0
            && (self.path == PATH_ANY || hops <= self.path)
    }

    /// Delay before attempt `attempt` (1 = the first retry) of a frame whose
    /// airtime is `air_ms`, on a full frame's `full_ms` and a slot of
    /// `slot_ms`, with `jitter` drawn per attempt.
    pub fn delay_ms(
        &self,
        attempt: u8,
        air_ms: u64,
        full_ms: u64,
        slot_ms: u64,
        jitter: &mut impl Jitter,
    ) -> u64 {
        match self.mode {
            RetryMode::Off => 0,
            RetryMode::Keymind => {
                full_ms + 20 * air_ms + air_ms * jitter.next_below(201) as u64 / 100
            }
            RetryMode::Heard | RetryMode::Backbone | RetryMode::Auto => {
                let window = 2 * air_ms + CW_MAX_SLOTS * slot_ms + 250;
                let shift = attempt.saturating_sub(1).min(4);
                let w32 = u32::try_from(window).unwrap_or(u32::MAX);
                (window << shift) + jitter.next_below(w32) as u64
            }
        }
    }
}

/// KeymindCascade's flood retry cap for a relayed MeshCore packet type
/// (`Mesh::applyFloodRetryAttemptPolicy`, repeater defaults): group text gets
/// the full count; responses, direct text, anonymous requests and path returns
/// 2 once relayed; requests and adverts none; anything else 1.
pub fn keymind_mc_cap(payload_type: u8) -> u8 {
    use rustmesh_meshcore::{
        PT_ADVERT, PT_ANON_REQ, PT_GRP_TXT, PT_PATH, PT_REQ, PT_RESPONSE, PT_TXT_MSG,
    };
    match payload_type {
        PT_GRP_TXT => MAX_COUNT,
        PT_RESPONSE | PT_TXT_MSG | PT_ANON_REQ | PT_PATH => 2,
        PT_REQ | PT_ADVERT => 0,
        _ => 1,
    }
}

/// Counters. Every `sent` is a transmit **attempt**, never a delivery.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RetryStats {
    /// Frames tracked.
    pub tracked: u32,
    /// Retry transmissions.
    pub sent: u32,
    /// Sequences stopped by an echo (a copy further along, or — in `heard` —
    /// any copy after our send).
    pub echoed: u32,
    /// Sequences that used every attempt without an echo.
    pub exhausted: u32,
    /// Frames not tracked because every slot was busy.
    pub full: u32,
    /// Frames tracked under the edge rule.
    pub edge: u32,
    /// Frames not tracked under the edge rule (no client heard, or `edge 0`).
    pub leaf: u32,
    /// Packets not tracked, or attempts not queued, during a ducting event.
    pub ducted: u32,
    /// Sequences stopped by a backbone (`until`) relay's copy.
    pub held: u32,
}

/// `id` is in a 256-bit relay set.
fn has(set: &[u32; 8], id: u8) -> bool {
    set[id as usize / 32] & (1 << (id % 32)) != 0
}

/// `id` is one of the relays named in `set` (0 names none).
pub fn named(set: &[u8; 3], id: u8) -> bool {
    id != 0 && set.contains(&id)
}

/// A relaying neighbour.
#[derive(Clone, Copy, Debug)]
struct Neighbour {
    id: u8,
    last: u64,
    /// Relayed copies heard from it, halved every [`COPIES_HALF_MS`].
    copies: u16,
    /// Nodes seen next to it in flood paths (MeshCore).
    adj: Adj,
}

impl Neighbour {
    /// Backbone score: its degree in the paths we hear when there are any
    /// (MeshCore), else the copies it relayed.
    fn score(&self) -> u16 {
        match self.adj.degree() {
            0 => self.copies,
            d => d,
        }
    }
}

/// Nodes seen beside one node in flood paths, as 128-bit sets of their first
/// byte: the current [`ADJ_AGE_MS`] and the one before, so a link no path
/// shows for that long is forgotten.
#[derive(Clone, Copy, Debug, Default)]
struct Adj {
    cur: [u32; 4],
    prev: [u32; 4],
}

impl Adj {
    fn add(&mut self, b: u8) {
        self.cur[(b & 127) as usize / 32] |= 1 << (b % 32);
    }

    fn degree(&self) -> u16 {
        (0..4)
            .map(|i| (self.cur[i] | self.prev[i]).count_ones())
            .sum::<u32>() as u16
    }

    fn age(&mut self) {
        self.prev = self.cur;
        self.cur = [0; 4];
    }
}

/// Distinct relaying neighbours per 10-minute bucket against a slow baseline
/// (`duct`).
#[derive(Debug, Default)]
pub struct DuctWatch {
    /// Bucket number of `cur`.
    bucket: u64,
    /// Relay bytes heard in the current bucket.
    cur: [u32; 8],
    /// Neighbours in the last complete bucket.
    pub last: u16,
    /// Baseline, sixteenths of a neighbour.
    base_x16: u32,
    /// Buckets in the baseline.
    n: u16,
    /// The last complete bucket was an event.
    pub on: bool,
}

impl DuctWatch {
    fn roll(&mut self, now: u64, pct: u8) {
        let b = now / DUCT_BUCKET_MS;
        if b <= self.bucket {
            return;
        }
        if self.bucket > 0 || self.cur != [0; 8] {
            let c = self.cur.iter().map(|w| w.count_ones()).sum::<u32>() as u16;
            self.last = c;
            let base = self.base_x16 / 16;
            self.on = pct > 0
                && self.n >= DUCT_MIN_BUCKETS
                && c as u32 * 100 >= base * pct as u32
                && c as u32 >= base + DUCT_MIN_RISE as u32;
            if !self.on {
                let x = c as u32 * 16;
                self.base_x16 = if self.n == 0 {
                    x
                } else {
                    (self.base_x16 * (DUCT_EWMA - 1) + x) / DUCT_EWMA
                };
                self.n = self.n.saturating_add(1);
            }
        }
        self.cur = [0; 8];
        self.bucket = b;
    }

    /// A relayed frame was heard from relay byte `relay`.
    pub fn note(&mut self, relay: u8, now: u64, pct: u8) {
        self.roll(now, pct);
        self.cur[relay as usize / 32] |= 1 << (relay % 32);
    }

    /// An event is on.
    pub fn ducting(&mut self, now: u64, pct: u8) -> bool {
        self.roll(now, pct);
        pct > 0 && self.on
    }

    /// Baseline, neighbours. Read by the ducting tests and a bench that
    /// wants to see the watch's slow average; nothing in the daemon does.
    #[allow(dead_code)]
    pub fn baseline(&self) -> u16 {
        (self.base_x16 / 16) as u16
    }
}

#[derive(Clone, Debug)]
struct Entry {
    tag: u16,
    key: u64,
    budget: u8,
    left: u8,
    attempt: u8,
    /// A retry copy is in the transmit queue under `tag`.
    queued: bool,
    /// The first send went out.
    sent: bool,
    /// Any copy heard after the first send stops it (`Heard`).
    any_copy: bool,
    /// Relay bytes heard carrying this packet, as a 256-bit set.
    holders: [u32; 8],
    /// Relay byte we got it from, and ours (Meshtastic): an equal hop limit
    /// from anyone else after our send is the echo.
    upstream: Option<(u8, u8)>,
    /// Relays whose copy alone stops it (the backbone when tracked); all 0
    /// for the mode's own rule.
    until: [u8; 3],
    touched: u64,
}

/// Tracked frames.
#[derive(Debug, Default)]
pub struct Retries {
    entries: Vec<Entry>,
    /// Relaying neighbours.
    neighbours: Vec<Neighbour>,
    /// When relayed-copy counts were last halved.
    copies_halved: u64,
    /// Nodes seen beside us in flood paths (MeshCore), for `auto`.
    own_adj: Adj,
    /// When path adjacency last aged.
    adj_aged: u64,
    /// Holders of recent packets not tracked yet: key, relay-byte set.
    recent: Vec<(u64, [u32; 8])>,
    recent_next: usize,
    /// Clients heard originating directly: id byte, last heard.
    clients: Vec<(u8, u64)>,
    /// Last time a client that does not name itself (MeshCore group text)
    /// was heard originating directly.
    anon_client: Option<u64>,
    /// Ducting watch (`duct`).
    pub duct: DuctWatch,
    next_tag: u16,
    /// Counters.
    pub stats: RetryStats,
}

impl Retries {
    /// Track a frame queued for relay; returns its transmit-queue tag, or 0
    /// when it is not tracked. `key` names the packet (protocol identity),
    /// `hops` how many it has taken including ours, `budget` the hop budget
    /// left in our copy, `cap` limits the attempts below `count` (per packet
    /// type, [`keymind_mc_cap`]).
    pub fn track(
        &mut self,
        cfg: &RetryConfig,
        now: u64,
        key: u64,
        hops: u8,
        budget: u8,
        cap: u8,
    ) -> u16 {
        self.track_from(cfg, now, key, hops, budget, cap, 0)
    }

    /// [`Retries::track`] for a copy relayed to us by `from` (relay byte or
    /// path hash; 0 when unknown). That relay already has it and will not
    /// repeat it, so where few relays hear us it does not count among the
    /// relays whose copy stops ours (the backbone).
    #[allow(clippy::too_many_arguments)] // the reference's own shape: key,
                                         // budget and cap are three separate
                                         // protocol facts, not one struct.
    pub fn track_from(
        &mut self,
        cfg: &RetryConfig,
        now: u64,
        key: u64,
        hops: u8,
        budget: u8,
        cap: u8,
        from: u8,
    ) -> u16 {
        if !cfg.eligible(hops, budget) || cap == 0 {
            return 0;
        }
        if self.busy(cfg, now) {
            return 0;
        }
        let holders = self
            .recent
            .iter()
            .find(|r| r.0 == key)
            .map_or([0; 8], |r| r.1);
        // Flood retries only: the relays whose copy stops it.
        let mut until = if cfg.mode == RetryMode::Backbone {
            self.backbone(now)
        } else {
            [0; 3]
        };
        // Where few relays hear us the relay we got it from does not count:
        // on a chain every neighbour is backbone and the one behind us always
        // has it. With it the only one named, the mode's own rule decides.
        if self.sparse(now) {
            until = until.map(|b| if b == from { 0 } else { b });
        }
        let held = until.iter().any(|&b| b != 0 && has(&holders, b));
        let left = if held || self.covered(&holders, now) {
            // Edge attempts stop on the mode's own rule.
            until = [0; 3];
            match self.edge_left(cfg, now, held) {
                Some(n) => n,
                None => return 0,
            }
        } else {
            cfg.count
        };
        self.entries
            .retain(|e| now.saturating_sub(e.touched) < STALE_MS && e.key != key);
        self.next_tag = self.next_tag.wrapping_add(1).max(1);
        let e = Entry {
            tag: self.next_tag,
            key,
            budget,
            left: left.min(cap),
            attempt: 0,
            queued: false,
            sent: false,
            any_copy: cfg.mode == RetryMode::Heard,
            holders,
            upstream: None,
            until,
            touched: now,
        };
        if self.entries.len() >= SLOTS {
            self.stats.full = self.stats.full.wrapping_add(1);
            return 0;
        }
        self.entries.push(e);
        self.stats.tracked = self.stats.tracked.wrapping_add(1);
        self.next_tag
    }

    /// Attempts for a packet no neighbour still lacks (`held`: a backbone
    /// neighbour has it), under the edge rule; `None` for none.
    fn edge_left(&mut self, cfg: &RetryConfig, now: u64, held: bool) -> Option<u8> {
        match cfg.edge {
            EDGE_OFF if held => None,
            EDGE_OFF => Some(cfg.count),
            e if e > 0 && self.client_near(cfg, now) => {
                self.stats.edge = self.stats.edge.wrapping_add(1);
                Some(e)
            }
            _ => {
                self.stats.leaf = self.stats.leaf.wrapping_add(1);
                None
            }
        }
    }

    /// The tracked packet under `tag` is held by the nodes whose first
    /// bytes are `ids` (the path of the MeshCore copy we relay). When one of
    /// them stops its retries (the backbone), it is a packet the backbone
    /// has: the edge rule decides its attempts.
    pub fn seen_by(&mut self, cfg: &RetryConfig, tag: u16, ids: &[u8], now: u64) {
        let Some(i) = self.entries.iter().position(|e| e.tag == tag) else {
            return;
        };
        let hit = {
            let e = &self.entries[i];
            ids.iter().any(|&b| named(&e.until, b))
        };
        if !hit {
            return;
        }
        match self.edge_left(cfg, now, true) {
            Some(n) => {
                let e = &mut self.entries[i];
                e.left = e.left.min(n);
                e.until = [0; 3];
            }
            None => {
                self.entries.swap_remove(i);
            }
        }
    }

    /// A copy of packet `key` whose path names the node with first byte
    /// `id` (MeshCore): when that node is one whose copy stops a tracked
    /// packet, stop it. Returns the tag of its queued retry copy, if any.
    pub fn held_by(&mut self, key: u64, id: u8) -> Option<u16> {
        let i = self
            .entries
            .iter()
            .position(|e| e.key == key && named(&e.until, id))?;
        let e = self.entries.swap_remove(i);
        self.stats.held = self.stats.held.wrapping_add(1);
        e.queued.then_some(e.tag)
    }

    /// Our backbone neighbours: up to three relaying neighbours heard within
    /// [`BACKBONE_MS`] with the highest scores, at least [`BACKBONE_MIN`]
    /// (0 for an empty place).
    pub fn backbone(&self, now: u64) -> [u8; 3] {
        let mut out = [(0u16, 0u8); 3];
        for n in self.neighbours.iter() {
            let s = n.score();
            if now.saturating_sub(n.last) >= BACKBONE_MS || s < BACKBONE_MIN {
                continue;
            }
            if let Some(at) = out.iter().position(|o| s > o.0) {
                out.copy_within(at..2, at + 1);
                out[at] = (s, n.id);
            }
        }
        out.map(|o| o.1)
    }

    /// A flood's path as heard, as the first byte of each hash (MeshCore);
    /// `own` is ours. The nodes beside each of our neighbours in it count
    /// toward its degree, and the nodes beside us (the last one, whom we
    /// heard, and any around our own hash) toward ours.
    pub fn note_path(&mut self, ids: &[u8], own: u8, now: u64) {
        if now.saturating_sub(self.adj_aged) >= ADJ_AGE_MS {
            self.adj_aged = now;
            self.own_adj.age();
            self.neighbours.iter_mut().for_each(|n| n.adj.age());
        }
        let beside = |i: usize| [i.wrapping_sub(1), i + 1].map(|j| ids.get(j).copied());
        for (i, &id) in ids.iter().enumerate() {
            if id == own {
                for b in beside(i).into_iter().flatten().filter(|&b| b != own) {
                    self.own_adj.add(b);
                }
                continue;
            }
            let Some(n) = self.neighbours.iter_mut().find(|n| n.id == id) else {
                continue;
            };
            for b in beside(i).into_iter().flatten().filter(|&b| b != id) {
                n.adj.add(b);
            }
        }
        if let Some(&last) = ids.last().filter(|&&b| b != own) {
            self.own_adj.add(last);
        }
    }

    /// A tag for a frame tracked elsewhere (`overhear`), unique among ours.
    pub fn fresh_tag(&mut self) -> u16 {
        self.next_tag = self.next_tag.wrapping_add(1).max(1);
        self.next_tag
    }

    /// A tracked frame (first send or retry) finished sending. Returns the
    /// next attempt to queue: delay after `now` in ms, and the tag. `air_ms`
    /// is the frame's airtime, `full_ms` a full frame's (Keymind), `slot_ms`
    /// the egress slot's slot time (the echo window's contention term).
    #[allow(clippy::too_many_arguments)] // the delay is priced from three
                                         // airtime facts the caller measured;
                                         // folding them into a struct would
                                         // move the measurement, not hide it.
    pub fn on_sent(
        &mut self,
        cfg: &RetryConfig,
        tag: u16,
        now: u64,
        air_ms: u64,
        full_ms: u64,
        slot_ms: u64,
        jitter: &mut impl Jitter,
    ) -> Option<(u64, u16)> {
        let i = self.entries.iter().position(|e| e.tag == tag)?;
        self.entries[i].sent = true;
        let (retry, left) = {
            let e = &self.entries[i];
            (e.attempt > 0, e.left)
        };
        if retry {
            self.stats.sent = self.stats.sent.wrapping_add(1);
        }
        let more = left > 0 && cfg.mode != RetryMode::Off;
        let gated = more && self.busy(cfg, now);
        if !more || gated {
            if cfg.mode != RetryMode::Off && !gated {
                self.stats.exhausted = self.stats.exhausted.wrapping_add(1);
            }
            self.entries.swap_remove(i);
            return None;
        }
        let e = &mut self.entries[i];
        e.left -= 1;
        e.attempt += 1;
        e.queued = true;
        e.touched = now;
        let delay = cfg.delay_ms(e.attempt, air_ms, full_ms, slot_ms, jitter);
        Some((delay, e.tag))
    }

    /// The tracked packet under `tag` came from relay byte `from`, and ours
    /// is `own` (Meshtastic): see the module docs.
    pub fn set_upstream(&mut self, tag: u16, from: u8, own: u8) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.tag == tag) {
            e.upstream = Some((from, own));
        }
    }

    /// The packet `key` was heard with `budget` hops left, relayed by
    /// `relay` (Meshtastic relay byte, `None` on MeshCore). When that is less
    /// than our copy had, a relay further on repeated it: stop retrying. On
    /// Meshtastic an equal budget after our send from a relay that is not the
    /// upstream one counts too. In `Heard` mode any copy after our first send
    /// stops it.
    /// Returns the tag of a queued retry copy to remove from the transmit
    /// queue. A first send still queued is left alone (we relay once, as
    /// without retries).
    pub fn heard(&mut self, key: u64, budget: u8, relay: Option<u8>) -> Option<u16> {
        let level = |e: &Entry| match (e.upstream, relay) {
            (Some((from, own)), Some(r)) => e.sent && budget == e.budget && r != from && r != own,
            _ => false,
        };
        // An entry with relays named (`backbone`) waits for them.
        let i = self.entries.iter().position(|e| {
            e.key == key
                && e.until == [0; 3]
                && (budget < e.budget || (e.any_copy && e.sent) || level(e))
        })?;
        let e = self.entries.swap_remove(i);
        self.stats.echoed = self.stats.echoed.wrapping_add(1);
        e.queued.then_some(e.tag)
    }

    /// A copy of packet `key` was heard from relay byte `relay` (`relayed`:
    /// a relay sent it, not its origin). Notes the neighbour and the holder,
    /// and stops a tracked packet whose named relays (the backbone) include
    /// `relay`. Returns the tag to remove from the transmit queue, if any.
    pub fn heard_from(
        &mut self,
        cfg: &RetryConfig,
        key: u64,
        relay: u8,
        relayed: bool,
        now: u64,
    ) -> Option<u16> {
        if relayed {
            self.duct.note(relay, now, cfg.duct);
            self.clients.retain(|c| c.0 != relay);
            if now.saturating_sub(self.copies_halved) >= COPIES_HALF_MS {
                self.copies_halved = now;
                self.neighbours.iter_mut().for_each(|n| n.copies /= 2);
            }
            match self.neighbours.iter_mut().find(|n| n.id == relay) {
                Some(n) => {
                    n.last = now;
                    n.copies = n.copies.saturating_add(1);
                }
                None => {
                    if self.neighbours.len() >= NEIGHBOURS {
                        let oldest = (0..self.neighbours.len())
                            .min_by_key(|&i| self.neighbours[i].last)
                            .unwrap_or(0);
                        self.neighbours.swap_remove(oldest);
                    }
                    self.neighbours.push(Neighbour {
                        id: relay,
                        last: now,
                        copies: 1,
                        adj: Adj::default(),
                    });
                }
            }
        }
        let bit = |set: &mut [u32; 8]| set[relay as usize / 32] |= 1 << (relay % 32);
        let Some(i) = self.entries.iter().position(|e| e.key == key) else {
            match self.recent.iter_mut().find(|r| r.0 == key) {
                Some(r) => bit(&mut r.1),
                None => {
                    let mut set = [0; 8];
                    bit(&mut set);
                    if self.recent.len() < RECENT {
                        self.recent.push((key, set));
                    } else {
                        self.recent[self.recent_next] = (key, set);
                    }
                    self.recent_next = (self.recent_next + 1) % RECENT;
                }
            }
            return None;
        };
        bit(&mut self.entries[i].holders);
        if named(&self.entries[i].until, relay) {
            let e = self.entries.swap_remove(i);
            self.stats.held = self.stats.held.wrapping_add(1);
            return e.queued.then_some(e.tag);
        }
        None
    }

    /// A node was heard originating a packet directly; `id` is its first
    /// public key byte (MeshCore) or node number byte (Meshtastic), `None`
    /// when the packet does not name its sender. Relaying neighbours are not
    /// clients.
    pub fn heard_client(&mut self, id: Option<u8>, now: u64) {
        let Some(id) = id else {
            self.anon_client = Some(now);
            return;
        };
        if self.neighbours.iter().any(|n| n.id == id) {
            return;
        }
        match self.clients.iter_mut().find(|c| c.0 == id) {
            Some(c) => c.1 = now,
            None => {
                if self.clients.len() >= CLIENTS {
                    let oldest = (0..self.clients.len())
                        .min_by_key(|&i| self.clients[i].1)
                        .unwrap_or(0);
                    self.clients.swap_remove(oldest);
                }
                self.clients.push((id, now));
            }
        }
    }

    /// Clients heard within the `client` window; unnamed ones count as one.
    pub fn clients(&self, cfg: &RetryConfig, now: u64) -> usize {
        let win = cfg.client as u64 * 60_000;
        let recent = |t: u64| now.saturating_sub(t) < win;
        self.clients.iter().filter(|c| recent(c.1)).count()
            + usize::from(self.anon_client.is_some_and(recent))
    }

    fn client_near(&self, cfg: &RetryConfig, now: u64) -> bool {
        cfg.client == 0 || self.clients(cfg, now) > 0
    }

    /// A ducting event is on; counts it.
    fn busy(&mut self, cfg: &RetryConfig, now: u64) -> bool {
        let on = self.duct.ducting(now, cfg.duct);
        if on {
            self.stats.ducted = self.stats.ducted.wrapping_add(1);
        }
        on
    }

    /// Few relays hear us: at most [`SPARSE_MAX`] relaying neighbours heard
    /// within [`NEIGHBOUR_MS`].
    pub fn sparse(&self, now: u64) -> bool {
        self.neighbours
            .iter()
            .filter(|n| now.saturating_sub(n.last) < NEIGHBOUR_MS)
            .count()
            <= SPARSE_MAX
    }

    /// Every neighbour heard within [`NEIGHBOUR_MS`] is in `holders`.
    fn covered(&self, holders: &[u32; 8], now: u64) -> bool {
        self.neighbours
            .iter()
            .filter(|n| now.saturating_sub(n.last) < NEIGHBOUR_MS)
            .all(|n| has(holders, n.id))
    }

    /// Frames tracked now. Read by the module's tests and an engine test
    /// grading a queued relay; nothing else in the daemon does.
    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Attempts made for the tracked frame under `tag`: 0 when its first send
    /// has not gone out yet, >0 when the copy in the queue is a retry. The
    /// engine reads it to count a retry send apart from the first without
    /// exposing the entry.
    pub fn attempt_of(&self, tag: u16) -> u8 {
        self.entries
            .iter()
            .find(|e| e.tag == tag)
            .map_or(0, |e| e.attempt)
    }

    /// True when nothing is tracked.
    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A seeded counter: every delay a test sees is reproducible (the
    /// reference draws the same way from its xorshift).
    struct Seq(u32);

    impl Jitter for Seq {
        fn next_below(&mut self, n: u32) -> u32 {
            self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(10_139_042);
            if n == 0 {
                0
            } else {
                self.0 % n
            }
        }
    }

    /// No jitter at all: the doubling tests read the window itself.
    struct Zero;

    impl Jitter for Zero {
        fn next_below(&mut self, _: u32) -> u32 {
            0
        }
    }

    fn cfg(mode: RetryMode, count: u8, path: u8) -> RetryConfig {
        RetryConfig {
            mode,
            count,
            path,
            edge: EDGE_OFF,
            client: 0,
            duct: 0,
            overhear: false,
        }
    }

    /// An SF11/250 frame's airtime stand-ins: 40 B of payload-ish frame, a
    /// full 255 B frame, and the slot time. Exact values do not matter; the
    /// ratios do, and they match the reference's test radio.
    const AIR: u64 = 250;
    const FULL: u64 = 3_000;
    const SLOT: u64 = 45;

    #[test]
    fn eligibility_follows_mode_budget_and_path() {
        let c = cfg(RetryMode::Keymind, 3, 2);
        assert!(c.eligible(1, 3));
        assert!(c.eligible(2, 1));
        assert!(!c.eligible(3, 1), "beyond the path gate");
        assert!(
            !c.eligible(1, 0),
            "no relay can echo a frame with no hops left"
        );
        assert!(cfg(RetryMode::Keymind, 3, PATH_ANY).eligible(7, 1));
        assert!(!cfg(RetryMode::Off, 3, 2).eligible(1, 3));
        assert!(!cfg(RetryMode::Keymind, 0, 2).eligible(1, 3));
    }

    #[test]
    fn retries_until_count_then_exhausts() {
        let c = cfg(RetryMode::Keymind, 2, 2);
        let mut t = Retries::default();
        let mut rng = Seq(1);
        let tag = t.track(&c, 0, 7, 1, 3, MAX_COUNT);
        assert_ne!(tag, 0);
        let (d1, tg) = t
            .on_sent(&c, tag, 1_000, AIR, FULL, SLOT, &mut rng)
            .unwrap();
        assert_eq!(tg, tag);
        assert!(d1 > 0);
        let (d2, _) = t
            .on_sent(&c, tag, 1_000 + d1, AIR, FULL, SLOT, &mut rng)
            .unwrap();
        assert!(d2 > 0, "a second attempt still waits");
        assert!(t
            .on_sent(&c, tag, 1_000 + d1 + d2, AIR, FULL, SLOT, &mut rng)
            .is_none());
        assert_eq!(t.stats.sent, 2);
        assert_eq!(t.stats.exhausted, 1);
        assert!(t.is_empty());
    }

    #[test]
    fn the_echo_window_doubles_per_attempt() {
        let c = cfg(RetryMode::Heard, 3, PATH_ANY);
        let mut t = Retries::default();
        let mut zero = Zero;
        let tag = t.track(&c, 0, 7, 1, 3, MAX_COUNT);
        let w = 2 * AIR + CW_MAX_SLOTS * SLOT + 250;
        let (d1, _) = t.on_sent(&c, tag, 0, AIR, FULL, SLOT, &mut zero).unwrap();
        assert_eq!(d1, w, "attempt 1 waits one window");
        let (d2, _) = t.on_sent(&c, tag, d1, AIR, FULL, SLOT, &mut zero).unwrap();
        assert_eq!(d2, 2 * w, "attempt 2 waits two");
        let (d3, _) = t
            .on_sent(&c, tag, d1 + d2, AIR, FULL, SLOT, &mut zero)
            .unwrap();
        assert_eq!(d3, 4 * w, "and it doubles again");
        assert!(t
            .on_sent(&c, tag, d1 + d2 + d3, AIR, FULL, SLOT, &mut zero)
            .is_none());
    }

    #[test]
    fn echo_with_a_smaller_budget_stops_it() {
        let c = cfg(RetryMode::Keymind, 3, 2);
        let mut t = Retries::default();
        let mut rng = Seq(2);
        let tag = t.track(&c, 0, 7, 1, 3, MAX_COUNT);
        assert_eq!(
            t.heard(7, 3, None),
            None,
            "same budget: a sibling, not downstream"
        );
        assert_eq!(t.heard(8, 1, None), None, "another packet");
        // Echo before the first send finished: nothing queued to remove.
        assert_eq!(t.heard(7, 2, None), None);
        assert!(t.is_empty());
        assert!(t.on_sent(&c, tag, 10, AIR, FULL, SLOT, &mut rng).is_none());
        // Echo while a retry copy waits in the queue: remove it.
        let tag = t.track(&c, 0, 9, 1, 3, MAX_COUNT);
        t.on_sent(&c, tag, 10, AIR, FULL, SLOT, &mut rng).unwrap();
        assert_eq!(t.heard(9, 2, None), Some(tag));
        assert_eq!(t.stats.echoed, 2);
    }

    #[test]
    fn heard_mode_stops_on_any_copy_after_the_first_send() {
        let c = cfg(RetryMode::Heard, 3, 2);
        let mut t = Retries::default();
        let mut rng = Seq(4);
        let tag = t.track(&c, 0, 7, 1, 3, MAX_COUNT);
        assert_eq!(
            t.heard(7, 3, None),
            None,
            "before our send: an upstream copy"
        );
        assert_eq!(t.len(), 1);
        t.on_sent(&c, tag, 10, AIR, FULL, SLOT, &mut rng).unwrap();
        assert_eq!(t.heard(7, 3, None), Some(tag), "a sibling's copy after it");
        assert!(t.is_empty());
    }

    #[test]
    fn the_relay_we_got_it_from_does_not_stop_backbone_retries() {
        let c = cfg(RetryMode::Backbone, 3, PATH_ANY);
        let mut t = Retries::default();
        let mut rng = Seq(3);
        // A chain: backbone neighbours 0x11 (behind us) and 0x22 (ahead).
        for id in [0x11u8, 0x22] {
            for k in 0..3 {
                t.heard_from(&c, 100 + k, id, true, 0);
            }
        }
        assert_eq!(t.backbone(0), [0x11, 0x22, 0]);
        // 0x11 relayed it to us: it has it, yet we still retry for 0x22.
        t.heard_from(&c, 7, 0x11, true, 100);
        let tag = t.track_from(&c, 100, 7, 1, 3, MAX_COUNT, 0x11);
        assert_ne!(tag, 0);
        t.on_sent(&c, tag, 200, AIR, FULL, SLOT, &mut rng).unwrap();
        assert_eq!(
            t.heard_from(&c, 7, 0x11, true, 300),
            None,
            "the sender again"
        );
        assert_eq!(t.len(), 1);
        assert_eq!(t.heard_from(&c, 7, 0x22, true, 400), Some(tag));
        // Without the sender known, its copy counts: no retries at all.
        t.heard_from(&c, 8, 0x11, true, 500);
        assert_eq!(t.track(&c, 500, 8, 1, 3, MAX_COUNT), 0);
    }

    #[test]
    fn backbone_neighbours_are_the_busiest_relays_or_the_best_connected() {
        let c = cfg(RetryMode::Backbone, 3, PATH_ANY);
        let mut t = Retries::default();
        // Meshtastic: copies relayed. 0x11 relays 5, 0x22 3, 0x33 2, 0x44 1.
        for (id, n) in [(0x11u8, 5u64), (0x22, 3), (0x33, 2), (0x44, 1)] {
            for k in 0..n {
                t.heard_from(&c, 100 + k, id, true, 1_000);
            }
        }
        assert_eq!(t.backbone(1_000), [0x11, 0x22, 0x33]);
        // Counts halve each hour; a neighbour unheard for BACKBONE_MS drops.
        t.heard_from(&c, 200, 0x44, true, COPIES_HALF_MS);
        assert_eq!(t.backbone(COPIES_HALF_MS), [0x11, 0, 0], "5 -> 2; 3 -> 1");
        assert_eq!(t.backbone(BACKBONE_MS + 2_000), [0; 3]);
        // MeshCore: degree in paths outranks copies. 0x44 stands between
        // four different nodes in the paths heard.
        let mut t = Retries::default();
        for id in [0x11u8, 0x44] {
            for k in 0..3 {
                t.heard_from(&c, 300 + k, id, true, 0);
            }
        }
        t.note_path(&[0x01, 0x44, 0x02], 0x99, 0);
        t.note_path(&[0x03, 0x44, 0x04], 0x99, 0);
        t.note_path(&[0x05, 0x11, 0x06], 0x99, 0);
        assert_eq!(t.backbone(0), [0x44, 0x11, 0]);
    }

    #[test]
    fn auto_retries_far_only_with_a_hop_budget() {
        let c = cfg(RetryMode::Auto, 3, 2);
        let mt = c.resolved(true, false);
        let mc = c.resolved(false, false);
        assert_eq!((mt.mode, mt.path), (RetryMode::Backbone, PATH_ANY));
        assert_eq!((mc.mode, mc.path), (RetryMode::Backbone, 2));
        assert_eq!(
            c.resolved(false, true).path,
            AUTO_SPARSE_PATH,
            "sparse: farther"
        );
        assert_eq!(
            cfg(RetryMode::Auto, 3, 1).resolved(false, true).path,
            1,
            "a tighter limit stays"
        );
        assert_eq!(
            cfg(RetryMode::Heard, 3, 2).resolved(true, true).path,
            2,
            "other modes untouched"
        );
    }

    #[test]
    fn backbone_mode_waits_for_a_backbone_copy() {
        let c = cfg(RetryMode::Backbone, 3, PATH_ANY);
        let mut t = Retries::default();
        let mut rng = Seq(6);
        for k in 0..4 {
            t.heard_from(&c, 100 + k, 0x11, true, 0);
        }
        t.heard_from(&c, 7, 0x22, true, 10);
        let tag = t.track(&c, 10, 7, 1, 3, MAX_COUNT);
        t.on_sent(&c, tag, 20, AIR, FULL, SLOT, &mut rng).unwrap();
        // Downstream and sibling copies do not stop it.
        assert_eq!(t.heard(7, 1, Some(0x33)), None);
        assert_eq!(t.heard_from(&c, 7, 0x33, true, 30), None);
        assert_eq!(t.len(), 1);
        // The backbone neighbour's copy does.
        assert_eq!(t.heard_from(&c, 7, 0x11, true, 40), Some(tag));
        assert!(t.is_empty());
        assert_eq!(t.stats.held, 1);
        // A packet the backbone neighbour brought us: nothing to wait for
        // (edge off: no attempts).
        t.heard_from(&c, 8, 0x11, true, 50);
        assert_eq!(t.track(&c, 50, 8, 1, 3, MAX_COUNT), 0);
        // MeshCore: the backbone neighbour anywhere on our copy's path.
        let tag = t.track(&c, 60, 9, 2, 3, MAX_COUNT);
        t.seen_by(&c, tag, &[0x05, 0x11], 60);
        assert!(t.is_empty());
        // Or on a later copy's path.
        let tag = t.track(&c, 70, 10, 2, 3, MAX_COUNT);
        t.on_sent(&c, tag, 80, AIR, FULL, SLOT, &mut rng).unwrap();
        assert_eq!(t.held_by(10, 0x05), None);
        assert_eq!(t.held_by(10, 0x11), Some(tag));
    }

    #[test]
    fn edge_rule_limits_frames_no_neighbour_lacks() {
        let c = RetryConfig {
            edge: 1,
            client: 60,
            ..cfg(RetryMode::Keymind, 3, PATH_ANY)
        };
        let mut t = Retries::default();
        let mut rng = Seq(8);
        // Our only neighbour 0x11 sends us packet 7: nobody downstream.
        t.heard_from(&c, 7, 0x11, true, 0);
        assert_eq!(t.track(&c, 0, 7, 1, 3, MAX_COUNT), 0, "no client heard");
        assert_eq!(t.stats.leaf, 1);
        // A client heard directly: one attempt.
        t.heard_client(Some(0x42), 1_000);
        t.heard_client(Some(0x11), 1_000);
        assert_eq!(
            t.clients(&c, 1_000),
            1,
            "a relaying neighbour is not a client"
        );
        t.heard_from(&c, 8, 0x11, true, 2_000);
        let tag = t.track(&c, 2_000, 8, 1, 3, MAX_COUNT);
        assert_ne!(tag, 0);
        assert_eq!(t.stats.edge, 1);
        assert!(t
            .on_sent(&c, tag, 2_100, AIR, FULL, SLOT, &mut rng)
            .is_some());
        assert!(
            t.on_sent(&c, tag, 9_000, AIR, FULL, SLOT, &mut rng)
                .is_none(),
            "edge 1: one retry"
        );
        // Once 0x22 is known downstream, packet 9 from 0x11 gets `count`.
        t.heard_from(&c, 1, 0x22, true, 10_000);
        t.heard_from(&c, 9, 0x11, true, 10_000);
        let tag = t.track(&c, 10_000, 9, 1, 3, MAX_COUNT);
        let mut at = 10_100;
        for _ in 0..3 {
            let (d, _) = t.on_sent(&c, tag, at, AIR, FULL, SLOT, &mut rng).unwrap();
            at += d;
        }
        assert!(t.on_sent(&c, tag, at, AIR, FULL, SLOT, &mut rng).is_none());
        // The client window runs out.
        let late = 1_000 + 60 * 60_000;
        t.heard_from(&c, 10, 0x11, true, late);
        t.heard_from(&c, 10, 0x22, true, late);
        assert_eq!(t.track(&c, late, 10, 1, 3, MAX_COUNT), 0);
        // `edge off`: the full count, as KeymindCascade.
        let off = RetryConfig {
            edge: EDGE_OFF,
            ..c
        };
        t.heard_from(&off, 11, 0x11, true, late);
        t.heard_from(&off, 11, 0x22, true, late);
        assert_ne!(t.track(&off, late, 11, 1, 3, MAX_COUNT), 0);
    }

    #[test]
    fn ducting_watch_stops_retries_while_far_relays_are_heard() {
        let c = RetryConfig {
            duct: 150,
            ..cfg(RetryMode::Keymind, 3, PATH_ANY)
        };
        let mut t = Retries::default();
        let bucket = DUCT_BUCKET_MS;
        // An hour of four neighbours a bucket builds the baseline.
        for i in 0..DUCT_MIN_BUCKETS as u64 + 1 {
            for r in 0..4u8 {
                t.heard_from(&c, 1000 + i, r, true, i * bucket + 1_000);
            }
        }
        let now = (DUCT_MIN_BUCKETS as u64 + 1) * bucket + 1_000;
        assert_ne!(t.track(&c, now, 1, 1, 3, MAX_COUNT), 0);
        assert_eq!(t.duct.baseline(), 4);
        // A bucket with twelve: ducting, no new tracking.
        for r in 0..12u8 {
            t.heard_from(&c, 2000, r, true, now + 10);
        }
        let later = now + bucket;
        assert_eq!(t.track(&c, later, 2, 1, 3, MAX_COUNT), 0);
        assert!(t.duct.on);
        assert_eq!(t.stats.ducted, 1);
        assert_eq!(t.duct.baseline(), 4, "not learned during the event");
        // Back to four: over.
        for r in 0..4u8 {
            t.heard_from(&c, 3000, r, true, later + 10);
        }
        assert_ne!(t.track(&c, later + bucket, 3, 1, 3, MAX_COUNT), 0);
        // `duct 0` never stops it.
        let off = RetryConfig { duct: 0, ..c };
        for r in 0..40u8 {
            t.heard_from(&off, 4000, r, true, later + bucket + 10);
        }
        assert_ne!(t.track(&off, later + 2 * bucket, 4, 1, 3, MAX_COUNT), 0);
    }

    #[test]
    fn equal_hop_limit_after_our_send_is_the_echo_on_meshtastic() {
        // A downstream relay that does not decrement (frictionless or a
        // favourite router) repeats at our hop limit.
        let c = cfg(RetryMode::Keymind, 3, PATH_ANY);
        let mut t = Retries::default();
        let mut rng = Seq(9);
        let tag = t.track(&c, 0, 7, 1, 3, MAX_COUNT);
        t.set_upstream(tag, 0xAA, 0x11);
        assert_eq!(t.heard(7, 3, Some(0x22)), None, "before our send");
        t.on_sent(&c, tag, 10, AIR, FULL, SLOT, &mut rng).unwrap();
        assert_eq!(t.heard(7, 3, Some(0xAA)), None, "the upstream relay again");
        assert_eq!(t.heard(7, 3, Some(0x11)), None, "our own byte");
        assert_eq!(
            t.heard(7, 4, Some(0x22)),
            None,
            "more hops left: not downstream"
        );
        assert_eq!(t.heard(7, 3, Some(0x22)), Some(tag));
        // MeshCore (no relay byte, no upstream): strict.
        let tag = t.track(&c, 0, 8, 1, 3, MAX_COUNT);
        t.on_sent(&c, tag, 10, AIR, FULL, SLOT, &mut rng).unwrap();
        assert_eq!(t.heard(8, 3, None), None);
    }

    #[test]
    fn keymind_caps_follow_the_packet_type() {
        use rustmesh_meshcore::{
            PT_ADVERT, PT_ANON_REQ, PT_GRP_TXT, PT_PATH, PT_REQ, PT_RESPONSE, PT_TRACE, PT_TXT_MSG,
        };
        assert_eq!(keymind_mc_cap(PT_GRP_TXT), MAX_COUNT);
        assert_eq!(keymind_mc_cap(PT_TXT_MSG), 2);
        assert_eq!(keymind_mc_cap(PT_ADVERT), 0);
        assert_eq!(keymind_mc_cap(PT_REQ), 0);
        assert_eq!(keymind_mc_cap(PT_TRACE), 1);
        assert_eq!(keymind_mc_cap(PT_ANON_REQ), 2);
        assert_eq!(keymind_mc_cap(PT_PATH), 2);
        assert_eq!(keymind_mc_cap(PT_RESPONSE), 2);
        let c = cfg(RetryMode::Keymind, 3, PATH_ANY);
        let mut t = Retries::default();
        assert_eq!(t.track(&c, 0, 1, 1, 3, 0), 0, "cap 0 is never tracked");
        let mut rng = Seq(7);
        let tag = t.track(&c, 0, 2, 1, 3, 1);
        assert!(t.on_sent(&c, tag, 10, AIR, FULL, SLOT, &mut rng).is_some());
        assert!(
            t.on_sent(&c, tag, 20, AIR, FULL, SLOT, &mut rng).is_none(),
            "cap 1: one retry"
        );
    }

    #[test]
    fn keymind_delay_is_fixed_plus_jitter() {
        let c = cfg(RetryMode::Keymind, 3, 2);
        let mut rng = Seq(3);
        let base = FULL + 20 * AIR;
        for attempt in 1..4 {
            let d = c.delay_ms(attempt, AIR, FULL, SLOT, &mut rng);
            assert!((base..=base + 2 * AIR).contains(&d), "{d} vs {base}");
        }
    }

    #[test]
    fn slots_are_bounded_and_stale_entries_expire() {
        let c = cfg(RetryMode::Keymind, 3, PATH_ANY);
        let mut t = Retries::default();
        for k in 0..SLOTS as u64 {
            assert_ne!(t.track(&c, 0, k, 1, 3, MAX_COUNT), 0);
        }
        assert_eq!(t.track(&c, 0, 99, 1, 3, MAX_COUNT), 0);
        assert_eq!(t.stats.full, 1);
        assert_ne!(t.track(&c, STALE_MS, 100, 1, 3, MAX_COUNT), 0);
        assert_eq!(t.len(), 1);
    }

    #[test]
    fn a_zero_budget_frame_is_never_tracked() {
        // The honesty rule: a frame no relay can repeat has no echo to wait
        // for, so it is never tracked — whatever the mode says.
        let c = cfg(RetryMode::Heard, 3, PATH_ANY);
        let mut t = Retries::default();
        assert_eq!(t.track(&c, 0, 7, 1, 0, MAX_COUNT), 0);
        assert!(t.is_empty());
        // A Meshtastic copy whose relay hop limit is already 0: same rule.
        assert_eq!(t.track(&c, 0, 8, 4, 0, MAX_COUNT), 0);
    }
}
