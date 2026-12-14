//! `[position]`: the **fixed position** this radio publishes.
//!
//! A host-side repeater has no GPS. Everything this module puts on air therefore
//! comes from numbers an operator typed into a file, which is why
//! `config.position.fixed_position` — firmware's own name for "do not chase a
//! fix, these are the coordinates" (`config.pb.h:485`) — is the mode a daemon
//! with this table on always runs in.
//!
//! The two airframes take the same coordinates differently, and both
//! asymmetries are firmware's, not ours:
//!
//! * **Meshtastic `POSITION_APP`** (port 3) is a separate broadcast on a timer.
//!   The timer is not a knob to guess at: `position_broadcast_secs` defaults to
//!   `default_broadcast_interval_secs` (3600 s on a client, 12 h on a router —
//!   `Default.h:20,27`), and a *stationary* position is raised to
//!   `default_position_stationary_broadcast_secs` (6 h + one dedup tick,
//!   `Default.h:26-28`). A fixed position never moves, so the raise always
//!   applies — the reason a repeater does not chatter: a position at a known
//!   place, repeated inside the dedup window, would be discarded by every
//!   receiver anyway.
//! * **MeshCore advert.** There is no MeshCore position packet. A MeshCore
//!   node's coordinates travel *inside its advert* (`createSelfAdvert(name, lat,
//!   lon)`, `BaseChatMesh.cpp:32-41`; `AdvertDataBuilder` writes
//!   `lat*1e6`/`lon*1e6` after the flags byte, `AdvertDataHelpers.h:29-30`),
//!   signed with the rest of the identity, and there is **no altitude field at
//!   all** — `SensorManager` keeps one, but no advert encoder carries it. So
//!   this module hands the pair to [`crate::advertise`], and the altitude
//!   reaches the Meshtastic frame only.
//!
//! The scheduling rule is the one [`crate::nodeinfo`] and [`crate::advertise`]
//! use, for the same mechanical reason: a position must leave from a *chosen*
//! slot through `engine::emit_frame`, the path that does standby → frequency →
//! parameters (fact 32). A frame issued from the RX dwell never reaches the air
//! on this clone. The schedule is persisted in `[state]`, so a restart inside
//! the interval neither re-broadcasts early nor forgets the last one.

use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use rustmesh_meshtastic::identity::{self, Identity};
use rustmesh_meshtastic::{crypto, RadioHeader, HEADER_LEN};

use crate::config::{Config, IdentityEntity};
use crate::state::PositionState;

/// How long a run settles before its first position frame.
///
/// Firmware's own first-broadcast floor is 30 s plus 15 s per later module
/// (`MeshModule.h:12-13`), but that spacing exists so several modules booting
/// **together** on one device do not collide in their first minute. This daemon
/// runs one scheduler and leaves from the scan loop's own tick, so the collision
/// it prevents cannot happen; what matters is only that the banner and per-slot
/// table are on the terminal before a frame leaves. Two seconds is that, and it
/// is why a restart does not turn the first frame into a minute of silence.
pub const FIRST_DELAY: Duration = Duration::from_secs(2);

/// `hop_limit`/`hop_start` for our own frames — the same pair the companion
/// socket's sends use, so a position does not out-relay the traffic around it.
pub const HOP_LIMIT: u8 = 3;

/// The persisted half of the schedule (see [`crate::state`]).
#[derive(Debug, Clone, Copy, Default)]
pub struct Restored {
    pub sent: u64,
    pub last_id: u32,
    pub next_epoch: u64,
    /// See [`crate::nodeinfo::Restored::last_epoch`]: the same field for the
    /// same reason, so a 6.1 h stationary cadence does not read as "never sent".
    pub last_epoch: Option<u64>,
}

impl Restored {
    pub(crate) fn from_state(st: PositionState) -> Self {
        Self {
            sent: st.sent,
            last_id: st.last_id,
            next_epoch: st.next_epoch,
            last_epoch: st.last_epoch,
        }
    }
}

