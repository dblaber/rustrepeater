//! `[nodeinfo]`: the scheduled, **signed** Meshtastic identity broadcast.
//!
//! An unsigned nodeinfo is a weak claim. Firmware 2.8 checks it:
//! `NodeDB::refusesUnsignedIdentity` rejects a `User` whose sender identity does
//! not match the one it holds unless the packet is signed, and
//! `Router::verifyFirstContactNodeInfo` answers an unsigned first contact with a
//! zeroed signature so the sender retransmits *signed*. An unsigned identity from
//! a node never seen before is dropped **only under STRICT** `pkc`
//! (`CryptoEngine::checkXeddsaReceivePolicy`, `Router.cpp:724-727,778-790`); the
//! shipped default is COMPATIBLE, which accepts it unverified. A host-side
//! repeater that wants to appear in someone's node list therefore needs a Curve25519
//! identity and an XEdDSA signature over the header values the packet travels in,
//! which [`rustmesh_meshtastic::identity`] produces — pinned there against the vendored
//! `XEdDSA.cpp` and `ed25519_dalek`'s strict verifier.
//!
//! The identity is **not** `[device] node_id`. A node number is
//! `crc32(pubkey[32])` (`NodeDB::setIDs`, re-checked by `Router` against the key
//! inside a signed packet), so the key decides the address: with this table on the
//! daemon transmits as `!<crc32(pubkey)>`, and `[device] node_id` is what has to
//! agree with it. That is also why the key file is `0600` and refused otherwise —
//! whoever holds those bytes holds our node number and can sign as us.
//!
//! Scheduling follows [`crate::advertise`] rather than the relay queue, for one
//! mechanical reason: a relay item is issued out of the RX dwell and has to be
//! re-tuned before anything reaches the air (fact 32), while an identity frame
//! must leave from a *chosen* Meshtastic slot through `engine::emit_frame`, the
//! path that already does standby → frequency → parameters. The first broadcast
//! waits for the run to settle so the operator sees decoded traffic before the
//! radio talks, and `sent`/`last_id`/`next_epoch` are persisted so a restart
//! neither re-broadcasts inside the interval nor re-uses a packet id — a peer's
//! node cache tells two broadcasts apart by that id.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use rand_core::RngCore as _;
use rustmesh_meshtastic::identity::{self, Identity, UserProfile};
use rustmesh_meshtastic::{crypto, RadioHeader, HEADER_LEN};

use crate::config::{Config, IdentityEntity};
use crate::state::NodeInfoState;

/// How long a run settles before it first identifies itself. Longer than
/// MeshCore's first advert because an identity frame is the frame that says "this
/// radio is a node", it is the one a peer stores, and one decoded frame is already
/// enough to prove the radio hears.
pub const FIRST_DELAY: Duration = Duration::from_secs(30);

/// `hop_limit`/`hop_start` for our own packets — the same pair the companion
/// socket's texts use, so an identity frame does not out-relay the traffic it
/// announces.
pub const HOP_LIMIT: u8 = 3;

/// The persisted half of the schedule (see [`crate::state`]).
#[derive(Debug, Clone, Copy, Default)]
pub struct Restored {
    pub sent: u64,
    pub last_id: u32,
    pub next_epoch: u64,
    /// The last send instant this file recorded. Restored so a page that asks
    /// "when did this radio last announce itself" answers with a time instead of
    /// an em dash for the whole 4 h that follows a restart.
    pub last_epoch: Option<u64>,
}

impl Restored {
    pub(crate) fn from_state(st: NodeInfoState) -> Self {
        Self {
            sent: st.sent,
            last_id: st.last_id,
            next_epoch: st.next_epoch,
            last_epoch: st.last_epoch,
        }
    }
}

/// One planned identity broadcast: what to put on air, plus what the state file
/// has to remember about it.
pub struct Planned {
    /// 16-byte header + AES-CTR `Data`, ready for `engine::emit_frame`.
    pub frame: Vec<u8>,
    /// The packet id, kept so the next one is newer after a restart too.
    pub id: u32,
    /// Length of the plaintext `Data`, for the log line.
    pub plain_len: usize,
}

/// This run's Meshtastic identity and its broadcast schedule: our key, the air it
/// leaves on, the channel it is encrypted to, and when it is next due. `None` from
/// [`NodeInfo::from_config`] means "do not announce" — off, or a derived per-radio
/// config whose Meshtastic slot belongs to another radio.
pub struct NodeInfo {
    ident: Identity,
    long_name: String,
    short_name: String,
    /// The `DeviceConfig.Role` number the published `User` carries, derived from
    /// `[relay] role`: one value has to decide both why we repeat and what we
    /// claim about why we repeat.
    role: u32,
    /// The channel the frame is encrypted to — `[channel]`, the single row every
    /// other Meshtastic send uses (see [`NodeInfo::plan_frame`]).
    psk: Vec<u8>,
    channel_hash: u8,
    channel_name: String,
    /// Index into `Config::scan_plan()`.
    pub slot: usize,
    pub slot_name: String,
    key_path: PathBuf,
    interval: Duration,
    next_at: Instant,
    /// Unix second the next broadcast is due, kept as a number as well as in
    /// `next_at`: this is the value the state file stores, and deriving it from
    /// `next_at` drops the sub-second remainder on every save, which would creep
    /// the persisted schedule one second earlier per restart — the same trap
    /// `[mc_advertise]` documents.
    next_epoch_at: Option<u64>,
    last_id: u32,
    sent: u64,
    /// Unix second the last broadcast actually left (set by `note_sent`'s
    /// caller on the `Ok` arm). `None` until the first one goes out.
    last_epoch: Option<u64>,
    now_epoch: u64,
}

/// The node number an **existing** nodeinfo identity key implies, without
/// creating one. `Mqtt::gateway_id` needs a gateway identity for the firmware
/// uplink topic, and a publisher thread must not be the thing that writes a
/// private key on a run that only meant to listen (the scan loop owns key
/// creation).
///
/// This resolves from the **first** nodeinfo entity: the first declared
/// `[[identities]]` row of kind `nodeinfo`, else the legacy `[nodeinfo]` table's
/// implicit entity. For a legacy file that is exactly the old behaviour (the
/// implicit entity's key path equals `[nodeinfo] key_path`).
pub fn existing_node_num(cfg: &Config) -> Option<u32> {
    let entity = cfg.first_identity_entity("nodeinfo")?;
    if !entity.enabled {
        return None;
    }
    let path = entity.key_path(cfg.state.path.as_deref())?;
    let text = std::fs::read_to_string(path).ok()?;
    let secret = identity::parse_secret_text(&text)?;
    Some(Identity::from_secret(secret).node_num())
}

