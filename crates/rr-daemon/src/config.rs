//! TOML configuration (subset of PLAN.md §3 sketch — single radio/slot for
//! Phase 1; extra keys are rejected to catch typos early).

use serde::Deserialize;
use std::time::Duration;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub device: Device,
    pub radio: Radio,
    /// Additional radios (Phase 3 fabric). Each gets its own scan loop and
    /// its own companion socket; slots choose one by name. Empty = the single
    /// `[radio]`, which is every config written before Phase 3.
    #[serde(default)]
    pub radios: Vec<RadioDef>,
    /// Cross-radio shift policy (`[bridge]`), inert while one radio is fitted.
    #[serde(default)]
    pub bridge: BridgeConf,
    /// Primary slot (Phase-1 shape; also the first slot when `[[slots]]`
    /// is empty).
    pub slot: Slot,
    /// Additional scanned slots (Phase 2). Round-robin after the primary.
    #[serde(default)]
    pub slots: Vec<Slot>,
    #[serde(default)]
    pub duty: Duty,
    #[serde(default)]
    pub relay: Relay,
    /// Optional channel used by `tx-test` (kept in local, gitignored configs
    /// when it carries a PSK).
    #[serde(default)]
    pub channel: Option<Channel>,
    /// MeshCore group channels to decrypt in monitor output (RX only).
    #[serde(default)]
    pub mc_channels: Vec<McChannel>,
    /// MeshCore flood forwarding (opt-IN; off by default — see `McRelay`).
    #[serde(default)]
    pub mc_relay: McRelay,
    /// Originate signed MeshCore adverts (opt-IN; off by default — see
    /// [`McAdvertise`]).
    #[serde(default)]
    pub mc_advertise: McAdvertise,
    /// Companion socket (disabled when absent).
    #[serde(default)]
    pub server: ServerConf,
    /// State persistence (disabled when absent).
    #[serde(default)]
    pub state: StateConf,
    /// Neighbour table (nodes heard; MC adverts + MT headers).
    #[serde(default)]
    pub neighbours: Neighbours,
    /// Raw air-frame capture (disabled when absent).
    #[serde(default)]
    pub capture: Capture,
    /// HTTP/WS API (Phase 4). Disabled while `[web] listen` is unset.
    #[serde(default)]
    pub web: Web,
    /// The file this config was read from, when it came from one
    /// (`load` sets it; it is never written). The API's `/api/config` reads it
    /// back so the operator sees the file they own — comments and all — rather
    /// than a re-serialisation that would silently drop everything serde does
    /// not model.
    #[serde(skip, default)]
    pub source: Option<String>,
}

/// Raw capture of every frame the scan loop reads, appended to `path` as
/// `replay`-script lines (`slot = <name>` + `mt`/`mc <hex>`), so a live
/// capture becomes an offline fixture:
/// `rustrepeater replay <config> <capture-file>`. Append-mode, flushed per
/// frame, so a killed run keeps what it heard. This is how a real capture gets
/// regression coverage (the MeshCore advert-layout bug of 2026-11-24 was
/// invisible to a hand-built fixture).
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Capture {
    pub path: Option<String>,
}

/// Neighbour table sizing: bounded by `capacity`, TTL-pruned by `ttl_s`.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Neighbours {
    pub capacity: usize,
    pub ttl_s: u64,
}

impl Default for Neighbours {
    fn default() -> Self {
        Self {
            capacity: 256,
            ttl_s: 86_400,
        }
    }
}

/// State persistence config: `path` absent → disabled.
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct StateConf {
    pub path: Option<String>,
}

/// Companion socket config: `port` absent → server disabled.
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct ServerConf {
    pub port: Option<u16>,
}

/// The HTTP/WS API (`[web]`, Phase 4). Absent, or `listen` absent → no API.
///
/// It is a *reader* of the same views the companion socket serves and a writer
/// of the same two parked requests (`send`, `shutdown`): the scan loop owns the
/// radio, so no HTTP handler may touch it. That is also why applying a config
/// file says `restart_required` instead of pretending to retune a live run.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Web {
    /// `host:port` to serve on, e.g. `"127.0.0.1:8080"`. Absent → disabled.
    pub listen: Option<String>,
    /// Bearer token required on `/api/*`. Absent → the API is unauthenticated,
    /// which [`Config::validate`] allows only on a loopback bind.
    pub token: Option<String>,
    /// Read the token from this environment variable instead of putting a
    /// secret in the config file (the file is world-readable on many hosts,
    /// and `/api/config` hands its contents back over HTTP).
    pub token_env: Option<String>,
    /// Live-stream fan-out depth per run: how many events a slow websocket may
    /// fall behind before it is told to resync by cursor.
    pub live_capacity: usize,
    /// Who may **write a key** through `POST /api/config/channels`: `"loopback"`
    /// (default — the request's peer must be loopback) or `"any"`.
    ///
    /// The rest of the API is only ever as exposed as the bearer token, and a
    /// token authenticates without encrypting: a key typed into a browser is
    /// readable by anything that can read a cleartext request, which is the
    /// reason the *default* is loopback-only — on a LAN that means an SSH
    /// forward (`ssh -L 8090:127.0.0.1:8090 bench`), not a wider bind. `"any"`
    /// exists for the operator who has accepted that trade on a trusted
    /// network, needs a token (validate refuses it without one) and prints a
    /// warning line at startup, because a default that quietly widens is how a
    /// key ends up in a hotspot's access log.
    pub key_edits: String,
}

impl Default for Web {
    fn default() -> Self {
        Self {
            listen: None,
            token: None,
            token_env: None,
            live_capacity: 512,
            key_edits: "loopback".into(),
        }
    }
}

impl Web {
    /// The token to require, or `None` for an unauthenticated (loopback-only)
    /// API. A named environment variable that is not set is an error, not a
    /// silent downgrade to no auth.
    pub fn resolve_token(&self) -> anyhow::Result<Option<String>> {
        if let Some(name) = &self.token_env {
            let v = std::env::var(name).map_err(|_| {
                anyhow::anyhow!(
                    "[web] token_env = {name:?} is set but {name} is not in the environment"
                )
            })?;
            if v.trim().is_empty() {
                anyhow::bail!("[web] token_env = {name:?} resolved to an empty token");
            }
            return Ok(Some(v));
        }
        Ok(self.token.clone().filter(|t| !t.trim().is_empty()))
    }

    /// `host` half of [`Self::listen`], for the loopback check.
    pub fn host(&self) -> Option<&str> {
        self.listen
            .as_deref()
            .and_then(|l| l.rsplit_once(':'))
            .map(|(h, _)| h)
    }

    /// `port` half of [`Self::listen`].
    pub fn port(&self) -> Option<u16> {
        self.listen
            .as_deref()
            .and_then(|l| l.rsplit_once(':'))
            .and_then(|(_, p)| p.parse().ok())
    }

    /// Whether `listen` names a loopback address. A hostname that does not
    /// parse as an IP is *not* loopback: the safe reading of "I do not know
    /// where that points" is the wider exposure, not the narrower one.
    pub fn binds_loopback(&self) -> bool {
        self.host()
            .and_then(|h| {
                h.trim_start_matches('[')
                    .trim_end_matches(']')
                    .parse::<std::net::IpAddr>()
                    .ok()
            })
            .is_some_and(|ip| ip.is_loopback())
    }

    /// `key_edits = "any"`: channel keys may be written by a non-loopback peer.
    /// Only ever true with a token — [`Config::validate`] refuses otherwise.
    pub fn allows_network_key_edits(&self) -> bool {
        self.key_edits.trim().eq_ignore_ascii_case("any")
    }

    /// A fabric gives radio *i* the port `listen` + i, exactly as `[server]
    /// port` already does, so two radios do not fight over one listener.
    pub fn offset_listen(&self, i: u16) -> Option<String> {
        let l = self.listen.as_deref()?;
        let (host, p) = l.rsplit_once(':')?;
        let port = p.parse::<u16>().ok()?.checked_add(i)?;
        Some(if host.contains(':') {
            // IPv6 literal: keep the brackets the parser needs.
            format!("[{host}]:{port}")
        } else {
            format!("{host}:{port}")
        })
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McChannel {
    pub name: String,
    /// Group secret as base64 (16 or 32 bytes).
    pub secret_b64: String,
}

/// MeshCore flood forwarding — **opt-in**, default off.
///
/// MeshCore is flood-routed, so a repeater that retransmits everything it
/// hears can storm a live net. This relay therefore charges the egress slot's
/// airtime budget, drops frames whose flood path already contains our own hash
/// (armed when `path_hash` is configured), refuses anything past `max_hops`,
/// and by default refuses the slot a frame arrived on — see `same_slot`. The
/// copy it transmits is the heard frame with our `path_hash` appended to the
/// flood path and the hop count bumped, which is what a real MeshCore repeater
/// does (`Mesh::routeRecvPacket`, fact 20); a verbatim copy is what storms a
/// net, so `path_hash` is required.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct McRelay {
    pub enabled: bool,
    /// Stop forwarding once a frame's path has this many hops.
    pub max_hops: usize,
    /// Also forward `ADVERT` floods (they storm harder than chat traffic).
    pub adverts: bool,
    /// Forward back out the very slot the frame was heard on.
    ///
    /// Off by default, because "transmit on the air I am listening to" is the
    /// classic storm shape and has to be asked for. It is also the only shape a
    /// MeshCore repeater actually has: those are single-radio devices, so a
    /// bench with one MeshCore air cannot forward at all without this
    /// ([`Config::mc_egress_slots`]). It is safe for the same reason the stamp
    /// exists — the copy carries our `path_hash`, so `flood_would_loop` refuses
    /// any frame that already has it, and the ingress frame's packet hash is
    /// recorded the moment we hear it, so our own copy comes back as `mc dup`
    /// instead of a second transmit.
    pub same_slot: bool,
    /// Our MeshCore path hash (hex, e.g. `"0xA7C3F1"`, or `"auto"`), used both
    /// for the loop-guard and to stamp the copy we transmit. **Required** when
    /// `enabled`: a copy without our hash reads as a fresh zero-hop flood to
    /// every other repeater, which is exactly the storm this section exists to
    /// avoid.
    ///
    /// `"auto"` (or `"identity"`) takes it from the `[mc_advertise]` identity —
    /// the public-key prefix, i.e. our node id — and is the value to use
    /// whenever the bench has an identity at all, because that is what a
    /// repeater actually stamps (`Identity::copyHashTo`, "hash is just prefix of
    /// pub_key"). An explicit hash that is *not* our prefix still gets forwarded
    /// and counted, but it identifies no node: `Identity::isHashMatch` resolves a
    /// path entry by comparing it to `pub_key`, so no peer can attribute the
    /// repeat to us.
    ///
    /// Only the leading bytes the on-air hash size uses are compared or appended
    /// ([`rr_meshcore::relay::forward_for_relay`]) — MeshCore's shipped builds use
    /// 1-byte path hashes (`PATH_HASH_SIZE 1`), so on such a mesh this is the
    /// first byte that identifies us. Keep it three bytes so a wider mesh also
    /// works.
    pub path_hash: Option<String>,
    /// How long to hold a MeshCore forward before it goes on air, in ms.
    /// Falls back to `[relay] backoff_ms`, or 200 ms when that is unset —
    /// the role model governs the Meshtastic path only, so the MeshCore
    /// fallback is a plain constant. Ignored when [`Self::contention`] is set.
    pub forward_delay_ms: Option<u64>,
    /// Pick the forward's delay from upstream MeshCore's contention window instead
    /// of a fixed one — `Mesh::getRetransmitDelay()`: a uniform 0..4 multiple of
    /// **half the estimated airtime**.
    ///
    /// That grid is what keeps several repeaters on the same half-duplex air out
    /// of each other's frames: every retransmit starts on a slot boundary, so two
    /// repeaters only collide when they pick the *same* slot (1 in 5 per pair). A
    /// fixed delay is off that grid, and a fixed delay near half an airtime — our
    /// old 200 ms against a ~390 ms frame — is the worst offset available: it
    /// straddles two slots, so it collides with any repeater that picked either.
    pub contention: bool,
}

impl Default for McRelay {
    fn default() -> Self {
        Self {
            enabled: false,
            max_hops: 3,
            adverts: false,
            same_slot: false,
            path_hash: None,
            forward_delay_ms: None,
            contention: false,
        }
    }
}

impl McRelay {
    /// Whether [`Self::path_hash`] asks for the `[mc_advertise]` identity
    /// instead of naming bytes. Checked before [`Self::parsed_path_hash`]
    /// because "auto" is not hex and so parses as `None`.
    pub fn path_hash_is_auto(&self) -> bool {
        matches!(
            self.path_hash
                .as_deref()
                .map(str::trim)
                .map(|s| s.to_ascii_lowercase()),
            Some(ref s) if s == "auto" || s == "identity" || s == "node_id" || s == "node-id"
        )
    }

