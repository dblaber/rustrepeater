//! Neighbour table: who we can hear, per airframe, what they have told us, and
//! which relays carried them.
//!
//! Meshtastic gives us a cleartext `from` in every radio header, so MT
//! neighbours are simply the nodes we hear. MeshCore has no cleartext sender
//! (flood paths carry identity hashes), so MC neighbours come from `ADVERT`
//! packets: keyed by the advertised public-key prefix, and enriched with the
//! advert's name/type/position.
//!
//! Three things sit in this table, and they are kept apart on purpose:
//!
//! * **the row** — [`Neighbour`]: what a *hearing* tells us (count, timestamps,
//!   RSSI/SNR, hop count). Its shape is the `[state]` file's `neighbours` array
//!   and the companion socket's `nodes` rows, so it is deliberately unchanged
//!   from the version every existing reader parses.
//! * **the extension** — [`NodeExtra`]: what a *packet* tells us — a name and
//!   short name from a Meshtastic `NODEINFO_APP` `User`, a MeshCore advert's
//!   claimed name, the hardware model and role a node publishes, the snoop
//!   cursors of the packets those came from, the direct/relayed split, the relay
//!   bytes seen in front of this node. It travels beside the row in one private
//!   [`Row`] — one node, one row, one lifecycle — and reaches a reader merged
//!   into [`NodeRow`], which serialises as one flat object carrying both.
//! * **the relay table** — [`Relay`]: the path / `relay_node` *bytes* this air
//!   has actually carried, with the nodes each one could resolve to.
//!
//! ## Names are claims, and two rules follow from that
//!
//! A Meshtastic `User` is not verified against the packet's key (what
//! [`rustmesh_meshtastic::nodeinfo`] documents about its own reader) and a MeshCore
//! advert's Ed25519 signature is not checked on the RX path (AGENTS fact 19/23),
//! so every name here is *what a node announced*, never proof of who sent a
//! frame. Two mechanical rules keep that from turning into a wrong table:
//!
//! 1. **A blank never overwrites a name.** Firmware elides an empty `long_name`
//!    (proto3) and MeshCore rejects a nameless advert, so an absent name carries
//!    no information — dropping the one we have would lose a fact to gain
//!    nothing. [`Store::note_name`] reports that outcome instead of performing
//!    it, and [`Store::note_mt_name`] reports the related case where an
//!    announcement names a *different node number* than the header sent it from.
//! 2. **The two airframes cannot share a row.** Every key is `mt:<8 hex>` or
//!    `mc:<6 hex>`, so MeshCore node `b40142` and Meshtastic node `0x00b40142`
//!    are two rows, and a relay byte is only ever resolved against rows of the
//!    airframe it was seen on (see [`Store::candidates`]).
//!
//! ## Relay bytes, and why one byte is a candidate list
//!
//! A MeshCore flood-path entry is the forwarding node's *public-key prefix* — its
//! node id's leading byte (fact 29: `Identity::copyHashTo` is
//! `memcpy(dest, pub_key, len)`, and a peer resolves an entry with
//! `isHashMatch`). A Meshtastic `relay_node` is the *low byte* of the last node
//! that retransmitted (header byte 15). Same-looking byte, opposite ends of the
//! id, so the match rule is per-airframe: **prefix for MeshCore, suffix for
//! Meshtastic**. Either way it is one byte of a 3- or 4-byte id, so a match is a
//! *candidate* and never an answer — which is why [`Store::candidates`] returns a
//! ranked list and a relay row carries no name of its own.
//!
//! The ranking is the algorithm ramble's `RelayLabeling` uses
//! (`ramble/androidApp/src/androidMain/kotlin/chat/ramble/android/ui/util/RelayLabeling.kt:23-49`
//! and `:86-99` — read for the algorithm, not copied: different language,
//! different data model, and its `Contact` is a user's address book rather than a
//! passive listener's table). What it taught, in order:
//!
//! * `meshCoreContactByPathByte` matches `hexUserId.startsWith(prefix)` while
//!   `resolveNodeName` matches `hexUserId.endsWith(suffix)` for Meshtastic — the
//!   per-airframe rule above, from a working client rather than from a guess.
//! * `infraFirstComparator` breaks a tie by *infrastructure first*, then by a
//!   composite cost (`hops − snr/8`, so ~8 dB of advantage buys one hop), then by
//!   most recently heard. A byte shared by a client and a repeater is far more
//!   likely the repeater's, because a repeater is the thing that puts bytes into
//!   a path.
//! * `precedingRelaySubtitle` renders a relay byte that also matches the *sender*
//!   as `direct` rather than `via`. We do not need that rule — we have the hop
//!   pair, and `hop_start - hop_limit == 0` says "the origin transmitted"
//!   outright — but it is why [`Store::note_mt_path`] records nothing for a
//!   zero-hop frame.
//!
//! ## Persistence
//!
//! [`Store::snapshot`] keeps producing the `Vec<Neighbour>` the `[state]` file's
//! `neighbours` array already holds, so a name written into a row survives a
//! restart with no change to the state file at all. [`Store::state`] produces the
//! whole table (extension fields and relay bytes included) for one new
//! `#[serde(default)]` field on `StateFile`. Every field on every persisted struct
//! here is `#[serde(default)]`, so a state file written by an older daemon —
//! including one whose neighbour rows predate `hops`/`direct_seen` — still loads,
//! and a state file with none of these fields loads as an empty table. Loading
//! merges by max/min rather than summing: the file is a snapshot of cumulative
//! counters, so reading it twice must not double them.

// The read side of this table — `rows()`, `state()`, `candidates()`, the relay
// views, the `NodeExtra` accessors — is what the `/api/nodes` and
// `/api/neighbours/node/<node>` wiring calls, and `docs/INTEGRATE-neighbours.md`
// is the hand-off for exactly that. Until it lands, the scan loop is the only
// caller in the binary, so every reader here is `dead_code` in a non-test build
// while being exercised by the tests at the bottom of this file. Deleting each
// one to silence the lint, and re-adding it in the wiring commit, would lose the
// tests that pin what a candidate list and a "direct" row mean — which is the
// part that cost hours. **Remove this allow when the wiring lands.**

use serde::{Deserialize, Serialize};

pub const PROTO_MT: &str = "meshtastic";
pub const PROTO_MC: &str = "meshcore";

/// The name on this row came from a Meshtastic `NODEINFO_APP` `User`.
pub const NAME_SOURCE_MT_NODEINFO: &str = "meshtastic-nodeinfo";
/// The name on this row came from a MeshCore `ADVERT` (an unverified claim).
pub const NAME_SOURCE_MC_ADVERT: &str = "meshcore-advert";

/// Distinct `(byte, airframe)` relay rows kept. One byte per repeater per
/// airframe, so 64 is far past what a bench sees; the cap exists so a peer
/// cannot grow the state file by flooding distinct path bytes.
const RELAY_CAP: usize = 64;
/// Hop positions remembered per relay row.
const RELAY_POSITIONS: usize = 8;
/// Relay bytes remembered per node, in the order first seen.
const VIA_CAP: usize = 8;

/// One heard neighbour: what a *hearing* tells us.
///
/// `id` is a display key, not a MeshCore/Meshtastic identity: `mt:<8-hex node>`
/// or `mc:<6-hex identity/advert hash>`. The per-packet facts (names, hardware,
/// the snoop cursor a name came from) are [`NodeExtra`]'s, and both reach a
/// reader through [`NodeRow`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Neighbour {
    pub id: String,
    pub proto: String,
    pub name: Option<String>,
    /// MeshCore advert type name (chat/repeater/room/sensor), absent for MT.
    pub kind: Option<String>,
    pub heard: u32,
    pub last_seen: u64,
    pub rssi: Option<i8>,
    /// Best SNR seen (dB × 4, the radio's own unit). The *best*, deliberately:
    /// the API answers it as `best_snr`, and the last frame's SNR is
    /// [`NodeExtra::snr_last4`] — a node that was loud yesterday and is faint now
    /// is that pair, and one number cannot say so.
    pub snr4: Option<i8>,
    /// Where this node said it is, **degrees × 1e-6**, whichever airframe published
    /// it. Meshtastic's `Position.latitude_i` is ×1e-7 and a MeshCore advert's
    /// `lat` is ×1e-6; [`Position`] converts on the way in so one field holds both
    /// (`deg×1e-6` is 0.11 m, so nothing a map can resolve is lost).
    ///
    /// `None` means *this node has never told us where it is* — not a zero, and
    /// specifically not `0,0`: firmware's all-zero `Position` is "no fix", and
    /// Null Island (0°N 0°E, open water in the Gulf of Guinea) is the single most
    /// misleading thing a map can draw, because it looks like a real location.
    /// [`Position::new`] refuses `0,0` and out-of-range values for that reason.
    ///
    /// The names carry their unit on disk, with an alias for the file written
    /// before a Meshtastic position could land here, when this was MeshCore-only.
    #[serde(default, rename = "lat_e6", alias = "lat")]
    pub lat: Option<i32>,
    #[serde(default, rename = "lon_e6", alias = "lon")]
    pub lon: Option<i32>,
    /// Relays that carried the **most recent** frame from this node: `Some(0)`
    /// means the frame came from the node itself — this antenna heard it, not a
    /// repeater's copy — which is the entire content of "direct". `None` means no
    /// frame we have heard from it carried a hop count we could interpret.
    ///
    /// It is the last frame's count, not the best ever, on purpose: "can I reach
    /// it now" is the question a repeater operator asks, and the best-ever count
    /// answers a different one. [`Neighbour::direct_seen`] keeps the other half.
    #[serde(default)]
    pub hops: Option<u8>,
    /// Last time we heard this node at zero hops (`0` = never). A node that is
    /// usually in range and is not right now is a different fact from one we
    /// have only ever heard through someone else, and only a timestamp can tell
    /// them apart.
    #[serde(default)]
    pub direct_seen: u64,
}

impl Neighbour {
    /// The hex part of [`Neighbour::id`] — `b40142`, `F00D1A2B`.
    pub fn node(&self) -> &str {
        match self.id.split_once(':') {
            Some((_, hex)) => hex,
            None => &self.id,
        }
    }

    /// Heard with zero relays on the last frame. This is the *only* predicate
    /// the `/api/nodes?direct_only=1` contract filters on, and it is a statement
    /// about the frame, not about where the node lives: see [`Direct`].
    pub fn is_direct(&self) -> bool {
        self.hops == Some(0)
    }

    /// Ever heard at zero hops, whether or not the latest frame was.
    pub fn ever_direct(&self) -> bool {
        self.direct_seen > 0
    }

    /// The published coordinate in **degrees**, which is what a map plots and what
    /// `/api/nodes` answers. `None` stays `None`: a node that has never published a
    /// position has no degrees, and `Some(0.0)` would put it in the sea.
    pub fn lat_deg(&self) -> Option<f64> {
        self.lat.map(|v| f64::from(v) / 1e6)
    }

    /// See [`Neighbour::lat_deg`]. Both are set together, by [`Position`]: an
    /// advert without one half of a pair is not a coordinate, and a `Position`
    /// without `latitude_i`/`longitude_i` is a telemetry-only update.
    pub fn lon_deg(&self) -> Option<f64> {
        self.lon.map(|v| f64::from(v) / 1e6)
    }
}

/// What a *packet* has told us about a node, beside the row.
///
/// Every field is `#[serde(default)]`: this struct is flattened into the state
/// file's neighbour rows, and a file written before it existed must load.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeExtra {
    /// The two-or-three-character name, from a Meshtastic `User.short_name`.
    /// MeshCore has no short name, so this stays absent on that airframe.
    #[serde(default)]
    pub short_name: Option<String>,
    /// First hearing we can actually date. `0` = this row came from a state file
    /// written before the field existed, which is not the same as `1970`.
    #[serde(default)]
    pub first_seen: u64,
    /// Which packet the name came from: [`NAME_SOURCE_MT_NODEINFO`],
    /// [`NAME_SOURCE_MC_ADVERT`], or absent for a row we have only ever heard a
    /// header from. A name with no source is a name nobody can check.
    #[serde(default)]
    pub name_source: Option<String>,
    /// Snoop cursor of the packet the name came from — what lets a detail page
    /// open the viewer on the announcement rather than on nothing.
    #[serde(default)]
    pub name_seq: Option<u64>,
    /// Snoop cursor of the last frame heard *from* this node.
    #[serde(default)]
    pub last_seq: Option<u64>,
    /// Hearings at zero relays. For hearings this store counted, `heard ==
    /// direct + relayed + hops_unknown`; the third term is why "relayed" is
    /// counted rather than subtracted (a header whose hop pair made no sense is
    /// neither), and a row restored from a file that predates the split keeps its
    /// `heard` with the split at zero.
    #[serde(default)]
    pub direct_heard: u64,
    /// Hearings carried by at least one relay.
    #[serde(default)]
    pub relayed_heard: u64,
    /// Hearings whose hop count we could not read.
    #[serde(default)]
    pub hops_unknown_heard: u64,
    /// `User.hw_model` (`meshtastic_HardwareModel`), as published.
    #[serde(default)]
    pub hw_model: Option<u32>,
    /// `User.role` (`DeviceConfig.Role`), as published. Spell it with
    /// [`rustmesh_meshtastic::nodeinfo::role_name`]; the number is kept because a
    /// firmware newer than this tree can add one.
    #[serde(default)]
    pub mt_role: Option<u32>,
    /// The relay/path bytes seen in front of this node's frames, in the order
    /// first seen, as raw byte values (hex them in the view). A MeshCore byte is
    /// a *leading* byte of a node id, a Meshtastic byte the *low* byte of one —
    /// which is why [`Store::candidates`] needs the airframe as well as the byte.
    #[serde(default)]
    pub via: Vec<u8>,
    /// SNR of the **last** frame heard from this node (dB × 4), where
    /// [`Neighbour::snr4`] keeps the best ever. The `/api/nodes` contract asks for
    /// both (`snr` and `best_snr`), and a store that kept only the best would make
    /// the API answer `snr` with a number from a different frame than `rssi` —
    /// which is the same frame `rssi` describes. A failed `GetPacketStatus` leaves
    /// this alone: it is the last *measurement*, not the last attempt.
    #[serde(default)]
    pub snr_last4: Option<i8>,
    /// Newest MeshCore advert timestamp seen from this node. Peers drop a
    /// re-advert that is not strictly newer (fact 23), so this is how the table
    /// can say "it has re-advertised" rather than "we heard it twice".
    #[serde(default)]
    pub advert_ts: Option<u32>,
    /// The MeshCore row's **full** 32-byte public key, from the last advert its
    /// sender announced. The store's id carries only the 3-byte prefix, and a
    /// unicast reply needs more than that in two places: the GET_NEIGHBOURS
    /// answer sends a prefix of the full key, and a REQ's 1-byte `src_hash`
    /// resolves back to full keys here so the shared secret can be derived and
    /// the MAC tried (the MAC is the authentication — a wrong candidate simply
    /// fails to open). Set from every advert, replayed ones included: the key
    /// is a fact about the sender, not a claim its timestamp gates. Absent on a
    /// row we have only ever heard a group text or header from, and on any row
    /// restored from a state file written before this field existed.
    #[serde(default)]
    pub mc_pubkey: Option<[u8; 32]>,
    /// --- how the position on this row was obtained ------------------------
    ///
    /// Both airframes carry coordinates — Meshtastic in a `POSITION_APP` packet's
    /// `Position` (`latitude_i`/`longitude_i`, deg×1e-7), MeshCore in an **advert**
    /// (`lat`/`lon`, deg×1e-6, the `ADV_LATLON` flag, which is why a repeater
    /// advert like the live Corruptedstack one reads `0x92` = name+latlon+repeater,
    /// fact 19) — and the coordinates themselves are [`Neighbour::lat`]/
    /// [`Neighbour::lon`]. What is here is the provenance, because two numbers are
    /// not enough to trust them: neither airframe signs a location, and this daemon
    /// does not verify a MeshCore advert's Ed25519 signature (fact 19), so a
    /// coordinate is as true as the node that sent it.
    ///
    /// Metres above mean sea level (`Position.altitude_m`). MeshCore adverts carry
    /// no altitude at all, so a MeshCore row has none — not zero.
    #[serde(default)]
    pub alt_m: Option<i32>,
    /// Who told us, in words: `"meshtastic POSITION_APP"` or `"meshcore advert"`.
    /// The two have different precisions and different ages, so which one a
    /// coordinate came from is part of the coordinate.
    #[serde(default)]
    pub pos_via: Option<String>,
    /// When **we** heard this position (unix). A node that moved into earshot
    /// yesterday and has been silent since has an old one of these.
    #[serde(default)]
    pub pos_ts: Option<u64>,
    /// The sender's own fix time when it published one (`Position.time`; a MeshCore
    /// advert has no separate fix stamp, so it is absent there). `pos_ts` − this is
    /// how stale the sender's own GPS reading was, which is a different fact from
    /// how long ago we heard it.
    #[serde(default)]
    pub pos_fix_ts: Option<u64>,
    /// `Position.precision_bits`: how many leading bits the sender chose to keep,
    /// so a coarse position reads as the deliberate choice it is
    /// (`mesh.proto:211`). Absent means it published full precision.
    #[serde(default)]
    pub pos_precision_bits: Option<u32>,
    /// The snoop cursor of the frame this position arrived in, for the packet
    /// viewer link. Resolved against the live ring at read time like the other two
    /// links, so an evicted frame answers `null` rather than a stale `seq`.
    #[serde(default)]
    pub pos_seq: Option<u64>,
}