impl NodeInfo {
    /// Load the key the config names, creating it (and only it) on first use.
    ///
    /// `Ok(None)` means off, or a derived per-radio config whose Meshtastic slot
    /// belongs to another radio. Errors are real mistakes — an unusable key file,
    /// no channel to encrypt to — never a silent non-broadcast: an operator who
    /// asked to be visible must learn that they are not.
    ///
    /// The legacy entry point: it builds the implicit `nodeinfo` entity (whose
    /// fields mirror `[nodeinfo]` exactly) and delegates to
    /// [`NodeInfo::from_entity`], so a file with no `[[identities]]` rows behaves
    /// byte-for-byte as it did before the many-identity shape existed.
    #[allow(dead_code)]
    pub fn from_config(cfg: &Config, restored: Option<Restored>) -> Result<Option<Self>> {
        Self::from_entity(cfg, &cfg.implicit_entity("nodeinfo"), restored)
    }

    /// Build the scheduled nodeinfo for one **named identity entity**. The
    /// generalised constructor: the name, cadence, key file and slot all come
    /// from `entity`, so the same code path serves a declared `[[identities]]`
    /// row and the implicit legacy entity.
    ///
    /// `Ok(None)` means off, not a `nodeinfo` kind, or no Meshtastic slot
    /// carries it (dormant). Errors are real mistakes — an unusable key file, no
    /// channel to encrypt to — never a silent non-broadcast.
    pub fn from_entity(
        cfg: &Config,
        entity: &IdentityEntity,
        restored: Option<Restored>,
    ) -> Result<Option<Self>> {
        if !entity.enabled || entity.kind != "nodeinfo" {
            return Ok(None);
        }
        let plan = cfg.scan_plan();
        let Some(slot) = cfg.identity_egress_id(&entity.id) else {
            return Ok(None);
        };
        anyhow::ensure!(
            plan[slot].protocol == "meshtastic",
            "[nodeinfo] slot {:?} is {} air: a Meshtastic frame there would leave on that \
             slot's sync word, which no Meshtastic node receives (fact 30, pointed at TX)",
            plan[slot].name,
            plan[slot].protocol
        );
        // The frame leaves signed with whatever Meshtastic send channel this run
        // would use for any other frame: the file's own `[channel]` when there is
        // one, else firmware's LongFast when `[relay] default_channel` armed it.
        // Same resolver the socket TX path uses, so an advert can never leave
        // under a channel a send would refuse.
        let (channel_name, psk, channel_hash) = crate::engine::mt_egress(cfg, None)?;
        let Some(path) = entity.key_path(cfg.state.path.as_deref()) else {
            anyhow::bail!("[[identities]] {}: a nodeinfo needs a key path", entity.id);
        };
        let (ident, created) = load_or_create_key(&path)?;
        if created {
            eprintln!(
                "[nodeinfo] created identity {} in {} (mode 0600 — that file IS our node number \
                 and our signature; losing it means a new node)",
                ident.node_id(),
                path.display()
            );
        }
        warn_about_node_id(cfg, &ident);

        let rest = restored.unwrap_or_default();
        let interval = Duration::from_secs(entity.interval());
        let now_epoch = crate::state::unix_now();
        let remaining = rest.next_epoch.saturating_sub(now_epoch);
        let next_at = if rest.next_epoch > now_epoch {
            // Still inside the interval we promised the net last time.
            Instant::now() + Duration::from_secs(remaining)
        } else {
            Instant::now() + FIRST_DELAY
        };
        Ok(Some(Self {
            ident,
            long_name: entity.long_name_for(cfg),
            short_name: entity.short_name_for(cfg),
            role: identity::role_number(cfg.mt_role()),
            // The name and hash the *frame will carry*, resolved by the same
            // function a socket send uses — not a second derivation here.
            channel_hash,
            channel_name,
            psk,
            slot,
            slot_name: plan[slot].name.clone(),
            key_path: path,
            interval,
            next_at,
            next_epoch_at: (rest.next_epoch > now_epoch).then_some(rest.next_epoch),
            last_id: rest.last_id,
            sent: rest.sent,
            // Restored, not reset: "last sent 2 h ago" beside a 4 h interval is
            // the answer to the operator's actual question, and the state file
            // already records it (`NodeInfoState::last_epoch`). A pre-existing
            // state file with no such field leaves it `None`, which the API
            // reports as unknown rather than inventing an instant.
            last_epoch: rest.last_epoch,
            now_epoch,
        }))
    }

    /// The `!xxxxxxxx` every app renders, and the address our frames are signed by.
    pub fn node_id(&self) -> String {
        self.ident.node_id()
    }

    /// The signing identity itself (it is `Clone` and holds the private key in
    /// memory only). Cloned once at start so the scan loop can answer a nodeinfo
    /// request later — `NiBook` keeps counters and never key material, and this
    /// scheduler is consumed into it.
    pub fn identity(&self) -> identity::Identity {
        self.ident.clone()
    }

    /// The header's `from`. Not a choice: it is `crc32(public_key)`.
    pub fn node_num(&self) -> u32 {
        self.ident.node_num()
    }

    pub fn public_key(&self) -> [u8; identity::PUBLIC_LEN] {
        self.ident.public_key()
    }

    pub fn key_path(&self) -> &Path {
        &self.key_path
    }

    /// The `User.role` number we publish.
    pub fn role(&self) -> u32 {
        self.role
    }

    /// The two names we publish, after the `[device] name` default and the caps.
    pub fn names(&self) -> (&str, &str) {
        (&self.long_name, &self.short_name)
    }

    /// Which channel's rows our identity travels in.
    pub fn channel_name(&self) -> &str {
        &self.channel_name
    }

    /// The channel hash in our header — the same byte a peer's armed channel has
    /// to match to try the key at all.
    pub fn channel_hash(&self) -> u8 {
        self.channel_hash
    }