    /// Parsed [`Self::path_hash`]; `None` when unset, `"auto"`, or malformed.
    pub fn parsed_path_hash(&self) -> Option<[u8; 3]> {
        if self.path_hash_is_auto() {
            return None;
        }
        let s = self.path_hash.as_deref()?.trim().trim_start_matches("0x");
        let b = (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16))
            .collect::<Result<Vec<_>, _>>()
            .ok()?;
        if b.len() != 3 {
            return None;
        }
        Some([b[0], b[1], b[2]])
    }

    /// How long a MeshCore forward waits after the frame was heard, before it
    /// goes on air.
    ///
    /// With [`Self::contention`], this is upstream's rule —
    /// `Mesh::getRetransmitDelay()` = `nextInt(0, 5) * (est_airtime * 52 / 50 / 2)`
    /// — a uniform 0..4 multiple of **half the estimated airtime**. Every shipped
    /// repeater puts its copy on that grid, so joining it means we collide only on
    /// an exact slot tie; a fixed delay is off-grid and, near half an airtime,
    /// straddles two slots (see [`Self::contention`]). Otherwise the delay is
    /// [`Self::forward_delay_ms`], falling back to the pinned backoff passed
    /// by the caller (200 ms when `[relay] backoff_ms` is unset).
    pub fn forward_delay(&self, airtime: Duration, backoff_ms: u64) -> Duration {
        if self.contention {
            // mesh::RNG::nextInt(0, 5) is `num % (5 - 0)`, so 0..=4 evenly.
            let slot = rand_core::RngCore::next_u32(&mut rand_core::OsRng) % 5;
            (airtime * 52 / 100) * slot
        } else {
            Duration::from_millis(self.forward_delay_ms.unwrap_or(backoff_ms))
        }
    }
}

/// Originate MeshCore adverts — **opt-in**, default off.
///
/// An advert is the one MeshCore frame that says *who* sent it: the payload
/// opens with our public key and everything after it is Ed25519-signed, and
/// `Mesh::onRecvPacket` verifies that signature before it stores the contact or
/// forwards the packet. That makes it the only MeshCore TX a peer can attribute
/// to us — group texts carry no identity, and a forwarded flood copy is dropped
/// by the `wasSeen` table of every node that already heard the original (fact
/// 20) — so it is also the deterministic witness that real firmware parsed our
/// transmission.
///
/// It is still an act of publishing: the name lands in strangers' contact
/// lists and their repeaters carry it. Hence default off, and hence the
/// interval: MeshCore nodes re-advertise every `advert_interval` (2 h) and a
/// peer drops a re-advert whose timestamp is not strictly newer, so the engine
/// keeps a strictly increasing timestamp across restarts (see [`crate::state`]).
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct McAdvertise {
    pub enabled: bool,
    /// Name peers show. MeshCore requires one (`onAdvertRecv` rejects a nameless
    /// advert) and rejects `[] \ : , ? *`, which
    /// [`rr_meshcore::identity::advert_data`] strips.
    pub name: Option<String>,
    /// `"repeater"` (the default) or `"chat"`.
    #[serde(rename = "type")]
    pub adv_type: String,
    /// Seconds between adverts. MeshCore's own default is 7200.
    pub interval_s: u64,
    /// Seed file holding the 32-byte identity seed; created with mode 0600 when
    /// missing. Default: `mc-identity.key` beside the state file, or in the
    /// working directory when there is no `[state] path`.
    pub key: Option<String>,
    /// Which MeshCore slot to send on; default the first MeshCore slot in the
    /// plan. Required in a `[[radios]]` fabric, so exactly one radio advertises.
    pub slot: Option<String>,
}

impl Default for McAdvertise {
    fn default() -> Self {
        Self {
            enabled: false,
            name: None,
            adv_type: "repeater".into(),
            interval_s: 7200,
            key: None,
            slot: None,
        }
    }
}

impl McAdvertise {
    pub fn is_repeater(&self) -> bool {
        !self.adv_type.eq_ignore_ascii_case("chat")
    }

    /// Name to advertise, or the reason we cannot advertise (`validate` uses
    /// this so a broken name is a config error, not a silent non-advert).
    pub fn advertised_name(&self) -> anyhow::Result<&str> {
        let name = self
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow::anyhow!("[mc_advertise] enabled needs a name"))?;
        rr_meshcore::identity::advert_data(name, self.is_repeater())
            .ok_or_else(|| anyhow::anyhow!("[mc_advertise] name {name:?} has no usable chars"))?;
        Ok(name)
    }

    /// Where the identity seed lives. Beside the state file when there is one:
    /// a private key should not appear in whatever directory a daemon happened
    /// to be started from, and it belongs with the rest of that radio's state.
    /// With no state file either, it is the per-user config dir — see
    /// `rr_meshcore::identity::default_key_path`.
    pub fn key_path(&self, state_path: Option<&str>) -> std::path::PathBuf {
        if let Some(k) = self.key.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            return expand_home(k);
        }
        match state_path {
            Some(p) => {
                let mut path = std::path::PathBuf::from(p);
                path.set_file_name("mc-identity.key");
                path
            }
            None => rr_meshcore::identity::default_key_path()
                .unwrap_or_else(|| std::path::PathBuf::from("mc-identity.key")),
        }
    }
}

/// Expand a leading `~` (a key path is the one place an operator wants it).
fn expand_home(p: &str) -> std::path::PathBuf {
    if let Some(rest) = p.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            return std::path::PathBuf::from(home).join(rest);
        }
    }
    std::path::PathBuf::from(p)
}