/// Where a node said it is, in degrees, before it touches a row.
///
/// Both airframes publish coordinates and neither unit is degrees: Meshtastic's
/// `Position.latitude_i`/`longitude_i` are deg×1e-7 (`mesh.proto:9`), a MeshCore
/// advert's `lat`/`lon` are deg×1e-6 (`AdvertDataParser`). Converting in one place
/// is the difference between a map and a marker 100 000× off the coast.
///
/// A position is a **claim**, exactly like a name: Meshtastic signs nothing on it,
/// and this daemon does not verify a MeshCore advert's Ed25519 signature (fact 19).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Position {
    pub lat: f64,
    pub lon: f64,
    pub alt_m: Option<i32>,
    /// The sender's own fix time, unix, when it published one.
    pub fix_ts: Option<u64>,
    /// `Position.precision_bits`: how many leading bits the sender kept.
    pub precision_bits: Option<u32>,
    /// Which airframe and which message, in words. The engine passes
    /// [`Position::VIA_MT`] or [`Position::VIA_MC`].
    pub via: &'static str,
}

impl Position {
    pub const VIA_MT: &'static str = "meshtastic POSITION_APP";
    pub const VIA_MC: &'static str = "meshcore advert";

    /// A coordinate, or `None` when the numbers are not a place on earth.
    ///
    /// `0,0` is refused outright: it is firmware's all-zero "no position" (an unset
    /// `Position` is all zeros, and a node with no fix sends no `Position` at all),
    /// and a marker at Null Island — 0°N 0°E, open water in the Gulf of Guinea — is
    /// the single most misleading thing a map can draw, because it looks like a
    /// real location. Out-of-range values are refused for the same reason: a
    /// latitude of 91 is a parse bug, and a map that plotted it would hide the bug.
    pub fn new(
        lat: f64,
        lon: f64,
        alt_m: Option<i32>,
        fix_ts: Option<u64>,
        precision_bits: Option<u32>,
        via: &'static str,
    ) -> Option<Self> {
        if !lat.is_finite() || !lon.is_finite() {
            return None;
        }
        if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
            return None;
        }
        if lat == 0.0 && lon == 0.0 {
            return None;
        }
        Some(Self {
            lat,
            lon,
            alt_m,
            fix_ts,
            precision_bits,
            via,
        })
    }

    /// A Meshtastic `POSITION_APP` payload's `Position`, decoded by
    /// [`rustmesh_meshtastic::ports`]. A `Position` with no `latitude_i`/`longitude_i`
    /// field is a *telemetry-only* update (altitude, or a time bump), and reports
    /// no position rather than reporting the epoch as a coordinate.
    pub fn from_mt(p: &rustmesh_meshtastic::ports::Position) -> Option<Self> {
        let (lat_i, lon_i) = (p.latitude_i?, p.longitude_i?);
        Self::new(
            f64::from(lat_i) / 1e7,
            f64::from(lon_i) / 1e7,
            p.altitude_m,
            p.time.map(u64::from),
            p.precision_bits,
            Self::VIA_MT,
        )
    }

    /// A MeshCore advert's coordinates, deg×1e-6. Both are present only under the
    /// `ADV_LATLON` flag, so one without the other is a parse we do not trust.
    pub fn from_mc(lat: Option<i32>, lon: Option<i32>) -> Option<Self> {
        let (lat_i, lon_i) = (lat?, lon?);
        Self::new(
            f64::from(lat_i) / 1e6,
            f64::from(lon_i) / 1e6,
            // MeshCore adverts carry no altitude field at all: absent, never 0 m.
            None,
            None,
            None,
            Self::VIA_MC,
        )
    }
}

/// One neighbour as a reader sees it: the row and the extension flattened into
/// one object, plus three values derived from them.
///
/// The derived fields are serialised for the reader's convenience and
/// **recomputed** whenever a row is built ([`Store::rows`]) or restored — they
/// are a function of the row, not an observation, and a state file carrying a
/// stale one must not make this table repeat it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeRow {
    #[serde(flatten)]
    pub base: Neighbour,
    /// [`Neighbour::node`]: the hex id, for a route keyed on a node.
    #[serde(default)]
    pub node: String,
    /// [`Neighbour::is_direct`].
    #[serde(default)]
    pub direct: bool,
    /// Describes itself as infrastructure — a Meshtastic ROUTER / REPEATER /
    /// ROUTER_LATE, or a MeshCore repeater advert. A *claim*: it is what the node
    /// published, and it is the first tie-break [`Store::candidates`] applies.
    #[serde(default)]
    pub infrastructure: bool,
    #[serde(flatten)]
    pub extra: NodeExtra,
}

impl NodeRow {
    /// Build the reader's row from a hearing and what that node has announced.
    ///
    /// The three derived fields are computed here and nowhere else, which is the
    /// point: a caller (a test, a state file being restored) cannot supply a
    /// `direct` or `infrastructure` that disagrees with the row it sits on.
    pub fn new(base: Neighbour, extra: NodeExtra) -> Self {
        let infrastructure = is_infrastructure(&base.proto, base.kind.as_deref(), extra.mt_role);
        Self {
            node: base.node().to_string(),
            direct: base.is_direct(),
            infrastructure,
            base,
            extra,
        }
    }
}

/// How a relay byte matched a node's id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Match {
    /// MeshCore: the entry is the **leading** byte(s) of the node's public key,
    /// which is the leading byte(s) of its node id (fact 29).
    Prefix,
    /// Meshtastic: `relay_node` is the **low byte** of the forwarding node id.
    Suffix,
}

/// Which half of the match set [`Store::matches`] walks. Two names because the
/// two counts answer different questions and must not be one boolean read the
/// wrong way round: `candidates()` is "who could this be", `unnamed_matches()` is
/// "how many more nodes match this byte".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Named {
    OnlyNamed,
    OnlyUnnamed,
}

/// One node a relay byte could be.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Candidate {
    /// Hex node id, without the `mt:`/`mc:` store key.
    pub node: String,
    /// The store key, for a link back to the neighbour row.
    pub id: String,
    pub protocol: String,
    pub name: Option<String>,
    pub short_name: Option<String>,
    pub infrastructure: bool,
    pub hops: Option<u8>,
    pub rssi: Option<i8>,
    /// Best SNR heard from that node (dB × 4) — the `snr` half of the relay cost
    /// this list is ranked by.
    pub snr4: Option<i8>,
    pub last_seen: u64,
    /// Which end of the id the byte matched, so a view can say *how* it guessed.
    pub matched: Match,
}

/// One relay byte this air has actually carried.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Relay {
    pub byte: u8,
    /// The airframe it was seen on. The same number means opposite things on the
    /// two of them (see [`Match`]), so they are never merged into one row.
    pub proto: String,
    /// Frames that carried it.
    #[serde(default)]
    pub heard: u64,
    #[serde(default)]
    pub first_seen: u64,
    #[serde(default)]
    pub last_seen: u64,
    /// Which position(s) in the path it appeared at, 0 = the relay nearest the
    /// origin. MeshCore gives us every entry; a Meshtastic header names only the
    /// last one, at position `hops - 1`.
    #[serde(default)]
    pub positions: Vec<u8>,
    /// RSSI of the last frame that carried it — a measurement of *that relay's*
    /// signal at this antenna, which is the useful number about a repeater and a
    /// different thing from the origin's.
    #[serde(default)]
    pub rssi: Option<i8>,
    /// Best SNR of any frame that carried it (dB × 4).
    #[serde(default)]
    pub snr4: Option<i8>,
}

/// A [`Relay`] with its candidate list resolved: the shape `/api/nodes`'
/// `relays[]` answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayView {
    /// The byte as two lowercase hex digits, because that is how it reads on air.
    pub byte: String,
    pub protocol: String,
    pub heard: u64,
    pub first_seen: u64,
    pub last_seen: u64,
    pub hops_positions: Vec<u8>,
    pub rssi: Option<i8>,
    pub snr4: Option<i8>,
    /// Named nodes this byte could be, best guess first. Empty means *no node we
    /// have ever named matches this byte* — an answer, not a gap: an unnamed
    /// relay stays unnamed rather than being given a name the daemon did not
    /// observe.
    pub candidates: Vec<Candidate>,
    /// Rows that match the byte but have never announced a name, so "2 other
    /// nodes match this byte" stays true when those two never announced.
    pub unnamed_matches: usize,
}

/// Which "direct" a read means. The three are different questions, and the
/// `/api/nodes` contract uses [`Direct::LastFrameZeroRelays`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Direct {
    /// Every row.
    #[default]
    All,
    /// `hops == Some(0)`: the **last** frame from this node reached this antenna
    /// with no relay in front of it. This is what `direct_only` filters on, and
    /// it is about the frame we most recently heard, not about where the node is.
    LastFrameZeroRelays,
    /// `direct_seen > 0`: we have heard it at zero hops **at some point**. A node
    /// usually in range that is behind a hill today is in this set and not in the
    /// one above, which is the difference between "out of range" and "never in
    /// range".
    EverHeard,
}

impl Direct {
    /// Parse a query value: `1`/`true`/`direct`/`last` mean the contract's
    /// filter, `ever` the historical one, `0`/`all` no filter. Anything else is
    /// `None`, so a route can answer 400 rather than guess.
    pub fn from_query(v: &str) -> Option<Self> {
        match v.trim().to_ascii_lowercase().as_str() {
            "" | "0" | "all" | "false" | "no" => Some(Self::All),
            "1" | "true" | "yes" | "direct" | "last" => Some(Self::LastFrameZeroRelays),
            "ever" => Some(Self::EverHeard),
            _ => None,
        }
    }

    /// Whether a row satisfies this rule. Public because the API reads the
    /// *pushed* rows, not the table, and the filter has to be this one decision —
    /// a second `is_direct` written at the route is how a page and the table
    /// start disagreeing about who was heard directly.
    pub fn matches(self, r: &Neighbour) -> bool {
        match self {
            Self::All => true,
            Self::LastFrameZeroRelays => r.is_direct(),
            Self::EverHeard => r.ever_direct(),
        }
    }
}

/// Which airframe's rows a read keeps — the second axis beside [`Direct`]
/// (protocol × directness), and the same rule shape: one decision, several
/// spellings, anything unrecognised is `None` so the route answers 400 rather
/// than hand back the unfiltered table the caller did not ask for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Airframe {
    /// Every row, both protocols.
    #[default]
    All,
    /// `proto == meshtastic` only.
    Meshtastic,
    /// `proto == meshcore` only.
    MeshCore,
}

impl Airframe {
    /// Parse a query value: `mt`/`meshtastic` and `mc`/`meshcore` narrow to one
    /// airframe, `0`/`all`/`""`/`both` keep both. Case-insensitive; anything else
    /// is `None`.
    pub fn from_query(v: &str) -> Option<Self> {
        match v.trim().to_ascii_lowercase().as_str() {
            "" | "0" | "all" | "both" | "false" | "no" => Some(Self::All),
            "mt" | "meshtastic" => Some(Self::Meshtastic),
            "mc" | "meshcore" => Some(Self::MeshCore),
            _ => None,
        }
    }

    /// The wire spelling of this filter, as `GET /api/nodes`'s `airframe` field.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Meshtastic => "meshtastic",
            Self::MeshCore => "meshcore",
        }
    }

    /// Whether a row belongs to this airframe. Same single-decision rule as
    /// [`Direct::matches`]: the API and the tests share this one predicate.
    pub fn matches(self, r: &Neighbour) -> bool {
        match self {
            Self::All => true,
            Self::Meshtastic => r.proto == PROTO_MT,
            Self::MeshCore => r.proto == PROTO_MC,
        }
    }

    /// The same decision for a **relay byte**, which is a row of a different
    /// table: it carries the protocol as a string, not as a node.
    ///
    /// A relay byte is a fact about one protocol's addressing (a Meshtastic
    /// `relay_node` is the low byte of an id, a MeshCore path entry the leading
    /// byte — fact 29), so a read narrowed to one protocol has no business
    /// answering the other's relays beside it.
    pub fn matches_protocol(self, proto: &str) -> bool {
        match self {
            Self::All => true,
            Self::Meshtastic => proto == PROTO_MT,
            Self::MeshCore => proto == PROTO_MC,
        }
    }
}

/// What a packet announced about a node, from whichever decoder read it.
///
/// It exists so this table does not have to know which of the crate's two `User`
/// shapes the RX path used: [`rustmesh_meshtastic::nodeinfo::User`] (the
/// neighbour-oriented reader, with `node_num()`),
/// [`rustmesh_meshtastic::ports::User`] (the packet viewer's shape) and
/// [`rustmesh_meshcore::relay::Advert`] all convert into it.
#[derive(Debug, Clone, Copy, Default)]
pub struct NameClaim<'a> {
    pub long_name: Option<&'a str>,
    pub short_name: Option<&'a str>,
    pub hw_model: Option<u32>,
    pub mt_role: Option<u32>,
    /// Where it came from: [`NAME_SOURCE_MT_NODEINFO`] or [`NAME_SOURCE_MC_ADVERT`].
    pub source: &'static str,
    /// Snoop cursor of the packet, when the caller has one.
    pub seq: Option<u64>,
}

