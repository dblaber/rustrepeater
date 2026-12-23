//! `[mc_advertise]`: the scheduled, signed MeshCore advert.
//!
//! Everything about this module is a reason not to transmit: it is opt-in, it
//! waits for the run to settle before the first frame, and it never reuses a
//! timestamp. What it buys is the one MeshCore proof this bench cannot get
//! otherwise — a peer can *attribute* an advert (the payload opens with our
//! public key and everything after it is Ed25519-signed, and `Mesh::onRecvPacket`
//! checks that signature before it stores the contact or forwards the packet),
//! whereas a group text carries no identity and a forwarded flood copy is
//! dropped by the `wasSeen` table of everyone who heard the original (fact 20).
//!
//! The scheduling rule that actually matters is the timestamp, not the interval:
//! a peer only accepts a re-advert whose timestamp is *strictly newer* than the
//! one it holds (`BaseChatMesh::onAdvertRecv`, "Possible replay attack"), so the
//! last one we signed is persisted in the state file and the next is
//! `max(now, last + 1)`. Without that, a restart inside the same second would
//! emit a frame every repeater on the net silently discards.

use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use rustmesh_meshcore::identity::{self, Keys, SEED_LEN};

use crate::config::{Config, IdentityEntity};
use crate::state::AdvertState;

/// A little settling before the first advert: the banner and the per-slot table
/// should be on the terminal before a frame leaves, and a run that is about to
/// be Ctrl-C'd should not have already published to the net.
const FIRST_ADVERT_DELAY: Duration = Duration::from_millis(2_000);

// The zero-hop local advert is **on demand only** (firmware's `advert.zerohop`
// CLI, `cli_commands.md:80`). Firmware's 2-minute default exists only on a
// factory-fresh node: `CommonCLI::savePrefs` disables it whenever the interval
// is under 60 minutes (`CommonCLI.cpp:160-164`), so a configured repeater —
// which this daemon always is — has `advert.interval = 0`. No timer here.

/// The persisted half of the schedule (see [`crate::state`]).
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Restored {
    pub last_ts: u32,
    pub next_epoch: u64,
    pub sent: u64,
}

impl Restored {
    pub(crate) fn from_state(st: AdvertState) -> Self {
        Self {
            last_ts: st.last_ts,
            next_epoch: st.next_epoch,
            sent: st.sent,
        }
    }
}

/// A scheduled advert: our identity, the slot it leaves on, and when it is next
/// due. `None` from [`Advertiser::from_config`] means "do not advertise", which
/// is the default and also the answer for a monitor run.
pub(crate) struct Advertiser {
    keys: Keys,
    /// The key file this advertiser actually loaded — the entity's own, which
    /// for a declared `[[identities]]` row is the row's `key`, not the legacy
    /// table's default. The banner prints this, because a line naming a key
    /// path the run never opened sends the operator to the wrong file.
    key_path: std::path::PathBuf,
    /// `app_data` (flags + name), fixed for the identity: only the timestamp
    /// changes between adverts, which is what makes the signature check testable
    /// against a captured frame.
    data: Vec<u8>,
    name: String,
    repeater: bool,
    /// Flood-path hash size this node's originations declare
    /// (`[mc_relay] path_hash_size`): the scheduled flood advert is an
    /// origination, so it writes the size with zero entries and relays
    /// behind us stamp that many bytes. The zero-hop form is direct and
    /// carries no path at all, so it ignores this.
    path_hash_size: u8,
    /// Index into `Config::scan_plan()`.
    pub slot: usize,
    pub slot_name: String,
    interval: Duration,
    next_at: Instant,
    /// Unix second the next advert is due, kept as a number as well as in
    /// `next_at`: this is the value the state file stores, and deriving it from
    /// `next_at` drops the sub-second remainder on every save, which crept the
    /// persisted schedule a second earlier per restart.
    next_epoch_at: Option<u64>,
    last_ts: u32,
    sent: u64,
    /// Unix second the last advert actually left. `None` until the first one
    /// goes out; a restart does not invent one from the state file, because the
    /// state file holds the schedule, not a wall-clock send stamp.
    last_epoch: Option<u64>,
    now_epoch: u64,
}

