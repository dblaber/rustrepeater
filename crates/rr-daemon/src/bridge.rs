//! Phase 3: the cross-radio bridge — what may leave on *another* radio.
//!
//! One radio's engine already decides whether to rebroadcast on the air it
//! just heard a frame on ([`rustmesh_meshtastic::rebroadcast_verdict`]). A second
//! radio turns that into a different question, and the answer has to be
//! explicit because the failure mode is a flood loop between our own radios.
//!
//! The model is a **digipeater**: a shift onto another radio consumes a hop,
//! exactly as a same-air rebroadcast does. The far side is a real network
//! segment — clients there use that frequency and flood the packet onward
//! themselves — so the default is *one* shift per packet per egress radio,
//! with the packet's own hop budget as the ceiling. `mt_repeats` exists for
//! the pair-with-no-listeners case (a blind link between two repeaters, or a
//! far radio feeding an IGate), where nothing on the egress side can repeat
//! and the shift has to be re-sent to be useful.
//!
//! The four guards, in the order they are applied:
//!
//! 1. never out of the radio that heard it (that is just a same-air repeat,
//!    and that engine already made its own decision),
//! 2. protocol must match, and (by default) so must the Meshtastic channel: a
//!    frame from one net should not be pushed onto a slot armed with another
//!    unless the operator says the far air is meant to carry it. The shift is a
//!    verbatim copy — nothing is re-keyed, the channel byte travels in the
//!    header — so `[bridge] mt_require_channel = false` opens this up, which is
//!    how a repeater on the *public* channel (hash `0x08`) bridges when the PSK
//!    for it is not configured locally,
//! 3. one shift per (packet, egress radio) until the TTL expires, plus a hop
//!    budget (`hop_limit` reaching 0 ends the packet's journey),
//! 4. if the egress radio heard that packet *itself*, stay off the air: the
//!    far side plainly already has it, so shifting is a pure duplicate.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

/// Which airframe a slot carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Proto {
    Meshtastic,
    MeshCore,
}

impl Proto {
    /// Config strings ("meshtastic"/"meshcore"); anything else is out of
    /// bridge scope and returns `None`.
    pub fn from_config(s: &str) -> Option<Proto> {
        match s.trim().to_ascii_lowercase().as_str() {
            "meshtastic" | "mt" => Some(Proto::Meshtastic),
            "meshcore" | "mc" => Some(Proto::MeshCore),
            _ => None,
        }
    }
}

impl std::fmt::Display for Proto {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Proto::Meshtastic => "meshtastic",
            Proto::MeshCore => "meshcore",
        })
    }
}

/// What the bridge dedups on: Meshtastic uses `(from, id)` like the same-air
/// engine, MeshCore the payload hash.
pub type FrameKey = [u8; 8];

/// Meshtastic packet identity, in the same (from, id) space the relay engine
/// already keeps in its seen-cache.
pub fn mt_key(from: u32, id: u32) -> FrameKey {
    let mut k = [0u8; 8];
    k[..4].copy_from_slice(&from.to_be_bytes());
    k[4..].copy_from_slice(&id.to_be_bytes());
    k
}

/// One egress the caller resolved (a slot on another radio, with the channel
/// hash that slot is armed with — `None` = unknown, so nothing is shifted).
#[derive(Debug, Clone, Copy)]
pub struct Candidate<'a> {
    pub radio: &'a str,
    pub slot: &'a str,
    pub proto: Proto,
    pub channel_hash: Option<u8>,
}

/// A frame some radio just received, as the bridge sees it.
#[derive(Debug, Clone, Copy)]
pub struct Ingress<'a> {
    pub radio: &'a str,
    pub proto: Proto,
    pub key: FrameKey,
    pub channel_hash: Option<u8>,
    /// Meshtastic hop limit; MeshCore flood frames have no such field.
    pub hop_limit: Option<u8>,
}