impl<'a> NameClaim<'a> {
    /// Nothing a table could show. A claim like this never touches a name.
    pub fn is_blank(&self) -> bool {
        self.long_name.is_none_or(|s| s.trim().is_empty())
            && self.short_name.is_none_or(|s| s.trim().is_empty())
    }
}

/// What [`Store::note_name`] did, so the engine can log the truth of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NameUpdate {
    /// The row's name or short name changed.
    pub changed: bool,
    /// The announcement named a different node number than the header sent it
    /// from. The name is still attached to the header's node — that is the node
    /// we heard, and it is how every client names nodes — but the disagreement is
    /// worth a log line, because one of the two claims is false.
    pub mismatch: Option<u32>,
}

/// The whole table, for one `#[serde(default)]` field in the `[state]` file.
///
/// `nodes` carries the merged [`NodeRow`], so it is a superset of the existing
/// `neighbours` array: an old file's rows load into it (every new field
/// defaults), and a new file's rows still load into the old array (serde ignores
/// the fields it does not know).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StoreState {
    #[serde(default)]
    pub nodes: Vec<NodeRow>,
    #[serde(default)]
    pub relays: Vec<Relay>,
}

/// One node: the hearing row and everything its packets announced.
#[derive(Debug, Clone)]
struct Row {
    base: Neighbour,
    extra: NodeExtra,
}

/// The neighbour table.
///
/// Single-threaded, and free of `Shared`, config and threads by design: the scan
/// loop owns it, mirrors [`Store::snapshot`] into the companion-socket view, and
/// hands it to the state file. A reader that wants the merged rows asks for
/// [`Store::rows`].
#[derive(Debug)]
pub struct Store {
    cap: usize,
    ttl_s: u64,
    rows: Vec<Row>,
    relays: Vec<Relay>,
}

/// The table's earlier name, kept so `engine.rs`'s
/// `use crate::neighbours::Table as Neighbours` and every existing call site
/// compiles unchanged. New callers should say [`Store`].
pub type Table = Store;

/// The store key for a Meshtastic node number. Uppercase, because that is how
/// the engine's `rx from=…` lines and every existing reader print it.
pub fn mt_id(from: u32) -> String {
    format!("mt:{from:08X}")
}

/// The store key for a MeshCore node id (the 6-hex public-key prefix).
pub fn mc_id(node: &str) -> String {
    format!("mc:{node}")
}

/// One MeshCore row in the shape a GET_NEIGHBOURS reply needs: the full
/// public key (the reply sends a prefix of it), when this radio last heard the
/// node, and its SNR. Built by [`Store::mc_direct_rows`]; the sort, offset and
/// count the request asked for are the caller's, because the ordering is this
/// table's fact and the reply's budget is firmware's.
#[derive(Debug, Clone)]
pub struct McNeighbourRow {
    pub pubkey: [u8; 32],
    /// Unix second of the last hearing.
    pub last_seen: u64,
    /// Last heard SNR (falling back to best ever), dB × 4; `None` when no
    /// frame from this node carried a level we could read.
    pub snr4: Option<i8>,
}
impl Store {
    /// `ttl_s` drops entries not heard from recently; `cap` bounds the file
    /// and the socket reply.
    pub fn new(cap: usize, ttl_s: u64) -> Self {
        Self {
            cap,
            ttl_s,
            rows: Vec::new(),
            relays: Vec::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    // ---------------------------------------------------------------- reading

    /// A row by its store key (`mt:F00D1A2B`, `mc:b40142`).
    pub fn get(&self, id: &str) -> Option<&Neighbour> {
        self.rows.iter().find(|r| r.base.id == id).map(|r| &r.base)
    }

    /// Every node, merged, most recently heard first.
    ///
    /// Not filtered by [`Direct`]: the scan loop pushes this one snapshot to
    /// [`crate::server::Shared`] and the read side selects, so `?direct_only=1`
    /// and the unfiltered list are the same rows and cannot disagree about a
    /// count. The predicate is [`Direct::matches`], the single definition both
    /// sides use.
    pub fn rows(&self) -> Vec<NodeRow> {
        let mut out: Vec<NodeRow> = self
            .rows
            .iter()
            .map(|r| NodeRow::new(r.base.clone(), r.extra.clone()))
            .collect();
        out.sort_by_key(|r| std::cmp::Reverse(r.base.last_seen));
        out
    }

    /// Most recently heard first, in the shape the `[state]` file's `neighbours`
    /// array and `ctl nodes` already carry.
    pub fn snapshot(&self) -> Vec<Neighbour> {
        let mut rows: Vec<Neighbour> = self.rows.iter().map(|r| r.base.clone()).collect();
        rows.sort_by_key(|r| std::cmp::Reverse(r.last_seen));
        rows
    }

    /// The whole table for persistence: merged rows plus the relay bytes.
    pub fn state(&self) -> StoreState {
        StoreState {
            nodes: self.rows(),
            relays: self.relays.clone(),
        }
    }

    /// Every observed relay byte, candidates resolved, busiest first.
    pub fn relay_views(&self) -> Vec<RelayView> {
        let mut out: Vec<RelayView> = self.relays.iter().map(|r| self.relay_view(r)).collect();
        out.sort_by(|a, b| {
            b.heard
                .cmp(&a.heard)
                .then(b.last_seen.cmp(&a.last_seen))
                .then(a.byte.cmp(&b.byte))
        });
        out
    }

    /// The nodes a relay byte could be, best guess first, **named nodes only**.
    ///
    /// The rule is per-airframe because the two protocols put the byte at
    /// opposite ends of the id (ramble's `meshCoreContactByPathByte` matches a
    /// prefix, `resolveNodeName` a suffix for Meshtastic):
    ///
    /// * MeshCore — the entry is the forwarding node's public-key prefix, i.e.
    ///   the leading byte of its node id (fact 29).
    /// * Meshtastic — `relay_node` is the low byte of the forwarding node id.
    ///
    /// A row of the other airframe is never a candidate: `0xb4` seen on a
    /// MeshCore path has nothing to do with Meshtastic node `0x000000b4`.
    ///
    /// Ranking is ramble's `infraFirstComparator` (`RelayLabeling.kt:29-33`):
    /// infrastructure first, then lowest relay cost (fewest hops, strongest SNR —
    /// ~8 dB buys one hop), then most recently heard.
    pub fn candidates(&self, byte: u8, proto: &str) -> Vec<Candidate> {
        self.matches(byte, proto, Named::OnlyNamed)
    }

    /// Rows that match a byte but have never announced a name — the count that
    /// lets a view say "one named, two more match" without pretending the other
    /// two are the same node.
    pub fn unnamed_matches(&self, byte: u8, proto: &str) -> usize {
        self.matches(byte, proto, Named::OnlyUnnamed).len()
    }

    /// Whether a relay byte matches a node's id under that airframe's rule.
    /// Public so a view can say "this byte is also the sender's own id" — the
    /// case ramble renders as `direct` rather than `via`.
    pub fn byte_matches(byte: u8, node_hex: &str, proto: &str) -> bool {
        let needle = format!("{byte:02x}");
        let hex = node_hex.to_ascii_lowercase();
        if hex.is_empty() {
            return false;
        }
        match match_rule(proto) {
            Match::Prefix => hex.starts_with(&needle),
            Match::Suffix => hex.ends_with(&needle),
        }
    }

    // ------------------------------------------------------------- hearing MT

    /// Heard a Meshtastic frame from `from` (cleartext header).
    /// `rssi`/`snr4` are `Option` because `GetPacketStatus` can fail: a failed
    /// read is not a measurement of 0 dBm (which would read as "this node is
    /// next to us"), and must not overwrite the last real one.
    pub fn note_mt(
        &mut self,
        from: u32,
        rssi: Option<i8>,
        snr4: Option<i8>,
        hops: Option<u8>,
        now: u64,
    ) {
        let r = self.touch(&mt_id(from), PROTO_MT, now);
        note_signal(r, rssi, snr4);
        note_hops(r, hops, now);
    }

    /// The relay byte a Meshtastic header names, and the node it was in front of.
    ///
    /// Only `relay_node` (header byte 15, "last byte of last relaying node") is
    /// recorded. `next_hop` (byte 14) deliberately is **not**: it says who the
    /// frame is *addressed to* on its next leg, not someone who already carried
    /// it, and on a broadcast it is usually 0. Recording it would put an addressee
    /// in a table of forwarders.
    ///
    /// A zero-hop frame records nothing, because nothing relayed it — that is the
    /// fact [`Neighbour::is_direct`] already carries. A relayed frame with
    /// `relay_node == 0` also records nothing: we know it was repeated and not by
    /// whom, and a row for byte `0x00` would be an invented relay.
    pub fn note_mt_path(
        &mut self,
        h: &rustmesh_meshtastic::RadioHeader,
        rssi: Option<i8>,
        snr4: Option<i8>,
        now: u64,
    ) {
        let Some(hops) = h.hop_start.checked_sub(h.hop_limit) else {
            return;
        };
        if hops == 0 || h.relay_node == 0 {
            return;
        }
        self.note_relay(h.relay_node, PROTO_MT, hops - 1, rssi, snr4, now);
        self.note_via(&mt_id(h.from), h.relay_node);
    }

    /// A Meshtastic `NODEINFO_APP` packet (portnum 4 — *not* 6, which is
    /// `ADMIN_APP`; see [`rustmesh_meshtastic::nodeinfo`]) that we could decrypt.
    ///
    /// The name is attached to `from`, the node the header says sent it: that is
    /// the node we heard, and it is how every client names nodes. When the
    /// payload's own `User.id` disagrees, [`NameUpdate::mismatch`] says so — one
    /// of the two claims is false, and a table that silently picked one would
    /// hide that.
    ///
    /// Call it *after* [`Store::note_mt`] for the same frame (the engine already
    /// does, in that order): a name is not itself another frame heard.
    pub fn note_mt_name(
        &mut self,
        from: u32,
        user: &rustmesh_meshtastic::nodeinfo::User,
        seq: Option<u64>,
        now: u64,
    ) -> NameUpdate {
        let mut claim = NameClaim::from(user);
        claim.seq = seq;
        let mut out = self.note_name(&mt_id(from), PROTO_MT, claim, now);
        // A `User` whose id we cannot read is as much a disagreement as one whose
        // id names someone else; `0` says "the payload named no node number"
        // rather than leaving the caller to re-parse the message.
        out.mismatch = match user.node_num() {
            Some(n) if n != from => Some(n),
            None if user.id.is_some() => Some(0),
            _ => None,
        };
        out
    }

    // ------------------------------------------------------------- hearing MC

    /// Heard a MeshCore advert; `key` identifies the sender, `a` decodes it,
    /// `hops` is how many path entries the frame carried (`0` = it came from the
    /// advertiser itself).
    pub fn note_mc_advert(
        &mut self,
        key: &str,
        a: &rustmesh_meshcore::relay::Advert,
        rssi: Option<i8>,
        snr4: Option<i8>,
        hops: Option<u8>,
        now: u64,
    ) -> bool {
        let id = mc_id(key);
        let fresh = self.get(&id).is_none();
        let r = self.touch(&id, PROTO_MC, now);
        // The full key is a fact about the sender, not a claim its timestamp
        // gates, so it is written even for a replayed (non-`current`) advert:
        // the row's id is derived from this very key, so it can never name a
        // different node.
        r.extra.mc_pubkey = Some(a.pubkey);
        // Gap 22 — an advert's *claims* are gated together on its timestamp, the
        // way upstream gates them (`mc:src/helpers/BaseChatMesh.cpp:133-136`:
        // `timestamp <= last_advert_timestamp` returns before the name, type and
        // latlon are copied, calling an equal-or-older advert a possible replay
        // attack). The previous shape wrote `kind` and the name first and only
        // then compared timestamps, so a replay of an old advert renamed a node
        // back to its old name while printing a newer `advert_ts` beside it — the
        // row claiming both that it was current and the stale text.
        //
        // Strictly newer, not `>=`: MeshCore requires a re-advert to be newer
        // because a node never re-sends an identical one (fact 23), so an equal
        // stamp is a copy, not an update.
        //
        // What is *not* gated is what this radio measured for itself — the hear
        // counters, RSSI/SNR, hop count, `last_seen` — those are our hearing, not
        // the peer's claim, and a replayed frame is still a frame we heard.
        let current = r.extra.advert_ts.is_none_or(|t| a.timestamp > t);
        if current {
            r.base.kind = Some(rustmesh_meshcore::relay::adv_type_name(a.adv_type).to_string());
            // A name is a claim (fact 19/23): the signature is not verified here,
            // so this is "what this node announced", and `name_source` says as
            // much.
            let mut claim = NameClaim::from(a);
            claim.source = NAME_SOURCE_MC_ADVERT;
            apply_name(&mut r.base, &mut r.extra, claim);
            r.extra.advert_ts = Some(a.timestamp);
        }
        note_signal(r, rssi, snr4);
        note_hops(r, hops, now);
        fresh
    }

    /// Full public keys of MeshCore rows whose key starts with `prefix`, up to
    /// `cap` — the candidate scan a REQ's 1-byte `src_hash` resolves through
    /// (`crate::mc_requests`). The order is the store's (most recently heard
    /// first is **not** it: `rows` is; this walks `rows` as held), and the cap
    /// is firmware's own "max 4 matches supported ATM"
    /// (`mc:src/Mesh.cpp:141`). A row whose key's first byte does not match is
    /// not a candidate even when its id looks close — the match is on the key,
    /// which is what `Identity::isHashMatch` compares.
    pub fn mc_pubkey_candidates(&self, prefix: u8, cap: usize) -> Vec<[u8; 32]> {
        self.rows
            .iter()
            .filter(|r| r.base.proto == PROTO_MC)
            .filter_map(|r| r.extra.mc_pubkey)
            .filter(|pk| pk[0] == prefix)
            .take(cap)
            .collect()
    }

    /// The MeshCore rows a GET_NEIGHBOURS answer may list: every row this radio
    /// has heard **directly** (zero relays at least once) whose full key the
    /// table holds. Firmware's own list is narrower still — it keeps only
    /// zero-hop *repeater* adverts (`MyMesh::onAdvertRecv`) — but "nodes this
    /// antenna has heard itself" is the honest answer from a store that counts
    /// hearings, not advert types, and the deviation is written down in
    /// `crate::mc_requests`. Rows without a full key (heard only as group
    /// texts) are not listed: the answer sends key prefixes, and a row with no
    /// key has none to send.
    pub fn mc_direct_rows(&self) -> Vec<McNeighbourRow> {
        self.rows
            .iter()
            .filter(|r| r.base.proto == PROTO_MC && r.base.ever_direct())
            .filter_map(|r| {
                r.extra.mc_pubkey.map(|pubkey| McNeighbourRow {
                    pubkey,
                    last_seen: r.base.last_seen,
                    // The last frame's level when there is one, the best ever
                    // otherwise — the same pairing `/api/nodes` serves, and
                    // `None` stays `None` for the caller to render as it sees
                    // fit (the reply's byte has no "unknown", so it answers 0).
                    snr4: r.extra.snr_last4.or(r.base.snr4),
                })
            })
            .collect()
    }

    /// The flood-path entries of a MeshCore frame, each recorded at its position.
    ///
    /// `origin` is the node whose frame this was, *when the frame says*: only an
    /// advert carries an identity (fact 19), so a group text records its path
    /// bytes in the relay table and attaches them to no node. That is not a gap to
    /// close by guessing a sender from the first path entry — the first entry is a
    /// *relay*, never the origin.
    ///
    /// Entries are keyed by their leading byte. Shipped MeshCore uses a 1-byte
    /// path hash (fact 20) and every capture this bench holds agrees, so the key
    /// is the whole entry in practice; a wider entry only narrows the true match
    /// set, so keying on one byte can over-list *candidates*, which is the safe
    /// direction for a list that is never an answer.
    pub fn note_mc_path(
        &mut self,
        f: &rustmesh_meshcore::Frame,
        origin: Option<&str>,
        rssi: Option<i8>,
        snr4: Option<i8>,
        now: u64,
    ) {
        let bytes: Vec<(u8, u8)> = f
            .path_entries()
            .enumerate()
            .filter_map(|(i, e)| e.first().map(|&b| (b, u8::try_from(i).unwrap_or(u8::MAX))))
            .collect();
        for (byte, position) in bytes {
            self.note_relay(byte, PROTO_MC, position, rssi, snr4, now);
            if let Some(key) = origin {
                self.note_via(&mc_id(key), byte);
            }
        }
    }

    // ------------------------------------------------------------------ names

    /// Attach a packet's name claim to a row.
    ///
    /// A blank claim changes nothing (module docs, rule 1). A non-blank one wins
    /// over the previous name — a node that renames itself has said so — and
    /// `name_source`/`name_seq` move with it, so a row always says *which* packet
    /// its name came from. This never counts a hearing: the caller has already
    /// noted the frame the name arrived in.
    pub fn note_name(
        &mut self,
        id: &str,
        proto: &str,
        claim: NameClaim<'_>,
        now: u64,
    ) -> NameUpdate {
        let r = self.ensure(id, proto, now);
        NameUpdate {
            changed: apply_name(&mut r.base, &mut r.extra, claim),
            mismatch: None,
        }
    }

    /// Record the snoop cursor of the last frame heard from a node, so a detail
    /// page can link the packet it was last seen in. `None` leaves it alone, and
    /// so does an unknown row: a cursor for a node we have never heard would be a
    /// link to a packet that does not exist.
    pub fn note_seq(&mut self, id: &str, seq: Option<u64>) {
        let Some(seq) = seq else { return };
        if let Some(r) = self.rows.iter_mut().find(|r| r.base.id == id) {
            r.extra.last_seq = Some(seq);
        }
    }

    /// A position a node published, attached to the row for the node whose frame
    /// carried it.
    ///
    /// Like [`Store::note_via`] it will not invent a row: a position always arrives
    /// in a frame we heard and the engine notes that frame first, so a missing row
    /// means the caller has the wrong key. It returns whether a row was updated.
    ///
    /// The **last** position heard wins, even an older fix reported later, for the
    /// same reason [`Neighbour::rssi`] is the last frame's level and not the best:
    /// the row describes the most recent thing this antenna heard.
    /// [`NodeExtra::pos_ts`] against [`NodeExtra::pos_fix_ts`] is what tells an
    /// operator the sender was reporting a stale fix.
    pub fn note_position(&mut self, id: &str, p: Position, seq: Option<u64>, now: u64) -> bool {
        let Some(r) = self.rows.iter_mut().find(|r| r.base.id == id) else {
            return false;
        };
        r.base.lat = Some((p.lat * 1e6).round() as i32);
        r.base.lon = Some((p.lon * 1e6).round() as i32);
        r.extra.alt_m = p.alt_m;
        r.extra.pos_via = Some(p.via.to_string());
        r.extra.pos_ts = Some(now);
        r.extra.pos_fix_ts = p.fix_ts;
        r.extra.pos_precision_bits = p.precision_bits;
        r.extra.pos_seq = seq;
        true
    }

    // ------------------------------------------------------------- lifecycle

    /// Put persisted rows back into the table. Rows with no `first_seen` keep
    /// none: `0` means "we did not see it happen", which is not `1970`.
    pub fn load(&mut self, rows: Vec<Neighbour>, now: u64) {
        self.rows = rows
            .into_iter()
            .map(|base| Row {
                base,
                extra: NodeExtra::default(),
            })
            .collect();
        self.prune(now);
    }

    /// Put a whole persisted table back, merged over whatever is already there.
    ///
    /// Merge, not replace, and **max/min rather than sum**: the file is a
    /// snapshot of cumulative counters, so reading it twice — or reading it after
    /// [`Store::load`] fed the same rows in through the legacy `neighbours`
    /// array — must not double a count or move a timestamp backwards. The
    /// derived fields on an incoming row are ignored: they are recomputed from
    /// the row, never trusted from a file.
    pub fn restore(&mut self, st: &StoreState, now: u64) {
        for incoming in &st.nodes {
            let id = incoming.base.id.clone();
            match self.rows.iter_mut().position(|r| r.base.id == id) {
                Some(i) => {
                    let r = &mut self.rows[i];
                    merge_row(&mut r.base, &mut r.extra, incoming);
                }
                None => self.rows.push(Row {
                    base: incoming.base.clone(),
                    extra: incoming.extra.clone(),
                }),
            }
        }
        for relay in &st.relays {
            self.merge_relay(relay.clone());
        }
        // A snoop cursor from a previous process names a packet **this** run never
        // pushed: the ring lives in memory and starts empty, and even where the
        // counter itself survives a restart the row it points at does not. So the
        // cursors come off, and the API answers a link only for a packet it can
        // actually still produce (`Shared::packet_cursor_for`). A stale cursor
        // would otherwise be a link to somebody else's frame.
        for r in &mut self.rows {
            r.extra.last_seq = None;
            r.extra.name_seq = None;
        }
        self.prune(now);
    }

    /// Drop rows not heard from within the TTL, and keep the relay table inside
    /// its cap. A row with `last_seen == 0` is a restored row we have never heard
    /// in this run and is kept: pruning it would delete the name it carries.
    pub fn prune(&mut self, now: u64) {
        let ttl = self.ttl_s;
        self.rows
            .retain(|r| now.saturating_sub(r.base.last_seen) <= ttl || r.base.last_seen == 0);
        if self.relays.len() > RELAY_CAP {
            self.relays.sort_by_key(|r| std::cmp::Reverse(r.last_seen));
            self.relays.truncate(RELAY_CAP);
        }
    }

    // --------------------------------------------------------------- internals

    /// Find a row, creating an empty one if it is missing. Counts nothing: a name
    /// is not a frame heard.
    fn ensure(&mut self, id: &str, proto: &str, now: u64) -> &mut Row {
        if self.rows.iter().position(|r| r.base.id == id).is_none() {
            if self.rows.len() >= self.cap {
                // Evict the stalest row to keep the table bounded.
                let worst = self
                    .rows
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, r)| r.base.last_seen)
                    .map(|(i, _)| i);
                if let Some(i) = worst {
                    self.rows.remove(i);
                }
            }
            self.rows.push(Row {
                base: Neighbour {
                    id: id.to_string(),
                    proto: proto.to_string(),
                    name: None,
                    kind: None,
                    heard: 0,
                    last_seen: now,
                    rssi: None,
                    snr4: None,
                    lat: None,
                    lon: None,
                    hops: None,
                    direct_seen: 0,
                },
                extra: NodeExtra {
                    first_seen: now,
                    ..NodeExtra::default()
                },
            });
        }
        self.rows
            .iter_mut()
            .find(|r| r.base.id == id)
            .expect("row just inserted")
    }