impl Advertiser {
    /// `Ok(None)` when `[mc_advertise]` is off. Errors are real config mistakes
    /// (an unusable name, a slot that is not MeshCore) — never a silent
    /// non-advert, because an operator who asked to be visible must learn that
    /// they are not.
    ///
    /// This is the legacy entry point: it builds the implicit `mc_advertise`
    /// entity (whose fields mirror `[mc_advertise]` exactly) and delegates to
    /// [`Advertiser::from_entity`], so a file with no `[[identities]]` rows
    /// behaves byte-for-byte as it did before the many-identity shape existed.
    #[allow(dead_code)]
    pub fn from_config(cfg: &Config, restored: Option<Restored>) -> Result<Option<Self>> {
        Self::from_entity(cfg, &cfg.implicit_entity("mc_advertise"), restored)
    }

    /// Build the scheduled advert for one **named identity entity**. This is
    /// the generalised constructor: everything it reads — the name, the device
    /// type, the cadence, the key file and the slot — comes from `entity`, not
    /// from a singleton table, so the same code path serves a declared
    /// `[[identities]]` row and the implicit legacy entity.
    ///
    /// `Ok(None)` means "do not advertise": the entity is off, it is not an
    /// `mc_advertise` kind, or no slot carries it (dormant, not an error).
    pub fn from_entity(
        cfg: &Config,
        entity: &IdentityEntity,
        restored: Option<Restored>,
    ) -> Result<Option<Self>> {
        if !entity.enabled || entity.kind != "mc_advertise" {
            return Ok(None);
        }
        let name = entity.advertised_name()?.to_string();
        let repeater = entity.is_repeater();
        // The fixed position, when one is armed, travels **inside this advert's
        // signed app_data** — MeshCore has no position packet, so this is the
        // only MeshCore frame that can carry coordinates (`createSelfAdvert(name,
        // lat, lon)`, BaseChatMesh.cpp:32-41). Degrees*1e6 is the scale upstream
        // writes (`AdvertDataHelpers.h:29-30`), and the pair is `None` when no
        // position entity is armed, which the encoder reads as the no-position
        // form. The first position entity is the legacy `[position]` table's
        // implicit entity for a file that declares none.
        let latlon = cfg
            .first_identity_entity("position")
            .filter(|p| p.enabled)
            .and_then(|p| p.lat_lon_e6());
        let data = identity::advert_data_at(&name, repeater, latlon)
            .context("[mc_advertise] name has no usable characters")?;

        let plan = cfg.scan_plan();
        // The slot owns the identity: this resolves the slot carrying the
        // entity's `mc_advertise` kind (a slot-owning file's `identities` list,
        // the legacy `[mc_advertise] slot` key, or the first MeshCore slot). No
        // slot means the identity is dormant, not a config error — removing the
        // slot is allowed.
        let Some(slot) = cfg.identity_egress_id(&entity.id) else {
            return Ok(None);
        };

        let Some(path) = entity.key_path(cfg.state.path.as_deref()) else {
            anyhow::bail!("[[identities]] {}: an advert needs a key path", entity.id);
        };
        let (keys, created) = load_or_create_keys(&path)?;
        if created {
            eprintln!(
                "[mc_advertise] created identity {} in {} (mode 0600 — this is a private \
                 key; losing it means a new node id)",
                keys.node_id(),
                path.display()
            );
        }

        let rest = restored.unwrap_or_default();
        let interval = Duration::from_secs(entity.interval());
        let now_epoch = crate::state::unix_now();
        let remaining = rest.next_epoch.saturating_sub(now_epoch);
        let next_at = if rest.next_epoch > now_epoch {
            // Still inside the interval we promised the net last time.
            Instant::now() + Duration::from_secs(remaining)
        } else {
            Instant::now() + FIRST_ADVERT_DELAY
        };
        Ok(Some(Self {
            keys,
            key_path: path,
            data,
            name,
            repeater,
            path_hash_size: cfg.mc_relay.path_hash_size,
            slot,
            slot_name: plan[slot].name.clone(),
            interval,
            next_at,
            next_epoch_at: (rest.next_epoch > now_epoch).then_some(rest.next_epoch),
            last_ts: rest.last_ts,
            sent: rest.sent,
            // Set only when the file proves a send. `last_ts` is the advert's own
            // on-air timestamp, so 0 means "no advert yet" — an uninitialised
            // `AdvertState::default()` — and the row stays absent rather than
            // claiming the Unix epoch.
            last_epoch: (rest.last_ts != 0).then_some(u64::from(rest.last_ts)),
            now_epoch,
        }))
    }