/// What goes to the radio, plus what the state file has to remember about it.
pub struct Planned {
    /// 16-byte header + AES-CTR `Data`, ready for `engine::emit_frame`.
    pub frame: Vec<u8>,
    pub id: u32,
    /// Unix second the position is stamped with.
    pub at_s: u32,
}

/// The `mesh.proto.Data` container of an **unsigned** `POSITION_APP`.
///
/// One call, on purpose: `crypto::data_packet` is the crate's already-graded
/// encoder (tag `0x08` + varint portnum, then tag `0x12` + length + payload). A
/// hand copy is how this daemon would ship a container a peer parses as some
/// other message — which is exactly what a first draft did, emitting the
/// portnum *value* where the tag belonged, and the sim test caught it.
fn position_data(payload: &[u8]) -> Vec<u8> {
    crypto::data_packet(
        u16::try_from(rustmesh_meshtastic::position::PORTNUM_POSITION_APP)
            .expect("POSITION_APP is a port a u16 holds"),
        payload,
    )
}

/// This run's fixed position and its broadcast schedule.
///
/// `None` from [`Position::from_config`] means "do not publish one" — the table
/// is off, this is not a Meshtastic air, or the run is a monitor. Every one of
/// those is a legitimate answer, and the banner names which.
pub struct Position {
    /// The identity a position is signed with, when the run has one. `None` is a
    /// legitimate unsigned frame: a signed `POSITION_APP` is what firmware sends
    /// under BALANCED/STRICT (`Router.cpp:1247-1253`), but a host with no key
    /// file can still send a valid, unsigned `POSITION_APP`.
    ident: Option<Identity>,
    pub lat_i: i32,
    pub lon_i: i32,
    pub alt_m: Option<i32>,
    /// The per-channel precision firmware would apply — already clamped for a
    /// public channel by [`crate::config::IdentityEntity::precision_for`].
    pub precision_bits: u32,
    /// The pair in MeshCore's deg×1e6 units, handed to `[mc_advertise]` (which
    /// builds its own advert app_data) rather than re-derived there.
    latlon_e6: Option<(i32, i32)>,
    /// The channel the frame is encrypted to — `[channel]`, the single row every
    /// other Meshtastic send uses.
    psk: Vec<u8>,
    channel_hash: u8,
    channel_name: String,
    /// Index into `Config::scan_plan()`.
    pub slot: usize,
    pub slot_name: String,
    interval: Duration,
    next_at: Instant,
    /// Unix second the next broadcast is due; the value the state file stores.
    next_epoch_at: Option<u64>,
    last_id: u32,
    sent: u64,
    /// The sender address an **unsigned** frame carries. A signed frame takes it
    /// from the key instead — `crc32(pub_key)` is the address firmware checks.
    /// `None` means this run has no identity at all: `[device] node_id` unset and
    /// no `[nodeinfo]` key, so an unsigned frame would have to invent a sender
    /// (gap 20) and `plan_frame` refuses instead.
    node_num: Option<u32>,
    now_epoch: u64,
    /// Unix second the last frame actually left. `None` until the first one; a
    /// restart does not invent one, because the state file keeps the schedule,
    /// not a wall-clock send stamp.
    last_epoch: Option<u64>,
}

impl Position {
    /// `Ok(None)` when `[position]` is off, this is not a Meshtastic air, or the
    /// slots belong to another radio. Errors are real config mistakes — a
    /// coordinate pair that cannot be encoded, no channel to sign with — never a
    /// silent non-position.
    #[allow(dead_code)]
    pub fn from_config(cfg: &Config, restored: Option<Restored>) -> Result<Option<Self>> {
        Self::from_entity(cfg, &cfg.implicit_entity("position"), restored)
    }