    pub fn sent(&self) -> u64 {
        self.sent
    }

    pub fn last_id(&self) -> u32 {
        self.last_id
    }

    /// Unix second the last broadcast went out, or `None` before the first.
    pub fn last_epoch(&self) -> Option<u64> {
        self.last_epoch
    }

    /// Unix second the next broadcast is due, for `ctl status`, the API and the
    /// state file.
    pub fn next_epoch(&self) -> u64 {
        self.next_epoch_at.unwrap_or_else(|| {
            let left = self
                .next_at
                .saturating_duration_since(Instant::now())
                .as_secs();
            self.now_epoch.saturating_add(left)
        })
    }

    pub fn banner(&self, cfg: &Config) -> String {
        format!(
            "[nodeinfo] {} as {:?}/{:?} (role {}), slot {:?} ch {:?} 0x{:02x} every {} s, \
             signed key {}",
            self.ident.node_id(),
            self.long_name,
            self.short_name,
            self.role,
            self.slot_name,
            self.channel_name,
            self.channel_hash,
            cfg.nodeinfo.interval_s,
            self.key_path.display(),
        )
    }

    pub fn due(&self, now: Instant) -> bool {
        now >= self.next_at
    }

    /// Build the next broadcast and advance the schedule.
    ///
    /// The frame is a whole radio packet: a 16-byte header plus the AES-CTR
    /// `Data`. The signature covers the `User` **and** the envelope — `from`, the
    /// packet id, `to`, the portnum, the flags — because
    /// `CryptoEngine::decryptSignature` rebuilds that 34-byte prelude from the
    /// *received* header. So both halves are built here, from one place, and the
    /// finished bytes are then read back the way a peer reads them: decrypt, decode
    /// `Data`, verify under the published key. A frame whose signature does not
    /// match its own header is worse than not sending one — firmware discards it,
    /// and the only symptom is silence (fact 21).
    ///
    /// The egress is `[channel]`, the single Meshtastic row every other send uses.
    /// Firmware sends nodeinfo on its primary channel (index 0) whatever the local
    /// names are; this daemon has one row and cannot index a peer's channels, so an
    /// operator on a multi-channel node sees our identity on the row they armed.
    /// Documented deviation, same rule as a companion-socket text.
    ///
    /// The schedule advances before the self-check, deliberately: a broadcast that
    /// refuses to go out must not become a TX retry loop on a live net.
    pub fn plan_frame(&mut self, now: Instant) -> Result<Planned> {
        let id = next_id(self.last_id);
        self.last_id = id;
        self.next_at = now + self.interval;
        self.now_epoch = crate::state::unix_now();
        self.next_epoch_at = Some(self.now_epoch.saturating_add(self.interval.as_secs()));

        let profile = UserProfile {
            long_name: &self.long_name,
            short_name: &self.short_name,
            role: self.role,
            // `meshtastic_HardwareModel_UNSET`: we are not a board anyone can look
            // up, and inventing a model would put a fake antenna gain into
            // someone's coverage map.
            hw_model: identity::HW_MODEL_UNSET,
        };
        // `ok_to_mqtt` false: this daemon's own MQTT bridge publishes what it
        // *hears*, and marking our identity ok-to-repeat there would be a second,
        // ungated path for the same frame.
        let bc = identity::signed_nodeinfo(
            &self.ident,
            id,
            rustmesh_meshtastic::BROADCAST,
            &profile,
            false,
            false,
        );
        let header = RadioHeader {
            to: bc.to,
            from: bc.from,
            id: bc.packet_id,
            hop_limit: HOP_LIMIT,
            hop_start: HOP_LIMIT,
            channel_hash: self.channel_hash,
            next_hop: 0,
            // Firmware stamps its own last byte on **every** send, our own
            // identity broadcast included (`fw:src/mesh/Router.cpp:537`, reached
            // from `FloodingRouter::send` at `FloodingRouter.cpp:21`). A zero
            // here told a downstream node that this frame had not been relayed
            // by anybody — including by the node it came from (gap 19).
            relay_node: self.node_num() as u8,
            // We originate this frame: firmware clears `want_ack` on broadcasts
            // and `via_mqtt` is only ever set by an MQTT gateway.
            want_ack: false,
            via_mqtt: false,
        };
        // `bc.data` *is* the complete `Data` message, so this is the whole frame:
        // header, then that payload encrypted with the egress channel's key.
        // Wrapping it in `crypto::data_packet` first would encode the Data message
        // twice, and a peer would read a portnum where our signature is.
        let cipher = crypto::encrypt_channel(&self.psk, header.from, header.id, &bc.data);
        let mut frame = header.encode().to_vec();
        frame.extend_from_slice(&cipher);

        self.check(&frame, &bc.data)?;
        Ok(Planned {
            frame,
            id,
            plain_len: bc.data.len(),
        })
    }

    /// Answer a `want_response` nodeinfo addressed to us (gap 26): a **unicast**
    /// signed `User` built the way `setReplyTo` shapes a reply
    /// (`fw:src/mesh/MeshModule.cpp:264-283`).
    ///
    /// Two departures from [`NodeInfo::plan_frame`], both firmware's:
    /// `to` is the requester's node number (not the broadcast id) and
    /// `request_id` is *its* packet id, which is what lets the sender pair the
    /// answer with the request it made. `hop_limit` comes from
    /// `getHopLimitForResponse`, passed in by the caller: a reply crosses the
    /// same depth as the request that asked for it, capped the way firmware caps
    /// it. This does not touch the broadcast schedule — a reply is not our
    /// announcement, and a peer must not think we re-advertised.
    pub fn reply_frame(&mut self, to_from: u32, request_id: u32, hop_limit: u8) -> Result<Vec<u8>> {
        // A fresh id every time, on the same monotonic rule `plan_frame` uses: a
        // reused packet id is a frame the requester has already seen and will
        // drop (firmware's `wasSeen`), so an answer that reuses one is silence
        // wearing a reply's clothes.
        let id = next_id(self.last_id);
        self.last_id = id;
        let profile = UserProfile {
            long_name: &self.long_name,
            short_name: &self.short_name,
            role: self.role,
            hw_model: identity::HW_MODEL_UNSET,
        };
        let bc = rustmesh_meshtastic::identity::signed_nodeinfo_reply(
            &self.ident,
            id,
            to_from,
            request_id,
            &profile,
        );
        let header = RadioHeader {
            to: bc.to,
            from: bc.from,
            id: bc.packet_id,
            hop_limit,
            hop_start: hop_limit,
            // `setReplyTo` keeps the channel the request came in on, and this
            // daemon has exactly one: the reply must be readable on the air the
            // requester is tuned to.
            channel_hash: self.channel_hash,
            next_hop: 0,
            relay_node: self.node_num() as u8,
            // An answer asks nothing back: no ack, and no MQTT relay.
            want_ack: false,
            via_mqtt: false,
        };
        let cipher = crypto::encrypt_channel(&self.psk, header.from, header.id, &bc.data);
        let mut frame = header.encode().to_vec();
        frame.extend_from_slice(&cipher);
        self.check_reply(&frame, &bc.data)?;
        Ok(frame)
    }