    pub fn node_id(&self) -> String {
        self.keys.node_id()
    }

    /// The flood-path hash this identity must stamp forwarded frames with: its
    /// public-key prefix, which is also its node id. See
    /// [`rustmesh_meshcore::identity::Keys::path_hash`] for why the bytes are not a
    /// free choice.
    pub fn path_hash(&self) -> [u8; 3] {
        self.keys.path_hash()
    }

    pub fn sent(&self) -> u64 {
        self.sent
    }

    pub fn last_ts(&self) -> u32 {
        self.last_ts
    }

    /// The public key this identity answers a `DISCOVER_REQ` with (gap 29): the
    /// same bytes an advert signs with, so the requester stores exactly the
    /// identity our frames carry.
    pub fn pubkey(&self) -> [u8; 32] {
        self.keys.pubkey()
    }

    /// The identity's keys themselves — the private half a unicast reply needs
    /// (`Keys::shared_secret`), which is why the responder holds the primary
    /// advertiser's `Keys` and not just its public bytes. Never leaves the
    /// daemon: no view, no state field, no log line carries it.
    pub fn keys(&self) -> &Keys {
        &self.keys
    }

    /// The name peers show in their contact list for this identity — and the
    /// name a group text we originate embeds as its sender, because that is
    /// the only name this node presents on MeshCore air (firmware's
    /// `sendGroupMessage` embeds the node's own name, `BaseChatMesh.cpp:523`).
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Unix second the last advert went out, or `None` before the first.
    pub fn last_epoch(&self) -> Option<u64> {
        self.last_epoch
    }

    /// Unix second the next advert is due, for `ctl status` and the state file.
    pub fn next_epoch(&self) -> u64 {
        self.next_epoch_at.unwrap_or_else(|| {
            let left = self
                .next_at
                .saturating_duration_since(Instant::now())
                .as_secs();
            self.now_epoch.saturating_add(left)
        })
    }

    pub fn banner(&self) -> String {
        format!(
            "[mc_advertise] node {} as {:?} ({}), slot {:?} every {} s, key {}",
            self.keys.node_id(),
            self.name,
            if self.repeater { "repeater" } else { "chat" },
            self.slot_name,
            self.interval.as_secs(),
            self.key_path.display(),
        )
    }

    pub fn due(&self, now: Instant) -> bool {
        now >= self.next_at
    }

    /// Build the frame to transmit now and advance the bookkeeping. The
    /// timestamp is `max(now, last + 1)`: a peer that already holds a newer
    /// advert drops ours as a replay, so the counter has to move even when the
    /// wall clock does not (a restart, an NTP step backwards).
    ///
    /// What comes back is the **on-air packet**, not the advert payload: a
    /// MeshCore frame is `[(type<<2)|flood][path_len][payload]`, and
    /// `Keys::advert()` gives only the payload. Handing that straight to the
    /// radio sends `pubkey[0..2]` in the header's place, which a peer decodes as
    /// some other payload type with a bogus flood path — silently dropped, and
    /// the reason the daemon's advert was two bytes shorter than `rmesh
    /// mc-advert`'s on the same name.
    ///
    /// The bookkeeping advances before the self-check, deliberately: an advert
    /// that refuses to go out must not turn into a TX retry loop on a live net.
    pub fn plan_frame(&mut self, now: Instant, now_epoch: u64) -> Result<(Vec<u8>, u32)> {
        let (frame, ts) = self.signed_frame(now_epoch, false)?;
        self.next_at = now + self.interval;
        self.next_epoch_at = Some(now_epoch.saturating_add(self.interval.as_secs()));
        Ok((frame, ts))
    }