    /// Build the scheduled position for one **named identity entity**. The
    /// generalised constructor: the coordinates, altitude, precision, cadence
    /// and slot all come from `entity`, so the same code path serves a declared
    /// `[[identities]]` row and the implicit legacy entity.
    ///
    /// `Ok(None)` means off, not a `position` kind, or no Meshtastic slot
    /// carries it (dormant). Errors are real config mistakes — a coordinate pair
    /// that cannot be encoded, no channel to sign with — never a silent
    /// non-position.
    pub fn from_entity(
        cfg: &Config,
        entity: &IdentityEntity,
        restored: Option<Restored>,
    ) -> Result<Option<Self>> {
        if !entity.enabled || entity.kind != "position" {
            return Ok(None);
        }
        let (lat_i, lon_i) = entity
            .lat_lon_i()
            .context("[position] lat/lon are not a coordinate pair")?;
        // MeshCore wants deg×1e6, Meshtastic deg×1e7 — two scales, one source.
        let latlon_e6 = entity.lat_lon_e6();
        let plan = cfg.scan_plan();
        // Slot-owned assignment; a removed slot leaves the position dormant
        // rather than making the file invalid.
        let Some(slot) = cfg.identity_egress_id(&entity.id) else {
            return Ok(None);
        };
        // The egress is the same resolver every Meshtastic send uses, so a
        // position can never leave under a channel a text would refuse.
        let (channel_name, psk, channel_hash) = crate::engine::mt_egress(cfg, None)?;
        // Firmware clamps a publicly-decryptable channel to 15 bits
        // (`PositionPrecision.h:11`, `PositionPrecision.cpp:26-33`): any listener
        // can read a public channel, so a fine fix there is a privacy accident.
        // `LongFast` is firmware's published channel, so `configured_is_public_
        // longfast` is the flag that tells the daemon the clamp applies.
        let public = cfg.configured_is_public_longfast() || cfg.channel.is_none();
        let precision_bits = entity.precision_for(public);
        let interval = Duration::from_secs(entity.effective_interval_s());
        let now_epoch = crate::state::unix_now();
        let rest = restored.unwrap_or_default();
        let remaining = rest.next_epoch.saturating_sub(now_epoch);
        let next_at = if rest.next_epoch > now_epoch {
            Instant::now() + Duration::from_secs(remaining)
        } else {
            Instant::now() + FIRST_DELAY
        };
        // A run with no `[nodeinfo]` and an existing key file still signs; a run
        // with neither sends an unsigned `POSITION_APP`, and the banner says so.
        let ident = signer(cfg);
        Ok(Some(Self {
            ident,
            lat_i,
            lon_i,
            alt_m: entity.alt_m,
            precision_bits,
            latlon_e6,
            psk,
            channel_hash,
            channel_name,
            slot,
            slot_name: plan[slot].name.clone(),
            interval,
            next_at,
            next_epoch_at: (rest.next_epoch > now_epoch).then_some(rest.next_epoch),
            last_id: rest.last_id,
            sent: rest.sent,
            // A `[device] node_id`, else the id the run's `[nodeinfo]` key
            // implies, else *nothing* — gap 20. This used to fall back to a
            // made-up `0xF00D1A2B`, which put a node on air that no key can
            // vouch for and no peer can answer. A signed frame never needed it
            // anyway (its `from` is `crc32(pub_key)`), so the only path that
            // reads this field is the one `plan_frame` now refuses.
            node_num: cfg
                .node_id()
                .or_else(|| crate::nodeinfo::existing_node_num(cfg)),
            now_epoch,
            // Restored like the other two schedules: a fixed position fires
            // every 6.1 h, so "unknown" here would blank the row for most of a
            // run's life.
            last_epoch: rest.last_epoch,
        }))
    }

    pub fn slot_name(&self) -> &str {
        &self.slot_name
    }

    pub fn sent(&self) -> u64 {
        self.sent
    }

    pub fn last_id(&self) -> u32 {
        self.last_id
    }