    /// Count a frame that really reached the air. The *schedule* is advanced by
    /// [`NodeInfo::plan_frame`] instead, so a failed transmit cannot loop.
    pub fn note_sent(&mut self) {
        self.sent += 1;
        self.last_epoch = Some(crate::state::unix_now());
    }

    /// Read our own finished packet back exactly the way the scan loop reads
    /// someone else's, and insist it is a signed nodeinfo from this identity.
    fn check(&self, frame: &[u8], signed_data: &[u8]) -> Result<()> {
        check_frame(&self.ident, frame, &self.psk, signed_data, true)
    }

    /// The reply's verifier: same signature and key checks, without the
    /// broadcast assertion a **unicast** answer must fail by design.
    fn check_reply(&self, frame: &[u8], signed_data: &[u8]) -> Result<()> {
        check_frame(&self.ident, frame, &self.psk, signed_data, false)
    }
}

/// Read a finished packet back the way a peer does and insist it is a signed
/// nodeinfo from `ident`. Kept free of [`NodeInfo`] so a test can hand it bytes
/// that a mis-wired header would produce.
fn check_frame(
    ident: &Identity,
    frame: &[u8],
    psk: &[u8],
    signed_data: &[u8],
    broadcast: bool,
) -> Result<()> {
    let header = RadioHeader::decode(frame).context("nodeinfo: built an unparsable frame")?;
    anyhow::ensure!(
        header.from == ident.node_num(),
        "nodeinfo: header from {:08x} is not this identity's node {} — a peer's `Router` \
         drops a signed User whose key does not hash to the sender",
        header.from,
        ident.node_id()
    );
    anyhow::ensure!(
        header.id != 0,
        "nodeinfo: packet id 0 is not a valid identity broadcast (firmware ignores it)"
    );
    // A periodic identity is a broadcast; a **reply** is a unicast, so only the
    // broadcast shape is asserted here (`setReplyTo` addresses an answer).
    if broadcast {
        anyhow::ensure!(
            header.is_broadcast(),
            "nodeinfo: an identity broadcast must go to the broadcast address"
        );
    } else {
        anyhow::ensure!(
            !header.is_broadcast() && header.to != 0,
            "nodeinfo: a reply must be addressed to one node, not broadcast"
        );
    }
    // CTR is symmetric, so this is exactly how we decrypt a peer's frame.
    let plain = crypto::encrypt_channel(psk, header.from, header.id, &frame[HEADER_LEN..]);
    anyhow::ensure!(
        plain == signed_data,
        "nodeinfo: the encrypted payload is not the bytes we signed"
    );
    let data = identity::parse_data(&plain).context("nodeinfo: our packet is not signed Data")?;
    anyhow::ensure!(
        data.portnum == identity::PORTNUM_NODEINFO_APP,
        "nodeinfo: portnum {} is not NODEINFO_APP",
        data.portnum
    );
    anyhow::ensure!(
        data.verify(&ident.public_key(), header.from, header.id, header.to),
        "nodeinfo: our own signature did not verify against our own key — not transmitting"
    );
    // The key inside the `User` is what the node number hashes and what a peer
    // verifies under, so a payload carrying a different key is a different node.
    anyhow::ensure!(
        field_bytes(&data.payload, 8).as_deref() == Some(&ident.public_key()[..]),
        "nodeinfo: User.public_key is not the key that signed this"
    );
    Ok(())
}

/// Say out loud what `[device] node_id` now contradicts. A peer checks a signed
/// packet's `from` against `crc32(User.public_key)`, so an identity that disagrees
/// with the configured id means our *texts* are addressed as one node while our
/// signed identity says we are another. Silence at startup is the difference
/// between a confusing net and a fixable config.
fn warn_about_node_id(cfg: &Config, ident: &Identity) {
    let Some(want) = cfg.node_id() else {
        return;
    };
    if want == ident.node_num() {
        return;
    }
    eprintln!(
        "[nodeinfo] WARN: [device] node_id is {want:08x} but this identity is {} — the key \
         decides, so frames leave as !{:08x}. Firmware derives a node number as crc32 of the \
         public key (NodeDB::setIDs) and re-checks it against a signed User, so node_id = \
         \"{id:x}\" is what has to change — or replace the key file to match the id.",
        ident.node_id(),
        ident.node_num(),
        id = ident.node_num(),
    );
}

/// A packet id newer than the last one we signed, and never 0.
///
/// A peer's node cache tells two broadcasts apart by this id, so a repeat reads as
/// a replay. Firmware takes its ids from a pseudo-random counter; ours is drawn at
/// random and forced forward, which is strictly stronger for our purpose (it
/// cannot go backwards inside a peer's dedup window) and keeps moving across a
/// restart because the last one is persisted.
pub(crate) fn next_id(last: u32) -> u32 {
    let mut raw = [0u8; 4];
    rand_core::OsRng.fill_bytes(&mut raw);
    let id = u32::from_le_bytes(raw);
    if id > last {
        id
    } else {
        // Includes the wrap: `last.wrapping_add(1)` is 1 when `last` is
        // `u32::MAX`, and `.max(1)` keeps 0 out — firmware ignores id 0.
        last.wrapping_add(1).max(1)
    }
}