    /// Build the **zero-hop local advert** on demand — firmware's
    /// `advert.zerohop` (`sendZeroHop`: `ROUTE_DIRECT`, `path_len = 0`;
    /// `cli_commands.md:80`). It is not scheduled: a configured repeater has
    /// `advert.interval = 0` in firmware too, because `savePrefs` disables
    /// anything under 60 minutes. The button that calls this is the operator's
    /// way to hand a nearby app a `Direct` (0-hop) contact without a timer.
    pub fn plan_local_frame(&mut self, now_epoch: u64) -> Result<(Vec<u8>, u32)> {
        self.signed_frame(now_epoch, true)
    }

    /// Timestamp + signature, shared by the flood and zero-hop forms. A peer
    /// accepts only a strictly newer advert, so both timers draw from the same
    /// `last_ts` counter.
    fn signed_frame(&mut self, now_epoch: u64, zero_hop: bool) -> Result<(Vec<u8>, u32)> {
        use rustmesh_meshcore::relay::{ADVERT_DATA_OFF, ADVERT_SIG_OFF};
        let ts = now_epoch.max(u64::from(self.last_ts) + 1) as u32;
        self.last_ts = ts;
        self.now_epoch = now_epoch;

        let blob = self.keys.advert(ts, &self.data);
        // Same rule as `rmesh mc-advert`: a wrong message layout is not a
        // warning on our side, it is a "forged signature" drop on theirs, so we
        // refuse to spend the airtime rather than transmit it.
        anyhow::ensure!(
            identity::verify(
                &self.keys.pubkey(),
                ts,
                &blob[ADVERT_DATA_OFF..],
                &blob[ADVERT_SIG_OFF..ADVERT_DATA_OFF],
            ),
            "our own advert signature did not verify — not transmitting"
        );
        let frame = if zero_hop {
            rustmesh_meshcore::build_zero_hop_frame(rustmesh_meshcore::PT_ADVERT, &blob)
        } else {
            rustmesh_meshcore::build_flood_frame_sized(
                rustmesh_meshcore::PT_ADVERT,
                &blob,
                self.path_hash_size,
            )
            .context("[mc_relay] path_hash_size is outside 1..=3")?
        };
        Ok((frame, ts))
    }

    /// Count a frame that really reached the air. The *schedule* is advanced by
    /// [`Advertiser::plan_frame`] instead, deliberately: an advert that fails to
    /// transmit must not turn into a TX retry loop on a live net.
    pub fn note_sent(&mut self) {
        self.sent += 1;
        self.last_epoch = Some(crate::state::unix_now());
    }
}