    /// [`Store::ensure`] plus the two things a *hearing* means: one more frame,
    /// and this is the last time we saw it.
    fn touch(&mut self, id: &str, proto: &str, now: u64) -> &mut Row {
        let r = self.ensure(id, proto, now);
        r.base.heard += 1;
        r.base.last_seen = now;
        r
    }

    /// Record that a relay byte carried this node's frames. A node we have never
    /// heard gets no row from this: `via` describes a frame we heard, and
    /// inventing a row for a byte would put a node in the table that we have
    /// counted zero frames from.
    fn note_via(&mut self, id: &str, byte: u8) {
        let Some(r) = self.rows.iter_mut().find(|r| r.base.id == id) else {
            return;
        };
        if !r.extra.via.contains(&byte) && r.extra.via.len() < VIA_CAP {
            r.extra.via.push(byte);
        }
    }

    /// One hearing of one relay byte at one position in the path.
    fn note_relay(
        &mut self,
        byte: u8,
        proto: &str,
        position: u8,
        rssi: Option<i8>,
        snr4: Option<i8>,
        now: u64,
    ) {
        let at = match self
            .relays
            .iter()
            .position(|r| r.byte == byte && r.proto == proto)
        {
            Some(i) => i,
            None => {
                self.relays.push(Relay {
                    byte,
                    proto: proto.to_string(),
                    heard: 0,
                    first_seen: now,
                    last_seen: now,
                    positions: Vec::new(),
                    rssi: None,
                    snr4: None,
                });
                self.relays.len() - 1
            }
        };
        let r = &mut self.relays[at];
        r.heard += 1;
        r.last_seen = now;
        if r.first_seen == 0 {
            r.first_seen = now;
        }
        if !r.positions.contains(&position) && r.positions.len() < RELAY_POSITIONS {
            r.positions.push(position);
            r.positions.sort_unstable();
        }
        note_signal(r, rssi, snr4);
    }

    fn merge_relay(&mut self, incoming: Relay) {
        match self
            .relays
            .iter()
            .position(|r| r.byte == incoming.byte && r.proto == incoming.proto)
        {
            Some(i) => {
                let r = &mut self.relays[i];
                r.heard = r.heard.max(incoming.heard);
                r.first_seen = min_nonzero(r.first_seen, incoming.first_seen);
                r.last_seen = r.last_seen.max(incoming.last_seen);
                for p in incoming.positions {
                    if !r.positions.contains(&p) && r.positions.len() < RELAY_POSITIONS {
                        r.positions.push(p);
                    }
                }
                r.positions.sort_unstable();
                r.rssi = incoming.rssi.or(r.rssi);
                r.snr4 = r.snr4.max(incoming.snr4);
            }
            None => self.relays.push(incoming),
        }
    }

    fn relay_view(&self, r: &Relay) -> RelayView {
        RelayView {
            byte: format!("{:02x}", r.byte),
            protocol: r.proto.clone(),
            heard: r.heard,
            first_seen: r.first_seen,
            last_seen: r.last_seen,
            hops_positions: r.positions.clone(),
            rssi: r.rssi,
            snr4: r.snr4,
            candidates: self.candidates(r.byte, &r.proto),
            unnamed_matches: self.unnamed_matches(r.byte, &r.proto),
        }
    }

    /// The rows whose id matches a byte on this airframe, ranked. `which` picks
    /// named or nameless rows, so the two counts a view needs come from the same
    /// walk and cannot disagree about what matched.
    fn matches(&self, byte: u8, proto: &str, which: Named) -> Vec<Candidate> {
        let mut out: Vec<Candidate> = self
            .rows
            .iter()
            .filter(|r| r.base.proto == proto)
            .filter(|r| Store::byte_matches(byte, r.base.node(), proto))
            .filter(|r| match which {
                Named::OnlyNamed => r.base.name.is_some(),
                Named::OnlyUnnamed => r.base.name.is_none(),
            })
            .map(|r| Candidate {
                node: r.base.node().to_string(),
                id: r.base.id.clone(),
                protocol: r.base.proto.clone(),
                name: r.base.name.clone(),
                short_name: r.extra.short_name.clone(),
                infrastructure: is_infrastructure(
                    &r.base.proto,
                    r.base.kind.as_deref(),
                    r.extra.mt_role,
                ),
                hops: r.base.hops,
                rssi: r.base.rssi,
                snr4: r.base.snr4,
                last_seen: r.base.last_seen,
                matched: match_rule(proto),
            })
            .collect();
        // ramble's `infraFirstComparator`: infrastructure, then relay cost, then
        // most recently heard. Ideas from `RelayLabeling.kt:23-33`, not its code.
        out.sort_by(|a, b| {
            b.infrastructure
                .cmp(&a.infrastructure)
                .then(relay_cost(a.hops, a.snr4).total_cmp(&relay_cost(b.hops, b.snr4)))
                .then(b.last_seen.cmp(&a.last_seen))
                .then(a.node.cmp(&b.node))
        });
        out
    }
}
impl<'a> From<&'a rustmesh_meshtastic::nodeinfo::User> for NameClaim<'a> {
    fn from(u: &'a rustmesh_meshtastic::nodeinfo::User) -> Self {
        Self {
            long_name: u.long_name.as_deref(),
            short_name: u.short_name.as_deref(),
            hw_model: u.hw_model,
            mt_role: u.role,
            source: NAME_SOURCE_MT_NODEINFO,
            seq: None,
        }
    }
}

impl<'a> From<&'a rustmesh_meshtastic::ports::User> for NameClaim<'a> {
    fn from(u: &'a rustmesh_meshtastic::ports::User) -> Self {
        Self {
            long_name: u.long_name.as_deref(),
            short_name: u.short_name.as_deref(),
            hw_model: u.hw_model,
            mt_role: u.role,
            source: NAME_SOURCE_MT_NODEINFO,
            seq: None,
        }
    }
}

impl<'a> From<&'a rustmesh_meshcore::relay::Advert> for NameClaim<'a> {
    fn from(a: &'a rustmesh_meshcore::relay::Advert) -> Self {
        Self {
            long_name: a.name.as_deref(),
            // MeshCore has no short name: the advert's `name` is the whole claim.
            short_name: None,
            hw_model: None,
            mt_role: None,
            source: NAME_SOURCE_MC_ADVERT,
            seq: None,
        }
    }
}

/// Record how the frame reached us. Zero relays is the only sighting that can be
/// called direct, and it stamps [`Neighbour::direct_seen`] so a node that is out
/// of range *today* still shows when it was last in range.
///
/// `None` (a header whose hop pair makes no sense, so nothing was learned)
/// leaves both fields alone rather than downgrading a known answer to unknown —
/// the same rule [`note_signal`] applies to a failed `GetPacketStatus`. It is
/// still counted, in [`NodeExtra::hops_unknown_heard`], because "we heard it and
/// could not tell" is not the same as "we did not hear it".
fn note_hops(r: &mut Row, hops: Option<u8>, now: u64) {
    let Some(hops) = hops else {
        r.extra.hops_unknown_heard += 1;
        return;
    };
    r.base.hops = Some(hops);
    if hops == 0 {
        r.base.direct_seen = now;
        r.extra.direct_heard += 1;
    } else {
        r.extra.relayed_heard += 1;
    }
}