/// Why a candidate was refused. Kept granular because these are the counters
/// that explain a bridge that appears deaf.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// The egress radio is the one that heard it — that is same-air business.
    SameRadio,
    /// Slot carries the other airframe (MeshCore advert bridging is separate).
    WrongProto,
    /// Shifting is switched off for this airframe.
    Disabled,
    /// Slot is armed with a different channel, or we cannot tell.
    ChannelMismatch,
    /// Already shifted onto that radio within the TTL.
    Seen,
    /// Repeat budget for this (packet, radio) exhausted.
    Budget,
    /// Hop limit would go below zero: the packet's journey is over.
    HopExhausted,
    /// The egress radio received this packet itself.
    EgressHeard,
}

/// What to do about one candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action<'a> {
    /// Re-transmit on that radio/slot. Meshtastic keeps its bytes; a MeshCore
    /// flood additionally gets our path hash stamped on at the egress radio
    /// (`rustmesh_meshcore::relay::forward_for_relay`), because a path-less copy is
    /// what storms a net.
    Forward {
        radio: &'a str,
        slot: &'a str,
    },
    /// Re-transmit with the hop field rewritten to `hop_limit`.
    Shift {
        radio: &'a str,
        slot: &'a str,
        hop_limit: u8,
    },
    Skip(Reason),
}

impl<'a> Action<'a> {
    pub fn is_relay(&self) -> bool {
        matches!(self, Action::Forward { .. } | Action::Shift { .. })
    }
}

/// Tuning, mirrored by `[bridge]` in the config.
#[derive(Debug, Clone)]
pub struct Policy {
    /// Allow Meshtastic frames to leave another radio.
    pub mt_shift: bool,
    /// Extra shifts beyond the first for one (packet, radio) pair: 0 is the
    /// digipeater default (the far side's clients carry it from there).
    pub mt_repeats: u8,
    /// Hops a shift costs. 1 matches firmware (a repeater is a hop); 0 leaves
    /// the frame byte-identical for a pure translator.
    pub mt_hop_cost: u8,
    /// Require the egress slot's armed channel hash to equal the heard frame's
    /// channel byte. True keeps a private net's traffic off air armed for
    /// another net; false lets a repeater bridge traffic it cannot decrypt
    /// (the public channel), which is safe because the copy is verbatim — the
    /// channel byte is part of the frame, not of our configuration.
    pub mt_require_channel: bool,
    /// Allow MeshCore frames onto another radio (opt-in: MC is flood-routed,
    /// so this stacks on top of the same-radio flood rules). Needs
    /// `[mc_relay] path_hash` — the egress radio stamps our hash into the flood
    /// path, and with no hash to stamp it drops the frame rather than transmit
    /// a path-less copy.
    pub mc_shift: bool,
    /// As `mt_repeats`, for MeshCore.
    pub mc_repeats: u8,
    /// (packet, radio) entries kept, and for how long.
    pub capacity: usize,
    pub ttl: Duration,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            // On by default: pairing radios is the reason to own two. It only
            // ever fires when the config actually describes a second radio.
            mt_shift: true,
            mt_repeats: 0,
            mt_hop_cost: 1,
            mt_require_channel: true,
            // Off: cross-radio MC forwarding is the flood-storm risk this
            // project has kept behind an opt-in since Phase 2.
            mc_shift: false,
            mc_repeats: 0,
            capacity: 4096,
            ttl: Duration::from_secs(120),
        }
    }
}

/// One (packet, egress radio) decision record.
#[derive(Debug, Clone, Copy)]
struct Entry {
    last: Instant,
    /// Shifts already granted (counts the first one).
    shifted: u8,
    /// The egress radio received the packet itself.
    heard: bool,
}

/// Cross-radio bridge state: the per-(packet, radio) ledger behind [`Policy`].
///
/// Single-owner by design — the fabric funnels every radio's ingress through
/// one task, so no locking is needed and the ledger stays a plain map.
#[derive(Default)]
pub struct Bridge {
    policy: Policy,
    table: HashMap<(FrameKey, usize), Entry>,
    order: VecDeque<(FrameKey, usize)>,
    /// Radio names → dense index, so the ledger key stays small and copyable.
    radios: Vec<String>,
    /// Decision counters by reason, for `ctl status`.
    pub skipped: HashMap<&'static str, u64>,
    forwarded: u64,
}