    /// Unix second the last frame went out, or `None` before the first.
    pub fn last_epoch(&self) -> Option<u64> {
        self.last_epoch
    }

    /// Unix second the next broadcast is due, for `ctl status` and the state
    /// file.
    pub fn next_epoch(&self) -> u64 {
        self.next_epoch_at.unwrap_or_else(|| {
            let left = self
                .next_at
                .saturating_duration_since(Instant::now())
                .as_secs();
            self.now_epoch.saturating_add(left)
        })
    }

    /// The MeshCore half: the `latlon` pair `[mc_advertise]` signs into its
    /// adverts, or `None` when MeshCore never sees it.
    pub fn mc_latlon(&self) -> Option<(i32, i32)> {
        self.latlon_e6
    }

    /// Is this frame signed? `false` is a daemon with no identity key — a
    /// legitimate state, but not a signed one.
    pub fn signed(&self) -> bool {
        self.ident.is_some()
    }

    pub fn banner(&self, cfg: &Config) -> String {
        format!(
            "[position] fixed at {:.5},{:.5}{} ({} bit{}) on slot {:?} ch {:?} 0x{:02x} \
             every {} s · {}{}",
            f64::from(self.lat_i) / 1e7,
            f64::from(self.lon_i) / 1e7,
            self.alt_m
                .map(|a| format!(" alt {a} m MSL"))
                .unwrap_or_default(),
            self.precision_bits,
            if self.precision_bits == 1 { "" } else { "s" },
            self.slot_name,
            self.channel_name,
            self.channel_hash,
            cfg.position.effective_interval_s(),
            // The two asymmetries an operator will wonder about.
            match self.latlon_e6 {
                Some(_) => "MeshCore advert carries lat/lon (no altitude field)",
                None => "no MeshCore advert to carry it",
            },
            match self.ident {
                Some(_) => " · signed",
                None => " · unsigned (no identity key)",
            },
        )
    }

    pub fn due(&self, now: Instant) -> bool {
        now >= self.next_at
    }

    /// Build the next frame and advance the schedule.
    ///
    /// A whole radio packet: a 16-byte header plus the AES-CTR `Data`, signed
    /// when there is an identity to sign with — a signed `POSITION_APP` is what
    /// firmware itself sends under BALANCED/STRICT (`Router.cpp:1247-1253`). The
    /// self-check reads the finished bytes back the way a peer reads them, so a
    /// wrong header cannot leave this daemon silently.
    ///
    /// The schedule advances before the self-check, deliberately: a position that
    /// refuses to go out must not become a TX retry loop on a live net.
    pub fn plan_frame(&mut self, now: Instant, now_epoch: u64) -> Result<Planned> {
        let id = crate::nodeinfo::next_id(self.last_id);
        self.last_id = id;
        self.next_at = now + self.interval;

        let spec = rustmesh_meshtastic::position::Spec {
            lat_i: self.lat_i,
            lon_i: self.lon_i,
            alt_m: self.alt_m,
            precision_bits: self.precision_bits,
            time_s: now_epoch as u32,
            seq: self.sent.wrapping_add(1) as u32,
            next_update_s: self.interval.as_secs() as u32,
        };
        let payload = rustmesh_meshtastic::position::encode_truncated(&spec);

        let (from, data) = match &self.ident {
            Some(me) => {
                let bc = identity::signed_position(
                    me,
                    id,
                    rustmesh_meshtastic::BROADCAST,
                    &payload,
                    false,
                    false,
                );
                (bc.from, bc.data)
            }
            // No signed container: build the unsigned `Data` one here.
            None => (0, position_data(&payload)),
        };
        // A signed frame's `from` is `crc32(pubkey)`, which firmware checks
        // against the key. An unsigned frame still needs a real sender, and
        // gap 20 says this run must not invent one: `node_num` is
        // `[device] node_id` or the `[nodeinfo]` key's number, and with
        // neither there is nothing honest to put in `from`. Refused before any
        // schedule field moves, so a refusal costs no send and no interval.
        let from = if from != 0 {
            from
        } else {
            self.node_num.context(
                "cannot send an unsigned position: no node number — set [device] node_id or \
                 enable [nodeinfo] so the identity key supplies the address",
            )?
        };
        let header = RadioHeader {
            to: rustmesh_meshtastic::BROADCAST,
            from,
            id,
            hop_limit: HOP_LIMIT,
            hop_start: HOP_LIMIT,
            channel_hash: self.channel_hash,
            next_hop: 0,
            // Our own last byte, as firmware stamps on every send
            // (`fw:src/mesh/Router.cpp:537`) — see the same fix in `nodeinfo.rs`
            // (gap 19). Originated here, so no `want_ack` on a broadcast and no
            // `via_mqtt` except from an MQTT gateway
            // (`fw:src/mesh/Router.cpp:530-531`).
            relay_node: from as u8,
            want_ack: false,
            via_mqtt: false,
        };
        let cipher = crypto::encrypt_channel(&self.psk, header.from, header.id, &data);
        let mut frame = header.encode().to_vec();
        frame.extend_from_slice(&cipher);
        self.next_epoch_at = Some(now_epoch.saturating_add(self.interval.as_secs()));
        self.now_epoch = now_epoch;
        self.check(&frame, &payload)?;
        Ok(Planned {
            frame,
            id,
            at_s: now_epoch as u32,
        })
    }