/// Read the key, or make one. Same contract as
/// [`crate::advertise::load_or_create_keys`], with one addition: the mode is
/// checked **before** the bytes are used. A group- or world-readable identity key
/// means a co-tenant owns our node number and can sign as us, which is not a thing
/// to discover after peers have filed a node under the number.
pub fn load_or_create_key(path: &Path) -> Result<(Identity, bool)> {
    if let Ok(text) = std::fs::read_to_string(path) {
        check_private(path)?;
        let secret = identity::parse_secret_text(&text).with_context(|| {
            format!(
                "{} is not a base64 or hex {}-byte Meshtastic identity key",
                path.display(),
                identity::SECRET_LEN
            )
        })?;
        return Ok((Identity::from_secret(secret), false));
    }
    // The default is a per-user config directory that does not exist on a fresh
    // host, and `create_new` does not make parents: without this the first run
    // fails with "No such file or directory" on a path the operator never typed.
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    }
    let ident = Identity::generate();
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .with_context(|| {
            format!(
                "cannot create the identity file {} (its directory must exist)",
                path.display()
            )
        })?;
    use std::io::Write as _;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    f.write_all(identity::format_secret_file(&ident.secret(), &ident.node_id()).as_bytes())
        .with_context(|| format!("cannot write {}", path.display()))?;
    Ok((ident, true))
}

/// Refuse a key other users can read.
#[cfg(unix)]
fn check_private(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    let mode = std::fs::metadata(path)
        .with_context(|| format!("cannot stat {}", path.display()))?
        .permissions()
        .mode();
    anyhow::ensure!(
        mode & 0o077 == 0,
        "refusing to use {}: its mode has group/other bits set. chmod 600 it — that file is \
         our node number and our signature",
        path.display()
    );
    Ok(())
}

#[cfg(not(unix))]
fn check_private(_path: &Path) -> Result<()> {
    Ok(())
}

/// Read a protobuf varint at `at`; returns `(value, bytes consumed)`.
fn read_varint(buf: &[u8], at: usize) -> Option<(u64, usize)> {
    let mut value: u64 = 0;
    let mut shift = 0u32;
    let mut used = 0usize;
    loop {
        let byte = *buf.get(at + used)?;
        value |= u64::from(byte & 0x7f) << shift;
        used += 1;
        if byte & 0x80 == 0 {
            return Some((value, used));
        }
        shift += 7;
        if shift >= 64 {
            return None;
        }
    }
}

/// One length-delimited field of a protobuf message, by number. Used only to read
/// `User.public_key` (field 8) back out of our own payload the way a peer's
/// `NodeDB` does; a malformed message answers `None`, never a guess.
fn field_bytes(msg: &[u8], want: u32) -> Option<Vec<u8>> {
    let mut i = 0;
    while i < msg.len() {
        let (key, used) = read_varint(msg, i)?;
        i += used;
        match key & 7 {
            0 => {
                let (_, used) = read_varint(msg, i)?;
                i += used;
            }
            2 => {
                let (len, used) = read_varint(msg, i)?;
                i += used;
                let end = i.checked_add(len as usize)?;
                if end > msg.len() {
                    return None;
                }
                if key >> 3 == u64::from(want) {
                    return Some(msg[i..end].to_vec());
                }
                i = end;
            }
            5 => i += 4,
            1 => i += 8,
            _ => return None,
        }
    }
    None
}