impl McChannel {
    pub fn secret(&self) -> anyhow::Result<Vec<u8>> {
        use base64::Engine as _;
        let k = base64::engine::general_purpose::STANDARD
            .decode(self.secret_b64.trim())
            .map_err(|e| anyhow::anyhow!("mc_channels[{}].secret_b64: {e}", self.name))?;
        if k.len() != 16 && k.len() != 32 {
            anyhow::bail!("mc_channels secret must decode to 16 or 32 bytes");
        }
        Ok(k)
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Channel {
    /// Channel name; XOR-hashed with the PSK to stamp the radio header.
    pub name: String,
    /// PSK as base64 (16 or 32 bytes).
    pub psk_b64: String,
}

impl Channel {
    pub fn psk(&self) -> anyhow::Result<Vec<u8>> {
        use base64::Engine as _;
        let k = base64::engine::general_purpose::STANDARD
            .decode(self.psk_b64.trim())
            .map_err(|e| anyhow::anyhow!("channel.psk_b64: {e}"))?;
        if k.len() != 16 && k.len() != 32 {
            anyhow::bail!("channel.psk_b64 must decode to 16 or 32 bytes");
        }
        Ok(k)
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Device {
    pub name: String,
    /// Own node id as hex string ("0x12345678"); stamps relay_node on
    /// forwarded packets. Optional in Phase 1.
    pub node_id: Option<String>,
}

impl Default for Device {
    fn default() -> Self {
        Self {
            name: "rustrepeater".into(),
            node_id: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Radio {
    /// This radio's name, used by `[[slots]] radio = ...` and in bridge
    /// decisions. Only needs setting when a second radio joins the fabric.
    #[serde(default = "default_radio_name")]
    pub name: String,
    /// "ch341" (proven) or "spidev" (untested on hardware).
    pub backend: String,
    #[serde(default)]
    pub usb: Usb,
    /// Used when `backend = "spidev"`.
    #[serde(default)]
    pub spi: Spi,
    /// Used when `backend = "sim"` (the lab harness; see `Sim`).
    #[serde(default)]
    pub sim: Sim,
    #[serde(default)]
    pub pins: Pins,
    #[serde(default = "default_power")]
    pub tx_power_dbm: u8,
    /// SetModulationParams SF byte offset. Keep 0: the "runs one SF low"
    /// theory was disproven against a meshtasticd wire trace (§1.3-13) —
    /// RadioLib writes the true SF and is heard fine.
    #[serde(default)]
    pub sf_bias: i8,
}

/// Which CH341 adapter to claim. With one radio on the host all fields may
/// stay unset. With two, `port` is the stable one: `bus`/`address` are
/// assigned at enumeration and move on every replug and reboot.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Usb {
    pub vid: Option<u16>,
    pub pid: Option<u16>,
    /// lsusb bus number (changes on replug).
    pub bus: Option<u8>,
    /// Device address on that bus (changes on replug).
    pub address: Option<u8>,
    /// Physical topology, e.g. `"3-2.4"` (bus 3, hub port 2, port 4). A bare
    /// `"2.4"` matches the same socket chain on any bus. `rr-cli devices`
    /// prints it for every adapter present.
    pub port: Option<String>,
    /// `iSerialNumber`, when the adapter exposes one (bare CH341 parts,
    /// MeshToad included, do not).
    pub serial: Option<String>,
}

impl Default for Usb {
    fn default() -> Self {
        Self {
            vid: Some(0x1A86),
            pid: Some(0x5512),
            bus: None,
            address: None,
            port: None,
            serial: None,
        }
    }
}

/// `backend = "spidev"` transport: `/dev/spidevX.Y` plus gpio-cdev lines.
/// UNTESTED on hardware — see `crates/rr-spidev`.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Spi {
    pub device: String,
    pub gpio_chip: String,
    pub speed_hz: u32,
    /// gpiochip line per radio signal; omit (or `null`) for signals the board
    /// does not wire. `cs` omitted = use the spidev node's own hardware CS.
    pub cs: Option<u32>,
    pub rxen: Option<u32>,
    pub reset: Option<u32>,
    pub busy: Option<u32>,
    pub irq: Option<u32>,
}

impl Default for Spi {
    fn default() -> Self {
        Self {
            device: "/dev/spidev0.0".into(),
            gpio_chip: "/dev/gpiochip0".into(),
            speed_hz: rr_spidev::DEFAULT_SPEED_HZ,
            // No guessed header lines: [radio.spi] must say what is wired.
            cs: None,
            rxen: None,
            reset: None,
            busy: None,
            irq: None,
        }
    }
}

/// `backend = "sim"`: a simulated board on a shared in-process air medium
/// (`rr-sim`). A lab harness, not a runtime option — it exists so the multi-radio
/// fabric can be run end to end on a host with one (or zero) radios. Nothing
/// auto-selects it, `open_radio` prints `SIMULATED` in the banner, and a frame
/// transmitted on it can never be heard by anything but another simulated board.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Sim {
    /// Boards sharing a medium name share air; different names are independent
    /// networks, so tests can run side by side without hearing each other.
    pub medium: String,
    /// Which board on that medium this one is. Two radios naming the same
    /// `(medium, node)` are refused by `validate` — the same mistake as two
    /// radios selecting one USB adapter.
    pub node: usize,
    /// Wall-clock compression: 20.0 makes every airtime twenty times shorter.
    /// It changes how long the wall clock waits, never what is audible or in
    /// which order.
    pub speed: f64,
}

impl Default for Sim {
    fn default() -> Self {
        Self {
            medium: "bench".into(),
            node: 0,
            speed: 1.0,
        }
    }
}

/// CH341 GPIO numbers (MeshToad wiring).
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Pins {
    pub cs: u8,
    pub reset: u8,
    pub busy: u8,
    pub irq: u8,
    pub rxen: u8,
}

impl Default for Pins {
    fn default() -> Self {
        Self {
            cs: 0,
            reset: 2,
            busy: 4,
            irq: 6,
            rxen: 1,
        }
    }
}

fn default_radio_name() -> String {
    "a".into()
}

fn default_backend() -> String {
    "ch341".into()
}

/// One extra radio in the fabric (`[[radios]]`). Deliberately the same fields
/// as `[radio]`: a second board is not a special case, it is another radio,
/// and a `[[radios]]` entry that leaves the selector out would be ambiguous
/// (`validate` says so rather than letting both tasks fight over one adapter).
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RadioDef {
    pub name: String,
    pub backend: String,
    pub usb: Usb,
    pub spi: Spi,
    pub sim: Sim,
    pub pins: Pins,
    pub tx_power_dbm: u8,
    pub sf_bias: i8,
}

impl Default for RadioDef {
    fn default() -> Self {
        Self {
            name: String::new(),
            backend: default_backend(),
            usb: Usb::default(),
            spi: Spi::default(),
            sim: Sim::default(),
            pins: Pins::default(),
            tx_power_dbm: default_power(),
            sf_bias: 0,
        }
    }
}

impl RadioDef {
    /// As the `[radio]` shape the engine and `rr-radio` already speak.
    fn as_radio(&self) -> Radio {
        Radio {
            name: self.name.clone(),
            backend: self.backend.clone(),
            usb: self.usb.clone(),
            spi: self.spi.clone(),
            sim: self.sim.clone(),
            pins: self.pins.clone(),
            tx_power_dbm: self.tx_power_dbm,
            sf_bias: self.sf_bias,
        }
    }
}

/// `[bridge]`: when a frame heard on one radio may be re-transmitted on
/// another. Rules and the reasoning live in [`crate::bridge`]; this is the
/// knob set. Defaults keep Meshtastic shifts on (that pairing is the reason to
/// own two boards) and MeshCore cross-radio forwarding off (a flood router
/// re-sending on a second net is how storms start).
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BridgeConf {
    /// Master switch: false = each radio runs standalone.
    pub enabled: bool,
    pub mt_shift: bool,
    pub mt_repeats: u8,
    pub mt_hop_cost: u8,
    /// Require the egress slot's armed `[channel]` hash to equal the heard
    /// frame's channel byte. Default true: two radios on one net usually mean
    /// the same private channel. Set false to bridge traffic you cannot decrypt
    /// (the public channel, hash `0x08`) — the shift is a verbatim copy either
    /// way, the channel byte travels in the header.
    pub mt_require_channel: bool,
    pub mc_shift: bool,
    pub mc_repeats: u8,
    /// (packet, radio) decision ledger size and TTL.
    pub capacity: usize,
    pub ttl_s: u64,
}

impl Default for BridgeConf {
    fn default() -> Self {
        Self {
            enabled: true,
            mt_shift: true,
            mt_repeats: 0,
            mt_hop_cost: 1,
            mt_require_channel: true,
            mc_shift: false,
            mc_repeats: 0,
            capacity: 4096,
            ttl_s: 120,
        }
    }
}

impl BridgeConf {
    pub fn policy(&self) -> crate::bridge::Policy {
        crate::bridge::Policy {
            mt_shift: self.mt_shift,
            mt_repeats: self.mt_repeats,
            mt_hop_cost: self.mt_hop_cost,
            mt_require_channel: self.mt_require_channel,
            mc_shift: self.mc_shift,
            mc_repeats: self.mc_repeats,
            capacity: self.capacity,
            ttl: Duration::from_secs(self.ttl_s),
        }
    }
}

fn default_power() -> u8 {
    22
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Slot {
    #[serde(default)]
    pub name: String,
    /// "meshtastic" (Phase 1) | "meshcore" (Phase 2).
    pub protocol: String,
    pub freq_hz: u32,
    pub bw_khz: u32,
    pub sf: u8,
    pub cr: u8,
    /// Preamble symbols. Omit it and the default follows the airframe: 16 for
    /// Meshtastic, MeshCore's own rule (32 at SF<=8, else 16) for MeshCore —
    /// RadioLib recomputes the preamble from the SF on every `setParams`, so a
    /// MeshCore slot's preamble belongs to its SF, not to a constant.
    #[serde(default)]
    pub preamble: Option<u16>,
    /// LoRa sync-word register value (0x0740, two bytes): Meshtastic = 0x24B4
    /// (sync byte 0x2B), MeshCore = 0x1424 (byte 0x12). **Omit it and it follows
    /// the slot's protocol** — see [`Slot::sync_word`], because a MeshCore slot
    /// left on Meshtastic's sync word hears *nothing at all*.
    #[serde(default)]
    pub sync_word: Option<u16>,
    /// LDRO policy: "auto" (default), "on", "off". MeshCore/RadioLib uses
    /// auto LDRO: SF11/62.5k has 32.8 ms symbols, so LDRO is ON on air.
    #[serde(default)]
    pub ldro: Option<String>,
    /// RX dwell before switching to the next slot (Phase 2 scan loop).
    ///
    /// Omit it and the default is derived from the slot's own airtime: the
    /// dwell must absorb a full frame of the size we expect plus headroom, or
    /// every frame near the tail of the window is missed (PLAN §3a). See
    /// [`Slot::dwell_ms`] for the calculation.
    #[serde(default)]
    pub dwell_ms: Option<u64>,
    /// Which radio scans this slot: `[radio] name` or a `[[radios]] name`.
    /// Unset means the primary radio, so single-radio configs are unchanged.
    #[serde(default)]
    pub radio: Option<String>,
    /// TX airtime budget for this slot as a % of `[duty] window_s`.
    /// Defaults to `[duty] budget_pct`; the radio-wide total is enforced on
    /// top of it (see `rr_core::airtime::SlotBudgets`).
    #[serde(default)]
    pub duty_pct: Option<u8>,
}

impl Slot {
    /// Effective preamble: as configured, else the airframe's own rule.
    pub fn preamble(&self) -> u16 {
        self.preamble
            .unwrap_or_else(|| match self.protocol.as_str() {
                "meshcore" => meshcore_preamble(self.sf),
                _ => 16,
            })
    }

    /// Effective sync word: as configured, else the airframe's own.
    ///
    /// This is protocol-derived for one blunt reason: an SX1262 running
    /// `packet_handler` mode filters on the sync word, so a MeshCore slot left on
    /// Meshtastic's `0x24B4` reports **no RX-Done at all** — no frames, no CRC
    /// errors, no preamble, complete silence that looks exactly like a dead net.
    /// The bench spent a day concluding "the MeshCore air is quiet" while a peer
    /// was visibly repeating frames, because a MeshCore config omitted this key
    /// (AGENTS fact 30). A MeshCore slot therefore defaults to MeshCore's
    /// `0x1424`; name the value to override it, as always.
    pub fn sync_word(&self) -> u16 {
        self.sync_word.unwrap_or(match self.protocol.as_str() {
            "meshcore" => 0x1424, // RadioLib RADIOLIB_SX126X_SYNC_WORD_PRIVATE 0x12
            _ => 0x24B4,          // Meshtastic firmware sync byte 0x2B
        })
    }

    /// True when this slot is armed with a sync word that cannot receive its own
    /// airframe — the two protocols differ by exactly this one register, so the
    /// mistake is invisible in every other respect.
    pub fn sync_word_is_wrong_for_protocol(&self) -> bool {
        let (sw, mt, mc) = (self.sync_word(), 0x24B4u16, 0x1424u16);
        match self.protocol.as_str() {
            "meshcore" => sw == mt,
            "meshtastic" => sw == mc,
            _ => false,
        }
    }

    /// Effective LDRO for this slot: explicit setting, else auto
    /// (RadioLib/MeshCore enables LDRO automatically when symbols ≥16 ms).
    pub fn ldro(&self) -> Option<bool> {
        match self.ldro.as_deref() {
            Some("on") => Some(true),
            Some("off") => Some(false),
            Some("auto") | None => None,
            Some(other) => {
                eprintln!("slot {:?}: unknown ldro {other:?} (auto|on|off)", self.name);
                None
            }
        }
    }

    /// Effective dwell, in milliseconds: the configured value, else the
    /// family-aware default ([`dwell_default_ms`]).
    pub fn dwell_ms(&self) -> u64 {
        if let Some(ms) = self.dwell_ms {
            return ms;
        }
        let ldro = self
            .ldro()
            .unwrap_or(symbol_us(self.sf, self.bw_khz) >= 16_000);
        dwell_default_ms(self.sf, self.bw_khz, self.cr, self.preamble(), ldro)
    }

    /// Expected airtime in milliseconds for [`DWELL_FRAME_BYTES`] bytes, with
    /// the slot's own LDRO policy — the number the dwell is built around.
    pub fn frame_airtime_ms(&self, payload_bytes: usize) -> u64 {
        let ldro = self
            .ldro()
            .unwrap_or(symbol_us(self.sf, self.bw_khz) >= 16_000);
        let ms = rr_core::airtime::airtime_ms(
            payload_bytes,
            &rr_core::airtime::AirtimeParams {
                sf: self.sf,
                bw_khz: self.bw_khz,
                cr: self.cr,
                preamble: self.preamble(),
                crc: true,
                ldro,
                explicit_header: true,
            },
        );
        ms as u64
    }
}

/// Symbol time in microseconds for a slot's SF/BW — the same formula as
/// `rr_sx1262::LoRaParams::symbol_us`, kept here so the dwell policy and the
/// TX path agree on the LDRO threshold without dragging a LoRaParams type into
/// the config layer.
pub fn symbol_us(sf: u8, bw_khz: u32) -> u64 {
    (1_000_000u64 << sf) / (bw_khz as u64 * 1000)
}

/// The payload size the dwell policy assumes — 128 bytes. Real Meshtastic
/// payloads cap out well below that; MeshCore group texts and adverts sit
/// under half of it. Choosing the *largest realistic* frame is what keeps a
/// frame starting at the head of the dwell out of the tail of the window.
pub(crate) const DWELL_FRAME_BYTES: usize = 128;

/// The dwell before switching to the next slot, for a slot whose airtime
/// is computed from its own settings: the airtime of a
/// [`DWELL_FRAME_BYTES`] frame plus headroom, floored so a slot that is fast
/// enough still gets a sensible window. This is deliberately not a fixed
/// number — SF11/250 takes ~2.0 s to demodulate 128 B while SF7/62.5k takes
/// ~0.8 s, and a flat dwell would make one family blind.
pub fn dwell_default_ms(sf: u8, bw_khz: u32, cr: u8, preamble: u16, ldro_on: bool) -> u64 {
    let ms = rr_core::airtime::airtime_ms(
        DWELL_FRAME_BYTES,
        &rr_core::airtime::AirtimeParams {
            sf,
            bw_khz,
            cr,
            preamble,
            crc: true,
            ldro: ldro_on,
            explicit_header: true,
        },
    );
    (ms as u64).saturating_add(250).max(500)
}

/// MeshCore's `RadioLibWrappers.h`: `preambleLengthForSF(sf) { return sf <= 8
/// ? 32 : 16; }`, applied by `setParams()` on every SF change. The rule lives in
/// [`rr_meshcore::preamble_for_sf`] because the MeshCore presets table has to
/// state the same consequence — this is the derivation those presets leave
/// unstated on purpose.
pub fn meshcore_preamble(sf: u8) -> u16 {
    rr_meshcore::preamble_for_sf(sf)
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Duty {
    pub window_s: u64,
    pub budget_pct: u8,
}

impl Default for Duty {
    fn default() -> Self {
        Self {
            window_s: 3600,
            budget_pct: 30,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Relay {
    /// Device role for Meshtastic rebroadcasts: `client` (default), `router`
    /// or `router_late`. Governs the rebroadcast window (early vs late), the
    /// dupe handling, and — for `router_late` — the late-window clamp.
    pub role: String,
    /// Pin the Meshtastic relay delay to a fixed number of milliseconds.
    /// `None` (the default) derives the delay from the role model (firmware's
    /// slot-time × CW math — see `rr-meshtastic::role`). A fixed value is
    /// kept as an escape hatch for lab configs; it also pins the
    /// bridge-shift delay.
    pub backoff_ms: Option<u64>,
    pub seen_ttl_s: u64,
    pub seen_capacity: usize,
    /// RX re-arm timeout; USB IRQ polling makes long continuous RX risky.
    pub rx_timeout_s: u64,
    /// Multi-slot receive mechanism: `"dwell"` (default) time-slices
    /// continuous RX across the plan; `"cad"` makes one CAD probe per visit
    /// and only arms RX on a detection — yayrf's scanner shape. The CAD
    /// planner sizes symbols per slot so the cycle fits the shortest
    /// preamble (`crate::cad`, AGENTS fact 35).
    pub scan: String,
    /// Listen-before-talk on the transmit path (yayrf's `TxScheduler`): one
    /// CAD probe on the egress slot before a queued transmit. Busy defers the
    /// item by `rand(1..4) * 120 ms` and requeues it; a channel that stays
    /// busy for `lbt_force_ms` is transmitted anyway (`TxForce`). Off by
    /// default so an existing deployment's air behaviour does not change;
    /// turn it on to match yayrf's relay scheduler.
    pub lbt: bool,
    /// Continuous-busy ceiling before LBT forces the transmit, milliseconds
    /// (yayrf `CAD_FAIL_MAX_MS = 4000`). Lab configs shorten it to test the
    /// force path without waiting four seconds.
    pub lbt_force_ms: u64,
    pub queue_depth: usize,
}

impl Default for Relay {
    fn default() -> Self {
        Self {
            role: "client".into(),
            backoff_ms: None,
            seen_ttl_s: 600,
            seen_capacity: 160,
            rx_timeout_s: 10,
            scan: "dwell".into(),
            lbt: false,
            lbt_force_ms: 4000,
            queue_depth: 16,
        }
    }
}

impl Duty {
    pub fn budget(&self) -> (Duration, u8) {
        (Duration::from_secs(self.window_s), self.budget_pct)
    }
}

impl Config {
    /// Board bring-up parameters for `rr-radio` (verified sequence lives
    /// there, not here).
    /// SlotSpec for any configured slot (primary slot = scan_plan()[0]).
    pub fn slot_spec(s: &Slot) -> rr_radio::SlotSpec {
        rr_radio::SlotSpec {
            freq_hz: s.freq_hz,
            bw_khz: s.bw_khz,
            sf: s.sf,
            cr: s.cr,
            preamble: s.preamble(),
            sync_word: s.sync_word(),
            ldro: s.ldro(),
        }
    }

    /// RadioSpec for any configured slot (primary slot = scan_plan()[0]).
    pub fn slot_radio_spec(&self, s: &Slot) -> rr_radio::RadioSpec {
        rr_radio::RadioSpec {
            backend: self.backend(),
            pins: rr_radio::Pins {
                cs: self.radio.pins.cs,
                reset: self.radio.pins.reset,
                busy: self.radio.pins.busy,
                irq: self.radio.pins.irq,
                rxen: self.radio.pins.rxen,
            },
            tx_power_dbm: self.radio.tx_power_dbm,
            sf_bias: self.radio.sf_bias,
            slot: Self::slot_spec(s),
        }
    }

    /// Transport selector for `[radio]`.
    pub fn backend(&self) -> rr_radio::Backend {
        if self.radio.backend == "spidev" {
            return rr_radio::Backend::Spi(self.backend_spi());
        }
        if self.radio.backend == "sim" {
            return rr_radio::Backend::Sim(self.backend_sim());
        }
        rr_radio::Backend::Ch341(rr_radio::UsbMatch {
            vid: self.radio.usb.vid,
            pid: self.radio.usb.pid,
            bus: self.radio.usb.bus,
            address: self.radio.usb.address,
            port: self.radio.usb.port.clone(),
            serial: self.radio.usb.serial.clone(),
        })
    }

    /// `[radio.spi]` as the transport crate's config (used by `backend()` and
    /// by `validate()`, which needs to ask it what is unwired).
    fn backend_spi(&self) -> rr_spidev::SpiConfig {
        use std::collections::BTreeMap;
        let sp = &self.radio.spi;
        let mut pins = BTreeMap::new();
        pins.insert(0u8, sp.cs); // radio CS: None = spidev node's own CS
        pins.insert(1u8, sp.rxen);
        pins.insert(2u8, sp.reset);
        pins.insert(4u8, sp.busy);
        pins.insert(6u8, sp.irq);
        rr_spidev::SpiConfig {
            spidev: sp.device.clone().into(),
            gpio_chip: sp.gpio_chip.clone().into(),
            speed_hz: sp.speed_hz,
            pins,
        }
    }

    /// `[radio.sim]` as the harness crate's config.
    fn backend_sim(&self) -> rr_sim::SimConfig {
        let sim = &self.radio.sim;
        rr_sim::SimConfig {
            medium: sim.medium.clone(),
            node: sim.node,
            speed: sim.speed,
            ..Default::default()
        }
    }

    /// Primary slot's RadioSpec (same as `slot_radio_spec(scan_plan()[0])`).
    pub fn radio_spec(&self) -> rr_radio::RadioSpec {
        self.slot_radio_spec(&self.slot)
    }

    pub fn node_id(&self) -> Option<u32> {
        self.device.node_id.as_deref().map(|s| {
            u32::from_str_radix(
                s.trim().trim_start_matches("0x").trim_start_matches("X"),
                16,
            )
            .unwrap_or(0)
        })
    }

    /// Effective scan order: primary `[slot]` first, then `[[slots]]`.
    pub fn scan_plan(&self) -> Vec<&Slot> {
        std::iter::once(&self.slot)
            .chain(self.slots.iter())
            .collect()
    }

    /// TX duty percentage for one slot (`[duty] budget_pct` unless the slot
    /// overrides it with its own `duty_pct`).
    pub fn duty_pct_for(&self, s: &Slot) -> u8 {
        s.duty_pct.unwrap_or(self.duty.budget_pct)
    }

    /// Every radio in the fabric, primary `[radio] first. A single-radio
    /// config yields exactly one entry, so callers handle both shapes the
    /// same way.
    pub fn radios(&self) -> Vec<RadioDef> {
        let primary = RadioDef {
            name: self.radio.name.clone(),
            backend: self.radio.backend.clone(),
            usb: self.radio.usb.clone(),
            spi: self.radio.spi.clone(),
            sim: self.radio.sim.clone(),
            pins: self.radio.pins.clone(),
            tx_power_dbm: self.radio.tx_power_dbm,
            sf_bias: self.radio.sf_bias,
        };
        std::iter::once(primary)
            .chain(self.radios.iter().cloned())
            .collect()
    }

    /// Which radio scans a slot (unset means the primary `[radio]`).
    pub fn radio_of<'a>(&'a self, s: &'a Slot) -> &'a str {
        s.radio.as_deref().unwrap_or(&self.radio.name)
    }

    /// The slots one radio scans, in declaration order (`[slot]` first).
    pub fn slots_for(&self, radio: &str) -> Vec<&Slot> {
        self.scan_plan()
            .into_iter()
            .filter(|s| self.radio_of(s) == radio)
            .collect()
    }

    /// More than one radio fitted, i.e. the bridge has anything to do.
    pub fn is_fabric(&self) -> bool {
        !self.radios.is_empty()
    }

    /// Where a [`Self::scan_plan`] index lives: `(radio index, that radio's own
    /// slot index)`. The fabric's tasks and its egress table are both keyed by
    /// the per-radio pair, so anything holding a global slot index (the replay
    /// harness, which walks one flat script) needs this to ask the bridge a
    /// question the radio tasks ask naturally.
    pub fn radio_slot_of(&self, global: usize) -> Option<(usize, usize)> {
        let s = *self.scan_plan().get(global)?;
        let radio = self
            .radios()
            .iter()
            .position(|r| self.radio_of(s) == r.name)?;
        let local = self
            .slots_for(self.radio_of(s))
            .iter()
            .position(|x| std::ptr::eq(*x, s))?;
        Some((radio, local))
    }

    /// One owned [`Config`] per radio: the same tuning, but describing only
    /// that radio and the slots it scans. This is how the fabric runs N radios
    /// through the *single-radio* engine that is already proven on the bench —
    /// and why each derived config takes its own companion-socket port
    /// (`[server] port + n`) and its own state file (`name-<radio>.json`):
    /// two engines cannot share either.
    pub fn per_radio(&self) -> Vec<Config> {
        self.radios()
            .iter()
            .enumerate()
            .filter_map(|(i, r)| {
                let plan = self.slots_for(&r.name);
                if plan.is_empty() {
                    return None;
                }
                let mut c = self.clone();
                c.radio = r.as_radio();
                // `[[radios]]` must not survive: a per-radio config is one
                // radio, and would otherwise spawn a fabric inside the fabric.
                c.radios.clear();
                c.slot = (*plan[0]).clone();
                c.slots = plan[1..].iter().map(|s| (*s).clone()).collect();
                if let Some(p) = c.server.port {
                    c.server.port = Some(p + i as u16);
                }
                // Same rule for the HTTP API: one listener per radio, so
                // `ctl`/curl can tell the radios apart instead of racing them.
                if let Some(l) = c.web.offset_listen(i as u16) {
                    c.web.listen = Some(l);
                }
                if let Some(p) = &c.state.path {
                    let stem = match p.rfind('.') {
                        Some(k) if k > p.rfind('/').unwrap_or(0) => Some(k),
                        _ => None,
                    };
                    c.state.path = Some(match stem {
                        Some(k) => format!("{}-{}{}", &p[..k], r.name, &p[k..]),
                        None => format!("{p}-{}", r.name),
                    });
                }
                Some(c)
            })
            .collect()
    }

    /// Transport fingerprint of a radio, for the "two radios, one adapter"
    /// check in [`Config::validate`].
    fn transport_key(r: &RadioDef) -> String {
        if r.backend == "sim" {
            // A simulated board is a transport too: two radios on one node would
            // share chip state and neither would behave like its config.
            return format!("sim medium {:?} node {}", r.sim.medium, r.sim.node);
        }
        if r.backend == "spidev" {
            format!("spidev {} {}", r.spi.device, r.spi.gpio_chip)
        } else {
            let u = &r.usb;
            let pinned = u.port.is_some() || u.serial.is_some() || u.bus.is_some();
            format!(
                "ch341 port={:?} serial={:?} bus={:?} addr={:?}{}",
                u.port,
                u.serial,
                u.bus,
                u.address,
                if pinned { "" } else { " unpinned" }
            )
        }
    }

    /// Scan-plan indices `[mc_relay]` may forward a flood heard on `ingress`
    /// to: every other MeshCore slot, plus `ingress` itself when
    /// [`McRelay::same_slot`] is set. With one MeshCore slot and `same_slot`
    /// off this is empty, which is the honest answer — a forward has to go
    /// somewhere, and there is nowhere but the air it came from.
    ///
    /// Slots on the *same frequency but a different PHY* are never egress: an
    /// SX1262 demodulates exactly one SF/BW/CR/sync at a time, so a copy put out
    /// at the spreading factor nobody is listening at is not a second chance to
    /// be heard, it is airtime thrown away (the shape a one-radio multi-preset
    /// scan falls into by accident). A different frequency is a different air,
    /// which is precisely what scanning two presets is for.
    pub fn mc_egress_slots(&self, ingress: usize) -> Vec<usize> {
        let plan = self.scan_plan();
        // A Meshtastic digipeat always leaves by the slot it came in on; a
        // MeshCore forward is a *different* frame (our hash appended), so it
        // only gets the ingress slot back when the operator asked for it.
        let same =
            self.mc_relay.same_slot && plan.get(ingress).is_some_and(|s| s.protocol == "meshcore");
        let mut out = if same { vec![ingress] } else { Vec::new() };
        let src = match plan.get(ingress) {
            Some(s) => *s,
            None => return out,
        };
        out.extend(
            plan.iter()
                .enumerate()
                .filter(|(i, s)| {
                    *i != ingress && s.protocol == "meshcore" && !same_freq_other_phy(src, s)
                })
                .map(|(i, _)| i),
        );
        out
    }
}

/// Same frequency, incompatible PHY: nothing on that air could decode us.
fn same_freq_other_phy(a: &Slot, b: &Slot) -> bool {
    a.freq_hz == b.freq_hz
        && (a.sf != b.sf || a.bw_khz != b.bw_khz || a.cr != b.cr || a.sync_word() != b.sync_word())
}

pub fn load(path: &std::path::Path) -> anyhow::Result<Config> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| anyhow::anyhow!("reading {}: {e}", path.display()))?;
    let mut cfg: Config = toml::from_str(&text)?;
    cfg.source = Some(path.display().to_string());
    cfg.validate()?;
    Ok(cfg)
}

impl Config {
    /// Cross-field checks a plain deserialise cannot express.
    pub fn validate(&self) -> anyhow::Result<()> {
        match self.radio.backend.as_str() {
            // ch341 is the only backend ever run on hardware; spidev compiles
            // and is selectable but has never clocked a byte here; sim is the
            // lab harness and says so in the run banner.
            "ch341" | "spidev" | "sim" => {}
            other => anyhow::bail!("backend {other:?} unknown (ch341 | spidev | sim)"),
        }
        if self.radio.backend == "sim" && self.radio.sim.medium.trim().is_empty() {
            anyhow::bail!(
                "[radio.sim] medium is empty: simulated boards are grouped by medium \
                 name, and an unnamed one cannot tell whose air it is sharing"
            );
        }
        if self.radio.backend == "spidev" {
            let missing = self.backend_spi().missing_required();
            if !missing.is_empty() {
                anyhow::bail!(
                    "[radio.spi]: {} line(s) not set — BUSY/IRQ reads cannot be \
                     faked, so nothing is guessed. Set them from your hat's \
                     pinout (cs and rxen stay optional; omit cs to use the \
                     spidev node's own hardware CS)",
                    missing.join(", ")
                );
            }
        }
        match self.relay.scan.as_str() {
            "dwell" | "cad" => {}
            other => anyhow::bail!(
                "[relay] scan {other:?} unknown — want dwell (time-sliced RX) | \
                 cad (probe each visit, arm RX on detection)"
            ),
        }
        if self.relay.lbt && self.relay.lbt_force_ms == 0 {
            anyhow::bail!(
                "[relay] lbt_force_ms must be > 0 (seconds of continuous busy before the \
                 transmit is forced; yayrf uses 4000)"
            );
        }
        if let Some(listen) = &self.web.listen {
            let port = self.web.port().ok_or_else(|| {
                anyhow::anyhow!("[web] listen {listen:?} is not host:port (try \"127.0.0.1:8080\")")
            })?;
            if self.web.live_capacity == 0 {
                anyhow::bail!("[web] live_capacity must be > 0 (0 drops every live event)");
            }
            // The API serves the config (redacted) and can ask for a transmit,
            // so a bind that leaves the machine has to be authenticated. A
            // hostname we cannot resolve here is treated as non-loopback: the
            // safe reading of "I don't know where that points".
            let loopback = self.web.binds_loopback();
            let authed = self
                .web
                .token
                .as_deref()
                .is_some_and(|t| !t.trim().is_empty())
                || self.web.token_env.is_some();
            if !loopback && !authed {
                anyhow::bail!(
                    "[web] listen {listen:?} is not a loopback address and no token is set: \
                     the API reads the config and can request a transmit. Set [web] token (or \
                     token_env), or bind 127.0.0.1:{port} and put a TLS reverse proxy in front."
                );
            }
            // `key_edits` only means anything with a listener, and `"any"` is
            // the wider promise: keys over a network. It still needs the token
            // for the same reason the rest of the API does — a bind is not a
            // credential — and a typo here must not fall back to a *wider*
            // reading than the operator asked for.
            match self.web.key_edits.trim().to_ascii_lowercase().as_str() {
                "loopback" => {}
                "any" if authed => {}
                "any" => anyhow::bail!(
                    "[web] key_edits = \"any\" accepts channel keys from network peers and \
                     has no token set. Give the API a token ([web] token / token_env) or \
                     leave key_edits = \"loopback\"."
                ),
                other => anyhow::bail!(
                    "[web] key_edits = {other:?} unknown — want \"loopback\" (the default: \
                     key writes only from a loopback peer) | \"any\" (also network peers; \
                     token required)"
                ),
            }
            if self.radios.len() > 1 && self.web.offset_listen(1).is_none() {
                anyhow::bail!(
                    "[web] listen {listen:?} has no numeric port to offset, and this config \
                     has {} radios — each radio serves its own API (listen = \
                     \"127.0.0.1:{port}\")",
                    self.radios.len()
                );
            }
        }
        if rr_meshtastic::role::Role::parse(&self.relay.role).is_none() {
            anyhow::bail!(
                "[relay] role {:?} unrecognised — want client | router | router_late",
                self.relay.role
            );
        }
        for s in self.scan_plan() {
            match s.protocol.as_str() {
                "meshtastic" | "meshcore" => {}
                other => anyhow::bail!("slot {:?}: unknown protocol {other:?}", s.name),
            }
            // The one mistake that makes a slot deaf without any symptom but
            // silence: the SX1262 filters RX on the sync word, so a MeshCore slot
            // on Meshtastic's 0x24B4 (or the reverse) reports no RX-Done, no CRC
            // error and no preamble — and the operator concludes the net is quiet
            // while a peer is visibly repeating frames. `Slot::sync_word` now
            // derives it per protocol, so reaching here means it was written by
            // hand; there is no configuration in which it can receive anything.
            if s.sync_word_is_wrong_for_protocol() {
                anyhow::bail!(
                    "slot {:?} (protocol {:?}) is armed with sync_word {:#06X}, which cannot \
                     receive its own airframe — MeshCore transmits 0x1424 and Meshtastic \
                     0x24B4, and the receiver drops everything else in silence. Remove the \
                     key to take the default for the protocol",
                    s.name,
                    s.protocol,
                    s.sync_word()
                );
            }
        }
        if self.mc_relay.enabled && self.mc_relay.parsed_path_hash().is_none() {
            if self.mc_relay.path_hash_is_auto() {
                anyhow::ensure!(
                    self.mc_advertise.enabled,
                    "[mc_relay] path_hash = \"auto\" takes our flood-path hash from the \
                     [mc_advertise] identity (its public-key prefix, i.e. our node id, \
                     which is what a MeshCore repeater actually stamps), but \
                     [mc_advertise] is disabled — enable it, or name the bytes explicitly"
                );
            } else {
                anyhow::bail!(
                    "[mc_relay] enabled but path_hash is unset or malformed (want \
                     \"auto\", or hex like \"0x7D1B09\"): a forwarded MeshCore copy must \
                     carry our flood-path hash — a copy without it reads as a fresh \
                     zero-hop flood to every other repeater, which is exactly the storm \
                     this section exists to avoid"
                );
            }
        }
        if self.mc_advertise.enabled {
            self.mc_advertise.advertised_name()?;
            if !matches!(
                self.mc_advertise.adv_type.to_ascii_lowercase().as_str(),
                "repeater" | "chat"
            ) {
                anyhow::bail!(
                    "[mc_advertise] type {:?} is not \"repeater\" or \"chat\"",
                    self.mc_advertise.adv_type
                );
            }
            // One advert is ~120 B; at SF7/62.5k that is ~0.76 s of airtime, so a
            // minute is already the aggressive end and anything below it reads as
            // a misconfigured key rather than an intent.
            if self.mc_advertise.interval_s < 60 {
                anyhow::bail!(
                    "[mc_advertise] interval_s must be >= 60 (got {})",
                    self.mc_advertise.interval_s
                );
            }
            let mc_slots: Vec<&str> = self
                .scan_plan()
                .iter()
                .filter(|s| s.protocol == "meshcore")
                .map(|s| s.name.as_str())
                .collect();
            if mc_slots.is_empty() {
                anyhow::bail!(
                    "[mc_advertise] enabled but no slot has protocol = \"meshcore\": an \
                     advert is MeshCore air and there would be nothing to send it on"
                );
            }
            if let Some(want) = &self.mc_advertise.slot {
                if !mc_slots.contains(&want.as_str()) {
                    anyhow::bail!(
                        "[mc_advertise] slot {want:?} is not a MeshCore slot in the plan \
                         (known: {})",
                        mc_slots.join(", ")
                    );
                }
            }
            if !self.radios.is_empty() && self.mc_advertise.slot.is_none() {
                anyhow::bail!(
                    "[mc_advertise] in a [[radios]] fabric must name `slot`: with every \
                     radio defaulting to its own first MeshCore slot, one identity would \
                     be advertised once per radio, which is a self-inflicted duplicate"
                );
            }
        }
        let radios = self.radios();
        let names: Vec<&str> = radios.iter().map(|r| r.name.as_str()).collect();
        for (i, n) in names.iter().enumerate() {
            if n.trim().is_empty() {
                anyhow::bail!("[[radios]] entry {} has no name", i + 1);
            }
            if names[..i].contains(n) {
                anyhow::bail!("two radios named {n:?}: slot `radio = ` could not choose");
            }
        }
        for s in self.scan_plan() {
            if let Some(r) = &s.radio {
                if !names.contains(&r.as_str()) {
                    anyhow::bail!(
                        "slot {:?}: radio {r:?} is not defined (known: {}) — set [radio] \
                         name or add a [[radios]] entry",
                        s.name,
                        names.join(", ")
                    );
                }
            }
        }
        if self.is_fabric() {
            // A radio with nothing to scan would just sit there; a radio with
            // the same transport as another would make both tasks fail to
            // claim, which is far harder to read from the logs.
            let mut keys = Vec::new();
            for r in &radios {
                let n = self.slots_for(&r.name).len();
                if n == 0 {
                    anyhow::bail!(
                        "radio {:?} scans no slot — give a [[slots]] entry radio = {:?} \
                         (or drop the radio)",
                        r.name,
                        r.name
                    );
                }
                let key = Self::transport_key(r);
                if let Some(prev) = keys.iter().position(|k: &String| k == &key) {
                    anyhow::bail!(
                        "radios {:?} and {:?} select the same transport ({key}) — one \
                         process cannot claim an adapter twice. `rr-cli devices` prints \
                         each adapter's USB port; pin them apart with [radios.usb] port",
                        radios[prev].name,
                        r.name
                    );
                }
                keys.push(key);
            }
            if self.bridge.enabled && !self.bridge.mt_shift && !self.bridge.mc_shift {
                anyhow::bail!(
                    "[bridge] enabled but mt_shift and mc_shift are both off — nothing \
                     could ever cross radios; set enabled = false to run standalone"
                );
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = r#"
[radio]
backend = "ch341"
[slot]
name = "longfast"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5
"#;

    fn parse(extra: &str) -> Config {
        let text = format!("{BASE}{extra}");
        let cfg: Config = toml::from_str(&text).expect("parses");
        cfg.validate().expect("validates");
        cfg
    }

    #[test]
    fn mc_relay_needs_a_path_hash() {
        // A forwarded MeshCore copy without our hash in the path is a storm
        // generator, so enabling the forwarder without a hash is a config error.
        let err = {
            let cfg: Config = toml::from_str(
                r#"
[radio]
backend = "ch341"
[slot]
name = "mc-a"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5
[mc_relay]
enabled = true
"#,
            )
            .expect("parses");
            cfg.validate().unwrap_err()
        };
        assert!(err.to_string().contains("path_hash"), "{err}");
        let cfg = parse(
            r#"
[mc_relay]
enabled = true
path_hash = "0xa7c3f1"
"#,
        );
        assert_eq!(cfg.mc_relay.parsed_path_hash(), Some([0xA7, 0xC3, 0xF1]));
        // Still off by default.
        assert!(!parse("").mc_relay.enabled);
    }

    /// When a forward goes on air is a repeater-timing question, not a latency
    /// preference: MeshCore repeaters share half-duplex air and space their copies
    /// on a half-airtime grid (`Mesh::getRetransmitDelay`).
    #[test]
    fn mc_forward_delay_is_fixed_or_an_upstream_contention_slot() {
        let airtime = Duration::from_millis(388);
        // With no pin, the engine passes 200 ms — the fallback the MeshCore
        // path has always had; see [`Relay::backoff_ms`] for why this is a
        // constant rather than the role model.
        assert_eq!(
            McRelay::default().forward_delay(airtime, 200),
            Duration::from_millis(200)
        );
        // A stated delay wins over the backoff.
        let fixed = McRelay {
            forward_delay_ms: Some(1500),
            ..Default::default()
        };
        assert_eq!(
            fixed.forward_delay(airtime, 200),
            Duration::from_millis(1500)
        );

        // `contention` reproduces `nextInt(0, 5) * (est_airtime * 52 / 50 / 2)`:
        // five slots, each a multiple of half the airtime.
        let rl = McRelay {
            contention: true,
            ..Default::default()
        };
        let base = airtime * 52 / 100;
        let mut slots = Vec::new();
        for _ in 0..400 {
            let d = rl.forward_delay(airtime, 200);
            assert!(
                (0..5).any(|k| d == base * k),
                "{d:?} is off the half-airtime grid (base {base:?})"
            );
            if !slots.contains(&d) {
                slots.push(d);
            }
        }
        // A "window" that always answered the same slot would not be one.
        assert!(slots.len() >= 4, "only {slots:?} ever drawn");
    }

    /// A `[mc_relay]` block asking for the identity rather than naming bytes, on
    /// the bench's single MeshCore slot.
    fn relay_with_auto(identity: &str) -> Config {
        toml::from_str(&format!(
            r#"
[radio]
backend = "ch341"
[slot]
name = "meshcore-us"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5
[mc_relay]
enabled = true
same_slot = true
path_hash = "auto"
{identity}"#
        ))
        .expect("parses")
    }

    /// The one wrong key that leaves a slot *completely* deaf.
    const MC_NO_SYNC: &str = r#"
[radio]
backend = "ch341"
[slot]
name = "meshcore-us"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5
"#;

    #[test]
    fn a_meshcore_slot_defaults_to_the_meshcore_sync_word() {
        // The bug: `sync_word` defaulted to Meshtastic's 0x24B4 whatever the
        // protocol, so a MeshCore slot that did not name the key was armed with a
        // sync word it could never match. The SX1262 filters RX on it, so the
        // symptom was *nothing*: rx=0, crc=0, no preamble — indistinguishable
        // from a quiet net, and the bench drew exactly that wrong conclusion
        // while a peer was demonstrably repeating frames (AGENTS fact 30).
        let cfg: Config = toml::from_str(MC_NO_SYNC).expect("parses");
        cfg.validate()
            .expect("a MeshCore slot with no sync_word is valid");
        assert_eq!(
            cfg.slot.sync_word(),
            0x1424,
            "0x1424 = RadioLib SYNC_WORD_PRIVATE, what MeshCore transmits"
        );
        assert_eq!(
            cfg.slot_radio_spec(cfg.scan_plan()[0]).slot.sync_word,
            0x1424,
            "and that is the value that reaches the radio"
        );
        assert!(!cfg.slot.sync_word_is_wrong_for_protocol());

        // Meshtastic keeps its own default, unchanged.
        assert_eq!(parse("").slot.sync_word(), 0x24B4);
        assert_eq!(
            parse("").slot_radio_spec(&parse("").slot).slot.sync_word,
            0x24B4
        );

        // Naming it still wins, in either spelling.
        let explicit: Config =
            toml::from_str(&format!("{MC_NO_SYNC}sync_word = 0x24B4\n")).expect("parses");
        assert_eq!(explicit.slot.sync_word, Some(0x24B4));
    }

    #[test]
    fn a_sync_word_that_cannot_hear_its_own_airframe_is_refused() {
        // There is no configuration in which this receives anything, and the
        // failure it produces is silence — so arm it and be told, rather than
        // spend a day trusting a dead slot.
        let bad: Config = toml::from_str(&format!("{MC_NO_SYNC}sync_word = 0x24B4\n")).unwrap();
        assert!(bad.slot.sync_word_is_wrong_for_protocol());
        let err = bad.validate().unwrap_err().to_string();
        assert!(err.contains("sync_word"), "{err}");
        assert!(err.contains("0x24B4"), "{err}");

        // And the reverse: a Meshtastic slot on MeshCore's word.
        let rev: Config = toml::from_str(
            r#"
[radio]
backend = "ch341"
[slot]
name = "longfast"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5
sync_word = 0x1424
"#,
        )
        .unwrap();
        assert!(rev.slot.sync_word_is_wrong_for_protocol());
        assert!(rev
            .validate()
            .unwrap_err()
            .to_string()
            .contains("sync_word"));
    }

    #[test]
    fn auto_path_hash_is_the_identity_and_needs_one() {
        // "auto" means our public-key prefix (what a repeater actually stamps),
        // so it can only resolve when an identity exists: [mc_advertise] on.
        let err = relay_with_auto("").validate().unwrap_err().to_string();
        assert!(
            err.contains("[mc_advertise]"),
            "should say where the hash comes from: {err}"
        );

        let cfg = relay_with_auto("[mc_advertise]\nenabled = true\nname = \"bench\"\n");
        cfg.validate().expect("auto + an identity validates");
        assert!(cfg.mc_relay.path_hash_is_auto());
        assert_eq!(
            cfg.mc_relay.parsed_path_hash(),
            None,
            "\"auto\" is a request, not bytes"
        );

        for alias in ["identity", "node_id", "AUTO", "Auto"] {
            let mut cfg = relay_with_auto("");
            cfg.mc_relay.path_hash = Some(alias.into());
            assert!(cfg.mc_relay.path_hash_is_auto(), "{alias} is auto too");
            assert_eq!(cfg.mc_relay.parsed_path_hash(), None);
        }

        // Hex is not auto, and a typo is still an error rather than a silent
        // anonymous forward.
        let mut cfg = relay_with_auto("");
        cfg.mc_relay.path_hash = Some("0x7d1b09".into());
        assert!(!cfg.mc_relay.path_hash_is_auto());
        assert_eq!(cfg.mc_relay.parsed_path_hash(), Some([0x7D, 0x1B, 0x09]));
        cfg.mc_relay.path_hash = Some("bench".into());
        assert!(cfg.validate().is_err(), "neither hex nor auto");
    }

    #[test]
    fn same_slot_is_the_single_radio_meshcore_repeater_shape() {
        // Every real MeshCore repeater is a single-radio device that floods back
        // out the air it heard, so refusing the ingress slot outright means this
        // bench cannot forward MeshCore at all on one MeshCore air.
        const MC_ONE: &str = r#"
[radio]
backend = "ch341"
[slot]
name = "meshcore-us"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5
[mc_relay]
enabled = true
path_hash = "0xa7c3f1"
"#;
        let load = |text: &str| {
            let cfg: Config = toml::from_str(text).expect("parses");
            cfg.validate().expect("validates");
            cfg
        };
        let one = load(MC_ONE);
        assert_eq!(
            one.mc_egress_slots(0),
            Vec::<usize>::new(),
            "one MeshCore air has nowhere to forward by default"
        );
        // `MC_ONE` ends inside `[mc_relay]`, so this lands in that table.
        let one = load(&format!("{MC_ONE}same_slot = true\n"));
        assert_eq!(
            one.mc_egress_slots(0),
            vec![0],
            "same_slot hands the repeater its own air back"
        );

        // With a second MeshCore air the other slot is the target either way,
        // and a Meshtastic ingress never gets itself back.
        const MC_TWO: &str = r#"
[[slots]]
name = "mc-a"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5
[[slots]]
name = "mc-b"
protocol = "meshcore"
freq_hz = 911_000_000
bw_khz = 62
sf = 7
cr = 5
[mc_relay]
enabled = true
path_hash = "0xa7c3f1"
"#;
        assert_eq!(parse(MC_TWO).mc_egress_slots(1), vec![2]);
        assert_eq!(
            parse(MC_TWO).mc_egress_slots(0),
            vec![1, 2],
            "BASE's slot is Meshtastic, so it is never its own MeshCore egress"
        );
        let both = parse(&format!("{MC_TWO}same_slot = true\n"));
        assert_eq!(both.mc_egress_slots(1), vec![1, 2]);
        assert_eq!(
            both.mc_egress_slots(0),
            vec![1, 2],
            "same_slot only ever re-adds a MeshCore ingress"
        );
    }

    #[test]
    fn a_same_frequency_slot_of_another_sf_is_never_an_egress() {
        // The one-radio multi-preset scan: 910.525 at SF7 *and* at SF11, because
        // MeshCore's SF is a user setting this net has changed before (fact 16).
        // Such a plan must forward on the air it heard — the other slot is the
        // same frequency demodulated differently, so a copy there is received by
        // nobody and only burns the duty budget.
        const MC_SF_SCAN: &str = r#"
[[slots]]
name = "mc-910-sf7"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5
[[slots]]
name = "mc-910-sf11"
protocol = "meshcore"
freq_hz = 910_525_000
bw_khz = 62
sf = 11
cr = 5
[mc_relay]
enabled = true
path_hash = "0xa7c3f1"
"#;
        // BASE's Meshtastic slot is index 0, so these two are 1 and 2.
        let off = parse(MC_SF_SCAN);
        assert_eq!(
            off.mc_egress_slots(1),
            Vec::<usize>::new(),
            "SF11 on the same frequency cannot carry an SF7 frame"
        );
        assert_eq!(off.mc_egress_slots(2), Vec::<usize>::new());
        // A Meshtastic ingress may still be MeshCore's egress: different air.
        assert_eq!(off.mc_egress_slots(0), vec![1, 2]);

        let on = parse(&format!("{MC_SF_SCAN}same_slot = true\n"));
        assert_eq!(
            on.mc_egress_slots(1),
            vec![1],
            "and with same_slot the copy leaves by exactly the preset it arrived on"
        );
        assert_eq!(on.mc_egress_slots(2), vec![2]);
    }

    /// One simulated board, on a short-airtime slot so a harness stays fast.
    const SIM: &str = r#"
[radio]
backend = "sim"
[radio.sim]
medium = "lab"
node = 3
speed = 20

[slot]
name = "s"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5
"#;

    #[test]
    fn a_sim_backend_names_its_medium_node_and_speed() {
        // `[radio] backend = "sim"` is the only way the lab harness ever runs:
        // nothing here is auto-detected, so a missing board can never be
        // silently replaced by a simulated one.
        let cfg: Config = toml::from_str(SIM).expect("parses");
        cfg.validate().expect("validates");
        assert_eq!(cfg.radio.backend, "sim");
        match cfg.backend() {
            rr_radio::Backend::Sim(ref s) => {
                assert_eq!((s.medium.as_str(), s.node, s.speed), ("lab", 3, 20.0));
            }
            ref other => panic!("{other:?}"),
        }
        // Defaults: one board named "bench", in real time.
        let defaults = SIM.replace("medium = \"lab\"\nnode = 3\nspeed = 20\n", "");
        let cfg: Config = toml::from_str(&defaults).expect("parses");
        match cfg.backend() {
            rr_radio::Backend::Sim(ref s) => {
                assert_eq!((s.medium.as_str(), s.node, s.speed), ("bench", 0, 1.0));
            }
            ref other => panic!("{other:?}"),
        }
    }

    #[test]
    fn an_unnamed_sim_medium_is_refused() {
        // The medium name is what groups boards onto one air; an empty one would
        // merge unrelated runs into shared air nobody asked for.
        let cfg: Config =
            toml::from_str(&SIM.replace("medium = \"lab\"", "medium = \"  \"")).expect("parses");
        let e = cfg.validate().unwrap_err().to_string();
        assert!(e.contains("medium is empty"), "{e}");
    }

    #[test]
    fn a_fabric_bridge_with_both_shifts_off_is_refused() {
        // `enabled = true` means "these radios are one repeater"; a bridge that
        // can move nothing is a config mistake, not a standalone run.
        let doc = r#"
[radio]
backend = "sim"
name = "a"
[radio.sim]
medium = "guard"
node = 0

[[radios]]
name = "b"
backend = "sim"
[radios.sim]
medium = "guard"
node = 1

[slot]
name = "s"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5
radio = "a"

[[slots]]
name = "t"
protocol = "meshtastic"
freq_hz = 908425000
bw_khz = 250
sf = 11
cr = 5
radio = "b"

[bridge]
enabled = true
mt_shift = false
mc_shift = false
"#;
        let cfg: Config = toml::from_str(doc).expect("parses");
        let e = cfg.validate().unwrap_err().to_string();
        assert!(e.contains("both off"), "{e}");
        let one_on = doc.replace("mt_shift = false", "mt_shift = true");
        toml::from_str::<Config>(&one_on)
            .expect("parses")
            .validate()
            .expect("one shift on is a real bridge");
    }

    /// Every committed example must parse *and* validate. They are the docs
    /// people copy, and a duplicated key inside one of them is invisible until
    /// someone tries to use it — which is exactly how `config.scan.toml` shipped
    /// with a duplicate `dwell_ms` for a while.
    #[test]
    fn every_example_config_loads() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples");
        let mut checked = 0;
        let mut entries: Vec<_> = std::fs::read_dir(&dir)
            .unwrap_or_else(|e| panic!("reading {}: {e}", dir.display()))
            .map(|e| e.expect("entry").path())
            .filter(|p| p.extension().is_some_and(|x| x == "toml"))
            // The operator's own local configs are gitignored and not ours to
            // hold to our defaults.
            .filter(|p| {
                p.file_name()
                    .is_some_and(|n| !n.to_string_lossy().contains(".local"))
            })
            .collect();
        entries.sort();
        for path in entries {
            let text = std::fs::read_to_string(&path).expect("readable");
            let cfg: Config =
                toml::from_str(&text).unwrap_or_else(|e| panic!("{}: parse: {e}", path.display()));
            cfg.validate()
                .unwrap_or_else(|e| panic!("{}: validate: {e}", path.display()));
            checked += 1;
        }
        assert!(
            checked >= 4,
            "expected the committed examples, found {checked} in {}",
            dir.display()
        );
    }

    #[test]
    fn an_unstated_bridge_channel_gate_stays_on() {
        // The safe direction: `[bridge]` with no `mt_require_channel` must keep
        // the same-channel guard, so a private net's traffic cannot reach
        // another net's air just because a second radio appeared.
        let cfg: Config = toml::from_str(
            r#"
[radio]
backend = "ch341"
[slot]
name = "s"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5
[bridge]
enabled = true
"#,
        )
        .expect("parses");
        assert!(cfg.bridge.mt_require_channel);
        assert!(cfg.bridge.policy().mt_require_channel);
        let off: Config = toml::from_str(
            r#"
[radio]
backend = "ch341"
[slot]
name = "s"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5
[bridge]
mt_require_channel = false
"#,
        )
        .expect("parses");
        assert!(!off.bridge.policy().mt_require_channel);
    }

    #[test]
    fn two_radios_on_one_simulated_board_are_refused() {
        // The sim claims a `(medium, node)` pair, so this would fail at open
        // time too — but "your two radios are the same board" is a config
        // mistake, and saying so before starting a task is worth the guard.
        let doc = r#"
[radio]
backend = "sim"
name = "a"
[radio.sim]
medium = "dup"
node = 0

[[radios]]
name = "b"
backend = "sim"
[radios.sim]
medium = "dup"
node = 0

[slot]
name = "s"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5
radio = "a"

[[slots]]
name = "t"
protocol = "meshtastic"
freq_hz = 908425000
bw_khz = 250
sf = 11
cr = 5
radio = "b"
"#;
        let cfg: Config = toml::from_str(doc).expect("parses");
        let e = cfg.validate().unwrap_err().to_string();
        assert!(e.contains("same transport"), "{e}");
        assert!(e.contains("sim medium \"dup\" node 0"), "{e}");
        // A different node on the same air is two boards, which is fine.
        toml::from_str::<Config>(&doc.replace(
            "medium = \"dup\"\nnode = 0\n\n[[radios]]",
            "medium = \"dup\"\nnode = 1\n\n[[radios]]",
        ))
        .expect("parses")
        .validate()
        .expect("two nodes on one medium are two boards");
    }

    #[test]
    fn capture_section_is_optional() {
        assert!(parse("").capture.path.is_none(), "off unless configured");
        let cfg = parse(
            r#"
[capture]
path = "/tmp/opencode/captured.hexl"
"#,
        );
        assert_eq!(
            cfg.capture.path.as_deref(),
            Some("/tmp/opencode/captured.hexl")
        );
    }

    #[test]
    fn usb_defaults_to_the_meshtoad_ids_and_no_pin() {
        let cfg = parse("");
        let b = cfg.backend();
        match b {
            rr_radio::Backend::Ch341(m) => {
                assert_eq!((m.vid, m.pid), (Some(0x1A86), Some(0x5512)));
                assert_eq!((m.bus, m.address), (None, None));
                assert_eq!((m.port.as_deref(), m.serial.as_deref()), (None, None));
            }
            other => panic!("expected ch341 backend, got {other:?}"),
        }
    }

    #[test]
    fn usb_port_and_serial_reach_the_backend_selector() {
        let cfg = parse(
            r#"
[radio.usb]
port = "3-2.4"
serial = "ABC123"
"#,
        );
        match cfg.backend() {
            rr_radio::Backend::Ch341(m) => {
                assert_eq!(m.port.as_deref(), Some("3-2.4"));
                assert_eq!(m.serial.as_deref(), Some("ABC123"));
                assert_eq!(m.bus, None);
            }
            other => panic!("{other:?}"),
        }
        // and through the spec every caller uses
        match cfg.radio_spec().backend {
            rr_radio::Backend::Ch341(m) => assert_eq!(m.port.as_deref(), Some("3-2.4")),
            _ => panic!("radio_spec lost the port"),
        }
    }

    #[test]
    fn spidev_section_builds_the_pin_map() {
        let doc = r#"
[radio]
backend = "spidev"
[radio.spi]
device = "/dev/spidev1.0"
gpio_chip = "/dev/gpiochip1"
speed_hz = 500000
reset = 22
busy = 17
irq = 27
rxen = 24

[slot]
name = "s"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5
"#;
        let cfg: Config = toml::from_str(doc).unwrap();
        cfg.validate().unwrap();
        match cfg.backend() {
            rr_radio::Backend::Spi(sp) => {
                assert_eq!(sp.spidev.to_str(), Some("/dev/spidev1.0"));
                assert_eq!(sp.gpio_chip.to_str(), Some("/dev/gpiochip1"));
                assert_eq!(sp.speed_hz, 500_000);
                assert_eq!(sp.pins.get(&2).copied().flatten(), Some(22));
                assert_eq!(sp.pins.get(&4).copied().flatten(), Some(17));
                assert_eq!(sp.pins.get(&6).copied().flatten(), Some(27));
                assert_eq!(sp.pins.get(&1).copied().flatten(), Some(24));
                assert_eq!(
                    sp.pins.get(&0).copied().flatten(),
                    None,
                    "cs omitted = controller's own CS"
                );
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn spidev_without_busy_or_irq_is_rejected() {
        let doc = r#"
[radio]
backend = "spidev"
[radio.spi]
reset = 22
irq = 27

[slot]
name = "s"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5
"#;
        let cfg: Config = toml::from_str(doc).expect("parses");
        let e = cfg.validate().expect_err("must be rejected");
        let msg = e.to_string();
        assert!(msg.contains("busy"), "{msg}");
        assert!(!msg.contains("reset"), "reset is set: {msg}");
    }

    #[test]
    fn unknown_backend_names_the_valid_ones() {
        let doc = r#"
[radio]
backend = "kissserial"

[slot]
name = "s"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5
"#;
        let cfg: Config = toml::from_str(doc).unwrap();
        let e = cfg.validate().err().unwrap();
        // `sim` is listed because it is a real backend now — a typo has to show
        // the whole valid set, including the lab harness.
        assert!(e.to_string().contains("ch341 | spidev | sim"), "{e}");
    }

    /// The shipped spidev example is documentation the user is meant to copy,
    /// so it has to actually load and validate.
    #[test]
    fn shipped_spidev_example_validates() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/examples/config.spidev.toml");
        let cfg = load(std::path::Path::new(path)).expect("example config must load");
        match cfg.backend() {
            rr_radio::Backend::Spi(sp) => {
                assert_eq!(sp.spidev.to_str().unwrap(), "/dev/spidev0.0");
                assert!(
                    sp.missing_required().is_empty(),
                    "{:?}",
                    sp.missing_required()
                );
            }
            other => panic!("expected spidev backend, got {other:?}"),
        }
    }

    /// ...and so does the default ch341 example, with no device pinned.
    #[test]
    fn shipped_ch341_example_selects_nothing_by_default() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/examples/config.toml");
        let cfg = load(std::path::Path::new(path)).expect("example config must load");
        match cfg.backend() {
            rr_radio::Backend::Ch341(m) => {
                assert!(
                    rr_radio::selector_of(&m).is_open(),
                    "the default example must not pin a device"
                );
                assert_eq!(
                    (m.bus, m.address, m.port, m.serial),
                    (None, None, None, None)
                );
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn an_unstated_preamble_follows_the_airframe_and_sf() {
        let mc = |sf: u8, pin: Option<u16>| {
            let text = format!(
                "[radio]\nbackend = \"ch341\"\n[slot]\nname = \"mc\"\nprotocol = \"meshcore\"\nfreq_hz = 910525000\nbw_khz = 62\nsf = {sf}\ncr = 5\n{}",
                pin.map(|p| format!("preamble = {p}\n")).unwrap_or_default()
            );
            let cfg: Config = toml::from_str(&text).expect("parses");
            cfg.validate().expect("validates");
            Config::slot_spec(cfg.scan_plan()[0]).preamble
        };
        // MeshCore derives the preamble from the SF: 32 at SF<=8, 16 above.
        assert_eq!(mc(7, None), 32, "region standard preset");
        assert_eq!(mc(8, None), 32);
        assert_eq!(mc(9, None), 16);
        assert_eq!(mc(11, None), 16, "the older narrow net");
        assert_eq!(mc(7, Some(8)), 8, "an explicit preamble is respected");

        let mt = r#"[radio]
backend = "ch341"
[slot]
name = "mt"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 7
cr = 5
"#;
        let cfg: Config = toml::from_str(mt).expect("parses");
        assert_eq!(
            Config::slot_spec(cfg.scan_plan()[0]).preamble,
            16,
            "Meshtastic's preamble is not SF-derived"
        );
    }

    #[test]
    fn symbol_time_matches_the_sx1262_formula() {
        // 2^sf / bw_hz — the same numbers `rr_sx1262::LoRaParams::symbol_us`
        // uses, so the dwell policy and the TX path agree on the 16 ms LDRO line.
        assert_eq!(symbol_us(11, 250), 8192);
        assert_eq!(symbol_us(7, 62), 2064);
        assert_eq!(symbol_us(11, 62), 33032);
    }

    #[test]
    fn sf11_62khz_auto_enables_ldro_and_costs_airtime() {
        // Symbols are 32.8 ms >= 16 ms, so the auto rule turns LDRO on — the
        // same rule the TX path applies. LDRO widens the frame, and this is
        // the whole point of deriving the dwell: the slot must absorb a
        // frame that is this long.
        let s = Slot {
            name: "mc".into(),
            protocol: "meshcore".into(),
            freq_hz: 910_525_000,
            bw_khz: 62,
            sf: 11,
            cr: 5,
            preamble: None,
            sync_word: None,
            ldro: None,
            dwell_ms: None,
            radio: None,
            duty_pct: None,
        };
        let auto = s.frame_airtime_ms(DWELL_FRAME_BYTES);
        let mut off = s.clone();
        off.ldro = Some("off".into());
        let forced = off.frame_airtime_ms(DWELL_FRAME_BYTES);
        assert!(
            auto > forced,
            "auto LDRO must cost airtime (auto {auto} vs off {forced})"
        );
        // 128 B at SF11/62.5k LDRO-on: ~9.3 s — the dwell default must absorb it.
        let d = s.dwell_ms();
        assert!(d >= auto, "dwell {d} must cover the frame airtime {auto}");
    }

    #[test]
    fn sf7_62khz_auto_leaves_ldro_off_and_stays_short() {
        // Symbols are 2.06 ms < 16 ms: LDRO stays off, the dwell is under 2 s.
        let s = Slot {
            name: "mc".into(),
            protocol: "meshcore".into(),
            freq_hz: 910_525_000,
            bw_khz: 62,
            sf: 7,
            cr: 5,
            preamble: None,
            sync_word: None,
            ldro: None,
            dwell_ms: None,
            radio: None,
            duty_pct: None,
        };
        let airtime = s.frame_airtime_ms(DWELL_FRAME_BYTES);
        assert!(airtime < 1000, "airtime {airtime}");
        assert!(s.dwell_ms() >= airtime, "dwell must absorb the frame");
    }

    #[test]
    fn usb_selectors_parse_every_documented_form() {
        let cases = [
            "3:7",
            "bus=3,addr=7",
            "3-2.4",
            "port=3-2.4",
            "2.4",
            "serial=ABC",
            "vid=0x1a86,pid=0x5512,port=2.4",
        ];
        for c in cases {
            let m = rr_radio::parse_usb_selector(c).unwrap_or_else(|e| panic!("{c:?}: {e}"));
            let s = rr_radio::selector_of(&m);
            // every form ends up constraining something
            assert!(!s.is_open(), "{c:?} constrains nothing");
        }
        assert!(rr_radio::parse_usb_selector("nonsense").is_err());
        assert!(rr_radio::parse_usb_selector("bus=abc").is_err());
        assert!(rr_radio::parse_usb_selector("mode=3").is_err());
    }

    /// `[web] key_edits` decides whether a channel key may cross a network, so
    /// it is a scope with a wider and a narrower reading — and the failure mode
    /// to prevent is a typo that quietly takes the wider one, not a spelling.
    #[test]
    fn key_edits_is_a_scope_and_a_typo_is_never_the_wider_one() {
        let net = |k: &str| {
            format!("[web]\nlisten = \"0.0.0.0:8080\"\ntoken = \"t\"\nkey_edits = \"{k}\"\n")
        };
        assert!(!parse(&net("loopback")).web.allows_network_key_edits());
        assert!(parse(&net("any")).web.allows_network_key_edits());
        // Case is not a scope: the wider reading survives "Any".
        assert!(parse(&net("Any")).web.allows_network_key_edits());
        // An unknown word is a config error, never a fall back to "any".
        let cfg: Config = toml::from_str(&format!("{BASE}{}", net("network"))).unwrap();
        let err = cfg.validate().unwrap_err().to_string();
        assert!(err.contains("key_edits"), "{err}");
        assert!(err.contains("loopback"), "{err}");
        // And the wider reading is not allowed without a token: a bind that
        // looks like loopback still gets the token requirement for key writes.
        let cfg: Config = toml::from_str(&format!(
            "{BASE}[web]\nlisten = \"127.0.0.1:8080\"\nkey_edits = \"any\"\n"
        ))
        .unwrap();
        let err = cfg.validate().unwrap_err().to_string();
        assert!(err.contains("token"), "{err}");
    }

    /// A hostname is not a loopback address: `localhost` resolves to loopback on
    /// this host and could resolve elsewhere on another, so the safe reading is
    /// "not loopback" (token required) rather than the optimistic one.
    #[test]
    fn a_hostname_is_not_treated_as_loopback() {
        let cfg: Config =
            toml::from_str(&format!("{BASE}[web]\nlisten = \"localhost:8080\"\n")).unwrap();
        assert!(!cfg.web.binds_loopback());
        let err = cfg.validate().unwrap_err().to_string();
        assert!(err.contains("not a loopback address"), "{err}");
        let cfg: Config =
            toml::from_str(&format!("{BASE}[web]\nlisten = \"[::1]:8080\"\n")).unwrap();
        assert!(
            cfg.web.binds_loopback(),
            "an IPv6 literal loopback is loopback"
        );
    }
}