/// Load the identity seed, or create one.
///
/// The file is written `create_new` + 0600 before the key goes in it: this is a
/// private key, and a world-readable one on a shared bench would let anyone
/// sign adverts as us.
pub(crate) fn load_or_create_keys(path: &Path) -> Result<(Keys, bool)> {
    if let Ok(text) = std::fs::read_to_string(path) {
        let seed = identity::parse_seed_text(&text).with_context(|| {
            format!(
                "{} is not a base64 or hex {SEED_LEN}-byte seed",
                path.display()
            )
        })?;
        return Ok((Keys::from_seed(seed), false));
    }
    // The default is a per-user config directory that does not exist on a fresh
    // host, and `create_new` does not make parents: without this the first run
    // fails with "No such file or directory" on a path the operator never typed.
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    }
    let keys = Keys::generate();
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
    f.write_all(identity::format_seed_file(&keys.seed(), &keys.node_id()).as_bytes())
        .with_context(|| format!("cannot write {}", path.display()))?;
    Ok((keys, true))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> std::path::PathBuf {
        let mut p = std::env::temp_dir();
        p.push(format!("rr-adv-{}-{}", std::process::id(), name));
        std::fs::create_dir_all(&p).unwrap();
        p.push("mc-identity.key");
        p
    }

    #[test]
    fn a_created_key_is_private_and_pins_the_identity() {
        let path = tmp("create");
        let _ = std::fs::remove_file(&path);
        let (k1, created) = load_or_create_keys(&path).unwrap();
        assert!(created);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600,
                "a world-readable identity file lets anyone sign as us"
            );
        }
        let (k2, created) = load_or_create_keys(&path).unwrap();
        assert!(!created);
        assert_eq!(k1.node_id(), k2.node_id());
        assert_eq!(k1.pubkey(), k2.pubkey());
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn a_hex_seed_is_accepted_so_another_tool_can_supply_the_identity() {
        let path = tmp("hex");
        let (keys, _) = load_or_create_keys(&path).unwrap();
        let hex = keys
            .seed()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        std::fs::write(&path, format!("# from another tool\n{hex}\n")).unwrap();
        let (re, _) = load_or_create_keys(&path).unwrap();
        assert_eq!(re.node_id(), keys.node_id());
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn a_malformed_key_file_is_an_error_not_a_new_identity() {
        // Silently minting a key here would quietly change our node id, which is
        // the opposite of what an operator expects from a file they wrote.
        let path = tmp("bad");
        std::fs::write(&path, "not a key at all\n").unwrap();
        let e = load_or_create_keys(&path).unwrap_err().to_string();
        assert!(e.contains("not a base64 or hex"), "{e}");
        std::fs::remove_file(&path).ok();
    }

    fn cfg_with(key: &Path, extra: &str) -> Config {
        let text = format!(
            r#"
[radio]
backend = "sim"

[radio.sim]
medium = "adv-{}"
node = 0

[slot]
name = "mc"
protocol = "meshcore"
freq_hz = 910525000
sf = 7
bw_khz = 62
cr = 5
preamble = 32
dwell_ms = 2000

[mc_advertise]
enabled = true
name = "rustrepeater bench"
key = "{}"
{extra}
"#,
            key.file_stem().unwrap().to_str().unwrap(),
            key.display(),
            extra = extra,
        );
        let cfg: Config = toml::from_str(&text).expect("parses");
        cfg.validate().expect("validates");
        cfg
    }

    #[test]
    fn a_disabled_section_means_no_advert() {
        let cfg: Config = toml::from_str(
            r#"
[radio]
backend = "sim"
[radio.sim]
medium = "adv-off"
[slot]
name = "mc"
protocol = "meshcore"
freq_hz = 910525000
sf = 7
bw_khz = 62
cr = 5
preamble = 32
dwell_ms = 2000
"#,
        )
        .unwrap();
        cfg.validate().unwrap();
        assert!(Advertiser::from_config(&cfg, None).unwrap().is_none());
        assert!(!cfg.mc_advertise.enabled);
    }

    #[test]
    fn our_relay_hash_is_our_node_id() {
        // `[mc_relay] path_hash = "auto"` must hand the engine the same bytes a
        // real repeater stamps: `Identity::copyHashTo` copies a prefix of the
        // public key, so our flood-path hash *is* our node id. A hash chosen out
        // of the air is still forwarded and counted, but it matches no identity
        // (`Identity::isHashMatch` compares a path entry to `pub_key`), so no
        // peer can name us for the repeat — which is exactly why the bench's
        // repeats never showed up in the operator's app.
        let key = tmp("hash");
        let _ = std::fs::remove_file(&key);
        let cfg = cfg_with(&key, "interval_s = 3600");
        let adv = Advertiser::from_config(&cfg, None).unwrap().unwrap();

        let hex = adv
            .path_hash()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        assert_eq!(hex, adv.node_id(), "the stamp and the node id agree");
        assert_eq!(adv.path_hash(), adv.keys.path_hash());
        assert_eq!(&adv.keys.pubkey()[..3], &adv.path_hash()[..]);
        std::fs::remove_file(&key).ok();
    }

    #[test]
    fn what_leaves_is_a_flood_packet_not_a_bare_advert_payload() {
        // The bug this guards: `Keys::advert()` returns the *payload*
        // (pubkey|ts|sig|app_data) and the radio needs the *packet*
        // (`[(type<<2)|flood][path_len][payload]`). Transmitting the payload put
        // pubkey[0..2] in the header's place — a peer read a different payload
        // type with a bogus flood path and dropped it, with nothing on our side
        // to show but an advert two bytes shorter than `rmesh mc-advert`'s.
        let key = tmp("framing");
        let _ = std::fs::remove_file(&key);
        let cfg = cfg_with(&key, "interval_s = 3600");
        let mut adv = Advertiser::from_config(&cfg, None).unwrap().unwrap();

        let (frame, ts) = adv.plan_frame(Instant::now(), 1_795_607_000).unwrap();
        assert_eq!(
            frame[0],
            (rustmesh_meshcore::PT_ADVERT << 2) | rustmesh_meshcore::ROUTE_FLOOD,
            "header byte: advert, flood-routed"
        );
        // Zero entries, but the default 3-byte hash size declared: the
        // fixture names no `[mc_relay]`, so `path_hash_size` is the default 3.
        assert_eq!(frame[1], 0x80, "zero entries, 3-byte hash size");
        assert_eq!(
            frame.len(),
            rustmesh_meshcore::relay::ADVERT_DATA_OFF + 2 + adv.data.len(),
            "header + path_len + payload"
        );

        // And a peer's view of it: parse it the way the scan loop parses air.
        let f = rustmesh_meshcore::Frame::parse(&frame).expect("a MeshCore node can parse it");
        assert_eq!(f.payload_type(), rustmesh_meshcore::PT_ADVERT);
        assert_eq!(f.path_hash_size, 3);
        assert_eq!(f.path_hops(), 0);
        let (node, name) = {
            let a = rustmesh_meshcore::relay::parse_advert(f.payload).expect("advert data decodes");
            (a.node_id(), a.name)
        };
        assert_eq!(
            node,
            adv.node_id(),
            "node id is the pubkey prefix, as upstream"
        );
        assert_eq!(name.as_deref(), Some("rustrepeater bench"));
        assert!(
            identity::verify(
                &adv.keys.pubkey(),
                ts,
                &f.payload[rustmesh_meshcore::relay::ADVERT_DATA_OFF..],
                &f.payload[rustmesh_meshcore::relay::ADVERT_SIG_OFF
                    ..rustmesh_meshcore::relay::ADVERT_DATA_OFF],
            ),
            "the signature over the bytes we transmit verifies"
        );
        std::fs::remove_file(&key).ok();
    }

    #[test]
    fn an_explicit_one_byte_path_hash_size_originates_as_one_byte() {
        // `[mc_relay] path_hash_size = 1` puts the flood advert back on
        // shipped firmware's default declaration; the zero-hop form stays
        // `path_len = 0` either way (it carries no path).
        let key = tmp("one-byte");
        let _ = std::fs::remove_file(&key);
        let cfg = cfg_with(&key, "interval_s = 3600\n[mc_relay]\npath_hash_size = 1\n");
        let mut adv = Advertiser::from_config(&cfg, None).unwrap().unwrap();
        let (frame, _) = adv.plan_frame(Instant::now(), 1_795_607_000).unwrap();
        assert_eq!(frame[1], 0x00, "zero entries, 1-byte hash size");
        let f = rustmesh_meshcore::Frame::parse(&frame).unwrap();
        assert_eq!(f.path_hash_size, 1);
        let (local, _) = adv.plan_local_frame(1_795_607_000).unwrap();
        assert_eq!(local[1], 0x00, "zero-hop stays path_len 0");
        std::fs::remove_file(&key).ok();
    }

    #[test]
    fn a_local_advert_is_zero_hop_and_on_demand_only() {
        // Firmware's `advert.zerohop`: `sendZeroHop` on the advert payload —
        // route DIRECT, empty path. It is not scheduled on a configured node:
        // `savePrefs` disables `advert.interval` below 60 minutes
        // (`CommonCLI.cpp:160-164`), which is why a configured repeater has
        // only the flood timer. This is the frame the UI's 0-hop button sends.
        let key = tmp("zero-hop");
        let _ = std::fs::remove_file(&key);
        let cfg = cfg_with(&key, "interval_s = 3600");
        let mut adv = Advertiser::from_config(&cfg, None).unwrap().unwrap();

        let flood_next = adv.next_at;
        let (frame, ts) = adv.plan_local_frame(1_795_607_000).unwrap();
        assert_eq!(
            frame[0],
            (rustmesh_meshcore::PT_ADVERT << 2) | rustmesh_meshcore::ROUTE_DIRECT,
            "a local advert is DIRECT-routed, not a flood"
        );
        assert_eq!(frame[1], 0x00, "path_len zero: zero hops");
        assert_eq!(adv.next_at, flood_next, "the flood timer did not move");

        let f = rustmesh_meshcore::Frame::parse(&frame).expect("parses");
        assert_eq!(f.payload_type(), rustmesh_meshcore::PT_ADVERT);
        assert!(f.is_direct() && f.path_hops() == 0);
        let a = rustmesh_meshcore::relay::parse_advert(f.payload).expect("advert decodes");
        assert_eq!(a.node_id(), adv.node_id());
        assert_eq!(a.name.as_deref(), Some("rustrepeater bench"));
        assert!(identity::verify(
            &adv.keys.pubkey(),
            ts,
            &f.payload[rustmesh_meshcore::relay::ADVERT_DATA_OFF..],
            &f.payload[rustmesh_meshcore::relay::ADVERT_SIG_OFF
                ..rustmesh_meshcore::relay::ADVERT_DATA_OFF],
        ));

        let (_, ts2) = adv.plan_frame(Instant::now(), 1_795_607_000).unwrap();
        assert_eq!(ts2, ts + 1, "both shapes share one monotonic timestamp");
        std::fs::remove_file(&key).ok();
    }

    #[test]
    fn timestamps_only_move_forward_even_when_the_clock_does_not() {
        let key = tmp("ts");
        let _ = std::fs::remove_file(&key);
        let cfg = cfg_with(&key, "interval_s = 60");
        let mut adv = Advertiser::from_config(&cfg, None)
            .unwrap()
            .expect("enabled");

        // Restore a state file from "the future": the wall clock behind us must
        // not let us re-issue a timestamp a peer already holds.
        adv.last_ts = 4_000_000_000;
        let now = Instant::now();
        let (frame, ts) = adv.plan_frame(now, 1_795_600_000).unwrap();
        assert_eq!(ts, 4_000_000_001, "strictly newer than the stored one");
        let (_, ts2) = adv.plan_frame(now, 1_795_600_000).unwrap();
        assert_eq!(ts2, ts + 1, "and monotonic within a run too");

        // The frame we scheduled really is a signed advert for this identity —
        // read the way a peer reads it, through `Frame::parse`. That matters:
        // this test used to index the pubkey at `[0..32]`, which is the *header*
        // once the frame is a real packet, and it is exactly why the
        // missing-header bug stayed green here while the CLI caught it by length.
        let f = rustmesh_meshcore::Frame::parse(&frame).expect("a MeshCore node can parse it");
        assert_eq!(f.payload_type(), rustmesh_meshcore::PT_ADVERT);
        let payload = f.payload;
        assert_eq!(&payload[..32], &adv.keys.pubkey()[..]);
        let adv_data = &payload[rustmesh_meshcore::relay::ADVERT_DATA_OFF..];
        assert_eq!(
            rustmesh_meshcore::relay::parse_advert(payload)
                .unwrap()
                .name
                .as_deref(),
            Some("rustrepeater bench")
        );
        assert!(identity::verify(
            &adv.keys.pubkey(),
            ts,
            adv_data,
            &payload[rustmesh_meshcore::relay::ADVERT_SIG_OFF
                ..rustmesh_meshcore::relay::ADVERT_DATA_OFF]
        ));
        std::fs::remove_file(&key).ok();
    }

    #[test]
    fn the_schedule_survives_a_restart_inside_the_interval() {
        let key = tmp("restart");
        let _ = std::fs::remove_file(&key);
        let cfg = cfg_with(&key, "interval_s = 7200");

        let mut adv = Advertiser::from_config(&cfg, None).unwrap().unwrap();
        assert!(
            adv.due(Instant::now() + FIRST_ADVERT_DELAY),
            "first advert comes after the settling delay"
        );
        // Clock-relative on purpose: a frozen "now" from a fixture drifts into the
        // past as real time advances, and then `restored.next_epoch > now` stops
        // being true and the test checks the wrong branch.
        let now_epoch = crate::state::unix_now();
        adv.plan_frame(Instant::now(), now_epoch).unwrap();
        adv.note_sent();
        assert!(!adv.due(Instant::now() + Duration::from_secs(60)));
        let next = adv.next_epoch();
        assert_eq!(
            next,
            now_epoch + 7200,
            "the schedule is the interval from the clock we stamped with"
        );

        // Same config, state restored: due in ~an hour, not now.
        let rest = Restored {
            last_ts: adv.last_ts(),
            next_epoch: next,
            sent: adv.sent(),
        };
        let adv2 = Advertiser::from_config(&cfg, Some(rest)).unwrap().unwrap();
        assert_eq!(
            adv2.next_epoch(),
            next,
            "the persisted second is stored verbatim: recomputing it from the monotonic \
             timer dropped the sub-second remainder and crept the schedule a second \
             earlier per restart"
        );
        assert_eq!(
            adv2.node_id(),
            adv.node_id(),
            "same identity, same key file"
        );
        assert_eq!(adv2.sent(), 1, "the counter is not reset by a restart");
        assert!(
            !adv2.due(Instant::now()),
            "the interval we promised the net holds"
        );
        assert!(adv2.due(adv2.next_at));
        std::fs::remove_file(&key).ok();
    }

    #[test]
    fn the_named_slot_picks_which_radio_advertises() {
        // A fabric hands every radio a derived config with the same
        // [mc_advertise]; only the one owning the named slot gets an advertiser.
        let key = tmp("slot");
        let _ = std::fs::remove_file(&key);
        let cfg = cfg_with(&key, "interval_s = 60\nslot = \"mc\"");
        let adv = Advertiser::from_config(&cfg, None).unwrap().unwrap();
        assert_eq!(adv.slot, 0);
        assert_eq!(adv.slot_name, "mc");

        let other = {
            let mut c = cfg.clone();
            c.slot.protocol = "meshtastic".into();
            c
        };
        assert!(
            Advertiser::from_config(&other, None).unwrap().is_none(),
            "a derived config with no MeshCore slot must advertise nothing"
        );
        std::fs::remove_file(&key).ok();
    }

    #[test]
    fn validate_refuses_an_advert_it_cannot_honour() {
        let base = r#"
[radio]
backend = "sim"
[radio.sim]
medium = "adv-valid"
[slot]
name = "mc"
protocol = "meshcore"
freq_hz = 910525000
sf = 7
bw_khz = 62
cr = 5
[mc_advertise]
enabled = true
"#;
        // No name: MeshCore rejects a nameless advert, so we refuse to send one.
        assert!(toml::from_str::<Config>(base).unwrap().validate().is_err());
        // Name made only of characters MeshCore reserves.
        let only_junk = format!("{base}name = \"[ ]\\\\:?,*\"\n");
        assert!(toml::from_str::<Config>(&only_junk)
            .unwrap()
            .validate()
            .is_err());
        // A type that is neither repeater nor chat would silently become one.
        let bad_type = format!("{base}name = \"ok\"\ntype = \"repeator\"\n");
        assert!(toml::from_str::<Config>(&bad_type)
            .unwrap()
            .validate()
            .is_err());
        // 5 s adverts would be a flood wearing a config file.
        let too_fast = format!("{base}name = \"ok\"\ninterval_s = 5\n");
        assert!(toml::from_str::<Config>(&too_fast)
            .unwrap()
            .validate()
            .is_err());
        // Advertising on Meshtastic air: with slot ownership inverted this is
        // dormant, not invalid. The removed slot is exactly the case the old
        // owner-column rule refused, so validation must succeed and the
        // scheduler must simply have nothing to send.
        let no_mc_slot = base.replace(
            "name = \"mc\"\nprotocol = \"meshcore\"",
            "name = \"mt\"\nprotocol = \"meshtastic\"",
        ) + "name = \"ok\"\n";
        let cfg = toml::from_str::<Config>(&no_mc_slot).unwrap();
        cfg.validate().unwrap();
        assert_eq!(cfg.identity_egress("mc_advertise"), None);
        assert!(crate::advertise::Advertiser::from_config(&cfg, None)
            .unwrap()
            .is_none());
        // And a good one, for contrast.
        let good = format!("{base}name = \"rustrepeater bench\"\n");
        toml::from_str::<Config>(&good).unwrap().validate().unwrap();
    }
}