    /// Count a frame that really reached the air. The schedule is advanced by
    /// [`Position::plan_frame`] instead, so a failed transmit cannot loop.
    pub fn note_sent(&mut self) {
        self.sent += 1;
        self.last_epoch = Some(crate::state::unix_now());
    }

    /// Read our own finished packet back the way the scan loop reads a peer's,
    /// and insist it is a `POSITION_APP` from this identity (when there is one).
    fn check(&self, frame: &[u8], payload: &[u8]) -> Result<()> {
        let header = RadioHeader::decode(frame).context("position: built an unparsable frame")?;
        anyhow::ensure!(
            header.id != 0,
            "position: packet id 0 is not a valid broadcast (firmware ignores it)"
        );
        anyhow::ensure!(
            header.is_broadcast(),
            "position: a position broadcast must go to the broadcast address"
        );
        let plain =
            crypto::encrypt_channel(&self.psk, header.from, header.id, &frame[HEADER_LEN..]);
        let Some((portnum, got)) = crypto::data_decode(&plain) else {
            anyhow::bail!("position: our packet is not a Data message");
        };
        anyhow::ensure!(
            portnum == rustmesh_meshtastic::position::PORTNUM_POSITION_APP,
            "position: portnum {portnum} is not POSITION_APP"
        );
        anyhow::ensure!(
            got == payload,
            "position: the encrypted payload is not the bytes we encoded"
        );
        if let Some(me) = &self.ident {
            anyhow::ensure!(
                header.from == me.node_num(),
                "position: header from {:08x} is not this identity's node {}",
                header.from,
                me.node_id()
            );
            let data =
                identity::parse_data(&plain).context("position: our packet is not signed Data")?;
            anyhow::ensure!(
                data.verify(&me.public_key(), header.from, header.id, header.to),
                "position: our own signature did not verify against our own key — not transmitting"
            );
        }
        Ok(())
    }
}

/// The identity a position is signed with: an existing `[nodeinfo]` seed, or
/// `None` when there is no key on disk yet.
///
/// This deliberately does **not** create a key. A new key file is a new node
/// number, and creating one from a position scheduler would move this node's
/// address on a run that only asked for a coordinate.
pub fn signer(cfg: &Config) -> Option<Identity> {
    let path = cfg.nodeinfo.key_path(cfg.state.path.as_deref());
    let text = std::fs::read_to_string(path).ok()?;
    rustmesh_meshtastic::identity::parse_secret_text(&text).map(Identity::from_secret)
}