impl Bridge {
    pub fn new(policy: Policy) -> Self {
        Self {
            policy,
            table: HashMap::new(),
            order: VecDeque::new(),
            radios: Vec::new(),
            skipped: HashMap::new(),
            forwarded: 0,
        }
    }

    /// Grants so far (a decision to shift or forward, whether or not the egress
    /// radio took it — see the fabric's own drop counter for the rest).
    pub fn forwarded(&self) -> u64 {
        self.forwarded
    }

    fn radio_ix(&mut self, radio: &str) -> usize {
        match self.radios.iter().position(|r| r == radio) {
            Some(i) => i,
            None => {
                self.radios.push(radio.to_string());
                self.radios.len() - 1
            }
        }
    }

    /// Record that the *egress* radio heard this packet itself, which makes any
    /// later shift onto it a duplicate (rule 4).
    pub fn note_heard(&mut self, key: FrameKey, radio: &str, now: Instant) {
        let ix = self.radio_ix(radio);
        self.touch(key, ix, now);
        if let Some(e) = self.table.get_mut(&(key, ix)) {
            e.heard = true;
        }
    }

    /// Decide every candidate for one ingress frame, in the order the guards
    /// are listed at the top of this module. Counts skips; grants are counted
    /// when the fabric reports them, on the way to the `granted` count below.
    pub fn verdict<'a>(
        &mut self,
        ing: &Ingress,
        cands: &[Candidate<'a>],
        now: Instant,
    ) -> Vec<Action<'a>> {
        let mut out = Vec::with_capacity(cands.len());
        let ing_ix = self.radio_ix(ing.radio);
        for c in cands {
            let act = self.decide(ing, c, ing_ix, now);
            match &act {
                Action::Skip(r) => {
                    *self.skipped.entry(reason_key(*r)).or_insert(0) += 1;
                }
                _ => self.forwarded += 1,
            }
            out.push(act);
        }
        out
    }

    fn decide<'a>(
        &mut self,
        ing: &Ingress,
        c: &Candidate<'a>,
        ing_ix: usize,
        now: Instant,
    ) -> Action<'a> {
        if c.radio == ing.radio || self.radio_ix(c.radio) == ing_ix {
            return Action::Skip(Reason::SameRadio);
        }
        if c.proto != ing.proto {
            return Action::Skip(Reason::WrongProto);
        }
        let (enabled, repeats, cost) = match ing.proto {
            Proto::Meshtastic => (
                self.policy.mt_shift,
                self.policy.mt_repeats,
                self.policy.mt_hop_cost,
            ),
            Proto::MeshCore => (self.policy.mc_shift, self.policy.mc_repeats, 0),
        };
        if !enabled {
            return Action::Skip(Reason::Disabled);
        }
        if ing.proto == Proto::Meshtastic && self.policy.mt_require_channel {
            // Same channel or nothing: a frame from channel A must not be
            // pushed onto B's air, and an unarmed slot cannot be checked.
            // With `mt_require_channel = false` this whole check is skipped:
            // the copy is verbatim, so the far air's clients decide by the
            // channel byte in the header exactly as the near air's do.
            match (ing.channel_hash, c.channel_hash) {
                (Some(a), Some(b)) if a == b => {}
                _ => return Action::Skip(Reason::ChannelMismatch),
            }
        }
        let egress_ix = self.radio_ix(c.radio);
        let entry = self.touch(ing.key, egress_ix, now);
        if entry.heard {
            return Action::Skip(Reason::EgressHeard);
        }
        // Budget is one initial shift plus `repeats` extras.
        if entry.shifted > repeats {
            return Action::Skip(if repeats == 0 {
                Reason::Seen
            } else {
                Reason::Budget
            });
        }
        match ing.proto {
            Proto::MeshCore => {
                self.grant(ing.key, egress_ix, now);
                Action::Forward {
                    radio: c.radio,
                    slot: c.slot,
                }
            }
            Proto::Meshtastic => {
                let hop = match ing.hop_limit {
                    Some(h) if h >= cost => h - cost,
                    // No shift spent: the packet's journey is finished.
                    Some(_) => return Action::Skip(Reason::HopExhausted),
                    // No header (raw/undecodable) → nothing to shift.
                    None => return Action::Skip(Reason::ChannelMismatch),
                };
                self.grant(ing.key, egress_ix, now);
                Action::Shift {
                    radio: c.radio,
                    slot: c.slot,
                    hop_limit: hop,
                }
            }
        }
    }

    /// Ledger entry for (packet, radio), refreshed and inserted if new.
    fn touch(&mut self, key: FrameKey, radio_ix: usize, now: Instant) -> Entry {
        let k = (key, radio_ix);
        if let Some(e) = self.table.get_mut(&k) {
            e.last = now;
            return *e;
        }
        self.evict_if_full();
        self.table.insert(
            k,
            Entry {
                last: now,
                shifted: 0,
                heard: false,
            },
        );
        self.order.push_back(k);
        Entry {
            last: now,
            shifted: 0,
            heard: false,
        }
    }

    fn grant(&mut self, key: FrameKey, radio_ix: usize, now: Instant) {
        let k = (key, radio_ix);
        if let Some(e) = self.table.get_mut(&k) {
            e.shifted = e.shifted.saturating_add(1);
            e.last = now;
        }
    }

    /// TTL sweep first (cheap and keeps the common case exact), then FIFO.
    fn evict_if_full(&mut self) {
        if self.table.len() < self.policy.capacity {
            return;
        }
        let cutoff = Instant::now() - self.policy.ttl;
        let stale: Vec<_> = self
            .table
            .iter()
            .filter(|(_, e)| e.last < cutoff)
            .map(|(k, _)| *k)
            .collect();
        for k in stale {
            self.table.remove(&k);
            if let Some(p) = self.order.iter().position(|o| o == &k) {
                self.order.remove(p);
            }
        }
        while self.table.len() >= self.policy.capacity.max(1) {
            match self.order.pop_front() {
                Some(k) => {
                    self.table.remove(&k);
                }
                None => break,
            }
        }
    }
}