/// The radio measurements a node row or a relay row keeps, so [`note_signal`] has
/// one implementation for both and the "a failed read is not 0 dBm" rule cannot
/// be applied to one and forgotten on the other.
trait Measured {
    fn rssi_slot(&mut self) -> &mut Option<i8>;
    fn snr4_slot(&mut self) -> &mut Option<i8>;
    /// The last frame's SNR, for rows that keep one. A relay row's answer is
    /// `None`: a relay's SNR is a fact about the air, and best-ever is all the
    /// relay table promises.
    fn snr_last_slot(&mut self) -> Option<&mut Option<i8>> {
        None
    }
}

impl Measured for Row {
    fn rssi_slot(&mut self) -> &mut Option<i8> {
        &mut self.base.rssi
    }
    fn snr4_slot(&mut self) -> &mut Option<i8> {
        &mut self.base.snr4
    }
    fn snr_last_slot(&mut self) -> Option<&mut Option<i8>> {
        Some(&mut self.extra.snr_last4)
    }
}

impl Measured for Relay {
    fn rssi_slot(&mut self) -> &mut Option<i8> {
        &mut self.rssi
    }
    fn snr4_slot(&mut self) -> &mut Option<i8> {
        &mut self.snr4
    }
}

/// Record a radio measurement, keeping the previous best when this frame's
/// `GetPacketStatus` failed.
fn note_signal<M: Measured>(r: &mut M, rssi: Option<i8>, snr4: Option<i8>) {
    if rssi.is_some() {
        *r.rssi_slot() = rssi;
    }
    *r.snr4_slot() = snr4.max(*r.snr4_slot());
    // `None` (no measurement this frame) leaves the last one standing, so the
    // pair `rssi`/`snr_last4` always describes the same, real frame.
    if let Some(last) = r.snr_last_slot() {
        if snr4.is_some() {
            *last = snr4;
        }
    }
}

/// Attach a non-blank claim to a row and say whether the *text* changed.
///
/// A blank claim returns `false` and touches nothing (module docs, rule 1).
/// `name_source` moves with every accepted claim, because the row must describe
/// where the name it is showing came from; `name_seq` moves only when the caller
/// had a cursor to give, so a claim from a path that has no snoop row cannot
/// erase the link to the announcement that did.
fn apply_name(base: &mut Neighbour, extra: &mut NodeExtra, claim: NameClaim<'_>) -> bool {
    if claim.is_blank() {
        return false;
    }
    let mut changed = false;
    if let Some(n) = claim.long_name.map(str::trim).filter(|s| !s.is_empty()) {
        if base.name.as_deref() != Some(n) {
            base.name = Some(n.to_string());
            changed = true;
        }
    }
    if let Some(s) = claim.short_name.map(str::trim).filter(|s| !s.is_empty()) {
        if extra.short_name.as_deref() != Some(s) {
            extra.short_name = Some(s.to_string());
            changed = true;
        }
    }
    if !claim.source.is_empty() {
        extra.name_source = Some(claim.source.to_string());
    }
    if claim.seq.is_some() {
        extra.name_seq = claim.seq;
    }
    // `Some` only: a MeshCore advert says nothing about hardware or role, and
    // must not erase what a Meshtastic `User` published.
    if claim.hw_model.is_some() {
        extra.hw_model = claim.hw_model;
    }
    if claim.mt_role.is_some() {
        extra.mt_role = claim.mt_role;
    }
    changed
}

/// Whether a node *describes itself* as infrastructure.
///
/// Both halves are claims — a Meshtastic `User.role` is unauthenticated
/// ([`rustmesh_meshtastic::nodeinfo`]'s own docs) and a MeshCore advert's signature is
/// not verified on the RX path (fact 19/23) — and that is fine, because this is
/// only the first tie-break in a candidate list that is never an answer. The
/// numbers are firmware's, not ours: `ROLE_ROUTER`, `ROLE_REPEATER` and
/// `ROLE_ROUTER_LATE` from [`rustmesh_meshtastic::nodeinfo`].
///
/// A MeshCore `room` is deliberately **not** included: a room is an always-on
/// chat endpoint that happens to flood, and the claim a path byte needs is "I
/// repeat". A repeater advert is the one MeshCore says about itself.
fn is_infrastructure(proto: &str, kind: Option<&str>, mt_role: Option<u32>) -> bool {
    use rustmesh_meshtastic::nodeinfo::{ROLE_REPEATER, ROLE_ROUTER, ROLE_ROUTER_LATE};
    if proto == PROTO_MC {
        let repeater =
            rustmesh_meshcore::relay::adv_type_name(rustmesh_meshcore::relay::ADV_TYPE_REPEATER);
        return kind == Some(repeater);
    }
    matches!(
        mt_role,
        Some(ROLE_ROUTER) | Some(ROLE_REPEATER) | Some(ROLE_ROUTER_LATE)
    )
}

/// Which end of a node id a path byte matches on which airframe. The store has
/// exactly two airframes, so anything that is not MeshCore gets the Meshtastic
/// rule rather than an `unwrap` on a string nobody can prove.
fn match_rule(proto: &str) -> Match {
    match proto {
        PROTO_MC => Match::Prefix,
        _ => Match::Suffix,
    }
}

/// ramble's composite tie-break (`RelayLabeling.kt:34-48`): fewer hops, and
/// ~8 dB of SNR buys one hop. Unknown hops are the *worst* case, not zero — a
/// node we cannot place must not win a tie against one we can. Unknown SNR is
/// 0 dB, which is neutral rather than an invented strong signal.
fn relay_cost(hops: Option<u8>, snr4: Option<i8>) -> f64 {
    let hops = hops.unwrap_or(u8::MAX) as f64;
    let snr_db = snr4.unwrap_or(0) as f64 / 4.0;
    hops - snr_db / 8.0
}

/// The earlier of two timestamps where `0` means "unknown", not "1970".
fn min_nonzero(a: u64, b: u64) -> u64 {
    match (a, b) {
        (0, x) | (x, 0) => x,
        (a, b) => a.min(b),
    }
}