/// One varint field of a protobuf message, by number. Only the tests read these
/// (`User.role` and `User.hw_model` are varints, which the reader above cannot
/// see); the transmit path signs the bytes it built and never re-parses them.
#[cfg(test)]
fn field_varint(msg: &[u8], want: u32) -> Option<u64> {
    let mut i = 0;
    while i < msg.len() {
        let (key, used) = read_varint(msg, i)?;
        i += used;
        match key & 7 {
            0 => {
                let (v, used) = read_varint(msg, i)?;
                i += used;
                if key >> 3 == u64::from(want) {
                    return Some(v);
                }
            }
            2 => {
                let (len, used) = read_varint(msg, i)?;
                i += used;
                i += usize::try_from(len).unwrap_or(usize::MAX);
            }
            5 => i += 4,
            1 => i += 8,
            _ => return None,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    /// A distinct key path per test: two tests must not fight over one identity,
    /// and the default (beside the state file) is not what these are about.
    fn key(tag: &str) -> PathBuf {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "rr-mtnodeinfo-{tag}-{}-{n}.key",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        path
    }

    /// The smallest config `[nodeinfo]` can be enabled in: one Meshtastic slot and
    /// one channel. The `[radio]` table is mandatory (`Config` has no default for
    /// it) but is never opened here: these tests grade the frame, not a chip, so
    /// it names `sim` with a medium no run ever attaches to.
    const BASE: &str = r#"
[device]
name = "rustrepeater bench"

[radio]
backend = "sim"
[radio.sim]
medium = "nodeinfo-tests"

[slot]
name = "longfast-us"
protocol = "meshtastic"
freq_hz = 906875000
sf = 11
bw_khz = 250
cr = 5

[channel]
name = "dmb"
psk_b64 = "ZQdD5UUFw3CuuVWp0E4QpQ=="
"#;

    fn enabled(key: &Path, extra: &str) -> String {
        format!(
            "{BASE}\n[nodeinfo]\nenabled = true\nkey = \"{}\"\n{extra}",
            key.display()
        )
    }

    fn config(key: &Path, extra: &str) -> Config {
        let cfg: Config = toml::from_str(&enabled(key, extra)).expect("parses");
        cfg.validate().expect("validates");
        cfg
    }

    fn psk(cfg: &Config) -> Vec<u8> {
        cfg.channel.as_ref().unwrap().psk().unwrap()
    }

    fn hash(cfg: &Config) -> u8 {
        let ch = cfg.channel.as_ref().unwrap();
        crypto::channel_hash(ch.name.as_bytes(), &ch.psk().unwrap())
    }

    /// Decrypt and decode a planned frame the way `handle_rx` does.
    fn heard(cfg: &Config, frame: &[u8]) -> (RadioHeader, identity::SignedData) {
        let key = psk(cfg);
        let header = RadioHeader::decode(frame).expect("a peer parses the header");
        let plain = crypto::encrypt_channel(&key, header.from, header.id, &frame[HEADER_LEN..]);
        let data = identity::parse_data(&plain).expect("signed Data");
        (header, data)
    }

    /// One length-delimited field of a protobuf message, as text.
    fn text(msg: &[u8], field: u32) -> Option<String> {
        field_bytes(msg, field).map(|b| String::from_utf8_lossy(&b).into_owned())
    }

    #[test]
    fn off_by_default_and_a_disabled_run_never_touches_a_key() {
        let cfg: Config = toml::from_str(BASE).unwrap();
        cfg.validate().unwrap();
        assert!(!cfg.nodeinfo.enabled);
        assert!(
            NodeInfo::from_config(&cfg, None).unwrap().is_none(),
            "a disabled table must not read or create a key"
        );
    }

    #[test]
    fn the_node_number_is_crc32_of_the_key_and_the_file_is_private() {
        let path = key("create");
        let cfg = config(&path, "");
        let ni = NodeInfo::from_config(&cfg, None).unwrap().unwrap();
        let secret = identity::parse_secret_text(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let expect = identity::crc32(&Identity::from_secret(secret).public_key());
        assert_eq!(
            ni.node_num(),
            expect,
            "the node number is crc32(pubkey) (`NodeDB::setIDs`), not what [device] node_id says"
        );
        assert_eq!(ni.node_id(), format!("!{expect:08x}"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600,
                "a world-readable identity file lets anyone be us"
            );
        }
        let again = NodeInfo::from_config(&cfg, None).unwrap().unwrap();
        assert_eq!(again.node_id(), ni.node_id(), "the file pins the identity");
        assert_eq!(
            ni.names(),
            ("rustrepeater bench", "rust"),
            "long_name defaults to [device] name and short_name to its first bytes"
        );
        let _ = std::fs::remove_file(&path);
    }

    /// The error path of [`NodeInfo::from_config`], without asking `NodeInfo` for
    /// a `Debug` impl it must not have: the struct holds a private key.
    fn expect_fail(cfg: &Config, what: &str) -> String {
        match NodeInfo::from_config(cfg, None) {
            Err(e) => e.to_string(),
            Ok(_) => panic!("expected {what} to be refused"),
        }
    }

    #[test]
    fn an_unusable_key_file_is_an_error_and_never_a_new_identity() {
        let path = key("junk");
        std::fs::write(&path, "hunter2\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            // The mode check comes first, so make the file private to get past it:
            // this case is about a file that is not a key at all.
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let err = expect_fail(&config(&path, ""), "a file that is not a key");
        assert!(err.contains("is not a base64 or hex"), "{err}");
        let _ = std::fs::remove_file(&path);

        let path = key("mode");
        let ident = Identity::generate();
        std::fs::write(
            &path,
            identity::format_secret_file(&ident.secret(), &ident.node_id()),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        let err = expect_fail(&config(&path, ""), "a world-readable key");
        assert!(err.contains("group/other bits"), "{err}");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_hex_seed_is_accepted_so_another_tool_can_supply_the_identity() {
        let path = key("hex");
        let ident = Identity::generate();
        let hex = ident
            .secret()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        std::fs::write(&path, format!("# from another tool\n{hex}\n")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let ni = NodeInfo::from_config(&config(&path, ""), None)
            .unwrap()
            .unwrap();
        assert_eq!(ni.node_id(), ident.node_id());
        assert_eq!(ni.public_key(), ident.public_key());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn what_leaves_is_a_signed_nodeinfo_a_peer_can_read() {
        let path = key("frame");
        let cfg = config(
            &path,
            r#"long_name = "rustrepeater bench"
short_name = "RPT""#,
        );
        let mut ni = NodeInfo::from_config(&cfg, None).unwrap().unwrap();
        let planned = ni.plan_frame(Instant::now()).unwrap();

        let (header, data) = heard(&cfg, &planned.frame);
        assert!(header.is_broadcast());
        assert_eq!(
            header.from,
            ni.node_num(),
            "the header carries the identity"
        );
        assert_eq!(header.id, planned.id, "the signed id is the transmitted id");
        assert_eq!((header.hop_limit, header.hop_start), (HOP_LIMIT, HOP_LIMIT));
        assert_eq!(
            header.channel_hash,
            hash(&cfg),
            "the header's hash is the one the CTR nonce was built with"
        );
        // Gap 19: firmware stamps its own last byte on **every** send, our own
        // identity broadcast included (`fw:src/mesh/Router.cpp:537`, reached from
        // `FloodingRouter::send` at `FloodingRouter.cpp:21`). A zero here told
        // every downstream node that this frame had been relayed by nobody —
        // including by the node it came from. `want_ack`/`via_mqtt` are cleared
        // for the same firmware reason (`Router.cpp:530-531`: only an MQTT
        // gateway sets `via_mqtt`, and broadcasts never ask for an ACK).
        assert_eq!(
            header.relay_node,
            ni.node_num() as u8,
            "our own broadcast names us as the node that put it on air"
        );
        assert_eq!(header.next_hop, 0, "NO_NEXT_HOP_PREFERENCE on a broadcast");
        assert!(
            !header.want_ack && !header.via_mqtt,
            "an RF-originated broadcast invents neither flag"
        );
        assert_eq!(data.portnum, identity::PORTNUM_NODEINFO_APP, "NODEINFO_APP");
        assert!(
            data.verify(&ni.public_key(), header.from, header.id, header.to),
            "the signature binds this header to this identity"
        );
        assert_eq!(
            field_bytes(&data.payload, 8).as_deref(),
            Some(&ni.public_key()[..]),
            "User.public_key is the key that signed this"
        );
        // The `User` an app renders. `User.id` is firmware's `!xxxxxxxx` form.
        assert_eq!(
            text(&data.payload, 1).as_deref(),
            Some(ni.node_id().as_str())
        );
        assert_eq!(
            text(&data.payload, 2).as_deref(),
            Some("rustrepeater bench"),
            "long_name"
        );
        assert_eq!(text(&data.payload, 3).as_deref(), Some("RPT"), "short_name");
        // What gets encrypted is the whole `Data` message — the `User` payload,
        // the portnum, and the 64-byte signature that rides in that same message
        // (field 10) — so the plaintext is at least the payload plus the
        // signature, and an app renders only the payload part.
        assert!(
            planned.plain_len >= data.payload.len() + identity::SIGNATURE_LEN,
            "plain_len {} must cover the User ({}) and its signature",
            planned.plain_len,
            data.payload.len()
        );
        assert_eq!(
            planned.frame.len(),
            HEADER_LEN + planned.plain_len,
            "header + the encrypted Data message, and nothing else: this channel \
             crypto is AES-CTR with no appended tag, so `plain_len` is the honest \
             byte count the airtime was computed from"
        );

        // A peer without the channel key gets nothing at all, not a nodeinfo.
        let wrong = crypto::encrypt_channel(
            &[0x2a; 16],
            header.from,
            header.id,
            &planned.frame[HEADER_LEN..],
        );
        assert!(
            crypto::data_decode(&wrong).is_none(),
            "a wrong key must not look like a Data packet"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_signature_is_void_if_the_header_is_rewritten() {
        // Why the self-check exists: a replayer, or a relay that rewrote the header,
        // produces a packet whose signature no longer matches its envelope — and
        // firmware drops it without telling us.
        let path = key("tamper");
        let cfg = config(&path, "");
        let mut ni = NodeInfo::from_config(&cfg, None).unwrap().unwrap();
        let planned = ni.plan_frame(Instant::now()).unwrap();
        let (header, data) = heard(&cfg, &planned.frame);
        let pub_key = ni.public_key();
        assert!(data.verify(&pub_key, header.from, header.id, header.to));
        assert!(!data.verify(&pub_key, header.from ^ 1, header.id, header.to));
        assert!(!data.verify(&pub_key, header.from, header.id + 1, header.to));
        assert!(!data.verify(&pub_key, header.from, header.id, 0x0a0b_0c0d));
        let other = Identity::from_secret([0x99; identity::SECRET_LEN]);
        assert!(
            !data.verify(&other.public_key(), header.from, header.id, header.to),
            "a different identity must not verify our packet"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_frame_that_does_not_verify_is_not_transmitted() {
        // The check has to be a real check. Here: our key, someone else's address —
        // exactly what `refusesUnsignedIdentity` and `Router::handleReceived` reject,
        // and the shape a mis-wired header would take.
        let ident = Identity::from_secret([0x42; identity::SECRET_LEN]);
        let psk = [0x11u8; 16];
        let profile = UserProfile {
            long_name: "bench",
            short_name: "BCH",
            role: 0,
            hw_model: identity::HW_MODEL_UNSET,
        };
        let bc = identity::signed_nodeinfo(
            &ident,
            0x1234,
            rustmesh_meshtastic::BROADCAST,
            &profile,
            false,
            false,
        );
        let build = |from: u32| {
            let header = RadioHeader {
                to: rustmesh_meshtastic::BROADCAST,
                from,
                id: 0x1234,
                hop_limit: HOP_LIMIT,
                hop_start: HOP_LIMIT,
                channel_hash: 0x78,
                next_hop: 0,
                relay_node: 0,
                want_ack: false,
                via_mqtt: false,
            };
            let cipher = crypto::encrypt_channel(&psk, header.from, header.id, &bc.data);
            let mut f = header.encode().to_vec();
            f.extend_from_slice(&cipher);
            f
        };
        assert!(check_frame(&ident, &build(ident.node_num()), &psk, &bc.data, true).is_ok());
        let err = check_frame(&ident, &build(ident.node_num() ^ 1), &psk, &bc.data, true)
            .unwrap_err()
            .to_string();
        assert!(err.contains("is not this identity's node"), "{err}");
    }

    #[test]
    fn the_published_role_is_the_number_firmware_uses() {
        // `ROUTER_LATE` is 11 in `DeviceConfig.Role`; 4 is `REPEATER`, a value that
        // enum no longer has — the near-miss this pins.
        let path = key("role");
        let cfg = config(&path, "");
        let ni = NodeInfo::from_config(&cfg, None).unwrap().unwrap();
        assert_eq!(ni.role(), identity::role_number(cfg.mt_role()));
        assert_eq!(ni.role(), 0, "the default role is CLIENT, which is 0");
        assert!(ni.banner(&cfg).contains("role 0"), "{}", ni.banner(&cfg));
        let _ = std::fs::remove_file(&path);

        let path = key("role_late");
        let mut cfg = config(&path, "");
        cfg.relay.role = "router_late".into();
        cfg.validate().unwrap();
        let mut ni = NodeInfo::from_config(&cfg, None).unwrap().unwrap();
        assert_eq!(ni.role(), 11, "{:?}", cfg.mt_role());
        let planned = ni.plan_frame(Instant::now()).unwrap();
        let (_, data) = heard(&cfg, &planned.frame);
        assert_eq!(
            field_varint(&data.payload, 7),
            Some(11),
            "User.role is field 7 and carries the number"
        );
        assert_eq!(
            field_varint(&data.payload, 5),
            None,
            "hw_model is UNSET (0), which proto3 elides — and a peer's default is \
             UNSET too, so the omission reads as \"not a board you can look up\", \
             never as an unknown model"
        );
        assert!(ni.banner(&cfg).contains("role 11"), "{}", ni.banner(&cfg));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn names_are_capped_where_firmware_caps_them() {
        let path = key("caps");
        let cfg = config(
            &path,
            r#"long_name = "a repeater with a name far past twenty-four bytes"
short_name = "ABCDEFGH""#,
        );
        let ni = NodeInfo::from_config(&cfg, None).unwrap().unwrap();
        assert_eq!(ni.names().0.len(), identity::LONG_NAME_MAX);
        assert_eq!(ni.names().1.len(), identity::SHORT_NAME_MAX);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn the_first_broadcast_settles_and_the_next_is_one_interval_away() {
        let path = key("sched");
        let cfg = config(&path, "interval_s = 7200");
        let mut ni = NodeInfo::from_config(&cfg, None).unwrap().unwrap();
        assert!(!ni.due(Instant::now()), "a fresh run settles first");
        assert!(ni.due(Instant::now() + FIRST_DELAY));
        let before = crate::state::unix_now();
        ni.plan_frame(Instant::now()).unwrap();
        let next = ni.next_epoch();
        assert!(
            (before + 7200..=before + 7202).contains(&next),
            "the schedule is one interval from the clock we stamped with: {next} vs {before}"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_restarted_run_keeps_the_schedule_and_moves_the_packet_id() {
        let path = key("restart");
        let cfg = config(&path, "interval_s = 7200");
        let mut ni = NodeInfo::from_config(&cfg, None).unwrap().unwrap();
        let first = ni.plan_frame(Instant::now()).unwrap();
        ni.note_sent();
        let stored = NodeInfoState {
            sent: ni.sent(),
            last_id: ni.last_id(),
            next_epoch: ni.next_epoch(),
            last_epoch: ni.last_epoch(),
        };
        assert_eq!(stored.sent, 1);
        assert!(
            stored.next_epoch > crate::state::unix_now(),
            "the stored schedule is in the future: {}",
            stored.next_epoch
        );

        let mut again = NodeInfo::from_config(&cfg, Restored::from_state(stored).into())
            .unwrap()
            .unwrap();
        assert_eq!(again.sent(), 1, "the count is not reset by a restart");
        assert!(
            !again.due(Instant::now()),
            "a restart inside the interval must not re-broadcast"
        );
        assert_eq!(again.next_epoch(), stored.next_epoch, "stored verbatim");
        let second = again.plan_frame(Instant::now()).unwrap();
        assert_ne!(second.id, first.id, "a restart must not re-use a packet id");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn every_broadcast_is_a_newer_packet_id_and_never_zero() {
        let path = key("ids");
        let cfg = config(&path, "");
        let mut ni = NodeInfo::from_config(&cfg, None).unwrap().unwrap();
        let mut last = ni.last_id();
        for _ in 0..200 {
            let p = ni.plan_frame(Instant::now()).unwrap();
            assert_ne!(p.id, 0, "id 0 is not a packet id (firmware ignores it)");
            assert!(
                p.id > last,
                "a repeated or older id reads as a replay: {last} -> {}",
                p.id
            );
            last = p.id;
        }
        assert_eq!(next_id(u32::MAX), 1, "and the rule survives the wrap");
        assert_ne!(next_id(0), 0);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_configured_node_id_that_disagrees_is_warned_about() {
        let path = key("conflict");
        let mut cfg = config(&path, "");
        // Quiet when there is nothing to contradict.
        assert!(cfg.node_id().is_none());
        cfg.device.node_id = Some(format!("{:08x}", 0xdead_beef_u32));
        cfg.validate().unwrap();
        let ni = NodeInfo::from_config(&cfg, None).unwrap().unwrap();
        // The identity wins, and the warning is printed as a side effect: what this
        // asserts is that the frames really do leave as the identity's number.
        assert_ne!(ni.node_num(), 0xdead_beef);
        cfg.device.node_id = Some(format!("{:08x}", ni.node_num()));
        assert_eq!(
            cfg.node_id(),
            Some(ni.node_num()),
            "and it can be made to agree"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn validate_refuses_a_broadcast_it_cannot_honour() {
        // Nodeinfo aimed at MeshCore air would leave on that slot's sync word.
        // Nodeinfo named on MeshCore air: dormant rather than invalid. Removing
        // the Meshtastic slot must not refuse the slot write.
        let mc = BASE.replace(
            "name = \"longfast-us\"\nprotocol = \"meshtastic\"",
            "name = \"meshcore-us\"\nprotocol = \"meshcore\"",
        )
            + "\n[nodeinfo]\nenabled = true\nslot = \"meshcore-us\"\nkey = \"/tmp/rr-ni-mc.key\"\n";
        let mc_cfg = toml::from_str::<Config>(&mc).unwrap();
        mc_cfg.validate().unwrap();
        assert!(NodeInfo::from_config(&mc_cfg, None).unwrap().is_none());

        // A slot name that is not in the plan: same answer, dormant.
        let no_slot = format!(
            "{BASE}\n[nodeinfo]\nenabled = true\nslot = \"nope\"\nkey = \"/tmp/rr-ni-nope.key\"\n"
        );
        let no_slot_cfg = toml::from_str::<Config>(&no_slot).unwrap();
        no_slot_cfg.validate().unwrap();
        assert!(NodeInfo::from_config(&no_slot_cfg, None).unwrap().is_none());

        // A five-minute identity flood is not an identity announcement.
        let too_fast = format!(
            "{BASE}\n[nodeinfo]\nenabled = true\ninterval_s = 300\nkey = \"/tmp/rr-ni-fast.key\"\n"
        );
        let err = toml::from_str::<Config>(&too_fast)
            .unwrap()
            .validate()
            .unwrap_err()
            .to_string();
        assert!(err.contains("interval"), "{err}");

        // No [channel] and no built-in LongFast to fall back on: there is
        // nothing for the frame to be signed with, and the refusal names both
        // ways out instead of claiming a frame cannot be encrypted at all.
        let no_channel = BASE.replace(
            "\n[channel]\nname = \"dmb\"\npsk_b64 = \"ZQdD5UUFw3CuuVWp0E4QpQ==\"",
            "",
        ) + "\n[relay]\ndefault_channel = false\n\n[nodeinfo]\nenabled = true\nkey = \"/tmp/rr-ni-noch.key\"\n";
        let err = toml::from_str::<Config>(&no_channel)
            .unwrap()
            .validate()
            .map(|_| ())
            .unwrap_err()
            .to_string();
        assert!(err.contains("default_channel = true"), "{err}");

        // …and with `default_channel` left on (the default), firmware's own
        // LongFast channel is a real egress: a node with no private channel still
        // broadcasts its identity, which is what the flag is for.
        let public_only = BASE.replace(
            "\n[channel]\nname = \"dmb\"\npsk_b64 = \"ZQdD5UUFw3CuuVWp0E4QpQ==\"",
            "",
        ) + "\n[nodeinfo]\nenabled = true\nkey = \"/tmp/rr-ni-pub.key\"\n";
        toml::from_str::<Config>(&public_only)
            .unwrap()
            .validate()
            .expect("LongFast is an armed egress, so a file with no [channel] is legal");

        // And a good one, for contrast.
        let good = format!("{BASE}\n[nodeinfo]\nenabled = true\nkey = \"/tmp/rr-ni-good.key\"\n");
        toml::from_str::<Config>(&good).unwrap().validate().unwrap();
    }
}