fn reason_key(r: Reason) -> &'static str {
    match r {
        Reason::SameRadio => "same_radio",
        Reason::WrongProto => "wrong_proto",
        Reason::Disabled => "disabled",
        Reason::ChannelMismatch => "channel",
        Reason::Seen => "seen",
        Reason::Budget => "budget",
        Reason::HopExhausted => "hop_exhausted",
        Reason::EgressHeard => "egress_heard",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t0() -> Instant {
        Instant::now()
    }

    fn ing(radio: &'static str, hop: u8) -> Ingress<'static> {
        Ingress {
            radio,
            proto: Proto::Meshtastic,
            key: mt_key(0xDEAD_BEEF, 0x1234_5678),
            channel_hash: Some(0x78),
            hop_limit: Some(hop),
        }
    }

    fn cand(radio: &'static str, slot: &'static str, hash: Option<u8>) -> Candidate<'static> {
        Candidate {
            radio,
            slot,
            proto: Proto::Meshtastic,
            channel_hash: hash,
        }
    }

    #[test]
    fn a_shift_is_one_hop_onto_the_paired_radio() {
        let mut b = Bridge::new(Policy::default());
        let acts = b.verdict(&ing("a", 3), &[cand("b", "down", Some(0x78))], t0());
        assert_eq!(
            acts[0],
            Action::Shift {
                radio: "b",
                slot: "down",
                hop_limit: 2
            },
            "{acts:?}"
        );
        assert_eq!(b.forwarded(), 1);
    }

    #[test]
    fn never_out_of_the_radio_that_heard_it() {
        let mut b = Bridge::new(Policy::default());
        let acts = b.verdict(&ing("a", 3), &[cand("a", "other-slot", Some(0x78))], t0());
        assert_eq!(acts[0], Action::Skip(Reason::SameRadio));
    }

    #[test]
    fn the_default_requires_the_egress_slot_to_be_armed_with_the_same_channel() {
        let mut b = Bridge::new(Policy::default());
        let acts = b.verdict(
            &ing("a", 3),
            &[
                cand("b", "other-net", Some(0x52)),
                cand("c", "unarmed", None),
                cand("d", "same", Some(0x78)),
            ],
            t0(),
        );
        assert_eq!(acts[0], Action::Skip(Reason::ChannelMismatch));
        assert_eq!(acts[1], Action::Skip(Reason::ChannelMismatch));
        assert!(acts[2].is_relay());
    }

    /// The opt-out, spelled out: a repeater bridging the **public** channel
    /// (`0x08`) has no PSK to arm and no key to decrypt with, and does not need
    /// one — the shift copies the frame verbatim, so the channel byte travels
    /// in the header and the far air's clients match it against *their*
    /// channels, exactly as the near side's do.
    #[test]
    fn mt_require_channel_off_lets_a_foreign_or_unarmed_egress_shift() {
        let mut b = Bridge::new(Policy {
            mt_require_channel: false,
            ..Policy::default()
        });
        let acts = b.verdict(
            &ing("a", 3),
            &[
                cand("b", "other-net", Some(0x52)),
                cand("c", "unarmed", None),
                cand("d", "same", Some(0x78)),
            ],
            t0(),
        );
        for act in &acts {
            assert!(act.is_relay(), "{act:?}");
        }
        // Three radios, so three separate grants: the ledger is per egress.
        let again = b.verdict(
            &ing("a", 2),
            &[cand("b", "other-net", Some(0x52))],
            t0() + Duration::from_secs(1),
        );
        assert_eq!(again[0], Action::Skip(Reason::Seen));
    }

    #[test]
    fn one_shift_per_packet_per_egress_radio_until_ttl() {
        let mut b = Bridge::new(Policy::default());
        let now = t0();
        assert!(b.verdict(&ing("a", 3), &[cand("b", "d", Some(0x78))], now)[0].is_relay());
        // Same packet heard again on a (still) different radio: not the same
        // decision — B already has it.
        assert_eq!(
            b.verdict(
                &ing("a", 2),
                &[cand("b", "d", Some(0x78))],
                now + Duration::from_secs(1)
            )[0],
            Action::Skip(Reason::Seen)
        );
        // A *different* packet is unaffected.
        let other = Ingress {
            key: mt_key(0xDEAD_BEEF, 0x9999_0000),
            ..ing("a", 3)
        };
        assert!(b.verdict(&other, &[cand("b", "d", Some(0x78))], now)[0].is_relay());
    }

    #[test]
    fn two_egress_radios_are_budgeted_separately() {
        let mut b = Bridge::new(Policy::default());
        let now = t0();
        let acts = b.verdict(
            &ing("a", 3),
            &[cand("b", "d1", Some(0x78)), cand("c", "d2", Some(0x78))],
            now,
        );
        assert!(acts[0].is_relay() && acts[1].is_relay(), "{acts:?}");
    }

    #[test]
    fn hop_budget_ends_the_packets_journey() {
        let mut b = Bridge::new(Policy::default());
        let now = t0();
        // hop_limit 0 → the last hop already happened.
        assert_eq!(
            b.verdict(&ing("a", 0), &[cand("b", "d", Some(0x78))], now)[0],
            Action::Skip(Reason::HopExhausted)
        );
        // hop_limit 1 → shifted to 0: delivered, but not repeatable again.
        assert_eq!(
            b.verdict(&ing("a", 1), &[cand("c", "d", Some(0x78))], now)[0],
            Action::Shift {
                radio: "c",
                slot: "d",
                hop_limit: 0
            }
        );
        assert_eq!(b.skipped["hop_exhausted"], 1);
    }

    #[test]
    fn repeats_are_opt_in_and_bounded() {
        let p = Policy {
            mt_repeats: 2,
            mt_hop_cost: 0,
            ..Default::default()
        };
        let mut b = Bridge::new(p);
        let now = t0();
        for i in 1..=3 {
            let acts = b.verdict(
                &ing("a", 3),
                &[cand("b", "d", Some(0x78))],
                now + Duration::from_secs(i),
            );
            assert!(acts[0].is_relay(), "repeat {i} should pass: {acts:?}");
        }
        assert_eq!(
            b.verdict(
                &ing("a", 3),
                &[cand("b", "d", Some(0x78))],
                now + Duration::from_secs(9)
            )[0],
            Action::Skip(Reason::Budget),
            "1 initial + 2 repeats is the whole budget"
        );
    }

    #[test]
    fn a_translator_policy_leaves_the_frame_byte_identical() {
        let mut b = Bridge::new(Policy {
            mt_hop_cost: 0,
            ..Default::default()
        });
        assert_eq!(
            b.verdict(&ing("a", 3), &[cand("b", "d", Some(0x78))], t0())[0],
            Action::Shift {
                radio: "b",
                slot: "d",
                hop_limit: 3
            }
        );
    }

    #[test]
    fn meshcore_cross_radio_forwarding_stays_behind_an_opt_in() {
        let mc = Ingress {
            radio: "a",
            proto: Proto::MeshCore,
            key: [7u8; 8],
            channel_hash: Some(0x4D),
            hop_limit: None,
        };
        let cand = Candidate {
            radio: "b",
            slot: "mc2",
            proto: Proto::MeshCore,
            channel_hash: Some(0x4D),
        };
        let mut off = Bridge::new(Policy::default());
        assert_eq!(
            off.verdict(&mc, &[cand], t0())[0],
            Action::Skip(Reason::Disabled),
            "default off: MC floods must not be re-sent across radios silently"
        );
        let mut on = Bridge::new(Policy {
            mc_shift: true,
            ..Default::default()
        });
        assert_eq!(
            on.verdict(&mc, &[cand], t0())[0],
            Action::Forward {
                radio: "b",
                slot: "mc2"
            }
        );
    }

    #[test]
    fn a_packet_the_egress_radio_heard_itself_is_not_shifted() {
        let mut b = Bridge::new(Policy::default());
        let now = t0();
        let i = ing("a", 3);
        b.note_heard(i.key, "b", now);
        assert_eq!(
            b.verdict(&i, &[cand("b", "d", Some(0x78))], now)[0],
            Action::Skip(Reason::EgressHeard)
        );
    }

    #[test]
    fn the_ledger_stays_bounded() {
        let mut b = Bridge::new(Policy {
            capacity: 8,
            ..Default::default()
        });
        let now = t0();
        for i in 0..200u32 {
            let i2 = Ingress {
                key: mt_key(i, i ^ 0x5A5A),
                ..ing("a", 3)
            };
            b.verdict(&i2, &[cand("b", "d", Some(0x78))], now);
        }
        assert!(b.table.len() <= 8, "ledger grew to {}", b.table.len());
        assert!(b.order.len() <= 8);
    }

    #[test]
    fn keys_separate_packets_and_collapse_repeats() {
        assert_eq!(mt_key(1, 2), mt_key(1, 2));
        assert_ne!(mt_key(1, 2), mt_key(1, 3));
        assert_ne!(mt_key(1, 2), mt_key(2, 2));
    }

    #[test]
    fn config_protocol_names_parse() {
        assert_eq!(Proto::from_config("Meshtastic"), Some(Proto::Meshtastic));
        assert_eq!(Proto::from_config("mc"), Some(Proto::MeshCore));
        assert_eq!(Proto::from_config("aprs"), None);
    }
}