/// Fold a persisted row into the one we already hold. Max/min everywhere: the
/// file is a snapshot of cumulative counters, so a sum would double-count the
/// run that wrote it.
fn merge_row(base: &mut Neighbour, extra: &mut NodeExtra, incoming: &NodeRow) {
    let in_base = &incoming.base;
    let in_extra = &incoming.extra;
    // `hops` is the *last* frame's count, so it belongs to whichever row saw the
    // newer frame — taking the max of a hop count would report the older, more
    // distant sighting as the current one.
    if in_base.last_seen >= base.last_seen && in_base.hops.is_some() {
        base.hops = in_base.hops;
    }
    base.heard = base.heard.max(in_base.heard);
    base.last_seen = base.last_seen.max(in_base.last_seen);
    base.direct_seen = base.direct_seen.max(in_base.direct_seen);
    base.rssi = in_base.rssi.or(base.rssi);
    base.snr4 = base.snr4.max(in_base.snr4);
    // The last frame's SNR travels with the last frame — the same rule as `hops`,
    // and the opposite of `snr4`, which is a max by definition.
    if in_base.last_seen >= base.last_seen && in_extra.snr_last4.is_some() {
        extra.snr_last4 = in_extra.snr_last4;
    }
    if base.lat.is_none() {
        base.lat = in_base.lat;
        base.lon = in_base.lon;
    }
    if base.kind.is_none() {
        base.kind = in_base.kind.clone();
    }
    // A name we already hold wins: this run may have heard a newer announcement
    // than the file's, and overwriting it with an older claim would lose it.
    if base.name.is_none() && in_base.name.is_some() {
        base.name = in_base.name.clone();
        extra.name_source = in_extra.name_source.clone();
        extra.name_seq = in_extra.name_seq;
    }
    if extra.short_name.is_none() {
        extra.short_name = in_extra.short_name.clone();
    }
    extra.first_seen = min_nonzero(extra.first_seen, in_extra.first_seen);
    extra.last_seq = extra.last_seq.max(in_extra.last_seq);
    extra.name_seq = extra.name_seq.max(in_extra.name_seq);
    if extra.name_source.is_none() {
        extra.name_source = in_extra.name_source.clone();
    }
    extra.direct_heard = extra.direct_heard.max(in_extra.direct_heard);
    extra.relayed_heard = extra.relayed_heard.max(in_extra.relayed_heard);
    extra.hops_unknown_heard = extra.hops_unknown_heard.max(in_extra.hops_unknown_heard);
    if extra.hw_model.is_none() {
        extra.hw_model = in_extra.hw_model;
    }
    if extra.mt_role.is_none() {
        extra.mt_role = in_extra.mt_role;
    }
    extra.advert_ts = match (extra.advert_ts, in_extra.advert_ts) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    };
    for &b in &in_extra.via {
        if !extra.via.contains(&b) && extra.via.len() < VIA_CAP {
            extra.via.push(b);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    fn advert(name: &str, adv_type: u8) -> rustmesh_meshcore::relay::Advert {
        rustmesh_meshcore::relay::Advert {
            pubkey: [0xAA; 32],
            timestamp: 1_795_572_832,
            adv_type,
            name: Some(name.to_string()),
            lat: Some(37_123_456),
            lon: Some(-122_123_456),
        }
    }

    /// As [`advert`], with the advert's own timestamp. A test that gives one
    /// node *more than one* advert needs these to increase: a MeshCore node never
    /// re-sends an identical advert, so an equal-or-older stamp is a replay and
    /// its claims are dropped (gap 22). A fixture that wants a second advert to
    /// be believed has to ask for one that is actually newer.
    fn advert_at(name: &str, adv_type: u8, timestamp: u32) -> rustmesh_meshcore::relay::Advert {
        rustmesh_meshcore::relay::Advert {
            timestamp,
            ..advert(name, adv_type)
        }
    }

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    /// `Corruptedstack Rep`'s own advert, captured 2026-11-25 on the MeshCore net
    /// at 910.525 MHz SF7/BW62.5 — verbatim from
    /// `examples/airframes-live.hexl`, which is the hand-curated live-capture
    /// fixture. Fixtures here are heard bytes, never invented ones: a table of
    /// relay bytes is only worth as much as the air it was built from.
    const CAPTURED_ADVERT: &str = "1100b40142eeddfc48b5cc5f55407c10fa0602245ac8d49a2dc1098826f9e5a5e3503ab0066baf6d73607d0f2cefb08133a6701ae921f5beb84199bb4094e4c4501d4c807d6b40740084b73439f83f9ed90273cc717b7f14f9dc65a0baa2859ff0b1ec62450a926a3e6e023e238ffbf09fa68a20436f72727570746564737461636b20526570";

    /// A third party's group text with `b4`'s stamp on it (`15 01 b4 …`), from the
    /// same fixture. A group text carries no identity (fact 19), so this is the
    /// frame that proves the relay table can be filled from a path byte alone.
    const CAPTURED_STAMPED_TEXT: &str = "1501b44dbb5b2b3d87b6c3e0a20e3b55135c26537f558cfba3446769b05c4151bcda7f467e3f3baac1792317ab7376e3d927c6b6614d";

    /// This bench's own advert (node `7d1b09`) as `b4` forwarded it — the
    /// `mc tx-witness` frame of fact 31.
    const CAPTURED_OURS_RELAYED: &str = "1101b47d1b09d096b43afde458227fc67c2307b0c29121aa7d1c17c4d67c473efe461d746a076b683280c384a446f2b9c2f316215ec458ff4d43c69772226f41700f0804ccc39d0590dc13ac699822784094dbfd697bf64988f3dba6a767b5c4bf593564badb02827275737472657065617465722062656e6368";

    /// A `NODEINFO_APP` payload built by the crate's own encoder and read back by
    /// the crate's own decoder, so the name in these tests travelled the same
    /// wire format firmware writes (`identity::user_payload` is field-number
    /// cited to `mesh.pb.h:2308-2316`).
    fn nodeinfo(
        id: &str,
        long: &str,
        short: &str,
        role: u32,
        hw: u32,
    ) -> rustmesh_meshtastic::nodeinfo::User {
        let payload = rustmesh_meshtastic::identity::user_payload(
            id,
            &rustmesh_meshtastic::identity::UserProfile {
                long_name: long,
                short_name: short,
                role,
                hw_model: hw,
            },
            &[0x11; 32],
        );
        rustmesh_meshtastic::nodeinfo::nodeinfo_user(
            rustmesh_meshtastic::nodeinfo::PORTNUM_NODEINFO_APP,
            &payload,
        )
        .expect("our own encoder's output must decode")
    }

    /// Give a row a name. A candidate list is a list of *named* nodes — a byte
    /// that matches an unnamed row is counted in `unnamed_matches`, never named —
    /// so a test that asks who a byte could be has to have heard a name first.
    fn name_it(store: &mut Store, from: u32, long: &str, role: Option<u32>, now: u64) {
        store.note_name(
            &mt_id(from),
            PROTO_MT,
            NameClaim {
                long_name: Some(long),
                mt_role: role,
                source: NAME_SOURCE_MT_NODEINFO,
                ..Default::default()
            },
            now,
        );
    }

    /// The operator's ask, in one sentence: names collected from nodeinfos have
    /// to survive a restart. Two paths are graded, because the daemon has two:
    /// the `[state]` file's existing `neighbours` array (which already carries
    /// `name`, so it needs no schema change at all) and the whole-table
    /// [`StoreState`] that carries the short name, the name's source and the
    /// relay bytes.
    /// The merged row for a node id in any of the forms a caller meets: `b40142`,
    /// `mc:b40142`, `!F00D1A2B`, any case. This lookup is the read side's job (the
    /// API filters the pushed snapshot the same way), so the tests go through it
    /// rather than through a store method nothing in production calls.
    fn row_of(store: &Store, node: &str) -> Option<NodeRow> {
        let want = node.trim_start_matches('!').to_ascii_lowercase();
        let bare = want
            .strip_prefix("mt:")
            .or(want.strip_prefix("mc:"))
            .unwrap_or(&want);
        store
            .rows()
            .into_iter()
            .find(|r| r.node.eq_ignore_ascii_case(bare))
    }

    /// One observed relay byte, resolved. `None` when it has never been seen,
    /// which is a different answer from "seen, and no named node matches".
    fn relay(store: &Store, byte: u8, proto: &str) -> Option<RelayView> {
        let want = format!("{byte:02x}");
        store
            .relay_views()
            .into_iter()
            .find(|r| r.byte == want && r.protocol == proto)
    }

    /// The rows under one "direct" rule — the read side's filter, which is what
    /// `/api/nodes?direct_only=` applies to the pushed snapshot.
    fn filtered(store: &Store, direct: Direct) -> Vec<NodeRow> {
        store
            .rows()
            .into_iter()
            .filter(|r| direct.matches(&r.base))
            .collect()
    }

    /// The best candidate for a byte, when a caller has room for one.
    fn best(store: &Store, byte: u8, proto: &str) -> Option<Candidate> {
        store.candidates(byte, proto).into_iter().next()
    }

    #[test]
    fn a_name_survives_a_restart_through_the_state_file() {
        let mut store = Store::new(64, 86_400);
        store.note_mt(0xF00D_1A2B, Some(-55), Some(50), Some(0), 1_000);
        let user = nodeinfo("!f00d1a2b", "rustrepeater bench", "BCH", 2, 12);
        let up = store.note_mt_name(0xF00D_1A2B, &user, Some(77), 1_000);
        assert!(up.changed, "a name we did not have is a change");
        assert_eq!(up.mismatch, None, "the payload names the header's node");

        let row = row_of(&store, "f00d1a2b").expect("the row exists");
        assert_eq!(row.base.name.as_deref(), Some("rustrepeater bench"));
        assert_eq!(row.extra.short_name.as_deref(), Some("BCH"));
        assert_eq!(
            row.extra.mt_role,
            Some(rustmesh_meshtastic::nodeinfo::ROLE_ROUTER)
        );
        assert_eq!(row.extra.hw_model, Some(12));
        assert_eq!(
            row.extra.name_source.as_deref(),
            Some(NAME_SOURCE_MT_NODEINFO),
            "a name must say which packet it came from"
        );
        assert_eq!(
            row.extra.name_seq,
            Some(77),
            "and the cursor of that packet"
        );
        // The cursor of the *last* frame is a separate link: a detail page opens
        // the newest packet the node was in, not the oldest name it ever sent.
        store.note_seq(&mt_id(0xF00D_1A2B), Some(91));
        store.note_seq("mt:00000000", Some(92));
        assert!(
            store.get("mt:00000000").is_none(),
            "a cursor creates no row"
        );
        assert_eq!(row_of(&store, "f00d1a2b").unwrap().extra.last_seq, Some(91));
        assert_eq!(row_of(&store, "f00d1a2b").unwrap().extra.name_seq, Some(77));
        assert!(row.infrastructure, "it published role ROUTER");

        // Path 1: the existing `neighbours` array. `name` is already a field of
        // `Neighbour`, so `state.rs` persists the name with no change at all.
        let rows = store.snapshot();
        let json = serde_json::to_string(&rows).unwrap();
        let back: Vec<Neighbour> = serde_json::from_str(&json).unwrap();
        let mut after = Store::new(64, 86_400);
        after.load(back, 2_000);
        assert_eq!(
            after.get("mt:F00D1A2B").unwrap().name.as_deref(),
            Some("rustrepeater bench")
        );

        // Path 2: the whole table, which is where the short name and the source
        // live. A round trip through JSON is the restart.
        let json = serde_json::to_string(&store.state()).unwrap();
        let st: StoreState = serde_json::from_str(&json).unwrap();
        let mut after = Store::new(64, 86_400);
        after.restore(&st, 2_000);
        let row = row_of(&after, "F00D1A2B").expect("case-insensitive");
        assert_eq!(row.base.name.as_deref(), Some("rustrepeater bench"));
        assert_eq!(row.extra.short_name.as_deref(), Some("BCH"));
        assert_eq!(
            row.extra.name_source.as_deref(),
            Some(NAME_SOURCE_MT_NODEINFO)
        );
        assert_eq!(
            row.extra.first_seen, 1_000,
            "and so does when we first heard it"
        );
        // The *cursors* are the one thing that does not survive, and that is the
        // point: 77 was a frame the previous process pushed into a ring that lives
        // in memory and starts empty here. A restored cursor would be a link to
        // somebody else's packet, so `restore` takes them off and the API answers
        // `name_packet: null` until this run has heard the node again.
        assert_eq!(row.extra.name_seq, None, "a cursor is not a name");
        assert_eq!(row.extra.last_seq, None);
    }

    /// Restoring is not adding. The state file is a snapshot of cumulative
    /// counters, so a store that restored the same file twice — or restored it
    /// after `load` had already fed the same rows in through the legacy
    /// `neighbours` array — must report the same numbers, not double them.
    #[test]
    fn restoring_the_same_file_twice_does_not_double_the_counts() {
        let mut store = Store::new(64, 86_400);
        store.note_mt(0x4089_3FB6, Some(-60), Some(40), Some(1), 1_000);
        store.note_mt(0x4089_3FB6, Some(-58), Some(44), Some(0), 1_100);
        let st = store.state();

        let mut once = Store::new(64, 86_400);
        once.restore(&st, 1_200);
        once.restore(&st, 1_200);
        let a = row_of(&once, "40893FB6").unwrap();
        let b = row_of(&store, "40893FB6").unwrap();
        assert_eq!(a.base.heard, b.base.heard, "heard is a snapshot, not a sum");
        assert_eq!(a.base.last_seen, 1_100, "a timestamp never moves backwards");
        assert_eq!(a.extra.direct_heard, b.extra.direct_heard);
        assert_eq!(a.extra.relayed_heard, b.extra.relayed_heard);
        assert_eq!(a.extra.first_seen, 1_000, "and the earliest one survives");
    }

    /// A blank never overwrites a name. Firmware elides an empty `long_name`
    /// (proto3) and MeshCore rejects a nameless advert, so an announcement
    /// without a name carries no information about the name — dropping the one we
    /// have would lose a fact to gain nothing.
    #[test]
    fn a_blank_announcement_never_overwrites_a_name() {
        let mut store = Store::new(64, 86_400);
        store.note_mt(0xF00D_1A2B, Some(-55), Some(50), Some(0), 1_000);
        store.note_mt_name(
            0xF00D_1A2B,
            &nodeinfo("!f00d1a2b", "Bench", "BCH", 0, 0),
            Some(10),
            1_000,
        );

        // A `User` with neither name: proto3 elides both, and this is a real
        // message (a `User` carrying only `id` and a public key is what a PKC
        // exchange sends).
        let blank = rustmesh_meshtastic::nodeinfo::User {
            id: Some("!f00d1a2b".into()),
            ..Default::default()
        };
        let up = store.note_mt_name(0xF00D_1A2B, &blank, Some(11), 1_050);
        assert!(!up.changed);
        let r = store.get("mt:F00D1A2B").unwrap();
        assert_eq!(r.name.as_deref(), Some("Bench"), "the name is still there");
        assert_eq!(
            row_of(&store, "f00d1a2b").unwrap().extra.name_seq,
            Some(10),
            "and it still says which packet it came from"
        );

        // Whitespace is blank too: a peer that sends `" "` has not named itself.
        let up = store.note_name(
            "mt:F00D1A2B",
            PROTO_MT,
            NameClaim {
                long_name: Some("   "),
                short_name: Some("\t"),
                source: NAME_SOURCE_MT_NODEINFO,
                ..Default::default()
            },
            1_060,
        );
        assert!(!up.changed);
        assert_eq!(
            store.get("mt:F00D1A2B").unwrap().name.as_deref(),
            Some("Bench")
        );

        // A name-only announcement keeps the long name and updates the short one:
        // proto3 absence is per field, and a node that renames its OLED label has
        // really said something.
        let only_short = rustmesh_meshtastic::nodeinfo::User {
            short_name: Some("BCH2".into()),
            ..Default::default()
        };
        let up = store.note_mt_name(0xF00D_1A2B, &only_short, Some(12), 1_070);
        assert!(up.changed, "a new short name is a change");
        let row = row_of(&store, "f00d1a2b").unwrap();
        assert_eq!(row.base.name.as_deref(), Some("Bench"));
        assert_eq!(row.extra.short_name.as_deref(), Some("BCH2"));

        // MeshCore side: an advert with no name must not clear one either. The
        // stamps increase, because that is the only way a second advert from one
        // node is a real re-advert rather than a replay (gap 22) — a fixture that
        // reused one timestamp would be testing the replay gate, not the name.
        store.note_mc_advert(
            "b40142",
            &advert_at("Corruptedstack Rep", 2, 1_000),
            Some(-71),
            Some(28),
            Some(0),
            100,
        );
        store.note_mc_advert(
            "b40142",
            &advert_at("   ", 2, 1_001),
            Some(-70),
            Some(28),
            Some(0),
            200,
        );
        assert_eq!(
            store.get("mc:b40142").unwrap().name.as_deref(),
            Some("Corruptedstack Rep")
        );
        store.note_mc_advert(
            "b40142",
            &advert_at("New Name", 2, 1_002),
            Some(-70),
            Some(28),
            Some(0),
            300,
        );
        assert_eq!(
            store.get("mc:b40142").unwrap().name.as_deref(),
            Some("New Name"),
            "a node that renames itself has said so"
        );
        // …and a *replay* of the old advert does not rename it back (gap 22).
        // Upstream calls that a possible replay attack and returns before it
        // touches the name (`mc:src/helpers/BaseChatMesh.cpp:133-136`).
        store.note_mc_advert(
            "b40142",
            &advert_at("Corruptedstack Rep", 2, 1_001),
            Some(-60),
            Some(30),
            Some(0),
            400,
        );
        let row = store.get("mc:b40142").unwrap();
        assert_eq!(
            row.name.as_deref(),
            Some("New Name"),
            "an older advert's claims are dropped, not applied then rolled back"
        );
        assert_eq!(
            row.rssi,
            Some(-60),
            "what we measured for ourselves is kept"
        );
        assert_eq!(
            row_of(&store, "b40142").unwrap().extra.advert_ts,
            Some(1_002),
            "the stamp stays the newest one we believed"
        );
    }

    /// Gap 22's exact boundary: an advert stamped **equal** to the one already
    /// held is a copy, not an update. MeshCore refuses it upstream
    /// (`timestamp <= last_advert_timestamp` → "possible replay attack",
    /// `mc:src/helpers/BaseChatMesh.cpp:133-136`), because a node never re-sends
    /// an identical advert (fact 23). A `>=` here would let a duplicate frame
    /// rename a node to whatever an earlier copy carried.
    #[test]
    fn an_equal_advert_timestamp_is_a_copy_not_a_rename() {
        let mut store = Store::new(64, 86_400);
        store.note_mc_advert(
            "35aaaa",
            &advert_at("Deadc0de", 2, 2_000),
            Some(-70),
            Some(30),
            Some(0),
            100,
        );
        store.note_mc_advert(
            "35aaaa",
            &advert_at("Deadc0de", 2, 2_001),
            Some(-70),
            Some(30),
            Some(0),
            200,
        );
        // Same stamp, different name and type: every claim dropped.
        store.note_mc_advert(
            "35aaaa",
            &advert_at("Impostor", 1, 2_001),
            Some(-40),
            Some(35),
            Some(0),
            300,
        );
        let row = row_of(&store, "35aaaa").expect("the node is known");
        assert_eq!(
            row.base.name.as_deref(),
            Some("Deadc0de"),
            "an equal stamp is a replay of the frame we already believed"
        );
        assert_eq!(
            row.extra.advert_ts,
            Some(2_001),
            "and the stamp did not move"
        );
        assert_eq!(
            row.base.kind.as_deref(),
            Some("repeater"),
            "neither did the type it claimed (an applied copy would say chat)"
        );
        // One strictly newer advert is all it takes.
        store.note_mc_advert(
            "35aaaa",
            &advert_at("Deadc0de v2", 2, 2_002),
            Some(-70),
            Some(30),
            Some(0),
            400,
        );
        assert_eq!(
            row_of(&store, "35aaaa").unwrap().base.name.as_deref(),
            Some("Deadc0de v2"),
            "strictly newer is the gate, not newer-or-equal"
        );
    }

    /// A name is not a frame heard. The engine notes the frame and then the name
    /// in it, and the count must stay one, or every nodeinfo would inflate the
    /// "frames heard" number the metrics page divides by.
    #[test]
    fn a_name_is_not_a_second_frame_heard() {
        let mut store = Store::new(64, 86_400);
        store.note_mt(0xF00D_1A2B, Some(-55), Some(50), Some(0), 1_000);
        store.note_mt_name(
            0xF00D_1A2B,
            &nodeinfo("!f00d1a2b", "Bench", "BCH", 0, 0),
            Some(3),
            1_000,
        );
        let r = store.get("mt:F00D1A2B").unwrap();
        assert_eq!(r.heard, 1);
        assert_eq!(row_of(&store, "f00d1a2b").unwrap().extra.direct_heard, 1);
    }

    /// An announcement that names a different node than the header sent it from
    /// is a disagreement between two unauthenticated claims, and the table keeps
    /// the name on the node we *heard* while reporting the conflict, rather than
    /// silently picking one.
    #[test]
    fn an_announcement_about_another_node_is_reported_not_adopted() {
        let mut store = Store::new(64, 86_400);
        store.note_mt(0xF00D_1A2B, Some(-55), Some(50), Some(0), 1_000);
        let up = store.note_mt_name(
            0xF00D_1A2B,
            &nodeinfo("!40893fb6", "Someone Else", "SE", 0, 0),
            None,
            1_000,
        );
        assert_eq!(up.mismatch, Some(0x4089_3FB6));
        assert_eq!(
            store.get("mt:F00D1A2B").unwrap().name.as_deref(),
            Some("Someone Else")
        );
        assert!(
            store.get("mt:40893FB6").is_none(),
            "we never heard that node"
        );

        // An id we cannot read (`^all`, `^local`, or garbage) is the same class of
        // disagreement: the payload named no node number we can check.
        let up = store.note_mt_name(
            0xF00D_1A2B,
            &nodeinfo("^all", "Broadcast", "BC", 0, 0),
            None,
            1_010,
        );
        assert_eq!(up.mismatch, Some(0), "0 says 'named no node number'");
    }

    /// The relay byte a peer puts on the air resolves to a *candidate*, by the
    /// rule that airframe uses: MeshCore's path entry is the leading byte of the
    /// node id (fact 29), Meshtastic's `relay_node` is the low byte of it. Both
    /// halves here are captured frames, not fixtures written to pass.
    #[test]
    fn a_captured_repeater_byte_resolves_to_a_captured_node() {
        let mut store = Store::new(64, 86_400);

        // Hear the node: the captured advert, parsed the way the scan loop does.
        let raw = unhex(CAPTURED_ADVERT);
        let f = rustmesh_meshcore::Frame::parse(&raw).expect("a real frame parses");
        let a = rustmesh_meshcore::relay::parse_advert(f.payload).expect("an advert parses");
        assert_eq!(
            a.node_id(),
            "b40142",
            "the node id is the public-key prefix"
        );
        assert_eq!(
            a.name.as_deref(),
            Some("🦊 Corruptedstack Rep"),
            "the name is what the node announced, emoji and all"
        );
        store.note_mc_advert(
            &a.node_id(),
            &a,
            Some(-71),
            Some(28),
            Some(f.path_hops() as u8),
            1_000,
        );

        // Hear the byte: a third party's group text that `b4` stamped. It carries
        // no identity, so the path byte is all the relay table can ever be given.
        let raw = unhex(CAPTURED_STAMPED_TEXT);
        let f = rustmesh_meshcore::Frame::parse(&raw).unwrap();
        assert_eq!(f.path_hops(), 1);
        store.note_mc_path(&f, None, Some(-80), Some(12), 1_040);

        let cands = store.candidates(0xb4, PROTO_MC);
        assert_eq!(cands.len(), 1, "{cands:?}");
        assert_eq!(cands[0].node, "b40142");
        assert_eq!(cands[0].id, "mc:b40142");
        assert_eq!(cands[0].name.as_deref(), Some("🦊 Corruptedstack Rep"));
        assert_eq!(cands[0].matched, Match::Prefix);
        assert!(cands[0].infrastructure, "a repeater advert says it repeats");

        // The single-candidate convenience and the row lookup the detail route
        // uses, both on the byte the air actually carried.
        let best = best(&store, 0xb4, PROTO_MC).expect("one candidate");
        assert_eq!(best.id, "mc:b40142");
        assert_eq!(
            store.get("mc:b40142").unwrap().name.as_deref(),
            best.name.as_deref()
        );
        assert!(
            row_of(&store, "!b40142").is_some(),
            "a bare id in any spelling"
        );

        let view = relay(&store, 0xb4, PROTO_MC).expect("we have seen this byte");
        assert_eq!(view.byte, "b4");
        assert_eq!(view.protocol, PROTO_MC);
        assert_eq!(view.heard, 1);
        assert_eq!(view.hops_positions, vec![0], "the relay nearest the origin");
        assert_eq!(
            view.rssi,
            Some(-80),
            "the level of the frame that carried it"
        );
        assert_eq!(view.candidates.len(), 1);
        assert_eq!(view.unnamed_matches, 0);

        // Our own advert, copied by the same repeater: the byte is seen again, at
        // position 0, and the node it stamps is a *different* row.
        let raw = unhex(CAPTURED_OURS_RELAYED);
        let f = rustmesh_meshcore::Frame::parse(&raw).unwrap();
        let a = rustmesh_meshcore::relay::parse_advert(f.payload).unwrap();
        assert_eq!(a.node_id(), "7d1b09");
        store.note_mc_advert(
            &a.node_id(),
            &a,
            Some(-63),
            Some(36),
            Some(f.path_hops() as u8),
            1_080,
        );
        store.note_mc_path(&f, Some(&a.node_id()), Some(-63), Some(36), 1_080);

        let view = relay(&store, 0xb4, PROTO_MC).unwrap();
        assert_eq!(view.heard, 2, "two frames carried this byte");
        let ours = row_of(&store, "7d1b09").unwrap();
        assert_eq!(ours.extra.via, vec![0xb4], "and we know who carried ours");
        assert_eq!(ours.base.hops, Some(1), "the copy, not the original");
        assert_eq!(ours.base.direct_seen, 0, "we have never heard it direct");
        assert_eq!(ours.extra.relayed_heard, 1);

        // Every byte this air carried, busiest first: `b4` stamped two frames, so
        // it is the only row and it leads.
        let views = store.relay_views();
        assert_eq!(views.len(), 1);
        assert_eq!(views[0].byte, "b4");
        assert_eq!(views[0].heard, 2);

        // The byte is a *prefix*: `b40142` does not match `0x42`, and a Meshtastic
        // row is never a MeshCore candidate.
        assert!(
            store.candidates(0x42, PROTO_MC).is_empty(),
            "not a substring match"
        );
        assert!(
            store.candidates(0xb4, PROTO_MT).is_empty(),
            "different airframe"
        );
        assert!(relay(&store, 0x99, PROTO_MC).is_none(), "never seen at all");
    }

    /// The Meshtastic half of the same rule, and the two bytes a header carries:
    /// `relay_node` is a forwarder, `next_hop` is an addressee, and only the
    /// first belongs in a table of relays.
    #[test]
    fn a_meshtastic_relay_byte_is_the_low_byte_of_a_node_id() {
        let mut store = Store::new(64, 86_400);
        // Node 0x00B40142, heard once directly and once through relay 0x42.
        let mut h = rustmesh_meshtastic::RadioHeader {
            to: u32::MAX,
            from: 0x00B4_0142,
            id: 0x1234_5678,
            hop_limit: 6,
            hop_start: 7,
            channel_hash: 0x08,
            next_hop: 0,
            relay_node: 0x42,
            want_ack: false,
            via_mqtt: false,
        };
        store.note_mt(h.from, Some(-70), Some(20), Some(1), 1_000);
        name_it(&mut store, h.from, "Relay Node", None, 1_000);
        store.note_mt_path(&h, Some(-70), Some(20), 1_000);
        let cands = store.candidates(0x42, PROTO_MT);
        assert_eq!(cands.len(), 1);
        assert_eq!(cands[0].node, "00B40142");
        assert_eq!(cands[0].name.as_deref(), Some("Relay Node"));
        assert_eq!(cands[0].matched, Match::Suffix);
        assert_eq!(row_of(&store, "00b40142").unwrap().extra.via, vec![0x42]);
        // A byte that matches only unnamed rows is counted, not named.
        store.note_mt(0x0000_9942, Some(-80), Some(10), Some(1), 1_005);
        assert!(store.candidates(0x42, PROTO_MT).len() == 1, "one named");
        assert_eq!(store.unnamed_matches(0x42, PROTO_MT), 1, "one more matches");
        assert_eq!(relay(&store, 0x42, PROTO_MT).unwrap().unnamed_matches, 1);

        // A zero-hop frame records no relay: nothing relayed it, and that is what
        // `hops == Some(0)` already says.
        h.hop_limit = 7;
        h.relay_node = 0x99;
        store.note_mt_path(&h, Some(-70), Some(20), 1_010);
        assert!(
            relay(&store, 0x99, PROTO_MT).is_none(),
            "nothing relayed it"
        );

        // A relayed frame whose `relay_node` is 0 tells us it was repeated and not
        // by whom; a row for byte `0x00` would be an invented relay.
        h.hop_limit = 5;
        h.relay_node = 0;
        store.note_mt_path(&h, Some(-70), Some(20), 1_020);
        assert!(relay(&store, 0x00, PROTO_MT).is_none());
        assert_eq!(store.relay_views().len(), 1, "only the one real byte");
    }

    /// A shared byte is a tie between two claims, and the ranking is ramble's:
    /// infrastructure first, then the cheapest path (fewest hops, strongest SNR),
    /// then most recently heard.
    #[test]
    fn a_shared_byte_prefers_the_node_that_calls_itself_infrastructure() {
        // Both ids end in `b4`; only one publishes a router role.
        let mut store = Store::new(64, 86_400);
        store.note_mt(0x1111_11B4, Some(-90), Some(4), Some(3), 1_000);
        name_it(
            &mut store,
            0x1111_11B4,
            "Router",
            Some(rustmesh_meshtastic::nodeinfo::ROLE_ROUTER),
            1_000,
        );
        store.note_mt(0x2222_22B4, Some(-50), Some(40), Some(1), 1_000);
        name_it(&mut store, 0x2222_22B4, "Client", None, 1_000);
        let cands = store.candidates(0xb4, PROTO_MT);
        assert_eq!(cands.len(), 2);
        assert_eq!(
            cands[0].name.as_deref(),
            Some("Router"),
            "infrastructure first"
        );
        assert_eq!(cands[1].name.as_deref(), Some("Client"));

        // With the role gone, cost decides: 1 hop at +10 dB beats 3 hops at +1 dB.
        let mut store = Store::new(64, 86_400);
        store.note_mt(0x1111_11B4, Some(-90), Some(4), Some(3), 1_000);
        name_it(&mut store, 0x1111_11B4, "Far", None, 1_000);
        store.note_mt(0x2222_22B4, Some(-50), Some(40), Some(1), 1_000);
        name_it(&mut store, 0x2222_22B4, "Near", None, 1_000);
        let cands = store.candidates(0xb4, PROTO_MT);
        assert_eq!(cands[0].node, "222222B4", "the cheaper path");
        assert_eq!(cands[0].hops, Some(1));

        // And recency decides a cost tie, newest first.
        store.note_mt(0x1111_11B4, Some(-50), Some(40), Some(1), 2_000);
        let cands = store.candidates(0xb4, PROTO_MT);
        assert_eq!(cands[0].node, "111111B4", "same cost, heard later");
    }

    /// "Only show neighbours heard direct" is one filter and it means exactly one
    /// thing: zero relays on the last frame. The other readings are real questions
    /// too, so they are separate values rather than a second meaning of the same
    /// flag, and the three sets partition the hearings rather than overlapping.
    #[test]
    fn the_direct_filter_partitions_exactly_on_zero_relays() {
        let mut store = Store::new(64, 86_400);
        // A: last frame direct.
        store.note_mt(0x0000_00A1, Some(-50), Some(40), Some(0), 1_000);
        // B: only ever relayed.
        store.note_mt(0x0000_00B2, Some(-85), Some(8), Some(2), 1_000);
        // C: hop count unreadable (a header whose hop pair made no sense).
        store.note_mt(0x0000_00C3, Some(-70), Some(20), None, 1_000);
        // D: heard direct once, then through a repeater.
        store.note_mt(0x0000_00D4, Some(-55), Some(30), Some(0), 1_000);
        store.note_mt(0x0000_00D4, Some(-88), Some(30), Some(1), 1_100);

        let direct: Vec<String> = filtered(&store, Direct::LastFrameZeroRelays)
            .into_iter()
            .map(|r| r.node)
            .collect();
        assert_eq!(
            direct,
            vec!["000000A1"],
            "the filter is `hops == Some(0)`, nothing else"
        );

        let ever: Vec<String> = filtered(&store, Direct::EverHeard)
            .into_iter()
            .map(|r| r.node)
            .collect();
        assert_eq!(
            ever,
            vec!["000000D4", "000000A1"],
            "newest first, and D is in it"
        );

        assert_eq!(filtered(&store, Direct::All).len(), 4);

        // The partition is exact for every row this store counted.
        for r in store.rows() {
            let e = &r.extra;
            assert_eq!(
                u64::from(r.base.heard),
                e.direct_heard + e.relayed_heard + e.hops_unknown_heard,
                "{}: heard must split exactly into direct/relayed/unknown",
                r.node
            );
            assert_eq!(
                r.direct,
                r.base.hops == Some(0),
                "`direct` is the row, not a memory"
            );
        }

        // Query parsing: the contract's `1`, the historical `ever`, and a value
        // that is neither so a route can answer 400 instead of guessing.
        assert_eq!(Direct::from_query("1"), Some(Direct::LastFrameZeroRelays));
        assert_eq!(
            Direct::from_query("true"),
            Some(Direct::LastFrameZeroRelays)
        );
        assert_eq!(Direct::from_query("ever"), Some(Direct::EverHeard));
        assert_eq!(Direct::from_query("0"), Some(Direct::All));
        assert_eq!(Direct::from_query(""), Some(Direct::All));
        assert_eq!(Direct::from_query("maybe"), None);
    }

    /// Backward compatibility is the whole point of `#[serde(default)]` here: a
    /// daemon that has been running for weeks has a state file whose rows predate
    /// every field added by this module, and refusing to start is not an option.
    /// Forward compatibility matters just as much — the old `neighbours` array
    /// must still read a file the new code wrote.
    #[test]
    fn an_old_shaped_state_payload_still_loads() {
        // Exactly what a pre-`hops` daemon wrote: the ten fields it had.
        const OLD_ROWS: &str = r#"[
            {"id":"mt:F00D1A2B","proto":"meshtastic","name":"Old Bench","kind":null,
             "heard":7,"last_seen":1700000000,"rssi":-55,"snr4":50,"lat":null,"lon":null},
            {"id":"mc:b40142","proto":"meshcore","name":"Corruptedstack Rep","kind":"repeater",
             "heard":3,"last_seen":1700000100,"rssi":-71,"snr4":28,"lat":40779370,"lon":-111983400}
        ]"#;
        let rows: Vec<Neighbour> = serde_json::from_str(OLD_ROWS).expect("an old file loads");
        assert_eq!(rows[0].hops, None, "unknown, not zero");
        assert_eq!(rows[0].direct_seen, 0, "never, which is what we know");

        let mut store = Store::new(64, 86_400);
        store.load(rows, 1_700_000_200);
        assert_eq!(store.len(), 2);
        assert_eq!(
            store.get("mt:F00D1A2B").unwrap().name.as_deref(),
            Some("Old Bench")
        );
        let row = row_of(&store, "b40142").unwrap();
        assert_eq!(
            row.extra.first_seen, 0,
            "0 is 'we did not see it happen', not 1970"
        );
        assert_eq!(row.extra.via, Vec::<u8>::new());
        assert_eq!(
            row.extra.name_source, None,
            "a name with no source is a name we cannot check"
        );
        assert!(
            filtered(&store, Direct::LastFrameZeroRelays).is_empty(),
            "nothing is direct when we do not know"
        );

        // The same rows through the whole-table shape, and an empty table.
        let st: StoreState = serde_json::from_str(&format!(r#"{{"nodes":{OLD_ROWS}}}"#)).unwrap();
        assert_eq!(st.nodes.len(), 2);
        assert_eq!(st.relays.len(), 0);
        let mut store = Store::new(64, 86_400);
        store.restore(&st, 1_700_000_200);
        assert_eq!(
            store.get("mc:b40142").unwrap().name.as_deref(),
            Some("Corruptedstack Rep")
        );
        assert!(
            row_of(&store, "b40142").unwrap().infrastructure,
            "kind repeater"
        );

        let empty: StoreState = serde_json::from_str("{}").unwrap();
        assert!(empty.nodes.is_empty() && empty.relays.is_empty());
        let empty: StoreState = serde_json::from_str(r#"{"nodes":[],"relays":[]}"#).unwrap();
        assert!(empty.nodes.is_empty());

        // Forward: a row the new code wrote still loads into the old array type,
        // because serde ignores the fields it has never heard of.
        let mut store = Store::new(64, 86_400);
        store.note_mt(0xF00D_1A2B, Some(-55), Some(50), Some(0), 1_000);
        store.note_mt_name(
            0xF00D_1A2B,
            &nodeinfo("!f00d1a2b", "New Bench", "NB", 0, 0),
            Some(5),
            1_000,
        );
        let json = serde_json::to_string(&store.state().nodes[0]).unwrap();
        let old: Neighbour =
            serde_json::from_str(&json).expect("an old reader still parses a new row");
        assert_eq!(old.name.as_deref(), Some("New Bench"));
        assert_eq!(old.heard, 1);

        // And the real file shape, unedited: `StateFile` has `#[serde(default)]`
        // on every field, so a neighbour array of new rows loads into it.
        let file = format!(
            r#"{{"seen":[],"log":[],"neighbours":{},"advert":null,"nodeinfo":null}}"#,
            serde_json::to_string(&store.state().nodes).unwrap()
        );
        let st: crate::state::StateFile =
            serde_json::from_str(&file).expect("the real file shape loads");
        assert_eq!(st.neighbours.len(), 1);
        assert_eq!(st.neighbours[0].name.as_deref(), Some("New Bench"));
    }

    /// A node we usually hear directly and do not hear directly *now* is a
    /// different fact from one we have only ever heard through a repeater, and
    /// the two numbers separate them: `hops` is the latest frame, `direct_seen`
    /// the last time it was us who heard it.
    ///
    /// The shapes are the captured pair in `examples/airframes-live.hexl`: the
    /// advert as the node sent it (`11 00 …`, no path) and the same advert as a
    /// repeater copied it (`11 01 35 …`, one path entry).
    #[test]
    fn a_relayed_copy_does_not_erase_that_we_heard_the_node_itself() {
        let mut t = Table::new(8, 3600);
        t.note_mc_advert(
            "b40142",
            &advert("Corruptedstack Rep", 2),
            Some(-71),
            Some(28),
            Some(0),
            100,
        );
        assert_eq!(
            (
                t.get("mc:b40142").unwrap().hops,
                t.get("mc:b40142").unwrap().direct_seen
            ),
            (Some(0), 100)
        );
        // A repeater's copy arrives later. Still the same node (fact 19: the
        // advertiser's identity is in the payload, never the flood path).
        t.note_mc_advert(
            "b40142",
            &advert("Corruptedstack Rep", 2),
            Some(-88),
            Some(12),
            Some(1),
            140,
        );
        let r = t.get("mc:b40142").unwrap();
        assert_eq!(r.hops, Some(1), "the latest sighting is not direct");
        assert_eq!(r.direct_seen, 100, "and we have not forgotten that it was");
        // RSSI is the *last* frame's level (only SNR keeps a best-ever), so the
        // row now reports the relayed copy's −88. That is exactly why the hop
        // count has to travel with it: that reading describes the repeater.
        assert_eq!(r.rssi, Some(-88), "the row reports the frame we last heard");
        assert_eq!(r.snr4, Some(28), "while SNR keeps the best ever heard");

        // A node we have only ever heard through someone else.
        t.note_mc_advert(
            "350000",
            &advert("Deadc0de", 2),
            Some(-80),
            Some(8),
            Some(2),
            200,
        );
        let r = t.get("mc:350000").unwrap();
        assert_eq!((r.hops, r.direct_seen), (Some(2), 0), "never direct");
    }

    #[test]
    fn advert_rows_merge_and_count() {
        let mut t = Table::new(8, 3600);
        assert!(t.note_mc_advert(
            "aabbcc",
            &advert("repeater-1", 2),
            Some(-70),
            Some(24),
            Some(0),
            100
        ));
        assert!(!t.note_mc_advert(
            "aabbcc",
            &advert("repeater-1", 2),
            Some(-66),
            Some(30),
            Some(1),
            120
        ));
        let r = t.get("mc:aabbcc").unwrap();
        assert_eq!(r.heard, 2);
        assert_eq!(r.name.as_deref(), Some("repeater-1"));
        assert_eq!(r.kind.as_deref(), Some("repeater"));
        assert_eq!((r.rssi, r.snr4), (Some(-66), Some(30)));
        // The advert carried `ADV_LATLON`, and this row has no coordinate: the
        // store's advert path records what an advert *is* (identity, type, age),
        // and the engine calls [`Store::note_position`] afterwards, with the snoop
        // cursor of the frame the position arrived in. A row that could not say
        // which packet it came from would be a coordinate with no source.
        assert_eq!(r.lat, None);
        // The second advert came in on someone else's flood path, and the row
        // reports the frame we last heard, not the best one ever.
        assert_eq!(r.hops, Some(1));
        assert_eq!(r.direct_seen, 100, "zero-hop sighting, at the first advert");
        assert_eq!(t.len(), 1);
        // The advert timestamp is the newest one we saw, which is the only
        // question a peer cares about: a re-advert that is not newer is dropped
        // as a replay (fact 23), so an older one is not news.
        assert_eq!(
            row_of(&t, "aabbcc").unwrap().extra.advert_ts,
            Some(1_795_572_832)
        );
    }

    /// A frame whose `GetPacketStatus` read failed reports no measurement.
    /// Recording that as `0` dBm did happen, and it is worse than nothing: it
    /// reads as an exceptionally strong signal (the live log carried `rssi=0`
    /// for frames a second receiver measured at −1 dBm), it beats every real
    /// reading in any "best RSSI" comparison, and it silently overwrites the
    /// last honest number.
    #[test]
    fn a_failed_radio_read_keeps_the_last_real_measurement() {
        let mut t = Table::new(8, 3600);
        t.note_mt(0xF00D_1A2B, Some(-55), Some(50), Some(0), 100);
        t.note_mt(0xF00D_1A2B, None, None, None, 120);
        let r = t.get("mt:F00D1A2B").unwrap();
        assert_eq!((r.rssi, r.snr4), (Some(-55), Some(50)));
        assert_eq!(r.heard, 2, "the frame was still heard");
        // …and the hearing that could not be placed is counted as unknown rather
        // than being folded into either of the other two.
        let e = &row_of(&t, "f00d1a2b").unwrap().extra;
        assert_eq!(
            (e.direct_heard, e.relayed_heard, e.hops_unknown_heard),
            (1, 0, 1)
        );
    }

    /// The pair the `/api/nodes` contract asks for. `snr` is *this* frame's,
    /// `best_snr` is the best this run ever measured, and a frame the radio
    /// measured nothing about moves neither — so the two numbers a page prints
    /// beside each other are two facts, not one fact printed twice.
    #[test]
    fn a_rows_last_snr_and_best_snr_are_two_different_facts() {
        let mut store = Store::new(64, 86_400);
        store.note_mt(0xF00D_1A2B, Some(-60), Some(40), Some(0), 1_000);
        let row = row_of(&store, "f00d1a2b").unwrap();
        assert_eq!((row.base.snr4, row.extra.snr_last4), (Some(40), Some(40)));

        // A fainter frame: the best stays, the last moves.
        store.note_mt(0xF00D_1A2B, Some(-95), Some(4), Some(1), 1_001);
        let row = row_of(&store, "f00d1a2b").unwrap();
        assert_eq!(row.base.snr4, Some(40), "best ever");
        assert_eq!(row.extra.snr_last4, Some(4), "this frame's");
        assert_eq!(row.base.rssi, Some(-95), "and rssi is this frame's too");

        // A failed `GetPacketStatus` is not a measurement: neither number moves,
        // so the pair still describes one real frame.
        store.note_mt(0xF00D_1A2B, None, None, Some(1), 1_002);
        let row = row_of(&store, "f00d1a2b").unwrap();
        assert_eq!(
            (row.base.rssi, row.base.snr4, row.extra.snr_last4),
            (Some(-95), Some(40), Some(4))
        );

        // Restoring a file whose row saw the newer frame moves `last` and leaves
        // the best alone: `last` belongs to the newer sighting, `best` is a max.
        let mut file = Store::new(64, 86_400);
        file.note_mt(0xF00D_1A2B, Some(-99), Some(2), Some(2), 2_000);
        store.restore(&file.state(), 2_001);
        let row = row_of(&store, "f00d1a2b").unwrap();
        assert_eq!(row.extra.snr_last4, Some(2), "the newer row owns `last`");
        assert_eq!(row.base.snr4, Some(40), "the best is a max, not a memory");
    }

    #[test]
    fn mt_and_mc_coexist_and_prune() {
        let mut t = Table::new(8, 100);
        t.note_mt(0xDEAD_BEEF, Some(-80), Some(8), Some(2), 1000);
        t.note_mc_advert("112233", &advert("c", 1), Some(-70), Some(8), Some(0), 1001);
        assert_eq!(t.len(), 2);
        assert_eq!(t.get("mt:DEADBEEF").unwrap().proto, PROTO_MT);
        assert_eq!(t.snapshot()[0].id, "mc:112233", "newest first");
        t.prune(1200); // 199 s > ttl
        assert!(t.is_empty());
    }

    #[test]
    fn cap_evicts_stalest() {
        let mut t = Table::new(2, 3600);
        for (i, id) in ["aa", "bb", "cc"].iter().enumerate() {
            t.note_mc_advert(
                id,
                &advert("x", 1),
                Some(-70),
                Some(0),
                Some(0),
                100 + i as u64,
            );
        }
        assert_eq!(t.len(), 2);
        assert!(t.get("mc:aa").is_none(), "stalest evicted");
    }

    #[test]
    fn mc_rows_key_on_the_advertised_node() {
        // The engine keys adverts on Advert::node_id() (a public-key prefix,
        // as in MeshCore), never on the flood path — a relayed advert carries
        // the relay's hash, and a zero-hop advert has no path at all.
        let mut t = Table::new(8, 3600);
        let a = advert("corruptedstack", 1);
        assert_eq!(a.node_id(), "aaaaaa");
        t.note_mc_advert(&a.node_id(), &a, Some(-70), Some(8), Some(0), 10);
        assert!(t.get("mc:aaaaaa").is_some());
    }

    /// A row created by a name claim is a row about a node we have heard a packet
    /// from, but with no counted frame and no signal reading — and it must not
    /// invent either.
    #[test]
    fn a_name_on_an_unknown_node_creates_a_row_that_claims_nothing_more() {
        let mut t = Table::new(8, 3600);
        let up = t.note_name(
            &mt_id(0x0000_00FF),
            PROTO_MT,
            NameClaim {
                long_name: Some("Heard once, in a name"),
                source: NAME_SOURCE_MT_NODEINFO,
                seq: Some(9),
                ..Default::default()
            },
            500,
        );
        assert!(up.changed);
        let r = t.get("mt:000000FF").unwrap();
        assert_eq!(r.heard, 0, "a name is not a frame heard");
        assert_eq!(
            (r.rssi, r.snr4, r.hops),
            (None, None, None),
            "and carries no reading"
        );
        assert_eq!(r.direct_seen, 0);
        let row = row_of(&t, "000000ff").unwrap();
        assert_eq!(row.extra.name_seq, Some(9));
        assert_eq!(row.extra.first_seen, 500);
        // A relay byte for a node we have never heard creates no row: `via`
        // describes a frame we heard.
        let h = rustmesh_meshtastic::RadioHeader {
            to: u32::MAX,
            from: 0x0000_00FE,
            id: 1,
            hop_limit: 6,
            hop_start: 7,
            channel_hash: 8,
            next_hop: 0,
            relay_node: 0x77,
            want_ack: false,
            via_mqtt: false,
        };
        t.note_mt_path(&h, Some(-70), Some(10), 600);
        assert!(t.get("mt:000000FE").is_none());
        assert!(
            relay(&t, 0x77, PROTO_MT).is_some(),
            "the byte is still real"
        );
        t.note_mt(0x0000_00FE, Some(-70), Some(10), Some(1), 600);
        t.note_mt_path(&h, Some(-70), Some(10), 600);
        assert_eq!(row_of(&t, "000000fe").unwrap().extra.via, vec![0x77]);
    }

    /// The unit rule a map stands or falls on. Meshtastic sends deg×1e-7, MeshCore
    /// sends deg×1e-6, the row stores deg×1e-6 and the API answers degrees: one
    /// conversion in one place, graded from both airframes, because a factor of ten
    /// here puts a node's marker in the wrong ocean while every number on the page
    /// still looks like a coordinate.
    #[test]
    fn a_position_arrives_in_its_airframes_units_and_is_kept_in_ours() {
        let mut store = Store::new(64, 86_400);
        store.note_mt(0x8A20_0B4D, Some(-70), Some(20), Some(0), 1_000);

        // 40°N 8°W to the 7th decimal, which is what firmware's `latitude_i` is.
        let p = rustmesh_meshtastic::ports::Position {
            latitude_i: Some(400_000_000),
            longitude_i: Some(-80_000_000),
            altitude_m: Some(120),
            time: Some(1_795_572_832),
            location_source: Some(1),
            altitude_source: Some(1),
            precision_bits: Some(32),
        };
        let pos = crate::neighbours::Position::from_mt(&p).expect("a real coordinate");
        assert!(
            store.note_position(&mt_id(0x8A20_0B4D), pos, Some(44), 1_100),
            "the row key is the store's own `mt_id` form"
        );

        let row = row_of(&store, "8a200b4d").unwrap();
        assert_eq!(
            (row.base.lat_deg(), row.base.lon_deg()),
            (Some(40.0), Some(-8.0)),
            "1e-7 in, degrees out"
        );
        assert_eq!(
            (row.base.lat, row.base.lon),
            (Some(40_000_000), Some(-8_000_000)),
            "stored as 1e-6 like the file's other rows"
        );
        assert_eq!(row.extra.alt_m, Some(120));
        assert_eq!(
            row.extra.pos_via.as_deref(),
            Some(crate::neighbours::Position::VIA_MT)
        );
        assert_eq!(
            row.extra.pos_seq,
            Some(44),
            "and the packet that carried it"
        );
        assert_eq!(row.extra.pos_fix_ts, Some(1_795_572_832));

        // A MeshCore advert on the same row's units, and the row it belongs to is
        // the *advertiser*, not whoever's byte is in the flood path (fact 19).
        store.note_mc_advert(
            "b40142",
            &advert("Corruptedstack Rep", 2),
            None,
            None,
            Some(0),
            1_200,
        );
        let mc = crate::neighbours::Position::from_mc(advert("x", 2).lat, advert("x", 2).lon)
            .expect("the fixture has ADV_LATLON");
        assert!(store.note_position("mc:b40142", mc, None, 1_300));
        let row = row_of(&store, "b40142").unwrap();
        assert_eq!(
            (row.base.lat_deg(), row.base.lon_deg()),
            (Some(37.123456), Some(-122.123456)),
            "1e-6 in, degrees out"
        );
        assert_eq!(
            row.extra.pos_via.as_deref(),
            Some(crate::neighbours::Position::VIA_MC)
        );
        assert_eq!(
            row.extra.alt_m, None,
            "a MeshCore advert has no altitude — absent, never 0 m"
        );
    }

    /// The three refusals, each of which would otherwise be a marker in the wrong
    /// place: Null Island (firmware's all-zero "no position"), a coordinate outside
    /// the valid range (a parse bug), and a Meshtastic position packet that carried
    /// telemetry only.
    #[test]
    fn a_coordinate_that_is_not_a_place_is_refused_rather_than_plotted() {
        assert!(
            crate::neighbours::Position::from_mt(&rustmesh_meshtastic::ports::Position {
                latitude_i: Some(0),
                longitude_i: Some(0),
                ..Default::default()
            })
            .is_none(),
            "0,0 is firmware's zero value, not the Gulf of Guinea"
        );
        assert!(
            crate::neighbours::Position::from_mt(&rustmesh_meshtastic::ports::Position {
                latitude_i: Some(900_000_000), // 90.0° exactly is the edge …
                longitude_i: Some(1_800_000_000),
                ..Default::default()
            })
            .is_some()
        );
        assert!(
            crate::neighbours::Position::from_mt(&rustmesh_meshtastic::ports::Position {
                latitude_i: Some(910_000_000), // … 91° is a bug
                longitude_i: Some(0),
                ..Default::default()
            })
            .is_none()
        );
        assert!(
            crate::neighbours::Position::from_mt(&rustmesh_meshtastic::ports::Position {
                latitude_i: None,
                longitude_i: Some(-80_000_000),
                altitude_m: Some(120),
                ..Default::default()
            })
            .is_none(),
            "a telemetry-only position reports no position"
        );
        assert!(
            crate::neighbours::Position::from_mc(Some(37_123_456), None).is_none(),
            "one of a lat/lon pair is a parse we do not trust"
        );

        // And a position never creates a row: it is a fact about a node we have
        // heard, not a hearing.
        let mut store = Store::new(8, 3600);
        assert!(
            !store.note_position(
                "mt:deadbeef",
                crate::neighbours::Position::from_mc(Some(10_000_000), Some(20_000_000)).unwrap(),
                None,
                1_000
            ),
            "no row, no position"
        );
        assert!(store.get("mt:deadbeef").is_none());
    }
}
