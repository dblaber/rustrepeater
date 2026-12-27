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
    /// True when this `Config` is one member of a `[[radios]]` fabric, which
    /// only [`Config::per_radio`] can know: it is the function that clears
    /// `radios` so a per-radio scan loop cannot spawn a fabric inside the
    /// fabric, and after that the derived config looks exactly like a
    /// single-radio one.
    ///
    /// It is `serde(skip)`, never parseable from TOML. The MQTT publisher reads
    /// it to put the radio's name into its client id and topics: N publishers on
    /// one broker with one client id is not N publishers, it is one connection
    /// the broker keeps dropping (MQTT-3.1.4-2). A wrong answer here is silent
    /// until it is total, which is why it is not a parameter a caller passes.
    #[serde(skip)]
    pub fabric: bool,
    /// True when the source file assigned identities on slots. Carried across
    /// [`Config::per_radio`] even when this radio's filtered slot list no longer
    /// has an explicit list, so a derived config cannot fall back to a legacy
    /// default and advertise on another radio's slot.
    #[serde(skip)]
    pub slot_identity_mode: bool,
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
    /// Relay retries and overheard directed-packet stand-ins (`[retry]`).
    /// Off by default — see [`Retry`].
    #[serde(default)]
    pub retry: Retry,
    /// Optional channel used by `tx-test` (kept in local, gitignored configs
    /// when it carries a PSK).
    #[serde(default)]
    pub channel: Option<Channel>,
    /// Originate signed Meshtastic nodeinfo, so this radio is a node with a name
    /// and a public key on the air rather than an anonymous relay (opt-IN; off
    /// by default — see [`NodeInfo`]).
    #[serde(default)]
    pub nodeinfo: NodeInfo,
    /// MeshCore group channels to decrypt in monitor output (RX only).
    #[serde(default)]
    pub mc_channels: Vec<McChannel>,
    /// MeshCore flood forwarding (ON by default; the key is three-state — see
    /// `McRelay`).
    #[serde(default)]
    pub mc_relay: McRelay,
    /// Originate signed MeshCore adverts (opt-IN; off by default — see
    /// [`McAdvertise`]).
    #[serde(default)]
    pub mc_advertise: McAdvertise,
    /// A **fixed position**: coordinates an operator typed in, published as a
    /// Meshtastic `POSITION_APP` frame on a timer, and folded into the signed
    /// MeshCore advert. Off by default — a repeater that publishes a location is
    /// making a claim about where it is, and only the operator can decide that
    /// claim is wanted.
    #[serde(default)]
    pub position: FixedPosition,
    /// Named identity entities (`[[identities]]`): the many-identity shape. An
    /// empty vec is the legacy shape, where the three singleton tables above
    /// (`[mc_advertise]`, `[nodeinfo]`, `[position]`) are the only identities and
    /// [`Config::identity_entities`] synthesises one implicit entity per enabled
    /// table. A declared row always wins over the implicit entity of the same
    /// kind, so a file may migrate one table at a time.
    #[serde(default)]
    pub identities: Vec<IdentityEntity>,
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
    /// Telemetry to an MQTT broker. Off unless `[mqtt] enabled` **and** `url`.
    #[serde(default)]
    pub mqtt: Mqtt,
    /// RX-only survey parameters (`[survey]`). Defaults, and inert when
    /// absent: the mode is chosen by the run (`scan`), not by this table's
    /// presence.
    #[serde(default)]
    pub survey: Survey,
    /// RX-only spectrum analyzer parameters (`[spectrum]`). The mode is chosen
    /// by `rustrepeater spectrum` or the dashboard, never by table presence.
    #[serde(default)]
    pub spectrum: SpectrumConf,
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
/// `[survey]` — the parameter set the RX-only survey run mode (`scan`) walks.
///
/// A survey is a run mode, not a config presence: an absent `[survey]` parses
/// to defaults and is inert, and the mode is chosen by how the daemon is
/// started, not by writing this table. The table says what that run samples
/// and how: the frequency set (a band swept in `step_khz` steps plus any
/// explicit `freqs`), the spreading factors and bandwidths visited per
/// frequency, the symbol count and decode window one listen uses, and the
/// baseline frequency the run rests on between targets.
///
/// Every field is defaulted, so the table can carry just the keys an operator
/// wants to move — and [`Config::validate`] checks them whether or not this
/// run ever enters the mode, because a table that parses but names an
/// impossible frequency would only be discovered the day someone starts
/// `scan`.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Survey {
    /// Extra explicit target frequencies (Hz), visited in addition to the
    /// band sweep — or as the whole target list when `band` is absent.
    #[serde(default)]
    pub freqs: Vec<u32>,
    /// The band to sweep, `[start_hz, end_hz]` — exactly two entries when
    /// present.
    #[serde(default)]
    pub band: Option<Vec<u32>>,
    /// Sweep step in kHz.
    #[serde(default = "default_survey_step_khz")]
    pub step_khz: u32,
    /// Spreading factors to visit per frequency.
    #[serde(default = "default_survey_sfs")]
    pub sfs: Vec<u8>,
    /// Bandwidths (kHz) to visit per frequency. MeshCore's 62.5 kHz is
    /// carried as 62, the integer-kHz spelling the slot table and the presets
    /// use.
    #[serde(default = "default_survey_bws")]
    pub bws: Vec<u32>,
    /// Symbol count one detection listen uses.
    #[serde(default = "default_survey_symbols")]
    pub symbols: u8,
    /// The baseline frequency (Hz) the run rests on between survey targets.
    #[serde(default = "default_survey_baseline_hz")]
    pub baseline_hz: u32,
    /// How long one decode listen runs (ms) before the attempt is called off.
    #[serde(default = "default_survey_decode_ms")]
    pub decode_ms: u64,
}

fn default_survey_step_khz() -> u32 {
    250
}

fn default_survey_sfs() -> Vec<u8> {
    vec![7, 9, 11]
}

fn default_survey_bws() -> Vec<u32> {
    vec![62, 125, 250]
}

fn default_survey_symbols() -> u8 {
    2
}

fn default_survey_baseline_hz() -> u32 {
    920_000_000
}

fn default_survey_decode_ms() -> u64 {
    3000
}

impl Default for Survey {
    fn default() -> Self {
        Self {
            freqs: Vec::new(),
            band: None,
            step_khz: default_survey_step_khz(),
            sfs: default_survey_sfs(),
            bws: default_survey_bws(),
            symbols: default_survey_symbols(),
            baseline_hz: default_survey_baseline_hz(),
            decode_ms: default_survey_decode_ms(),
        }
    }
}

/// `[spectrum]` — the dedicated RX-only analyzer plan. Every field has a safe
/// default so a config without the table can start the analyzer; the table is
/// only read when the `spectrum` mode is selected.
#[derive(Debug, Clone, serde::Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SpectrumConf {
    /// Extra explicit frequencies (Hz), in addition to `band`.
    pub freqs: Vec<u32>,
    /// Inclusive band edges `[start_hz, end_hz]`. `[]` explicitly disables
    /// the default band, which is how a `freqs`-only plan is written.
    pub band: Option<Vec<u32>>,
    /// Frequency step in kHz.
    pub step_khz: u32,
    /// Receive filter bandwidth in kHz (62 means the chip's 62.5 kHz setting).
    pub bw_khz: u32,
    /// LoRa spreading factor used by RSSI and CAD sweeps.
    pub sf: u8,
    /// LoRa sync-word register value used by RSSI and CAD sweeps. RSSI itself
    /// does not demodulate, but CAD does, so this is physical metadata rather
    /// than an invented MeshCore assumption.
    pub sync_word: u16,
    /// Instantaneous RSSI readings per frequency.
    pub samples: u32,
    /// RX window per frequency, in milliseconds.
    pub dwell_ms: u64,
    /// Front-end settling delay before the first RSSI read, in milliseconds.
    pub settle_ms: u64,
    /// `rssi`, `cad`, `both`, or the explicitly experimental `spectral-scan`.
    pub method: String,
    /// RSSI/CAD completed sweeps retained by the daemon (16–256).
    pub history: usize,
    /// Experimental center rows retained by the daemon (16–4096). A default
    /// 105-center cycle needs more than the RSSI/CAD ring to avoid flapping.
    pub experimental_history: usize,
    /// Samples per bin for the experimental patched spectral scan.
    pub experimental_samples: u16,
}

impl Default for SpectrumConf {
    fn default() -> Self {
        Self {
            freqs: Vec::new(),
            band: Some(vec![902_000_000, 928_000_000]),
            step_khz: 250,
            bw_khz: 250,
            sf: 7,
            sync_word: 0x1424,
            samples: 4,
            dwell_ms: 100,
            settle_ms: 60,
            method: "rssi".into(),
            history: 128,
            experimental_history: crate::spectrum::EXPERIMENTAL_SPECTRUM_CAP,
            experimental_samples: 2048,
        }
    }
}

/// The HTTP/WS API (`[web]`, Phase 4). Absent, or `listen` absent → no API.
///
/// It is a *reader* of the same views the companion socket serves and a writer
/// of the same two parked requests (`send`, `shutdown`): the scan loop owns the
/// radio, so no HTTP handler may touch it. That is also why applying a config
/// file says `restart_required` instead of pretending to retune a live run.
///
/// One credential: the admin password, as HTTP Basic. The bearer token is gone —
/// it authenticated without encrypting anything the password does not already
/// authenticate, and it cost the dashboard a second login field for a credential
/// no operator ever typed. `curl` uses `-u admin:<pw>`, which is the same door.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Web {
    /// `host:port` to serve on, e.g. `"127.0.0.1:8080"`. Absent → disabled.
    pub listen: Option<String>,
    /// **The admin password**, as the Argon2id PHC string `rustrepeater passwd`
    /// prints. This is the credential an operator types into the dashboard, so
    /// the file holds a hash and never the password: the password is verified per
    /// connection and believed for a while after (`auth::Verifier`), because a
    /// browser replays HTTP Basic on every poll and Argon2 on each one would
    /// compete with the scan loop for the CPU.
    ///
    /// Takes precedence over `admin_password_env`. Refused alongside
    /// `admin_password` — the point of the hash is that the plaintext leaves the
    /// file.
    pub admin_password_hash: Option<String>,
    /// Name of an environment variable holding the admin password in cleartext,
    /// for a container that gets its credential from the environment rather than
    /// from a file on disk. Used only when `admin_password_hash` is absent.
    pub admin_password_env: Option<String>,
    /// The admin password, in cleartext, in the config file. Accepted so an
    /// operator can reach a working dashboard in one edit: it is warned about at
    /// startup and the file's mode is tightened to `0600` when it is read, and
    /// `rustrepeater passwd` is what removes the need for it.
    pub admin_password: Option<String>,
    /// Live-stream fan-out depth per run: how many events a slow websocket may
    /// fall behind before it is told to resync by cursor.
    pub live_capacity: usize,
    /// Who may **write a key** through `POST /api/config/channels`: `"loopback"`
    /// (default — the request's peer must be loopback) or `"any"`.
    ///
    /// The rest of the API is only ever as exposed as its credential, and a
    /// credential over cleartext authenticates without encrypting: a key typed
    /// into a browser is readable by anything that can read a cleartext request,
    /// which is the reason the *default* is loopback-only — on a LAN that means an
    /// SSH forward (`ssh -L 8090:127.0.0.1:8090 bench`), not a wider bind. `"any"`
    /// exists for the operator who has accepted that trade on a trusted network,
    /// needs some credential (validate refuses it without one) and prints a
    /// warning line at startup, because a default that quietly widens is how a
    /// key ends up in a hotspot's access log.
    pub key_edits: String,
}

impl Default for Web {
    fn default() -> Self {
        Self {
            listen: None,
            admin_password_hash: None,
            admin_password_env: None,
            admin_password: None,
            live_capacity: 512,
            key_edits: "loopback".into(),
        }
    }
}

impl Web {
    /// The admin credential, resolved from the three keys, or `None` when this
    /// listener asks for no password.
    ///
    /// Precedence is the hash first: `[web] admin_password_hash` is the form that
    /// keeps no secret in the file, so a run that has both uses the hash and says
    /// so at startup. `admin_password_env` is next (a container's credential), and
    /// a plaintext `[web] admin_password` last, which is the form the startup
    /// warning tells the operator to replace.
    pub fn resolve_admin_secret(&self) -> anyhow::Result<Option<crate::auth::AdminSecret>> {
        if let Some(hash) = self
            .admin_password_hash
            .as_deref()
            .filter(|h| !h.trim().is_empty())
        {
            return Ok(Some(crate::auth::AdminSecret::from_hash(hash)?));
        }
        if let Some(name) = &self.admin_password_env {
            let v = std::env::var(name).map_err(|_| {
                anyhow::anyhow!(
                    "[web] admin_password_env = {name:?} is set but {name} is not in the \
                     environment: export the admin password, or drop the key and use \
                     admin_password_hash"
                )
            })?;
            if v.is_empty() {
                anyhow::bail!("[web] admin_password_env = {name:?} resolved to an empty password");
            }
            return Ok(Some(crate::auth::AdminSecret::plaintext(&v)));
        }
        Ok(self
            .admin_password
            .as_deref()
            .filter(|p| !p.is_empty())
            .map(crate::auth::AdminSecret::plaintext))
    }

    /// Whether the file asks for any credential at all, before environment
    /// resolution: this is what decides whether a refusal is even possible, and
    /// what `key_edits = "any"` needs to be allowed.
    ///
    /// There is exactly one credential now — the admin password. The bearer token
    /// this used to also test for is gone: one human credential, one login field,
    /// and no second way to be turned away that the dashboard cannot offer.
    pub fn has_credential(&self) -> bool {
        self.admin_password_hash
            .as_deref()
            .is_some_and(|h| !h.trim().is_empty())
            || self.admin_password_env.is_some()
            || self
                .admin_password
                .as_deref()
                .is_some_and(|p| !p.is_empty())
    }

    /// The password is in the **file** as cleartext, which is the case that gets a
    /// startup warning and a tightened file mode.
    pub fn admin_password_in_file(&self) -> bool {
        self.admin_password
            .as_deref()
            .is_some_and(|p| !p.is_empty())
    }

    /// What to print at startup when a **non-loopback** listener has no
    /// credential. `None` means there is nothing to warn about — no listener, a
    /// loopback bind, or a configured credential.
    ///
    /// This used to be a refusal (`validate` required a credential off loopback).
    /// The rule now is that auth is **optional**: a credential over cleartext is
    /// not protection, so a wider bind was never made safe by it — what makes a
    /// bind safe is the firewall or the reverse proxy in front of it. A run that
    /// is open to its network therefore has to *say* so, in the run log where the
    /// operator will see it, rather than pretend a password was the difference.
    pub fn open_api_note(&self) -> Option<String> {
        let listen = self.listen.as_deref()?;
        if self.has_credential() || self.binds_loopback() {
            return None;
        }
        Some(format!(
            "[web] listen {listen:?} is not loopback and has no password set: the API is \
             open to every host that can reach it, and it serves the config file (redacted), \
             the packet log and every write endpoint. Set one from the dashboard's first-run \
             step (or run `rustrepeater passwd <config>`), or bind 127.0.0.1 and use \
             `ssh -L 8090:127.0.0.1:8090 <host>`."
        ))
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
    /// Only ever true with the admin password set, since that is what
    /// authenticates the peer that types the key. [`Config::validate`] refuses it
    /// otherwise.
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

/// One airframe's slice of the `[mqtt]` table. The bus is **per airframe**, not
/// per file: a Meshtastic gateway's topic tree (`msh/<region>/2/e/…`) is a
/// contract firmware's clients subscribe to, and putting MeshCore hearings in
/// it would lie about who sent them — so each airframe gets its own root, its
/// own client id and its own publisher session, and the two never share a
/// topic. The Meshtastic slice follows the official firmware's own defaults
/// (`Default.h:80` `default_mqtt_root "msh"`, `MQTT.cpp:389-391` a region
/// change rewrites the root to `msh/<region>`, `MQTT.cpp:407` `2/e/`); the
/// MeshCore slice has **no firmware to follow** — the MeshCore reference tree
/// ships no MQTT at all — so its defaults are this project's own, and the bus
/// shape is the JSON rows only, because MeshCore has no envelope a stock
/// client could read.
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct MqttAir {
    /// First topic level(s). Meshtastic defaults to `msh` (with `region` set,
    /// `msh/<region>` — firmware's own shape); MeshCore to `rustrepeater/meshcore`.
    pub topic_root: String,
    /// MQTT client identifier. Defaults to `rustrepeater-<radio>-mt` /
    /// `rustrepeater-<radio>-mc` **plus a short per-run token** — two boxes that
    /// never set one would otherwise derive the same name, and two connections
    /// that share an identifier disconnect each other in a loop (MQTT-3.1.4-2).
    /// Set this to pin a specific identifier; an explicit value gets no token.
    pub client_id: Option<String>,
}

impl MqttAir {
    /// The client identifier for one run. `shared_bus` is the fabric case: N
    /// engines, one broker, and an identifier each. `suffix` is the airframe's
    /// own (`mt`/`mc`), so the two sessions of one radio never collide.
    pub fn client_id_for(&self, radio: &str, shared_bus: bool, suffix: &str) -> String {
        let explicit = self
            .client_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let base = match explicit {
            Some(c) => c.to_string(),
            None => format!("rustrepeater-{radio}-{suffix}"),
        };
        let mut id = if shared_bus
            && !base.ends_with(&format!("-{radio}"))
            && !base.ends_with(&format!("-{suffix}-{radio}"))
        {
            format!("{base}-{radio}")
        } else {
            base
        };
        // The default id is derived from the radio name, which two deployments
        // that never set one share; the token keeps their identifiers apart.
        if explicit.is_none() {
            id.push('-');
            id.push_str(unique_token());
        }
        id
    }

    /// `<root>/<radio>` for a fabric, `<root>` for the single-radio run that is
    /// the normal deployment. Two radios under one root would fight over the
    /// **same retained `status` topic** — each one's `offline` erasing the
    /// other's `online` — and a topic that lies about the fleet is worse than
    /// one more level in the name.
    pub fn root_for(&self, radio: &str, shared_bus: bool) -> String {
        let root = self.topic_root.trim_matches('/');
        if shared_bus {
            format!("{root}/{radio}")
        } else {
            root.to_string()
        }
    }
}

/// A short random token appended to the **default** MQTT client identifier so
/// two deployments that never set a `client_id` do not collide on one broker.
///
/// The default id is derived from the radio name, so every box that leaves it
/// unset would otherwise answer the same identifier — and MQTT-3.1.4-2 makes the
/// broker drop one of two connections that share it, in a loop. This token is
/// drawn once per process (every caller in one run answers the same id, so the
/// status view and the live session never disagree) and is **not persisted**: a
/// restart draws a new one, which is harmless for a clean-session publisher and
/// keeps the id from doubling as a stable fingerprint of the box. An explicit
/// `client_id` is the operator's to keep unique and is never suffixed.
fn unique_token() -> &'static str {
    static TOKEN: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    TOKEN.get_or_init(|| {
        use rand_core::RngCore as _;
        let mut bytes = [0u8; 3];
        rand_core::OsRng.fill_bytes(&mut bytes);
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    })
}

/// A broker an airframe can reach **on its own**: the connection keys that
/// override `[mqtt]`'s when one protocol talks to a different broker than the
/// other. Embedded (flattened) into `[mqtt.meshtastic]` and `[mqtt.meshcore]`,
/// so the keys sit beside `topic_root`/`client_id`/`encryption` rather than in
/// a sub-table of their own.
///
/// The precedence rule is **shadowing, per chain**: an airframe whose slice
/// names a `password` or a `password_env` resolves its credential from those
/// two keys alone — the table's pair does not leak in — while `url` and
/// `username` fall back to the table's field by field. That keeps the common
/// shape (one broker, one credential, one airframe moved to a second broker
/// with its own) doing exactly what the file says, and makes "which broker
/// does MeshCore dial" a question with one answer per key.
///
/// Every key here is optional and means the same thing as its `[mqtt]`
/// namesake: see [`Mqtt::url`] for the URL rules and
/// [`Mqtt::resolve_password`] for the credential chain.
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct MqttBroker {
    /// This airframe's broker, `mqtt://host:port` / `tcp://host:port` / bare
    /// `host:port` — the same shapes [`Mqtt::url`] accepts, with the same
    /// refusals (no TLS, no credentials in the authority). `None` inherits
    /// `[mqtt] url`.
    pub url: Option<String>,
    /// This airframe's broker user. `None` inherits `[mqtt] username`.
    pub username: Option<String>,
    /// This airframe's broker password — a **secret**, redacted like
    /// [`Mqtt::password`]. Naming this key (or `password_env`) activates the
    /// slice's own credential chain: the table's pair is not consulted for
    /// this airframe.
    pub password: Option<String>,
    /// Read **this airframe's** password from this environment variable, with
    /// the same wins-when-set / falls-back-when-unset chain
    /// [`Mqtt::password_env`] has.
    pub password_env: Option<String>,
    /// This airframe's QoS, overriding [`Mqtt::qos`] for its session alone. Each
    /// airframe is its own connection, so a broker that tolerates PUBACKs for one
    /// protocol and not the other is expressible — and `qos` is a per-publish
    /// field, which makes it the one key here that has no reason to be shared.
    pub qos: Option<u8>,
    /// This airframe's CONNECT keepalive in seconds, overriding
    /// [`Mqtt::keepalive_s`]. It belongs to the connection, so it belongs here:
    /// a broker behind a NAT that drops one of two idle sockets is fixed by
    /// moving that session's keepalive, not both.
    pub keepalive_s: Option<u16>,
    /// This airframe's `status` re-publish cadence, overriding
    /// [`Mqtt::status_interval_s`].
    pub status_interval_s: Option<u64>,
    /// This airframe's `metrics` cadence, overriding [`Mqtt::metrics_interval_s`].
    /// `Some(0)` turns that topic off for this session only.
    pub metrics_interval_s: Option<u64>,
}

/// Telemetry to an MQTT broker (`[mqtt]`). Off unless `enabled` **and** a url —
/// the table's own or an airframe's.
///
/// **Each airframe names its own broker.** `[mqtt.meshtastic]` and
/// `[mqtt.meshcore]` each carry a `url`, a credential and the four tunables
/// (`qos`, `keepalive_s`, `status_interval_s`, `metrics_interval_s`), and those
/// override the table's for that protocol's session alone — the two sessions are
/// separate connections with separate credentials ([`MqttBroker`]). The table's
/// own `url`/`username`/`password`/`password_env`/`qos`/`keepalive_s`/
/// `status_interval_s`/`metrics_interval_s` are therefore the **defaults** an
/// airframe inherits when its slice says nothing: still honoured, still what a
/// one-broker file needs, but no longer where a page writes. With no slice
/// values, both airframes share the table exactly as before.
///
/// The publisher is a **reader**, exactly like the HTTP API: it walks the same
/// `server::Shared` views `rmesh ctl` reads and never touches the radio. That
/// is why it polls those rings by cursor instead of being handed frames by the
/// scan loop — the loop owns the chip, and a broker that is down or slow must
/// not be able to slow it down or make it drop a frame. Everything it publishes
/// is something the daemon already counted or logged.
///
/// Mute by default on two separate axes: `enabled` is false, and `plaintext` is
/// false. An operator who turns the first on still has to decide, explicitly,
/// that decrypted payloads may go onto a bus that anything subscribed to `#`
/// can read — the snoop ring holds plaintext because it is a loopback view of a
/// radio whose whole job is listening to other people's traffic, and a broker is
/// a different trust domain than this machine's RAM.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Mqtt {
    /// Publish at all. Still needs `url`.
    pub enabled: bool,
    /// `mqtt://host:port`, `tcp://host:port`, or a bare `host:port`. A TLS
    /// scheme is refused by [`Mqtt::broker`] rather than downgraded: this build
    /// has no TLS, and a quiet fallback to cleartext on a remote host is worse
    /// than the refusal.
    pub url: Option<String>,
    /// Meshtastic's slice of the bus: its own topic root, client id and
    /// firmware shape (`[mqtt.meshtastic]`).
    pub meshtastic: MqttMeshtastic,
    /// MeshCore's slice of the bus: its own topic root, client id and JSON rows
    /// (`[mqtt.meshcore]`). MeshCore ships no MQTT of its own, so there are no
    /// firmware defaults to follow here — the defaults are this project's.
    pub meshcore: MqttMeshcore,
    /// The Meshtastic region the topic root follows, when it is not named by
    /// hand. Firmware rewrites its root to `msh/<region>` on a region change
    /// (`MQTT.cpp:389-391`), and this is the same rule: the root is derived
    /// from the plan's first Meshtastic slot's region when the slot states one,
    /// and `msh` plain otherwise. Set it to name the tree explicitly.
    pub region: Option<String>,
    pub username: Option<String>,
    /// The broker password, stored in the file. A **secret**: redacted by
    /// `GET /api/config`, and a file carrying one is written `0600`. This is
    /// also what [`Mqtt::resolve_password`] falls back to when `password_env`
    /// names a variable the environment does not carry.
    pub password: Option<String>,
    /// Read the password from this environment variable. The variable **wins
    /// when it is set** — its name is the one credential the API may print
    /// (fact 42), so the environment is the credential the run prefers. A
    /// named variable that is **not** set falls back to a stored [`Mqtt::password`]
    /// and the run says so once; with neither, the publisher refuses rather than
    /// connecting anonymously — that failure would look like a wrong password,
    /// the last thing to suspect — and the refusal names both fixes.
    pub password_env: Option<String>,
    /// QoS for every publish: `0` (fire and forget) or `1` (PUBACK). `2` is
    /// refused — the codec decodes it, nothing here implements the four-way
    /// handshake, and publishing at 1 while reporting 2 would put a weaker
    /// guarantee on the bus than the operator configured.
    pub qos: u8,
    /// CONNECT keepalive in seconds; `0` asks the broker not to expect a PINGREQ,
    /// and this client then sends none — the timer it would ride on is gated on the
    /// same non-zero value.
    pub keepalive_s: u16,
    /// How often the retained `status` document is re-published.
    pub status_interval_s: u64,
    /// How often the counter snapshot is published. `0` turns that topic off.
    pub metrics_interval_s: u64,
    /// Include decrypted payload text in the MeshCore JSON rows. The
    /// Meshtastic slice has its own equivalent — `encryption`, because that is
    /// the knob firmware itself exposes (`MQTT.cpp:789-802`).
    pub plaintext: bool,
}

impl Default for Mqtt {
    fn default() -> Self {
        Self {
            enabled: false,
            url: None,
            meshtastic: MqttMeshtastic::default(),
            meshcore: MqttMeshcore::default(),
            region: None,
            username: None,
            password: None,
            password_env: None,
            qos: 0,
            keepalive_s: 30,
            status_interval_s: 30,
            metrics_interval_s: 60,
            plaintext: false,
        }
    }
}

/// Which wire shape an airframe's session writes.
///
/// The bus is per airframe, so the shape follows the airframe: Meshtastic has
/// firmware's contract to honour — a binary `ServiceEnvelope` on
/// `<root>/2/e/<channel>/!<gateway>` (`MQTT.cpp:407,815`), the only shape a
/// stock Meshtastic client, `meshmonitor` or `mesh_web_client` subscribes to —
/// and MeshCore has no firmware shape to follow (the reference tree ships no
/// MQTT at all), so its rows are this project's own JSON. `format` is no
/// longer a key the file states: it is derived, and one broker gets one shape
/// per airframe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BusFormat {
    /// A binary `ServiceEnvelope` protobuf per heard Meshtastic frame, on
    /// `<root>/2/e/<channel name>/!<gateway>` — what firmware publishes and the
    /// only shape a stock Meshtastic client or `meshmonitor` subscribes to.
    Firmware,
    /// This project's own JSON rows (`<root>/rx` and friends).
    Json,
}

impl BusFormat {
    /// The airframe's shape. `meshtastic` → [`BusFormat::Firmware`], everything
    /// else → [`BusFormat::Json`].
    #[allow(dead_code)]
    pub fn for_protocol(protocol: &str) -> Self {
        if protocol.eq_ignore_ascii_case("meshtastic") {
            Self::Firmware
        } else {
            Self::Json
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Firmware => "firmware",
            Self::Json => "json",
        }
    }
}

/// Which airframe a publisher session belongs to. The bus is **per airframe**:
/// one `[mqtt]` table, two sessions, two topic trees — Meshtastic's is
/// firmware's contract (`msh/<region>/2/e/…`), MeshCore's is this project's
/// own JSON rows, because the MeshCore reference tree ships no MQTT to follow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Air {
    Meshtastic,
    Meshcore,
}

impl Air {
    /// The config slice this session reads its root and client id from.
    pub fn slice<'a>(&self, mqtt: &'a Mqtt) -> &'a MqttAir {
        match self {
            Self::Meshtastic => &mqtt.meshtastic.air,
            Self::Meshcore => &mqtt.meshcore.air,
        }
    }

    /// The session's client-id suffix, so one radio's two sessions never share
    /// an identifier (MQTT-3.1.4-2).
    pub fn suffix(&self) -> &'static str {
        match self {
            Self::Meshtastic => "mt",
            Self::Meshcore => "mc",
        }
    }

    /// The airframe name as the bus view and docs spell it.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Meshtastic => "meshtastic",
            Self::Meshcore => "meshcore",
        }
    }

    /// The wire shape this session writes: firmware's envelope for Meshtastic,
    /// this project's JSON rows for MeshCore.
    pub fn format(&self) -> BusFormat {
        match self {
            Self::Meshtastic => BusFormat::Firmware,
            Self::Meshcore => BusFormat::Json,
        }
    }

    /// Both airframes, the order the sessions start in.
    pub const ALL: [Self; 2] = [Self::Meshtastic, Self::Meshcore];
}

/// Meshtastic's slice of `[mqtt]`: the tree firmware's own clients subscribe
/// to, the keys that belong to that contract alone, and — when this protocol
/// talks to a broker of its own — the connection keys that override `[mqtt]`'s
/// for this airframe only ([`MqttBroker`], flattened into the same table).
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct MqttMeshtastic {
    /// This airframe's broker: its own `url`/`username`/`password`/
    /// `password_env`, each inheriting `[mqtt]`'s when absent.
    #[serde(flatten)]
    pub broker: MqttBroker,
    /// The shared root and client id.
    pub air: MqttAir,
    /// Firmware's `encryption_enabled`, which the app labels **"Send encrypted
    /// packets to MQTT"** (`MQTT.cpp:789-802`). Default true, as firmware's
    /// own default is: every Meshtastic frame this radio hears goes up as the
    /// ciphertext it arrived with, so the bus carries the air whether or not we
    /// hold the key — and cannot carry a plaintext we never had. False: the
    /// `decoded` variant goes up instead, and a frame this daemon cannot
    /// decrypt publishes **nothing**, exactly as firmware does.
    pub encryption: bool,
    /// The node id the uplink topic and `ServiceEnvelope.gateway_id` carry:
    /// `!f00d1a2b` or bare hex. Defaults to the identity this run transmits as
    /// (`[nodeinfo]`'s node number, else `[device] node_id`): a gateway has
    /// to name itself, and a `2/e/` topic whose last level was invented is a
    /// phantom node on everybody's node list.
    pub gateway_id: Option<String>,
}

impl Default for MqttMeshtastic {
    fn default() -> Self {
        Self {
            broker: MqttBroker::default(),
            air: MqttAir {
                // `Default.h:80` — `#define default_mqtt_root "msh"`.
                topic_root: "msh".into(),
                client_id: None,
            },
            // Firmware's default is on (`MQTT.cpp:169`).
            encryption: true,
            gateway_id: None,
        }
    }
}

/// MeshCore's slice of `[mqtt]`: this project's own JSON rows, because the
/// MeshCore reference tree ships no MQTT to follow — plus, when this protocol
/// talks to a broker of its own, the connection keys that override `[mqtt]`'s
/// for this airframe only ([`MqttBroker`], flattened into the same table).
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct MqttMeshcore {
    /// This airframe's broker: its own `url`/`username`/`password`/
    /// `password_env`, each inheriting `[mqtt]`'s when absent.
    #[serde(flatten)]
    pub broker: MqttBroker,
    /// The shared root and client id.
    pub air: MqttAir,
    /// The CoreScope-compatible `meshcoretomqtt` publisher
    /// (`[mqtt.meshcore.corescope]`), off by default. A second, parallel
    /// session on this airframe's broker, under `meshcore/<REGION>/<OBSERVER>/…`
    /// — it never touches the JSON rows above.
    pub corescope: MqttCoreScope,
}

impl Default for MqttMeshcore {
    fn default() -> Self {
        Self {
            broker: MqttBroker::default(),
            air: MqttAir {
                // Not firmware's `msh` on purpose: MeshCore has no firmware
                // shape, and putting its rows under `msh/` would put them
                // where Meshtastic clients look.
                topic_root: "rustrepeater/meshcore".into(),
                client_id: None,
            },
            corescope: MqttCoreScope::default(),
        }
    }
}

/// The CoreScope (`meshcoretomqtt`) publisher: a second session on the
/// MeshCore broker, publishing the raw frames CoreScope's ingestor reads.
///
/// Off unless `enabled`. It reuses [`Mqtt::broker_for`], the credential chain
/// and the QoS/keepalive of [`Air::Meshcore`] — it is a second connection to
/// the broker the MeshCore session dials, with its own client id — and it
/// writes only under `meshcore/<REGION>/<OBSERVER_ID>/`, never under
/// `rustrepeater/` or `msh/`. See [`crate::mqtt`] for the wire shape and
/// `docs/mqtt.md` for the contract.
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct MqttCoreScope {
    /// Publish the CoreScope feed. Default off: the existing
    /// `rustrepeater/meshcore/*` feed is unchanged either way.
    pub enabled: bool,
    /// 3–8 character uppercase code, IATA-style (e.g. `EWR`). Required when
    /// `enabled`; keep it stable, because it is the first level of every
    /// CoreScope topic this run publishes.
    pub region: String,
    /// Stable observer id (≤128 chars, one topic level). `None` falls back to
    /// the radio name, which is stable for a given config; a 64-hex public key
    /// is preferred where CoreScope matches nodes on it. Must not change
    /// across restarts.
    pub observer_id: Option<String>,
    /// Observer display name (≤128 chars). `None` falls back to the resolved
    /// `observer_id`.
    pub origin: Option<String>,
    /// How often the non-retained `status` document is published. Default 60 s.
    pub status_interval_s: Option<u64>,
    /// MQTT client identifier for this session alone. `None` derives
    /// `rustrepeater-<radio>-corescope` plus a per-run token, so it cannot
    /// collide with the `…-mc` session on the same broker.
    pub client_id: Option<String>,
}

impl MqttCoreScope {
    /// The observer id this run publishes under: the file's, or the radio name.
    pub fn observer_id(&self, radio: &str) -> String {
        self.observer_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| radio.trim())
            .to_string()
    }

    /// The observer display name: the file's, or the resolved observer id.
    pub fn origin(&self, radio: &str) -> String {
        match self
            .origin
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(origin) => origin.to_string(),
            None => self.observer_id(radio),
        }
    }

    /// The `status` cadence: the file's, or 60 s.
    pub fn status_interval_s(&self) -> u64 {
        self.status_interval_s.unwrap_or(60)
    }

    /// The client identifier for this session. Delegates to [`MqttAir`]'s
    /// derivation with the `corescope` suffix, so the per-run token and the
    /// fabric radio level behave exactly as for the `mt`/`mc` sessions.
    pub fn client_id_for(&self, radio: &str, shared_bus: bool) -> String {
        MqttAir {
            topic_root: String::new(),
            client_id: self.client_id.clone(),
        }
        .client_id_for(radio, shared_bus, "corescope")
    }
}

/// The `!<8 hex>` form of a node id typed any of the ways an operator types it:
/// `!f00d1a2b`, `f00d1a2b` or `0xf00d1a2b`. `None` when it is not a node number,
/// which [`Config::validate`] turns into a refusal.
///
/// `pub(crate)` so `POST /api/config/mqtt` can refuse a bad `gateway_id` while it
/// is still reading the body, and answer the *normalised* form it will write: the
/// startup refusal is the same rule, and one spelling of it lives here.
pub(crate) fn node_id_form(text: &str) -> Option<String> {
    let body = text.trim().trim_start_matches('!');
    let hex = body.trim_start_matches("0x").trim_start_matches("0X");
    if hex.is_empty() || hex.len() > 8 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let num = u32::from_str_radix(hex, 16).ok()?;
    Some(format!("!{num:08x}"))
}

/// Where [`Mqtt::url`] points, parsed once at startup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MqttAddr {
    pub host: String,
    pub port: u16,
}

/// The default cleartext MQTT port (IANA `mqtt`).
const MQTT_PORT: u16 = 1883;

/// A URL with its userinfo replaced by `***`, for error lines.
///
/// Every refusal in [`Mqtt::broker`] quotes this and never the raw value. The
/// one URL shape this publisher refuses outright is the one that carries a
/// password, and the operator reads a refusal in a terminal, in the run log and
/// sometimes in a bug report — the same reason `GET /api/config` redacts by
/// key name rather than by asking whether a value matters.
fn url_for_log(raw: &str) -> String {
    let (head, sep, tail) = match raw.split_once("://") {
        Some((scheme, rest)) => (scheme, "://", rest),
        None => ("", "", raw),
    };
    match tail.split_once('@') {
        Some((_, host)) => format!("{head}{sep}***@{host}"),
        None => raw.to_string(),
    }
}

/// Whether an airframe's slice holds a credential chain of its own: a
/// non-empty `password` or a non-empty `password_env`. An empty string is
/// "not stored" everywhere else in this file — the route's removal is `""`,
/// and [`Mqtt::resolve_password`] filters it — so it does not activate a
/// chain here either: a slice that says `password = ""` inherits the table's
/// credential like every other absent key, rather than shadowing it with an
/// anonymous connect nobody asked for.
fn chain_stated(pw: Option<&String>, env: Option<&String>) -> bool {
    pw.is_some_and(|p| !p.is_empty()) || env.is_some_and(|e| !e.trim().is_empty())
}

/// Parse one broker URL — the table's or an airframe's — into an address.
/// `key` is what the refusals name (`"[mqtt] url"` or `"[mqtt.meshcore] url"`),
/// because "which of the two urls is malformed" is the first question a
/// per-airframe broker produces.
fn parse_broker_url(raw: &str, key: &str) -> anyhow::Result<MqttAddr> {
    let (scheme, rest) = match raw.find("://") {
        Some(i) => (raw[..i].to_ascii_lowercase(), &raw[i + 3..]),
        None => ("mqtt".to_string(), raw),
    };
    // What an error line may quote. A URL that carries credentials has to be
    // reported with them gone: these refusals go to stderr and into bug
    // reports, and a url with a password in it is exactly the case where the
    // operator still needs to read the message.
    let shown = url_for_log(raw);
    if matches!(scheme.as_str(), "mqtts" | "ssl" | "tls" | "mqtt+tls") {
        anyhow::bail!(
            "{key} {shown:?} asks for TLS and this build has none. Point it at a local \
             plaintext listener (mosquitto on loopback, or stunnel in front of the broker) — \
             it will not silently downgrade a remote host to cleartext."
        );
    }
    if !matches!(scheme.as_str(), "mqtt" | "tcp" | "mqtt+tcp") {
        anyhow::bail!(
            "{key} {shown:?} has scheme {scheme:?} — this publisher speaks MQTT 3.1.1 \
             over TCP and understands `mqtt://`, `tcp://` or a bare host:port"
        );
    }
    // Credentials in the URL are refused rather than stripped: a stripped
    // password would still have been written into the config file, where any
    // reader of it (and the redaction that serves `/api/config`) has to know
    // that this one key is secret even though its name is not.
    let (user_info, host_port) = match rest.rsplit_once('@') {
        Some((ui, hp)) => (Some(ui), hp),
        None => (None, rest),
    };
    if user_info.is_some() {
        anyhow::bail!(
            "{key} {shown:?} carries credentials; use username and password / password_env \
             instead — a URL password ends up in the run log"
        );
    }
    let host_port = host_port.trim_end_matches('/');
    if host_port.contains('/') {
        anyhow::bail!(
            "{key} {shown:?} has a path; put the topic prefix in the protocol's \
             `[mqtt.meshtastic.air] topic_root` or `[mqtt.meshcore.air] topic_root`"
        );
    }
    // `::1:1883` is ambiguous, so the port is only taken from the last colon
    // when what precedes it is a name or a bracketed literal.
    let (host, port) = match host_port.rsplit_once(':') {
        Some((h, p)) if !h.is_empty() || host_port.starts_with('[') => {
            let port: u16 = p
                .trim_matches(']')
                .parse()
                .map_err(|_| anyhow::anyhow!("{key} {shown:?} has a port that is not a number"))?;
            (h.trim_matches(['[', ']']).to_string(), port)
        }
        _ => (host_port.to_string(), MQTT_PORT),
    };
    if host.is_empty() {
        anyhow::bail!("{key} {shown:?} names no host");
    }
    Ok(MqttAddr { host, port })
}

/// The credential chain, for one table or one airframe's slice: `password_env`
/// wins when its variable is set and non-empty, a stored `password` is used
/// otherwise, and with neither the session simply carries no password.
///
/// It never refuses (operator instruction, 2026-12-20: "get rid of this env
/// requirement for the MQTT password … let it be in the main config file"). The
/// password is a config field first and `password_env` an optional override, not
/// a requirement: a named variable that is unset — or set to the empty string —
/// falls through to the stored password, and with no stored password the run
/// starts and connects without one. That is a deliberate choice: the operator's
/// broker password is not a secret worth refusing to start over, and a missing
/// credential surfaces as the broker's own refusal on the bus row, not as a dead
/// daemon.
fn resolve_chain(password: Option<&String>, password_env: Option<&String>) -> Option<String> {
    if let Some(name) = password_env {
        if let Ok(v) = std::env::var(name) {
            if !v.is_empty() {
                return Some(v);
            }
        }
    }
    password.cloned().filter(|p| !p.is_empty())
}

impl Mqtt {
    /// The bus shape of one airframe's session. It is **derived from the
    /// airframe**, not a key the file states: Meshtastic is firmware's contract
    /// (`BusFormat::Firmware`), MeshCore has no firmware shape to follow and
    /// gets this project's JSON rows. A file that still carries `[mqtt] format`
    /// is refused by [`Config::validate`] with a pointer, not silently ignored.
    #[allow(dead_code)]
    pub fn bus_format(&self, protocol: &str) -> BusFormat {
        BusFormat::for_protocol(protocol)
    }

    /// Whether this run has a Meshtastic slot — the air the `msh/` tree is for.
    pub fn has_meshtastic(&self, cfg: &Config) -> bool {
        cfg.scan_plan()
            .iter()
            .any(|s| s.protocol.eq_ignore_ascii_case("meshtastic"))
    }

    /// Whether this run has a MeshCore slot — the air the JSON rows are for.
    pub fn has_meshcore(&self, cfg: &Config) -> bool {
        cfg.scan_plan()
            .iter()
            .any(|s| s.protocol.eq_ignore_ascii_case("meshcore"))
    }

    /// The Meshtastic region the topic root follows: `[mqtt] region` when the
    /// file names one, else the region of the plan's first Meshtastic air that
    /// matches a firmware preset row, else `None` (plain `msh`).
    ///
    /// Firmware rewrites its own root to `msh/<region>` on a region change
    /// (`MQTT.cpp:389-391`), and this is the same rule with the same source of
    /// truth: a slot whose `(freq, sf, bw, cr)` matches a preset row carries
    /// that row's region. A slot matching no row is not guessed at — an
    /// invented region is a phantom tree.
    pub fn meshtastic_region(&self, cfg: &Config) -> Option<String> {
        if let Some(r) = self
            .region
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(r.to_string());
        }
        let plan = cfg.scan_plan();
        let slot = plan
            .iter()
            .find(|s| s.protocol.eq_ignore_ascii_case("meshtastic"))
            .copied()?;
        crate::mt_presets::ALL
            .iter()
            .find(|p| {
                p.freq_hz == slot.freq_hz
                    && p.sf == slot.sf
                    && p.bw_khz == slot.bw_khz
                    && p.cr == slot.cr
            })
            .map(|p| p.region.to_string())
    }

    /// The Meshtastic session's topic root: `msh/<region>` when a region is
    /// known, else plain `msh` — firmware's own default root
    /// (`Default.h:80`) and the shape a region change writes (`MQTT.cpp:389-391`).
    /// An explicit `[mqtt.meshtastic.air] topic_root` wins over both, because
    /// naming the tree by hand is the operator overriding the derivation.
    pub fn meshtastic_root(&self, cfg: &Config) -> String {
        let explicit = self.meshtastic.air.topic_root.trim_matches('/').to_string();
        // The default root is `msh`; anything else is a root the operator named,
        // and a named root is not rewritten by a region.
        if explicit != "msh" {
            return explicit;
        }
        match self.meshtastic_region(cfg) {
            Some(region) => format!("msh/{region}"),
            None => "msh".to_string(),
        }
    }

    /// The `!<8 hex>` this run reports as its own identity on the bus: the
    /// gateway segment of every `2/e/` topic and the `gateway_id` of every
    /// envelope. Order: `[mqtt.meshtastic] gateway_id`, then `[device] node_id`,
    /// then the node number an **existing** `[nodeinfo]` key implies.
    ///
    /// `None` means this run has no Meshtastic node number at all, and then the
    /// firmware format publishes nothing on `2/e/` rather than inventing one: a
    /// made-up id is a node every app lists and nobody can reach. A `[nodeinfo]`
    /// table whose key file does not exist yet is deliberately not resolved here
    /// either — the scan loop creates it on first run, and a publisher thread
    /// must not be the thing that writes a private key.
    pub fn gateway_id(&self, cfg: &Config) -> Option<String> {
        let explicit = self
            .meshtastic
            .gateway_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                cfg.device
                    .node_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            });
        match explicit {
            Some(text) => node_id_form(text),
            None => crate::nodeinfo::existing_node_num(cfg).map(|num| format!("!{num:08x}")),
        }
    }

    /// The firmware uplink topic for one heard frame: `<root>/2/e/<channel>/<gw>`.
    /// `MQTT.cpp:406-407` builds `cryptTopic = root + "/2/e/"` and `:815` appends
    /// the channel id and the gateway's node id. `root` is [`Mqtt::root_for`], so
    /// a fabric member keeps its own radio level and two gateways never publish
    /// into one another's tree.
    pub fn envelope_topic(&self, root: &str, channel: &str, gateway: &str) -> String {
        format!("{root}/2/e/{channel}/{gateway}")
    }

    /// Whether anything will be published: `enabled` **and** a broker url —
    /// the table's own, or an airframe's. An airframe whose slice names no url
    /// inherits the table's, so one url still arms both sessions.
    pub fn on(&self) -> bool {
        self.enabled && self.any_url()
    }

    /// Whether any broker url is stated anywhere: `[mqtt] url` or either
    /// airframe's own. This is what `enabled = true` needs to mean something.
    pub fn any_url(&self) -> bool {
        Air::ALL.iter().any(|a| self.url_for(*a).is_some())
    }

    /// The broker url this airframe's session uses: `[mqtt.<air>] url` when
    /// the file names one for it, `[mqtt] url` otherwise. `None` when neither
    /// does — which is a row an operator can act on, not a default to invent.
    pub fn url_for(&self, air: Air) -> Option<&str> {
        self.own_url(air)
            .or_else(|| self.url.as_deref().map(str::trim).filter(|s| !s.is_empty()))
    }

    /// This airframe's **own** broker url, when the file names one for it —
    /// never the table's fallback. The editor answers it per slice so a field
    /// can tell "names its own broker" from "inherits the shared one".
    pub fn own_url(&self, air: Air) -> Option<&str> {
        match air {
            Air::Meshtastic => self.meshtastic.broker.url.as_deref(),
            Air::Meshcore => self.meshcore.broker.url.as_deref(),
        }
        .map(str::trim)
        .filter(|s| !s.is_empty())
    }

    /// The broker address. Errors rather than defaulting a host: `[mqtt]
    /// enabled` with a URL that does not name one is a typo, and a publisher
    /// that quietly connected somewhere else would put this run's traffic on a
    /// stranger's broker.
    pub fn broker(&self) -> anyhow::Result<MqttAddr> {
        let raw = self
            .url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow::anyhow!("[mqtt] url is required when [mqtt] enabled = true"))?;
        parse_broker_url(raw, "[mqtt] url")
    }

    /// The broker address **one airframe's session** dials: its own url when
    /// the file names one, the table's otherwise. The refusal names whichever
    /// key was actually read, because "which broker does MeshCore dial" is
    /// exactly the question this answers.
    pub fn broker_for(&self, air: Air) -> anyhow::Result<MqttAddr> {
        let own = self.own_url(air);
        let raw = own
            .or_else(|| self.url.as_deref().map(str::trim).filter(|s| !s.is_empty()))
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "[mqtt.{}] has no broker URL to publish to: set [mqtt.{}] url, or set [mqtt] url \
                     for both protocols to share",
                    air.as_str(),
                    air.as_str()
                )
            })?;
        let key = if own.is_some() {
            format!("[mqtt.{}] url", air.as_str())
        } else {
            "[mqtt] url".to_string()
        };
        parse_broker_url(raw, &key)
    }

    /// This airframe's own broker url, parsed — `Err` when the slice names no
    /// url of its own at all. The editor's per-slice answer, through the same
    /// parser the run uses, so a preview cannot disagree with a refusal.
    pub fn own_broker(&self, air: Air) -> anyhow::Result<MqttAddr> {
        let raw = self.own_url(air).ok_or_else(|| {
            anyhow::anyhow!("[mqtt.{}] names no broker URL of its own", air.as_str())
        })?;
        parse_broker_url(raw, &format!("[mqtt.{}] url", air.as_str()))
    }

    /// The password to connect with, or `None` for an anonymous connect.
    ///
    /// `password_env` wins when its variable is set and non-empty. A named
    /// variable that is **not** set (or is set to the empty string) falls through
    /// to a stored `[mqtt] password`, and with neither the run simply carries no
    /// password — it never refuses to start. The password is a config field
    /// first (operator instruction, 2026-12-20); `password_env` is an optional
    /// override. A missing credential surfaces as the broker's own refusal on the
    /// bus row, where the operator can see it, not as a daemon that will not boot.
    pub fn resolve_password(&self) -> anyhow::Result<Option<String>> {
        Ok(resolve_chain(
            self.password.as_ref(),
            self.password_env.as_ref(),
        ))
    }

    /// The password **one airframe's session** connects with. The slice's own
    /// chain when the file gives that airframe a `password` or a
    /// `password_env` — shadowing, so the table's pair does not leak into a
    /// broker the operator gave it a credential for — and the table's chain
    /// otherwise, which is exactly [`Mqtt::resolve_password`]. Like the table's,
    /// it never refuses: an unset variable falls through to the stored password,
    /// and with neither the session carries none.
    pub fn resolve_password_for(&self, air: Air) -> anyhow::Result<Option<String>> {
        let (pw, env, own) = self.credentials_for(air);
        if own {
            Ok(resolve_chain(pw, env))
        } else {
            self.resolve_password()
        }
    }

    /// The `(password, password_env)` pair one airframe's session resolves
    /// from, and whether it is the slice's **own** chain: its slice's when the
    /// slice holds one, the table's otherwise.
    fn credentials_for(&self, air: Air) -> (Option<&String>, Option<&String>, bool) {
        let (pw, env) = match air {
            Air::Meshtastic => (
                self.meshtastic.broker.password.as_ref(),
                self.meshtastic.broker.password_env.as_ref(),
            ),
            Air::Meshcore => (
                self.meshcore.broker.password.as_ref(),
                self.meshcore.broker.password_env.as_ref(),
            ),
        };
        if chain_stated(pw, env) {
            (pw, env, true)
        } else {
            (self.password.as_ref(), self.password_env.as_ref(), false)
        }
    }

    /// The key a notice or a refusal names for this airframe's credential
    /// chain: `[mqtt.<air>]` when the slice holds one, `[mqtt]` otherwise —
    /// because "which password does this session carry" is two questions now.
    pub fn credential_label(&self, air: Air) -> String {
        if self.credentials_for(air).2 {
            format!("[mqtt.{}]", air.as_str())
        } else {
            "[mqtt]".to_string()
        }
    }

    /// The environment variable name this airframe's credential would come
    /// from, when one is named — for the startup notice that says which
    /// credential the run actually carries. The slice's when the slice holds a
    /// chain of its own, the table's otherwise.
    pub fn password_env_for(&self, air: Air) -> Option<&str> {
        let (_, env, _) = self.credentials_for(air);
        env.map(|s| s.as_str()).filter(|s| !s.trim().is_empty())
    }

    /// This airframe's broker user: its slice's when named, the table's
    /// otherwise.
    pub fn username_for(&self, air: Air) -> Option<&str> {
        let own = match air {
            Air::Meshtastic => self.meshtastic.broker.username.as_deref(),
            Air::Meshcore => self.meshcore.broker.username.as_deref(),
        };
        own.map(str::trim).filter(|s| !s.is_empty()).or_else(|| {
            self.username
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
    }

    /// The slice one airframe's session reads its broker and tunables from.
    /// `POST /api/config/mqtt` writes here, and the editor reads here.
    pub fn broker_slice(&self, air: Air) -> &MqttBroker {
        match air {
            Air::Meshtastic => &self.meshtastic.broker,
            Air::Meshcore => &self.meshcore.broker,
        }
    }

    /// This airframe's QoS: its slice's when named, the table's otherwise. Every
    /// publish of that session carries it, so it is the file's answer for that
    /// connection alone — never a value one protocol borrows from the other.
    pub fn qos_for(&self, air: Air) -> u8 {
        self.broker_slice(air).qos.unwrap_or(self.qos)
    }

    /// This airframe's CONNECT keepalive in seconds.
    pub fn keepalive_s_for(&self, air: Air) -> u16 {
        self.broker_slice(air)
            .keepalive_s
            .unwrap_or(self.keepalive_s)
    }

    /// This airframe's retained-`status` re-publish cadence in seconds.
    pub fn status_interval_s_for(&self, air: Air) -> u64 {
        self.broker_slice(air)
            .status_interval_s
            .unwrap_or(self.status_interval_s)
    }

    /// This airframe's `metrics` cadence in seconds; `0` turns that topic off for
    /// that session only.
    pub fn metrics_interval_s_for(&self, air: Air) -> u64 {
        self.broker_slice(air)
            .metrics_interval_s
            .unwrap_or(self.metrics_interval_s)
    }

    /// This airframe's stored broker password, for the write-only
    /// `{set, len}` answer — never the value.
    pub fn air_password(&self, air: Air) -> Option<&str> {
        match air {
            Air::Meshtastic => self.meshtastic.broker.password.as_deref(),
            Air::Meshcore => self.meshcore.broker.password.as_deref(),
        }
        .filter(|s| !s.is_empty())
    }

    /// The airframe's slice of the table: root + client id for the Meshtastic
    /// session, the same shape for the MeshCore one.
    pub fn slice(&self, air: Air) -> &MqttAir {
        air.slice(self)
    }

    /// The client identifier of one airframe's session. `shared_bus` is the
    /// fabric case: N engines, one broker, and an identifier each — the
    /// airframe suffix (`mt`/`mc`) is part of both sessions' identity, so the
    /// two never collide on one radio either.
    pub fn client_id_for(&self, radio: &str, shared_bus: bool, air: Air) -> String {
        self.slice(air)
            .client_id_for(radio, shared_bus, air.suffix())
    }

    /// The topic root of one airframe's session: `<root>/<radio>` for a fabric,
    /// `<root>` for the single-radio run that is the normal deployment. Two
    /// radios under one root would fight over the **same retained `status`
    /// topic** — each one's `offline` erasing the other's `online` — and a
    /// topic that lies about the fleet is worse than one more level in the name.
    ///
    /// `cfg` is the file being published from: the Meshtastic root is derived
    /// through [`Mqtt::meshtastic_root`] (region from the plan's first Meshtastic
    /// slot, or an explicitly named root), the MeshCore root is the raw table
    /// value with the radio level added.
    pub fn root_for(&self, radio: &str, shared_bus: bool, air: Air, cfg: &Config) -> String {
        match air {
            Air::Meshtastic => {
                let root = self.meshtastic_root(cfg);
                if shared_bus {
                    format!("{root}/{radio}")
                } else {
                    root
                }
            }
            Air::Meshcore => self.meshcore.air.root_for(radio, shared_bus),
        }
    }
}

/// The cadence `[mc_advertise]` arms when the file says nothing: one MeshCore
/// **flood** advert every 47 hours.
///
/// This is the number MeshCore's own repeater ships with — `_prefs.flood_advert_interval
/// = 47; // 47 hours` (`references/meshcore` @ `75b04ef`,
/// `examples/simple_repeater/MyMesh.cpp:905`, and the same in
/// `simple_room_server/MyMesh.cpp:662`) — not a number chosen here. The frame
/// class is the same one this daemon emits: an advert on the flood route (`11 …`,
/// which is what a peer stamps when it copies us — fact 20), so a repeater that
/// named itself an order of magnitude more often than every shipped MeshCore
/// repeater would be spending other people's channel time to be slightly more
/// findable.
///
/// What that default does **not** carry over is MeshCore's second timer: a shipped
/// repeater also sends a **zero-hop local** advert every 2 minutes
/// (`MyMesh.cpp:904`), which is what refreshes a directly-heard neighbour's view
/// of it. This daemon schedules only the flood advert, so one frame carries both
/// jobs — that is the honest reason to pick a faster value than 47 h, and the
/// bench's own `[mc_advertise] interval_s = 900` is exactly that: an operator
/// watching for a witness copy cannot wait two days for one. A file's own value
/// always outranks this default.
///
/// [`ADVERT_MIN_INTERVAL_S`] is the floor and `POST /api/config/adverts` writes any
/// value at or above it; MeshCore's own CLI will not set a flood advert faster
/// than 3 h (`CommonCLI.cpp:493-500`), which is what
/// [`BROADCAST_MIN_PICKER_S`] offers as its fastest option.
pub const MC_ADVERTISE_DEFAULT_INTERVAL_S: u64 = 47 * 3600;

/// The cadence `[nodeinfo]` arms when the file says nothing: one signed nodeinfo
/// every three hours, which is firmware's own default for every role.
///
/// `default_node_info_broadcast_secs 3 * 60 * 60` (`references/firmware` @
/// `f584291`, `src/mesh/Default.h:34`), applied when the device has no configured
/// value (`NodeDB.cpp:1330`) and read back as the module's timer
/// (`NodeInfoModule.cpp:131`). It is not a router-specific number: firmware's
/// role table moves `node_info_broadcast_secs` for `TAK`, `TAK_TRACKER` and
/// `CLIENT_HIDDEN` (`NodeDB.cpp:1881`, `:1896`, `:1908`) and leaves a router on
/// the default.
///
/// The cost is stated rather than hidden: a signed nodeinfo is ~130 bytes, about a
/// second of SF11/250 air, so eight seconds of airtime a day.
/// [`NODEINFO_MIN_INTERVAL_S`] refuses anything faster.
pub const NODEINFO_DEFAULT_INTERVAL_S: u64 = 3 * 3600;

/// The cadence `[position]` arms when the file says nothing: twelve hours, which
/// is firmware's default for a **router**.
///
/// `default_broadcast_interval_secs` is `IF_ROUTER(ONE_DAY / 2, 60 * 60)`
/// (`src/mesh/Default.h:20`) — 43 200 s for a router, 3600 s for a client — and it
/// is what `NodeDB.cpp:1481` writes into `position_broadcast_secs`. This daemon is
/// infrastructure, so the router arm is the one that describes it.
///
/// The number on air may be larger or smaller than this and still be right: a
/// value below [`POSITION_STATIONARY_FLOOR_S`] is *raised* by firmware rather than
/// refused (`PositionModule.cpp:589-598`), which is what
/// [`FixedPosition::effective_interval_s`] implements and what `effective_interval_s`
/// on the API serves. The MeshCore half is unaffected — MeshCore has no position
/// packet; the pair rides inside the advert and so follows
/// [`MC_ADVERTISE_DEFAULT_INTERVAL_S`].
pub const POSITION_DEFAULT_INTERVAL_S: u64 = 12 * 3600;

/// The cadence a broadcast of this `kind` arms when the row itself is silent.
///
/// One function because three places need the same answer and two of them are
/// writing the number down where an operator will read it back:
/// [`IdentityEntity::interval`] (a declared `[[identities]]` row that omitted
/// `interval_s`), `POST /api/config/identities` `add` (which writes a cadence into
/// the file for a row it is creating), and the served `interval_default_s` on every
/// identity view. A struct that stands for three kinds cannot answer this in
/// `Default::default()`, so it is answered here, by kind.
pub fn default_interval_for_kind(kind: &str) -> u64 {
    match kind {
        "mc_advertise" => MC_ADVERTISE_DEFAULT_INTERVAL_S,
        "position" => POSITION_DEFAULT_INTERVAL_S,
        // `"nodeinfo"`, and any kind a future table adds before this match learns
        // it: the identity cadence is the least surprising of the three.
        _ => NODEINFO_DEFAULT_INTERVAL_S,
    }
}

/// The floor for `[position] interval_s`: one second. The route accepts anything
/// at or above it because firmware does not refuse a fast position — it *raises* a
/// stationary one to [`POSITION_STATIONARY_FLOOR_S`] on air — so refusing 60 s in
/// the editor would be wrong twice over: the write is legal and the frame goes out
/// on the raised timer. One named constant rather than a bare `1`, because the
/// route, the draft check and `interval_route_min_s` on the API all answer it.
pub const POSITION_MIN_INTERVAL_S: u64 = 1;

/// The fastest cadence the **dashboard** offers for any of the three identity
/// tables: three hours — the operator's rule, "3 Hours should be minimum", and
/// coincidentally MeshCore's own floor for a flood advert
/// (`CommonCLI.cpp:493-500`: "interval range is 3-168 hours").
///
/// This is a picker floor, **not** a config floor, and the two must not be
/// conflated: a picker rule promoted into a validation rule would refuse the
/// bench's working `interval_s = 900` file at startup, which is the dead-button
/// failure this project has been asked to stop shipping twice. A file may still
/// hold a shorter value and the run honours it. The routes keep their own, lower
/// floors beside this one: [`ADVERT_MIN_INTERVAL_S`] (60 s),
/// [`NODEINFO_MIN_INTERVAL_S`] (1 h, firmware's own `min_node_info_broadcast_secs`)
/// and [`POSITION_MIN_INTERVAL_S`] (1 s). `config_api::summary` serves
/// `BROADCAST_MIN_PICKER_S.max(<table's floor>)` as `interval_min_s` and each
/// table's floor as `interval_route_min_s`, so a menu of presets and a typed field
/// that validates against the route can both be honest at once — and every default
/// above sits inside the offered range, so a fresh install's cadence is always
/// something the menu can light up rather than an off-menu value it can only warn
/// about.
pub const BROADCAST_MIN_PICKER_S: u64 = 3 * 3600;

/// The slowest cadence `POST /api/config/{adverts,nodeinfo,position}` will write.
/// `interval_s` is turned into an `Instant` offset and a wall-clock epoch for
/// `[state]`; 30 days is already "off" with extra steps, and the toggle says off,
/// so a larger number only makes a broken value harder to notice. One constant
/// for all three tables, published to the GUI as `interval_max_s` beside each
/// table's own floor so a picker never offers a value the route refuses.
pub const MAX_INTERVAL_S: u64 = 30 * 24 * 3600;

/// Originate **signed Meshtastic nodeinfo** so this radio is a named node and
/// not an anonymous relay (default off; see [`crate::nodeinfo`]).
///
/// A Meshtastic peer can attribute a *forwarded* frame to whoever stamped it,
/// but a digipeat says nothing about who parsed it (fact 22), and since 2.8 a
/// node that has never seen us refuses an **unsigned** nodeinfo outright under
/// STRICT `pkc`, and under the shipped COMPATIBLE default merely answers with a
/// zeroed signature to ask for a signed one (`NodeDB::refusesUnsignedIdentity`,
/// and `Router`'s `verifyFirstContactNodeInfo`). So the only way this host-side
/// radio appears in anyone's app is a `NODEINFO_APP` packet carrying a `User`
/// with our Curve25519 key inside, XEdDSA-signed over the header values it travels in —
/// and the node number is `crc32` of that key (`NodeDB::generateAndSaveKeys`),
/// not a label we pick.
///
/// The key file is a 32-byte seed at `key` (beside `[state] path` when there is
/// one, else `~/.config/rustrepeater/mt-identity.key`), created `0600` on
/// `create_new` and never overwritten — the same rule `[mc_advertise]` follows.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NodeInfo {
    /// Send signed nodeinfo on a timer. Off by default: this advertises *us*,
    /// and only the operator can decide that this radio should be a node.
    pub enabled: bool,
    /// `User.long_name` (firmware's cap is 24 UTF-8 bytes). Defaults to
    /// `[device] name`.
    pub long_name: Option<String>,
    /// `User.short_name`, 1–4 UTF-8 bytes. Defaults to the first four bytes of
    /// the long name; firmware rejects a nodeinfo with no name, so neither may
    /// be empty.
    pub short_name: Option<String>,
    /// Seconds between broadcasts. Default [`NODEINFO_DEFAULT_INTERVAL_S`]
    /// (900 s — Meshtastic's own cadence for a router on LongFast); floor
    /// [`NODEINFO_MIN_INTERVAL_S`] (the same 900 s), enforced by
    /// [`Config::validate`] and by `POST /api/config/nodeinfo` — the dashboard
    /// offers nothing faster than [`BROADCAST_MIN_PICKER_S`], but a file may
    /// still carry less. This is the payload that makes us visible, so a chatty
    /// value is self-inflicted congestion, not coverage.
    pub interval_s: u64,
    /// Slot to send on. Defaults to the first Meshtastic slot in the plan.
    pub slot: Option<String>,
    /// Seed file. `~` is expanded. Like [`McAdvertise::key`]: a path, never a key.
    pub key: Option<String>,
}

impl Default for NodeInfo {
    fn default() -> Self {
        Self {
            enabled: false,
            long_name: None,
            short_name: None,
            interval_s: NODEINFO_DEFAULT_INTERVAL_S,
            slot: None,
            key: None,
        }
    }
}

/// The floor for `[nodeinfo] interval_s`: one hour, which is firmware's own
/// floor for the same field — `min_node_info_broadcast_secs 60 * 60`
/// (`src/mesh/Default.h:37`, clamped back up in `AdminModule.cpp:943-945`). The
/// reason to keep it below [`NODEINFO_DEFAULT_INTERVAL_S`] is that a floor is
/// where an operator who has *measured* the air can go, and refusing them a value
/// the reference firmware accepts is us inventing a stricter protocol. Below an
/// hour a signed nodeinfo stops being an identity announcement and becomes channel
/// filler: the frame is ~130 bytes, about a second of SF11/250 air each time. The
/// dashboard offers nothing faster than [`BROADCAST_MIN_PICKER_S`]; this is the
/// floor a hand-written file and `POST /api/config/nodeinfo` still honour, served
/// as `interval_route_min_s` so the editor's typed field accepts it.
pub const NODEINFO_MIN_INTERVAL_S: u64 = 3600;

impl NodeInfo {
    /// Where the identity seed lives. Beside the state file when there is one —
    /// same rule and same reason as [`McAdvertise::key_path`]: a private key
    /// must not land in whatever directory the daemon happened to be started
    /// from, and it belongs with the rest of that radio's state. With no state
    /// file either, it is the per-user config dir
    /// ([`crate::nodeinfo`]'s default, mirroring
    /// `rustmesh_meshtastic::identity::default_key_path`).
    pub fn key_path(&self, state_path: Option<&str>) -> std::path::PathBuf {
        if let Some(k) = self.key.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            return expand_home(k);
        }
        match state_path {
            Some(p) => {
                let mut path = std::path::PathBuf::from(p);
                path.set_file_name("mt-identity.key");
                path
            }
            None => rustmesh_meshtastic::identity::default_key_path()
                .unwrap_or_else(|| std::path::PathBuf::from("mt-identity.key")),
        }
    }

    /// The slot this fires on: the slot that carries the identity kind, with
    /// the legacy `slot` key and first-Meshtastic fallback handled inside
    /// [`Config::identity_egress`]. A removed slot resolves to `None` (dormant),
    /// not an error.
    pub fn slot_of(&self, cfg: &Config) -> Option<usize> {
        cfg.identity_egress("nodeinfo")
    }

    /// `User.long_name` after the `[device] name` default and firmware's cap.
    pub fn long_name_for(&self, cfg: &Config) -> String {
        let name = self
            .long_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&cfg.device.name);
        rustmesh_meshtastic::identity::truncate_utf8(
            name,
            rustmesh_meshtastic::identity::LONG_NAME_MAX,
        )
        .to_string()
    }

    /// `User.short_name` after the `long_name[..4]` default and the 4-byte cap.
    pub fn short_name_for(&self, cfg: &Config) -> String {
        match self
            .short_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(s) => rustmesh_meshtastic::identity::truncate_utf8(
                s,
                rustmesh_meshtastic::identity::SHORT_NAME_MAX,
            )
            .to_string(),
            None => rustmesh_meshtastic::identity::truncate_utf8(
                &self.long_name_for(cfg),
                rustmesh_meshtastic::identity::SHORT_NAME_MAX,
            )
            .to_string(),
        }
    }
}

/// A **fixed position** — where this radio says it is (`[position]`).
///
/// Three things about this are not this project's choices, and each one is why
/// the table looks the way it does:
///
/// * **One source of truth, two airframes.** `lat`/`lon`/`alt_m` are degrees and
///   metres, and the two protocols' units differ by three orders of magnitude
///   (Meshtastic `latitude_i` is deg×1e-7, a MeshCore advert's `lat` is
///   deg×1e-6). Storing degrees means the conversion lives at exactly two
///   places — [`rustmesh_meshtastic::position`] and
///   [`rustmesh_meshcore::identity::advert_data_at`]'s caller — instead of in a config
///   file a human types into.
/// * **The cadence is firmware's, not a preference.** `interval_s` defaults to
///   `default_broadcast_interval_secs` — 3600 s on a client, 12 h on a router
///   (`references/firmware/src/mesh/Default.h:20`) — and a *stationary* position
///   is floored at `default_position_stationary_broadcast_secs` = 21 960 s, i.e.
///   the 6 h dedup window plus one tick (`Default.h:26-28`,
///   `TrafficManagementModule.h:201`). Firmware does not reject a smaller
///   configured value — `PositionModule::runOnce` raises the *effective* interval
///   to that floor whenever `fixed_position` is set
///   (`PositionModule.cpp:589-598`), so a fixed position simply never talks more
///   often than every 6.1 h. [`Self::effective_interval_s`] is that number.
/// * **MeshCore carries no altitude.** `AdvertDataBuilder` encodes lat and lon
///   and nothing else (`AdvertDataHelpers.h:29-30`), so `alt_m` reaches the
///   Meshtastic frame only. That asymmetry is real firmware, not a bug here, and
///   the API says so rather than showing a field that never leaves.
///
/// `precision_bits` is firmware's privacy knob (`PositionPrecision.cpp:9-33`):
/// 32 is the exact fix, 15 the cap a publicly-decryptable channel may carry
/// (`MAX_POSITION_PRECISION_PUBLIC_KEY`), and 0 means "send no position at all".
/// The default, 32, is what a private channel allows; the daemon clamps it per
/// channel rather than refusing a value the operator asked for.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FixedPosition {
    /// Publish on the Meshtastic slot's timer. Off leaves the rest of the table
    /// inert instead of half-armed.
    pub enabled: bool,
    /// Latitude in degrees, −90..90. `None` is "no position", never `0,0` —
    /// Null Island is a real place in the Gulf of Guinea and a marker there is
    /// indistinguishable from a parse bug (`crate::neighbours::Position::new`).
    pub lat: Option<f64>,
    /// Longitude in degrees, −180..180.
    pub lon: Option<f64>,
    /// Metres above mean sea level. Meshtastic only: a MeshCore advert has no
    /// field for it (`BaseChatMesh.cpp:32-41`).
    pub alt_m: Option<i32>,
    /// Seconds between broadcasts. Default [`POSITION_DEFAULT_INTERVAL_S`] (12 h —
    /// firmware's router default, `Default.h:20`). A value below
    /// [`POSITION_STATIONARY_FLOOR_S`] is **not** refused — firmware lifts it on
    /// air (`PositionModule.cpp:589-598`, and [`Self::effective_interval_s`]),
    /// so [`Config::validate`] and `POST /api/config/position` accept from
    /// [`POSITION_MIN_INTERVAL_S`] and the dashboard offers nothing faster than
    /// [`BROADCAST_MIN_PICKER_S`].
    pub interval_s: u64,
    /// Bits of coordinate precision to keep; 32 is exact, 15 the public-channel
    /// cap, 0 means send nothing.
    pub precision_bits: u32,
    /// Slot to leave from. `None` is the plan's own Meshtastic egress, and the
    /// MeshCore half is always the plan's MeshCore slot, because the advert is
    /// built there (`[mc_advertise]`).
    pub slot: Option<String>,
}

impl Default for FixedPosition {
    fn default() -> Self {
        Self {
            enabled: false,
            lat: None,
            lon: None,
            alt_m: None,
            interval_s: POSITION_DEFAULT_INTERVAL_S,
            // Full precision. The channel clamp is applied where the channel is
            // known, not here.
            precision_bits: 32,
            slot: None,
        }
    }
}

/// The floor for a **stationary** position broadcast. A fixed position never
/// moves, so this is what firmware's own effective-interval raise produces
/// (`PositionModule.cpp:589-598`): `max(position_broadcast_secs, floor)`. Below
/// it, receivers dedup the frame away and the airtime is wasted.
///
/// `default_position_stationary_broadcast_secs` is the dedup window
/// `default_traffic_mgmt_position_min_interval_secs` (6 h, `Default.h:46`) plus
/// one `kPosTimeTickMs` tick (6 min, `TrafficManagementModule.h:201`), which
/// `Default.h:26-28` spells out and a `static_assert`
/// (`TrafficManagementModule.cpp:1328-1330`) keeps honest.
pub const POSITION_STATIONARY_FLOOR_S: u64 = 6 * 3600 + 6 * 60;
impl FixedPosition {
    // The coordinate/precision/slot helpers that used to live here moved to
    // [`IdentityEntity`] (`lat_lon_i` / `lat_lon_e6` / `precision_for`) and
    // [`Config::identity_egress_id`], so a declared `[[identities]]` position
    // entity and the implicit legacy one share one conversion path. They are
    // not duplicated on this struct: the entity is what the scheduler builds
    // from, and two copies of a deg×1e6 scale is how a marker lands 100 km off.

    /// The interval this run would use if it armed now: the configured value,
    /// lifted to the stationary floor. `interval_s` is what the file says; this
    /// is what goes on air, and it is the raise `PositionModule::runOnce` makes
    /// (`PositionModule.cpp:589-598`) rather than a filter this daemon invents.
    pub fn effective_interval_s(&self) -> u64 {
        self.interval_s.max(POSITION_STATIONARY_FLOOR_S)
    }
}
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McChannel {
    /// Group channel name. A `#hashtag` name is special in MeshCore: its key is
    /// derived from the name itself, so a hashtag row may leave `secret_b64` out.
    pub name: String,
    /// Group secret as base64 (16 or 32 bytes).
    ///
    /// May be omitted (or empty) for a `#hashtag` channel: firmware derives that
    /// key as `sha256("#name")[..16]` and *publishes the derivation*
    /// (`docs/companion_protocol.md`, "Channel Types"), so writing it into a
    /// config file would be pretending a public fact is a secret. It is also
    /// what a client puts on air when it shares the channel: the name.
    #[serde(default)]
    pub secret_b64: Option<String>,
}

/// MeshCore flood forwarding — **opt-in**, default off.
///
/// MeshCore is flood-routed, so a repeater that retransmits everything it
/// hears can storm a live net. This relay therefore charges the egress slot's
/// airtime budget, drops frames whose flood path already contains our own hash
/// (armed when `path_hash` is configured), optionally refuses anything deeper
/// than `max_hops` (the default is firmware's own path-capacity ceiling, so by
/// default a deep mesh is relayed like every other repeater on it), and by
/// default refuses the slot a frame arrived on — see `same_slot`. The
/// copy it transmits is the heard frame with our `path_hash` appended to the
/// flood path and the hop count bumped, which is what a real MeshCore repeater
/// does (`Mesh::routeRecvPacket`, fact 20); a verbatim copy is what storms a
/// net, so `path_hash` is required.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct McRelay {
    /// Whether MeshCore flood relaying is armed. Three states, and the absent
    /// one is the common case:
    ///
    /// - **Key absent (the default): relaying is ON.** A slot that names no
    ///   `relay` inherits this, and the run arms the relay whenever a stamp can
    ///   resolve — explicit `path_hash` bytes, or `"auto"` *or the key absent*
    ///   with a MeshCore identity to read from: one enabled **and carried by a
    ///   slot** (a declared row no slot references is dormant — it "must not
    ///   borrow the first slot of its kind"). With nothing to read from the
    ///   relay is **dormant**: the daemon starts as usual and one banner line
    ///   says so, so the `/identities` wizard can create the identity — and
    ///   that write's own restart arms the relay. This is the shape every stock
    ///   MeshCore repeater has: a node that repeats by default, attributable by
    ///   its own stamp.
    /// - `true`: armed the same way — the stamp resolves from explicit bytes,
    ///   or from an identity when `path_hash` says `"auto"`. `"auto"` with
    ///   nothing to read from is **dormant** rather than a refusal (the engine
    ///   will not air a copy without a stamp), while an absent or malformed
    ///   `path_hash` is still refused: that is a decision the file has not
    ///   made, not a state to wait out. A copy without our hash reads as a
    ///   fresh zero-hop flood, which is why a stamp is required at all.
    /// - `false`: off; a slot can still opt in with its own `relay = true`.
    pub enabled: Option<bool>,
    /// Optional tightening: refuse to forward once a frame's flood path already
    /// carries this many stamps.
    ///
    /// **Firmware has no such threshold.** `Mesh::routeRecvPacket`
    /// (`mc:src/Mesh.cpp:344-357`) relays any flood whose path still fits one
    /// more stamp — `(n + 1) * hash_size <= MAX_PATH_SIZE`, 64 bytes, i.e. up
    /// to 63 one-byte hashes — and `forward_for_relay` enforces exactly that
    /// ceiling ("path full"). The default (64) therefore *is* the firmware
    /// behaviour: `path_hops()` never exceeds 63, so this check never fires and
    /// a deep mesh is relayed like every other repeater on it.
    ///
    /// A lower value is an operator choice to stop repeating earlier and save
    /// airtime, but it makes this node deaf to traffic deeper than it — the
    /// 2026-12-20 outage was the old default of 3 refusing every frame on a net
    /// whose traffic arrived at 9–19 hops, leaving the relay armed and silent.
    pub max_hops: usize,
    /// Also forward `ADVERT` floods.
    ///
    /// **On by default, because that is what every other repeater on the air
    /// does.** `Mesh::routeRecvPacket` has no advert exception at all: an ADVERT
    /// flood reaches `forwardForSend` like any other (`mc:src/Mesh.cpp:252-288`,
    /// where the signature is verified *before* it stores the contact **or**
    /// forwards the packet), and the 2026-11-24/25 captures on this net prove it
    /// live — `11 01 b4 78…` and `11 01 35 78…` are two repeaters' stamped copies
    /// of a third node's advert (facts 20 and 31).
    ///
    /// This matters more than it looks: **an advert is the only frame that
    /// teaches a client who a node is and how to reach it.** A repeater that
    /// drops them is a hole in exactly the mechanism a distant client needs — a
    /// far phone learns a contact's path from the *flood* advert's relay stamps
    /// (`populateContactFromAdvert` ← `CMD_GET_ADVERT_PATH`), and a repeater that
    /// refuses to carry one leaves every node behind it unnameable and
    /// untraceable. The old `false` was our own invented caution, the same class
    /// as the `max_hops = 3` and `same_slot = false` outages: a conservative
    /// default that reads as a broken network.
    ///
    /// The storm concern is real but already bounded by mechanisms firmware
    /// relies on: the Ed25519 verify (a forged advert is dropped by every real
    /// node, so we would be its only carrier — gap 3), the packet-hash dedup (a
    /// copy we hear back is `mc dup`, never a second transmit), and the strictly
    /// newer timestamp a re-advert needs (fact 23). A repeater advert is ~0.76 s
    /// of air; an operator who wants that back sets `false`, and the frame is
    /// then skipped *before* the verify, so the cost of refusing is one ed25519
    /// check we do not pay.
    pub adverts: bool,
    /// Forward back out the very slot the frame was heard on.
    ///
    /// **On by default.** A MeshCore repeater is a single-radio device — this is
    /// the only shape it actually has, and a plan with one MeshCore slot has
    /// nowhere else to send ([`Config::mc_egress_slots`]) — and it is safe for
    /// the same reason the stamp exists: the copy carries our `path_hash`, so
    /// `flood_would_loop` refuses any frame that already has it, and the
    /// ingress frame's packet hash is recorded the moment we hear it, so our own
    /// copy comes back as `mc dup` instead of a second transmit. A plan with
    /// more than one MeshCore slot pays one extra transmit per relayed frame
    /// (the ingress slot joins the egress list); set this to `false` to forward
    /// only to the *other* slots.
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
    /// ([`rustmesh_meshcore::relay::forward_for_relay`]) — MeshCore's shipped builds use
    /// 1-byte path hashes (`PATH_HASH_SIZE 1`), so on such a mesh this is the
    /// first byte that identifies us. Keep it three bytes so a wider mesh also
    /// works.
    pub path_hash: Option<String>,
    /// Bytes per flood-path entry in frames **this node originates** —
    /// adverts and `/tx` group texts — `1`, `2` or `3`, default **3**.
    ///
    /// This is the originator's choice, the companion's `hash_mode` + 1
    /// (`Mesh::sendFlood`'s `path_hash_size`): the `path_len` byte of a
    /// fresh flood declares the size with zero entries, and every relay
    /// behind it preserves the declaration and stamps that many bytes
    /// (`Mesh::routeRecvPacket` reads `getPathHashSize()` off the frame).
    /// It therefore changes nothing about relaying other nodes' floods —
    /// those keep the size their originator declared. Three bytes names a
    /// relay by three pubkey bytes instead of one (1-in-256 first-byte
    /// collisions cannot alias two nodes), at two extra bytes of air per
    /// hop and a 21-hop ceiling instead of 63 under `MAX_PATH_SIZE`.
    /// `1` reproduces shipped firmware's `PATH_HASH_SIZE` default.
    #[serde(default = "path_hash_size_default")]
    pub path_hash_size: u8,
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
    /// The transport codes (region scopes) this daemon can resolve, as
    /// `[high, low]` pairs. Firmware's rule is `MyMesh::allowPacketForward`
    /// (`mc:examples/simple_repeater/MyMesh.cpp:436-442`): a **transport**
    /// flood is relayed only when its codes match a region this node knows —
    /// "unknown transport code, or wildcard not allowed for FLOOD packet" is
    /// refused, because a repeater that forwards a scope it cannot verify is
    /// relaying traffic its region never licensed.
    ///
    /// Empty (the default) means no **specific** scope is forwarded, while a
    /// wildcard-scoped flood (`transport_codes[0] == 0`) still is: upstream's
    /// `findMatch` maps that to the wildcard region, which ships
    /// flood-allowed (`RegionMap.cpp:191`, `wildcard.flags = 0`). So the
    /// default refuses only scopes this node cannot verify, and a plain
    /// shared-channel deployment behaves as before. Set a pair when the
    /// operator's repeater serves one named region — never list invented codes
    /// just to admit traffic, because a wrong scope is relayed traffic the
    /// region never licensed.
    pub transport_codes: Vec<[u16; 2]>,
}

/// The originator's flood-path hash size when the file names none: 3
/// bytes, the least ambiguous size firmware accepts (1..=3).
fn path_hash_size_default() -> u8 {
    3
}

impl Default for McRelay {
    fn default() -> Self {
        Self {
            enabled: None,
            max_hops: 64,
            adverts: true,
            same_slot: true,
            path_hash: None,
            path_hash_size: path_hash_size_default(),
            forward_delay_ms: None,
            contention: false,
            transport_codes: Vec::new(),
        }
    }
}

impl McRelay {
    /// Whether a **transport-scoped** flood may be relayed
    /// (`MyMesh::allowPacketForward`, `mc:examples/simple_repeater/MyMesh.cpp:436-442`).
    ///
    /// Firmware's answer has three cases, ported exactly (`RegionMap::findMatch`,
    /// `mc:src/helpers/RegionMap.cpp:190-206`):
    /// - no codes (a plain `ROUTE_FLOOD`) → relayed;
    /// - `transport_codes[0] == 0` (the wildcard scope) → resolves to the
    ///   wildcard region, which ships flood-allowed, so it is relayed;
    /// - a specific code → relayed only when this node can resolve it, i.e. the
    ///   operator's `[mc_relay] transport_codes` table names that first code.
    ///   Anything else is "unknown transport code" and refused at the source.
    pub fn transport_allowed(&self, codes: Option<[u16; 2]>) -> bool {
        match codes {
            // No transport codes: a plain flood, which firmware relays freely.
            None => true,
            // `findMatch` line 191: a zero first code is the wildcard region,
            // and its shipped flags allow flooding. Refusing this was the
            // 2026-12-10 regression: a scoped send with a null scope (the
            // companion's `sendFloodScoped`, `codes = [0, 0]`) is relayed by
            // every stock repeater but was dropped here by an empty table.
            Some([0, _]) => true,
            // Upstream matches only `transport_codes[0]` (`RegionMap.cpp:199`);
            // the second code is the sender's return-region hint, which
            // companion firmware leaves 0 and never gates a forward on.
            Some(want) => self
                .transport_codes
                .iter()
                .any(|declared| declared[0] == want[0]),
        }
    }
    /// Whether [`Self::path_hash`] asks for the `[mc_advertise]` identity
    /// instead of naming bytes. Checked before [`Self::parsed_path_hash`]
    /// because "auto" is not hex and so parses as `None`.
    ///
    /// A *default-on* run — the `enabled` key absent — treats an absent
    /// `path_hash` as `"auto"`: a fresh box has no identity yet, and once
    /// [`Config::mc_advert_armed`] one exists its write's own restart arms the
    /// relay without the operator naming a stamp. An explicit `enabled =
    /// true` does **not** get this treatment — its refusal names the fix
    /// (`path_hash = "auto"` or bytes), which is the point of the explicit
    /// state.
    pub fn path_hash_is_auto(&self) -> bool {
        if matches!(
            self.path_hash
                .as_deref()
                .map(str::trim)
                .map(|s| s.to_ascii_lowercase()),
            Some(ref s) if s == "auto" || s == "identity" || s == "node_id" || s == "node-id"
        ) {
            return true;
        }
        self.path_hash.is_none() && self.enabled.is_none()
    }

    /// Whether relaying is armed from the table alone — the slot-independent
    /// half of [`Config::any_mc_slot_relaying`]: an absent key is on, `true`
    /// is on, `false` is off (a slot can still opt in with its own `relay`).
    pub fn relay_enabled(&self) -> bool {
        self.enabled.unwrap_or(true)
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
/// interval: [`MC_ADVERTISE_DEFAULT_INTERVAL_S`] is what MeshCore's own repeater
/// ships with for the flood advert. Note that a shipped node runs **two** timers
/// — a zero-hop local advert every 2 minutes (`MyMesh.cpp:904`) and this flood
/// advert every 47 hours (`MyMesh.cpp:905`) — and this daemon schedules only the
/// flood one. A peer also drops a re-advert whose timestamp is not strictly newer,
/// so the engine keeps a strictly increasing timestamp across restarts (see
/// [`crate::state`]).
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct McAdvertise {
    pub enabled: bool,
    /// Name peers show. MeshCore requires one (`onAdvertRecv` rejects a nameless
    /// advert) and rejects `[] \ : , ? *`, which
    /// [`rustmesh_meshcore::identity::advert_data`] strips.
    pub name: Option<String>,
    /// `"repeater"` (the default) or `"chat"`.
    #[serde(rename = "type")]
    pub adv_type: String,
    /// Seconds between adverts. Default [`MC_ADVERTISE_DEFAULT_INTERVAL_S`] — the
    /// 47 h flood cadence MeshCore's own repeater ships with. Floor
    /// [`ADVERT_MIN_INTERVAL_S`], while the dashboard offers nothing faster than
    /// [`BROADCAST_MIN_PICKER_S`] (which is also MeshCore's own CLI floor for a flood
    /// advert).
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
            interval_s: MC_ADVERTISE_DEFAULT_INTERVAL_S,
            key: None,
            slot: None,
        }
    }
}

/// The floor for `[mc_advertise] interval_s`. One advert is ~120 B — ~0.76 s of
/// MeshCore SF7/62.5k air — so a minute is already the aggressive end, and
/// anything below it reads as a misconfigured value rather than an intent. The
/// dashboard offers nothing faster than [`BROADCAST_MIN_PICKER_S`]; this is the
/// floor a hand-written file and `POST /api/config/adverts` still honour, which
/// is what keeps a bench proving an advert on air in minutes a working config.
pub const ADVERT_MIN_INTERVAL_S: u64 = 60;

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
        rustmesh_meshcore::identity::advert_data(name, self.is_repeater())
            .ok_or_else(|| anyhow::anyhow!("[mc_advertise] name {name:?} has no usable chars"))?;
        Ok(name)
    }

    /// Where the identity seed lives. Beside the state file when there is one:
    /// a private key should not appear in whatever directory a daemon happened
    /// to be started from, and it belongs with the rest of that radio's state.
    /// With no state file either, it is the per-user config dir — see
    /// `rustmesh_meshcore::identity::default_key_path`.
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
            None => rustmesh_meshcore::identity::default_key_path()
                .unwrap_or_else(|| std::path::PathBuf::from("mc-identity.key")),
        }
    }
}

/// Expand a leading `~`.
///
/// Every path an operator writes in the file goes through this — an identity
/// key, `[state] path`, `[capture] path` — because those are the only places a
/// config has to name a file on disk, and a config that a second user can copy
/// has to be able to say "my home directory" without naming anyone's.
pub(crate) fn expand_home(p: &str) -> std::path::PathBuf {
    if let Some(rest) = p.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            return std::path::PathBuf::from(home).join(rest);
        }
    }
    std::path::PathBuf::from(p)
}

impl McChannel {
    /// True when the file holds no key for this row, so the key comes from the
    /// channel *name* — a `#hashtag` channel. Nothing here is a secret, which is
    /// exactly why the API may say so out loud.
    pub fn is_derived(&self) -> bool {
        self.secret_b64
            .as_deref()
            .map(str::trim)
            .is_none_or(str::is_empty)
    }

    pub fn secret(&self) -> anyhow::Result<Vec<u8>> {
        if self.is_derived() {
            if !self.name.starts_with('#') {
                anyhow::bail!(
                    "mc_channels[{}].secret_b64 is missing: only a `#hashtag` channel may omit \
                     it, because MeshCore derives that key from the name alone",
                    self.name
                );
            }
            return Ok(rustmesh_meshcore::channel::hashtag_secret(&self.name).to_vec());
        }
        use base64::Engine as _;
        let k = base64::engine::general_purpose::STANDARD
            .decode(self.secret_b64.as_deref().unwrap_or("").trim())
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
    /// PSK as base64: a full 16- or 32-byte key, or the **one-byte short PSK
    /// index** a client shows as "PSK #n" (`AQ==` is #1, the firmware default;
    /// `Cw==` is #11). A short index is expanded exactly like firmware does —
    /// that key ships in every firmware binary, so it is not a secret.
    pub psk_b64: String,
    /// `meshtastic_channelSettings.use_aead`: this channel is AES-CCM rather
    /// than AES-CTR (gap 10, `fw:src/mesh/Channels.cpp:57`). It is not a
    /// preference: a peer that says AEAD and we treat as CTR produce different
    /// hashes *and* different ciphers, so the field is what the operator got
    /// from the peer, not a choice this daemon makes for them.
    #[serde(default)]
    pub use_aead: bool,
}

/// What `[channel] psk_b64` actually means, after firmware's own rules.
#[derive(Debug, Clone)]
pub struct Psk {
    /// The AES key the air is encrypted with.
    pub key: Vec<u8>,
    /// `Some(n)` when the configured PSK was a one-byte short index — the key
    /// is then one of firmware's *published* expansions, not a secret.
    pub index: Option<u8>,
    /// A sentence about the bytes we were handed (expanded from an index, or
    /// zero-padded), for the startup line and the API: a peer that was given
    /// half a key pads it the same way, so padding is what keeps the link
    /// working — silently *not* padding is what would make us deaf.
    pub note: Option<&'static str>,
}

impl Channel {
    pub fn psk(&self) -> anyhow::Result<Vec<u8>> {
        Ok(self.key()?.key)
    }

    /// Decode and expand the configured PSK the way `Channels::getKey` does
    /// (references/firmware/src/mesh/Channels.cpp:270-300).
    pub fn key(&self) -> anyhow::Result<Psk> {
        use base64::Engine as _;
        let raw = base64::engine::general_purpose::STANDARD
            .decode(self.psk_b64.trim())
            .map_err(|e| anyhow::anyhow!("channel.psk_b64: {e}"))?;
        let (key, note) = rustmesh_meshtastic::crypto::expand_psk(&raw)
            .map_err(|e| anyhow::anyhow!("channel.psk_b64: {e}"))?;
        Ok(Psk {
            index: (raw.len() == 1).then(|| raw[0]),
            key,
            note,
        })
    }
}

/// One Meshtastic key the daemon may decrypt a received frame with.
///
/// Built by [`Config::mt_keyring`]: the configured `[channel]`, plus firmware's
/// published default key. This is RX-only data — it names what may decode a
/// frame. TX egresses are derived separately (`[channel]` and the explicit
/// built-in `LongFast` row), so a key here never decides what a send signs with.
#[derive(Debug, Clone)]
pub struct MtKey {
    /// What a frame decoded with this key is labelled as. The built-in row's
    /// name says what the row *is* (`default #1`) rather than inventing the
    /// name the channel was given.
    pub name: String,
    /// The header hash this key produces for this row's own name: the fast path
    /// for a configured channel, and what it stamps on transmit.
    pub hash: u8,
    pub psk: Vec<u8>,
    /// `Some(n)` when this is one of firmware's short-PSK indexes, whose keys
    /// ship in every firmware binary — so trying it against a frame whose hash
    /// nothing else covers tests a *published* key, not somebody's secret.
    pub index: Option<u8>,
    /// The built-in default row: never the transmit egress, and its absence
    /// never makes a send refuse (the configured `[channel]` owns that).
    pub builtin: bool,
    /// What we did to the bytes we were given (expanded from an index, or
    /// zero-padded), so the banner can say it instead of implying it.
    pub note: Option<&'static str>,
    /// `use_aead`: this channel is AES-CCM, not AES-CTR (gap 10). The flag
    /// changes exactly two things — the hash it answers (`^0xAE`,
    /// `Channels.cpp:57`) and the cipher the frame body uses — so an operator
    /// with an AEAD channel is not asked to re-derive either.
    pub use_aead: bool,
}

impl MtKey {
    /// Whether this key may be tried against a frame whose header hash it does
    /// not produce. A channel *name* is an input to that hash and never travels
    /// on air, so a named channel that kept firmware's default key is only
    /// readable this way; a key the operator supplied is never spent on
    /// strangers' frames.
    pub fn published(&self) -> bool {
        self.index.is_some()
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
    /// CH341 only: dip `RXEN` low for this many milliseconds after each
    /// RX-Done, so the MeshToad's green LED — gated by `RXEN` through Q1
    /// (schematic p2), with no LED pin of its own — blinks once per
    /// received packet. `0` (the default) leaves the LED as the plain
    /// "in RX" lamp. Refused by [`Config::validate`] on any other backend:
    /// `spidev` hats have no `RXEN` to dip, and `sim` has no LED at all.
    #[serde(default)]
    pub rx_led_pulse_ms: u64,
}

impl Radio {
    /// The pulse width this radio actually blinks, or `None` when the LED
    /// stays a state lamp: off, or a backend that has no `RXEN` to dip.
    /// The engine asks this rather than re-deriving the gate, so the
    /// "CH341 only" rule has one spelling.
    pub fn rx_led_pulse(&self) -> Option<u64> {
        if self.backend == "ch341" && self.rx_led_pulse_ms > 0 {
            Some(self.rx_led_pulse_ms)
        } else {
            None
        }
    }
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
    /// `"2.4"` matches the same socket chain on any bus. `rmesh devices`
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
/// First field bring-up reported 2026-12-20 (RAK6421 + RAK13302, RX verified,
/// TX uncalibrated) — see `crates/rustmesh-spidev` and
/// [`docs/hardware.md`](../../../docs/hardware.md).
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
    /// Front-end-module **enable** lines (gpiochip line numbers), driven HIGH
    /// and held at open, before any reset, with a 100 ms settle — the RAK13302's
    /// SKY66122 needs GPIO 12 and 13 (slot 1) held out hi or the FEM is
    /// unconfigured: the chip answers SPI, RX hears almost nothing, TX never
    /// reaches the antenna. Boards without a switched FEM leave this empty.
    /// **Not** the same signal as `rxen`, which is the MeshToad's dynamic FEM
    /// RX-enable (low during TX bursts) — different semantics, different pins.
    pub en_pins: Vec<u32>,
}

impl Default for Spi {
    fn default() -> Self {
        Self {
            device: "/dev/spidev0.0".into(),
            gpio_chip: "/dev/gpiochip0".into(),
            speed_hz: rustmesh_spidev::DEFAULT_SPEED_HZ,
            // No guessed header lines: [radio.spi] must say what is wired.
            cs: None,
            rxen: None,
            reset: None,
            busy: None,
            irq: None,
            en_pins: Vec::new(),
        }
    }
}

/// `backend = "sim"`: a simulated board on a shared in-process air medium
/// (`rustmesh-sim`). A lab harness, not a runtime option — it exists so the multi-radio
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
    /// See [`Radio::rx_led_pulse_ms`].
    pub rx_led_pulse_ms: u64,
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
            rx_led_pulse_ms: 0,
        }
    }
}

impl RadioDef {
    /// As the `[radio]` shape the engine and `rustmesh-radio` already speak.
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
            rx_led_pulse_ms: self.rx_led_pulse_ms,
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
    /// top of it (see `rustmesh_airtime::SlotBudgets`).
    #[serde(default)]
    pub duty_pct: Option<u8>,
    /// Meshtastic rebroadcast role **for this slot's air**, overriding
    /// `[relay] role` for frames heard here. Each air plays its own part: a
    /// slot on a busy public channel that only pushes traffic onward wants
    /// `router` (early window); one that stands in for a local node wants
    /// `client` (late window, and it cancels a pending relay once another node
    /// has said it). **A MeshCore slot ignores it** — MeshCore has no roles,
    /// its forward timing is `[mc_relay] contention`. Unset means `[relay]
    /// role`, so single-air configs are unchanged.
    #[serde(default)]
    pub role: Option<String>,
    /// The identity broadcasts this slot carries, by kind: `mc_advertise`,
    /// `nodeinfo` or `position`. **The slot owns the assignment**, not the
    /// identity table: removing a slot removes its identities with it, which is
    /// why a removed slot can no longer make an identity invalid.
    ///
    /// `None` is the legacy shape (slot named by `[mc_advertise] slot = …` and
    /// friends); `Some(vec![])` is an explicit "carries no identity" in a file
    /// that already assigns identities on slots. When any slot is `Some`, the
    /// slot lists are authoritative and the legacy `slot` keys are ignored.
    ///
    #[serde(default)]
    pub identities: Option<Vec<String>>,
    /// The *named identity entity id* this slot carries, for the many-identity
    /// shape (`[[identities]]`). A slot references one entity; the entity's
    /// `kind` decides the airframe. `None` falls back to the legacy kind list
    /// (`identities`) and then to the table-owned `slot` keys.
    #[serde(default)]
    pub identity: Option<String>,
    /// Whether frames heard on **this slot's air** are forwarded, overriding
    /// the plan-wide default for this slot alone — the relay switch belongs to
    /// the air it repeats on, so a two-MeshCore-air bench can forward one and
    /// only listen on the other (operator ask, 2026-12-20). **A Meshtastic
    /// slot ignores it**: Meshtastic forwarding is governed by `[relay] role`
    /// (including `client_mute`), so the key stays in the file and warns at
    /// startup rather than being silently erased — the same rule `role` follows
    /// on a MeshCore slot. Unset means the inherited default: relaying is **on
    /// by default** unless `[mc_relay] enabled = false`.
    #[serde(default)]
    pub relay: Option<bool>,
}

/// The identity kinds a slot may carry, with the label a picker shows and the
/// airframe that kind must leave on. One list so `Config::validate`, the slot
/// API and the dashboard picker cannot drift about which identities exist.
pub const IDENTITY_CHOICES: &[(&str, &str, &str)] = &[
    ("mc_advertise", "MeshCore advert", "meshcore"),
    ("nodeinfo", "Meshtastic nodeinfo", "meshtastic"),
    ("position", "Fixed position", "meshtastic"),
];

/// The protocol an identity kind leaves on, or `None` for a typo.
pub fn identity_protocol(kind: &str) -> Option<&'static str> {
    IDENTITY_CHOICES
        .iter()
        .find(|(k, _, _)| *k == kind)
        .map(|(_, _, proto)| *proto)
}

/// The picker label for an identity kind.
pub fn identity_label(kind: &str) -> Option<&'static str> {
    IDENTITY_CHOICES
        .iter()
        .find(|(k, _, _)| *k == kind)
        .map(|(_, label, _)| *label)
}

/// The seed file a **declared** entity of `kind`/`id` derives when it names no
/// explicit key — the derivation [`IdentityEntity::key_path`] runs, available before
/// the entity exists. The identities route names new rows with it, and it must
/// be able to ask which ids' seeds are already taken: a removed row leaves its
/// key on disk (a key outlives its row), so an auto-named row landing on that
/// orphan would have `generate` adopt the very identity the operator removed —
/// same node id, same colliding first byte (fadeface, 2026-12-21). `None` for
/// a kind with no key of its own (`position`).
pub fn derived_key_path(
    kind: &str,
    id: &str,
    state_path: Option<&str>,
) -> Option<std::path::PathBuf> {
    let (legacy_name, prefix, default_path) = match kind {
        "mc_advertise" => (
            "mc-identity.key",
            "mc-identity",
            rustmesh_meshcore::identity::default_key_path(),
        ),
        "nodeinfo" => (
            "mt-identity.key",
            "mt-identity",
            rustmesh_meshtastic::identity::default_key_path(),
        ),
        _ => return None,
    };
    let file_name = if id == kind {
        legacy_name.to_string()
    } else {
        format!("{prefix}-{id}.key")
    };
    let mut path = match state_path {
        Some(p) => std::path::PathBuf::from(p),
        None => default_path.unwrap_or_else(|| std::path::PathBuf::from(legacy_name)),
    };
    path.set_file_name(file_name);
    Some(path)
}

/// A **named identity entity**: one scheduled broadcast identity, declared as a
/// `[[identities]]` row. This is the many-identity shape — a radio may carry
/// several adverts, several nodeinfos and (at most one) a fixed position, each
/// with its own key file and cadence, resolved to a slot by its kind.
///
/// A legacy file with no `[[identities]]` rows is read as if it declared one
/// implicit entity per enabled legacy table (`[mc_advertise]`, `[nodeinfo]`,
/// `[position]`), whose `id` is the kind string and whose fields mirror that
/// table exactly — see [`Config::identity_entities`]. A declared row of a kind
/// always wins over that kind's implicit entity, so a file may migrate one
/// table at a time without the two disagreeing.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct IdentityEntity {
    /// Stable name for the entity, referenced when a slot is assigned to it;
    /// unique across every entity. The implicit legacy entities use the kind
    /// string (`"nodeinfo"`).
    pub id: String,
    /// What this entity broadcasts: `"mc_advertise"`, `"nodeinfo"` or
    /// `"position"` (see [`identity_protocol`]).
    pub kind: String,
    /// Off means the entity is declared but not broadcast. Default true.
    pub enabled: bool,
    /// Seconds between broadcasts. Absent means this **kind's** default —
    /// [`default_interval_for_kind`] — because one struct stands for three kinds and
    /// `Default::default()` cannot see which one it is building. Read it through
    /// [`IdentityEntity::interval`]; the per-kind floor is enforced by
    /// [`Config::validate`].
    pub interval_s: Option<u64>,
    /// Identity seed file (a path, never a key). `None` means the per-entity
    /// default — `mc-identity-<id>.key` / `mt-identity-<id>.key` beside
    /// `[state] path`, else in the per-user config dir. The implicit legacy
    /// entities (whose `id` equals their `kind`) keep today's exact filenames
    /// (`mc-identity.key` / `mt-identity.key`). A `position` entity has no key.
    pub key: Option<String>,
    /// MeshCore advert name — required for `mc_advertise` (MeshCore rejects a
    /// nameless advert).
    pub name: Option<String>,
    /// `"repeater"` (default) or `"chat"` — the MeshCore advert device type.
    pub adv_type: String,
    /// Meshtastic `User.long_name` (nodeinfo). Defaults to `[device] name`.
    pub long_name: Option<String>,
    /// Meshtastic `User.short_name` (nodeinfo). Defaults to the long name's
    /// first four bytes.
    pub short_name: Option<String>,
    /// Latitude in degrees (position).
    pub lat: Option<f64>,
    /// Longitude in degrees (position).
    pub lon: Option<f64>,
    /// Metres MSL (position; Meshtastic only — MeshCore has no altitude field).
    pub alt_m: Option<i32>,
    /// Coordinate precision bits (position). Default 32; clamped to 15 on a
    /// publicly-decryptable channel where the channel is known.
    pub precision_bits: u32,
}

impl Default for IdentityEntity {
    fn default() -> Self {
        Self {
            id: String::new(),
            kind: String::new(),
            enabled: true,
            interval_s: None,
            key: None,
            name: None,
            adv_type: "repeater".into(),
            long_name: None,
            short_name: None,
            lat: None,
            lon: None,
            alt_m: None,
            precision_bits: 32,
        }
    }
}

impl IdentityEntity {
    /// The cadence this entity broadcasts at: its own `interval_s`, or its
    /// **kind's** default when the row stayed silent about it.
    ///
    /// Every consumer reads this rather than the field. A declared row is described
    /// by the same struct whatever it broadcasts, so the number a row left out can
    /// only be resolved where the kind is known — and resolving it wrong would put a
    /// MeshCore advert on Meshtastic's nodeinfo cadence, or a nodeinfo on the
    /// two-day advert cadence, silently, from a file that named no cadence at all.
    pub fn interval(&self) -> u64 {
        self.interval_s
            .unwrap_or_else(|| default_interval_for_kind(&self.kind))
    }

    /// The seed file this entity's identity lives in, or `None` for a
    /// `position` entity (which has no key).
    ///
    /// An explicit [`Self::key`] always wins. Otherwise the implicit legacy
    /// entities (`id == kind`) keep the exact filenames the singleton tables
    /// use today, and a declared entity gets a per-id name so two nodeinfos do
    /// not share one seed. The directory follows the same rule as
    /// [`McAdvertise::key_path`] / [`NodeInfo::key_path`]: beside `[state] path`
    /// when there is one, else the per-user config dir.
    pub fn key_path(&self, state_path: Option<&str>) -> Option<std::path::PathBuf> {
        if self.kind == "position" {
            return None;
        }
        if let Some(k) = self.key.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            return Some(expand_home(k));
        }
        derived_key_path(&self.kind, &self.id, state_path)
    }

    /// `User.long_name` after the `[device] name` default and firmware's cap —
    /// the entity-driven twin of [`NodeInfo::long_name_for`].
    pub fn long_name_for(&self, cfg: &Config) -> String {
        let name = self
            .long_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&cfg.device.name);
        rustmesh_meshtastic::identity::truncate_utf8(
            name,
            rustmesh_meshtastic::identity::LONG_NAME_MAX,
        )
        .to_string()
    }

    /// `User.short_name` after the `long_name[..4]` default and the 4-byte cap —
    /// the entity-driven twin of [`NodeInfo::short_name_for`].
    pub fn short_name_for(&self, cfg: &Config) -> String {
        match self
            .short_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(s) => rustmesh_meshtastic::identity::truncate_utf8(
                s,
                rustmesh_meshtastic::identity::SHORT_NAME_MAX,
            )
            .to_string(),
            None => rustmesh_meshtastic::identity::truncate_utf8(
                &self.long_name_for(cfg),
                rustmesh_meshtastic::identity::SHORT_NAME_MAX,
            )
            .to_string(),
        }
    }

    /// The advert name to broadcast, or the reason there is none — the
    /// entity-driven twin of [`McAdvertise::advertised_name`].
    pub fn advertised_name(&self) -> anyhow::Result<&str> {
        let name = self
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow::anyhow!("[[identities]] {} needs a name", self.id))?;
        rustmesh_meshcore::identity::advert_data(name, self.is_repeater())
            .ok_or_else(|| anyhow::anyhow!("name {name:?} has no usable chars"))?;
        Ok(name)
    }

    /// `"repeater"` unless the type says `"chat"` — the entity-driven twin of
    /// [`McAdvertise::is_repeater`].
    pub fn is_repeater(&self) -> bool {
        !self.adv_type.eq_ignore_ascii_case("chat")
    }

    /// The interval this entity would use if it armed now. For a `position`
    /// entity this is the configured value lifted to the stationary floor
    /// (firmware's raise, [`POSITION_STATIONARY_FLOOR_S`]); for the other kinds
    /// it is the configured value.
    pub fn effective_interval_s(&self) -> u64 {
        if self.kind == "position" {
            self.interval().max(POSITION_STATIONARY_FLOOR_S)
        } else {
            self.interval()
        }
    }

    /// The `(lat_i, lon_i)` pair in Meshtastic's deg×1e7 units, or `None` when
    /// the pair is not a coordinate. Both halves are required together: half a
    /// coordinate is not a place.
    pub fn lat_lon_i(&self) -> Option<(i32, i32)> {
        let lat = rustmesh_meshtastic::position::lat_from_deg(self.lat?)?;
        let lon = rustmesh_meshtastic::position::lon_from_deg(self.lon?)?;
        Some((lat, lon))
    }

    /// The pair in MeshCore's deg×1e6 units — a different scale, so
    /// [`Self::lat_lon_i`] cannot be reused. A MeshCore advert has no
    /// altitude, so this returns only the pair.
    pub fn lat_lon_e6(&self) -> Option<(i32, i32)> {
        let scale = |deg: f64, bound: f64| -> Option<i32> {
            if !deg.is_finite() || !(-bound..=bound).contains(&deg) {
                return None;
            }
            let v = (deg * 1e6).round();
            (f64::from(i32::MIN)..=f64::from(i32::MAX))
                .contains(&v)
                .then_some(v as i32)
        };
        Some((scale(self.lat?, 90.0)?, scale(self.lon?, 180.0)?))
    }

    /// The precision actually applied on `is_public` air (firmware clamps a
    /// publicly-decryptable channel to 15 bits) — any listener can read it, so
    /// a fine fix there is a privacy accident.
    pub fn precision_for(&self, is_public: bool) -> u32 {
        rustmesh_meshtastic::position::clamp_for_channel(self.precision_bits, is_public)
    }
}

/// The role names `[relay] role` and a slot's `role` accept. One list so the
/// config error, the startup banner and the API's slot views cannot drift from
/// what [`rustmesh_meshtastic::role::Role::parse`] accepts.
pub const ROLE_CHOICES: &[&str] = &["client", "client_mute", "router", "router_late"];

/// The same roles as a picker's rows: name plus the one line that says when to
/// pick it (firmware's `DeviceConfig` roles, AGENTS fact 33; `CLIENT_MUTE` is the
/// one that never rebroadcasts, `FloodingRouter.cpp:167-170`).
pub const ROLE_CHOICES_SHOWN: &[(&str, &str)] = &[
    (
        "client",
        "Late rebroadcast window; cancels a relay if another node has already sent the packet",
    ),
    (
        "client_mute",
        "Never rebroadcasts: receives and decodes packets but transmits nothing",
    ),
    ("router", "Early rebroadcast window; keeps its queued relay"),
    (
        "router_late",
        "Late rebroadcast window; keeps the relay but moves it to the end of that window",
    ),
];

impl Slot {
    /// The role this slot's air plays: its own `role` when set and recognised,
    /// else `fallback` (`[relay] role`). An unrecognised name is not silently
    /// rewritten here — `Config::validate` refuses it — but a caller that has
    /// no validation in its path (a draft being assembled) must not panic, so
    /// the fallback wins and the operator sees the config error elsewhere.
    pub fn role(
        &self,
        fallback: rustmesh_meshtastic::role::Role,
    ) -> rustmesh_meshtastic::role::Role {
        match self.role.as_deref() {
            Some(name) => rustmesh_meshtastic::role::Role::parse(name).unwrap_or(fallback),
            None => fallback,
        }
    }

    /// The role name a view should print for this slot, and whether it came
    /// from the slot or from `[relay] role`. MeshCore slots answer `None`:
    /// printing a Meshtastic role against MeshCore air would be a claim the
    /// daemon cannot support.
    pub fn role_view(&self, fallback: rustmesh_meshtastic::role::Role) -> Option<(String, bool)> {
        if self.protocol == "meshcore" {
            return None;
        }
        let name = self.role(fallback).name().to_string();
        Some((name, self.role.is_some()))
    }

    /// Whether this slot forwards MeshCore frames: its own `relay` when it
    /// names one, else the plan-wide inherited default
    /// ([`McRelay::relay_enabled`] — on unless the table says otherwise).
    pub fn mc_relays(&self, cfg: &Config) -> bool {
        self.relay.unwrap_or(cfg.mc_relay.relay_enabled())
    }

    /// The resolved MeshCore-forward state a view should print, and whether it
    /// came from the slot or from `[mc_relay]`. Meshtastic slots answer `None`:
    /// their forwarding is `[relay] role`'s business, and printing a MeshCore
    /// switch against Meshtastic air would be a claim the daemon cannot support.
    pub fn relay_view(&self, cfg: &Config) -> Option<(bool, bool)> {
        if self.protocol != "meshcore" {
            return None;
        }
        Some((self.mc_relays(cfg), self.relay.is_some()))
    }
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
        let ms = rustmesh_airtime::airtime_ms(
            payload_bytes,
            &rustmesh_airtime::AirtimeParams {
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

/// The dwell policy's and CAD planner's symbol time is `rustmesh_airtime`'s — one
/// formula for the whole tree, bandwidth correction included (`bw_khz` is the
/// integer kHz spelling; 62 spreads at 62.5 kHz, and the local copy of this
/// formula used to make every CAD visit 0.8 % optimistic on a MeshCore slot).
pub use rustmesh_airtime::symbol_us;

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
    let ms = rustmesh_airtime::airtime_ms(
        DWELL_FRAME_BYTES,
        &rustmesh_airtime::AirtimeParams {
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
/// [`rustmesh_meshcore::preamble_for_sf`] because the MeshCore presets table has to
/// state the same consequence — this is the derivation those presets leave
/// unstated on purpose.
pub fn meshcore_preamble(sf: u8) -> u16 {
    rustmesh_meshcore::preamble_for_sf(sf)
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
    /// slot-time × CW math — see `rustmesh-meshtastic::role`). A fixed value is
    /// kept as an escape hatch for lab configs; it also pins the
    /// bridge-shift delay.
    pub backoff_ms: Option<u64>,
    /// How long a heard packet stays a known duplicate, seconds. **`0` (the
    /// default) never expires a row** while the ring still holds it — firmware's
    /// own answer for both airframes (`fw:src/mesh/PhoneAPI.cpp:1082`
    /// `DEFAULT_*_FORWARDING_DB_TTL = 0`, and MeshCore's `_tables->wasSeen()`, a
    /// fixed-size ring with no timestamp at all). Both rings are capacity-bounded
    /// (`seen_capacity`), so a long TTL costs stored entries and nothing else,
    /// while a short one re-launches a relay for a duplicate that arrives late —
    /// which is exactly what a multi-hop net produces. A non-zero value is
    /// honoured for a deployment that wants the sweep.
    pub seen_ttl_s: u64,
    /// How many packets the dedup rings remember (Meshtastic `(from, id)` and
    /// MeshCore packet-hash each get one ring of this size).
    pub seen_capacity: usize,
    /// RX re-arm timeout; USB IRQ polling makes long continuous RX risky.
    pub rx_timeout_s: u64,
    /// Arm firmware's **published default key** (PSK #1, base64 `AQ==`) for RX
    /// decryption even when no `[channel]` names it. On by default: the key
    /// ships in every firmware binary, so a channel that still uses it is not
    /// secret traffic, and the default channel is the air an operator most
    /// often wants to read. Because a channel *name* is an input to the header
    /// hash and never travels on air, this key is also tried against frames
    /// whose hash nothing else covers — that is the only way to read a named
    /// channel that kept the default key. It is never the transmit egress and
    /// never replaces a configured channel. Set false to decode only what
    /// `[channel]` arms.
    pub default_channel: bool,
    /// Multi-slot receive mechanism: `"cad"` (the default) makes one CAD
    /// probe per visit and only arms RX on a detection — yayrf's scanner
    /// shape, and the reason a multi-slot plan hears most of what airs.
    /// `"dwell"` is the older mechanism, kept as an opt-in: it time-slices
    /// continuous RX across the plan, which is structurally blind for most of
    /// each cycle (`crate::coverage`). The CAD planner sizes symbols per slot
    /// so the cycle fits the shortest preamble (`crate::cad`, AGENTS fact 35).
    /// A single-slot plan is unaffected by either: one air needs no switching,
    /// so the radio is simply received on it continuously.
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
    /// Answer a **Meshtastic unicast addressed to us** the way a stock node
    /// does: `want_ack` earns `Routing{NONE}` (delivered), and a
    /// `want_response` that nothing here answers earns
    /// `Routing{NO_RESPONSE}` — a NAK, which is what stops the sender burning
    /// its retries and reporting `MAX_RETRANSMIT`. Audit gap 24; cited in
    /// [`crate::responder::offer_ack`].
    ///
    /// **Off by default**, because it is new air on a deployment that today
    /// answers only a nodeinfo request and a traceroute. It is bounded: only a
    /// frame whose `to` is *our* node number earns an answer, never a broadcast
    /// and never a frame aimed elsewhere. One frame heard through three
    /// repeaters earns three answers, which is firmware's own behaviour ("in
    /// case the our first ack gets lost", `ReliableRouter.cpp:110-112`).
    pub unicast_ack: bool,
    /// Wake-slot / idle-probe mode (yayrf's `wake.*`): with **exactly two**
    /// slots, the named one is the *probed* wake slot — the other stays in
    /// continuous RX while this one gets a single CAD probe every
    /// [`wake_probe_ms`](Self::wake_probe_ms). A detection arms RX on it long
    /// enough for a full frame, and once a frame is heard the slot keeps being
    /// probed every [`wake_active_ms`](Self::wake_active_ms) until it has been
    /// quiet for [`wake_timeout_s`](Self::wake_timeout_s). `None` (the
    /// default) scans the plan the way `scan` says, so an existing file is
    /// unchanged. A CAD-scan variant: it requires `scan = "cad"`, because a
    /// dwell plan would silently change meaning.
    #[serde(default)]
    pub wake_slot: Option<String>,
    /// Interval between probes of the wake slot while idle, milliseconds
    /// (yayrf `WAKE_PROBE_DEFAULT_MS = 1000`).
    #[serde(default = "wake_probe_default_ms")]
    pub wake_probe_ms: u16,
    /// Quiet time on the wake slot before it drops back to the idle cadence,
    /// seconds (yayrf `WAKE_TIMEOUT_DEFAULT_S = 60`).
    #[serde(default = "wake_timeout_default_s")]
    pub wake_timeout_s: u16,
    /// Probe interval while the wake slot is woken, milliseconds (yayrf
    /// `WAKE_ACTIVE_DEFAULT_MS = 200`): the main slot is still received
    /// between probes, so this trades its relaying for how fast the wake slot
    /// is heard.
    #[serde(default = "wake_active_default_ms")]
    pub wake_active_ms: u16,
    pub queue_depth: usize,
}

/// yayrf's `WAKE_PROBE_DEFAULT_MS`.
fn wake_probe_default_ms() -> u16 {
    1000
}
/// yayrf's `WAKE_TIMEOUT_DEFAULT_S`.
fn wake_timeout_default_s() -> u16 {
    60
}
/// yayrf's `WAKE_ACTIVE_DEFAULT_MS`.
fn wake_active_default_ms() -> u16 {
    200
}

impl Default for Relay {
    fn default() -> Self {
        Self {
            role: "client".into(),
            backoff_ms: None,
            // Firmware's no-expiry dedup table (gap 17/18); see the field doc.
            seen_ttl_s: 0,
            seen_capacity: 160,
            rx_timeout_s: 10,
            default_channel: true,
            // yayrf's shape out of the box: CAD probes with RX armed only on a
            // detection. `"dwell"` stays a legal, explicit opt-in for a plan
            // whose operator wants time-sliced RX.
            scan: "cad".into(),
            lbt: false,
            lbt_force_ms: 4000,
            unicast_ack: false,
            wake_slot: None,
            wake_probe_ms: wake_probe_default_ms(),
            wake_timeout_s: wake_timeout_default_s(),
            wake_active_ms: wake_active_default_ms(),
            queue_depth: 16,
        }
    }
}

/// Relay retries and overhear stand-ins (`[retry]`) — **opt-in, off by
/// default**.
///
/// Ported from the reference firmware's flood-retry rule: a relayed frame is
/// sent again after an echo window until a copy further along is heard (a
/// downstream relay repeated it), or the attempts run out. Every retry is a
/// transmit **attempt**, never a delivery, and the counters say so.
///
/// `mode = "off"` (the default) tracks nothing and changes no run's air
/// behaviour: the whole table is inert until a mode is named.
///
/// **Deliberately absent** from this port (the reference has them; this
/// daemon has no machinery for any of them): `direct` (directed retries —
/// needs a next-hop table), `unicast` (unicast retries — same), `defer` /
/// `defer_n` (leaving a flood to named relays), `detour` (rewriting a
/// directed frame's path around a silent hop — the overhear stand-in covers
/// the standing-in half), `until` / `alt` / `last` (named relays, alternate
/// next hops, destination-as-next-hop), and the `echo` mode (the reference
/// could not select it either: alone it gained nothing in simulation for more
/// airtime).
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Retry {
    /// Delay/stop policy: `"off"` (default), `"keymind"`, `"heard"`,
    /// `"backbone"` or `"auto"`. See [`crate::retry::RetryMode`] for what
    /// each stops on; `"echo"` is refused (not selectable).
    pub mode: String,
    /// Attempts after the first send. Absent: 2 when the mode is on, 0 when
    /// it is off. At most 15.
    pub count: Option<u8>,
    /// Most hops taken (ours included) for a frame to be retried; `255`
    /// (the default) is any. `auto` tightens this itself for MeshCore
    /// floods, which carry no hop budget.
    pub path: u8,
    /// Attempts for a frame every relaying neighbour already has (a leaf):
    /// `255` (the default) gives it `count`, as KeymindCascade does; 1-15
    /// arms the edge rule, which needs a client heard within `client_min`.
    pub edge: u8,
    /// Edge attempts only while a client was heard within this many minutes;
    /// `360` (the default), 0 for always.
    pub client_min: u16,
    /// No retries while the relaying neighbours heard are at or above this
    /// percent of their slow baseline (a ducting event); `0` (the default)
    /// never stops.
    pub duct: u8,
    /// MeshCore: stand in at once for overheard **directed** packets that do
    /// not name us, by a way known to work (a hash further down the path, a
    /// proven link, or a learned route — never an invented one; `no_route`
    /// is a counted outcome). Off by default. Needs a MeshCore slot and a
    /// path hash to route by.
    pub overhear: bool,
}

impl Default for Retry {
    fn default() -> Self {
        Self {
            mode: "off".into(),
            count: None,
            path: crate::retry::PATH_ANY,
            edge: crate::retry::EDGE_OFF,
            client_min: 360,
            duct: 0,
            overhear: false,
        }
    }
}

impl Retry {
    /// The pure state machine's config. An absent `count` means 2 when the
    /// mode is on and 0 when it is off; `validate` refuses a mode that does
    /// not parse, so the expect here is the same contract `[relay] role`
    /// makes.
    pub fn config(&self) -> crate::retry::RetryConfig {
        let mode = crate::retry::RetryMode::parse(&self.mode)
            .expect("config::validate parses the retry mode");
        crate::retry::RetryConfig {
            mode,
            count: self
                .count
                .unwrap_or(if mode == crate::retry::RetryMode::Off {
                    0
                } else {
                    2
                }),
            path: self.path,
            edge: self.edge,
            client: self.client_min,
            duct: self.duct,
            overhear: self.overhear,
        }
    }
}

impl Duty {
    pub fn budget(&self) -> (Duration, u8) {
        (Duration::from_secs(self.window_s), self.budget_pct)
    }
}

impl Config {
    /// Board bring-up parameters for `rustmesh-radio` (verified sequence lives
    /// there, not here).
    /// SlotSpec for any configured slot (primary slot = `scan_plan()[0]`).
    pub fn slot_spec(s: &Slot) -> rustmesh_radio::SlotSpec {
        rustmesh_radio::SlotSpec {
            freq_hz: s.freq_hz,
            bw_khz: s.bw_khz,
            sf: s.sf,
            cr: s.cr,
            preamble: s.preamble(),
            sync_word: s.sync_word(),
            ldro: s.ldro(),
        }
    }

    /// RadioSpec for any configured slot (primary slot = `scan_plan()[0]`).
    pub fn slot_radio_spec(&self, s: &Slot) -> rustmesh_radio::RadioSpec {
        rustmesh_radio::RadioSpec {
            backend: self.backend(),
            pins: rustmesh_radio::Pins {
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
    pub fn backend(&self) -> rustmesh_radio::Backend {
        if self.radio.backend == "spidev" {
            return rustmesh_radio::Backend::Spi(self.backend_spi());
        }
        if self.radio.backend == "sim" {
            return rustmesh_radio::Backend::Sim(self.backend_sim());
        }
        rustmesh_radio::Backend::Ch341(rustmesh_radio::UsbMatch {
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
    fn backend_spi(&self) -> rustmesh_spidev::SpiConfig {
        use std::collections::BTreeMap;
        let sp = &self.radio.spi;
        let mut pins = BTreeMap::new();
        pins.insert(0u8, sp.cs); // radio CS: None = spidev node's own CS
        pins.insert(1u8, sp.rxen);
        pins.insert(2u8, sp.reset);
        pins.insert(4u8, sp.busy);
        pins.insert(6u8, sp.irq);
        rustmesh_spidev::SpiConfig {
            spidev: sp.device.clone().into(),
            gpio_chip: sp.gpio_chip.clone().into(),
            speed_hz: sp.speed_hz,
            pins,
            en_pins: sp.en_pins.clone(),
        }
    }

    /// `[radio.sim]` as the harness crate's config.
    fn backend_sim(&self) -> rustmesh_sim::SimConfig {
        let sim = &self.radio.sim;
        rustmesh_sim::SimConfig {
            medium: sim.medium.clone(),
            node: sim.node,
            speed: sim.speed,
            ..Default::default()
        }
    }

    /// Primary slot's RadioSpec (same as `slot_radio_spec(scan_plan()[0])`).
    pub fn radio_spec(&self) -> rustmesh_radio::RadioSpec {
        self.slot_radio_spec(&self.slot)
    }

    /// `[relay] role` as the parsed role. A name that does not parse is refused
    /// by [`Config::validate`]; the fallback here is for a caller on a path that
    /// has not validated (a half-assembled draft), and it is firmware's own
    /// default. Two things read this on purpose: the scan loop, for the
    /// rebroadcast window, and `[nodeinfo]`, for the `User.role` number we
    /// publish — one value decides when we repeat and what we tell peers we are,
    /// so the dashboard cannot show one role while the air sees another.
    pub fn mt_role(&self) -> rustmesh_meshtastic::role::Role {
        rustmesh_meshtastic::role::Role::parse(&self.relay.role)
            .unwrap_or(rustmesh_meshtastic::role::Role::Client)
    }

    pub fn node_id(&self) -> Option<u32> {
        self.device.node_id.as_deref().and_then(|s| {
            // A node number is an address a peer routes answers to, so a
            // malformed `[device] node_id` must not silently become node 0:
            // firmware has no such node and every receiver drops an address-0
            // broadcast. `None` makes the caller refuse the transmit with the
            // gap-20 message ("no node number to send as") instead of putting a
            // garbage sender on the air; `validate` refuses the file up front.
            let text = s.trim().trim_start_matches("0x").trim_start_matches("X");
            u32::from_str_radix(text, 16).ok()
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

    /// True when this file assigns identities on slots (`identities = […]` on
    /// any slot). At that point the slot lists are authoritative and the legacy
    /// identity `slot = …` keys are ignored. An old file that names no slot
    /// identities keeps the legacy resolution, so it read exactly as it did.
    pub fn slots_own_identities(&self) -> bool {
        self.slot_identity_mode || self.scan_plan().iter().any(|s| s.identities.is_some())
    }

    /// Index of the slot an identity leaves on, by kind
    /// (`mc_advertise`/`nodeinfo`/`position`).
    ///
    /// **Slot-owned first**: in a file that assigns identities on slots, the
    /// first slot carrying the kind wins and the legacy keys are ignored. In a
    /// legacy file, the table's own `slot` names it if present; with no name it
    /// falls back to the first slot of the matching airframe (the old default).
    /// A missing name is **not** an error any more: the identity is simply not
    /// carried, so removing a slot cannot leave a dangling reference that
    /// refuses the slot write.
    pub fn identity_egress(&self, kind: &str) -> Option<usize> {
        let plan = self.scan_plan();
        if self.slots_own_identities() {
            return plan.iter().position(|s| {
                s.identities
                    .as_ref()
                    .is_some_and(|v| v.iter().any(|k| k == kind))
            });
        }
        // Legacy semantics, unchanged except that a missing/wrong-air name is
        // now `None` (dormant) instead of a validation error: a named slot that
        // is gone must not refuse the slot write.
        let legacy = |want: Option<&str>, proto: &str| -> Option<usize> {
            match want.map(str::trim).filter(|s| !s.is_empty()) {
                Some(want) => plan
                    .iter()
                    .position(|s| s.name == want && s.protocol == proto),
                None => plan.iter().position(|s| s.protocol == proto),
            }
        };
        match kind {
            "mc_advertise" => legacy(self.mc_advertise.slot.as_deref(), "meshcore"),
            "nodeinfo" => legacy(self.nodeinfo.slot.as_deref(), "meshtastic"),
            "position" => legacy(self.position.slot.as_deref(), "meshtastic"),
            _ => None,
        }
    }

    /// The implicit entity a legacy table stands for: `id` and `kind` both the
    /// kind string, fields mirrored from the singleton table. `enabled` carries
    /// the table's own flag, so a caller that builds one directly (the
    /// schedulers' `from_config` delegating to `from_entity`) honours an off
    /// table; [`Self::identity_entities`] only adds it when it is enabled, so
    /// the two agree.
    pub(crate) fn implicit_entity(&self, kind: &str) -> IdentityEntity {
        match kind {
            "mc_advertise" => IdentityEntity {
                id: "mc_advertise".into(),
                kind: "mc_advertise".into(),
                enabled: self.mc_advertise.enabled,
                interval_s: Some(self.mc_advertise.interval_s),
                key: self.mc_advertise.key.clone(),
                name: self.mc_advertise.name.clone(),
                adv_type: self.mc_advertise.adv_type.clone(),
                ..Default::default()
            },
            "nodeinfo" => IdentityEntity {
                id: "nodeinfo".into(),
                kind: "nodeinfo".into(),
                enabled: self.nodeinfo.enabled,
                interval_s: Some(self.nodeinfo.interval_s),
                key: self.nodeinfo.key.clone(),
                long_name: self.nodeinfo.long_name.clone(),
                short_name: self.nodeinfo.short_name.clone(),
                ..Default::default()
            },
            "position" => IdentityEntity {
                id: "position".into(),
                kind: "position".into(),
                enabled: self.position.enabled,
                interval_s: Some(self.position.interval_s),
                lat: self.position.lat,
                lon: self.position.lon,
                alt_m: self.position.alt_m,
                precision_bits: self.position.precision_bits,
                ..Default::default()
            },
            _ => IdentityEntity {
                id: kind.into(),
                kind: kind.into(),
                ..Default::default()
            },
        }
    }

    /// Every identity entity this run knows: one implicit entity per enabled legacy
    /// table, then the declared `[[identities]]` rows. An empty `[[identities]]` vec
    /// therefore yields exactly the legacy shape — one entity per enabled table,
    /// `id` == kind — so callers treat old and new files identically.
    ///
    /// The order is `mc_advertise`, `nodeinfo`, `position` for the implicit rows,
    /// then declaration order for the declared ones. "First entity of a kind" (the
    /// primary the engine and the API derive from) is therefore the legacy table
    /// while it is on, else the first declared row of that kind.
    pub fn identity_entities(&self) -> Vec<IdentityEntity> {
        // Every enabled table and every enabled declared row is an identity: this
        // run broadcasts each of them. There is deliberately no "declared rows
        // cover a kind" rule, because the identity page adds a new entity switched
        // off (a MeshCore advert with no name yet is refused by every peer), and a
        // rule that let an *inert* row own a kind would have taken the MeshCore
        // relay's stamp (`path_hash = "auto"` reads the armed advert's key prefix)
        // away on a write that asked for nothing of the kind — and switching that
        // row on would then have switched the file's own identity off, moving this
        // radio to a brand-new node id. Which node we are is never a side effect.
        //
        // The legacy tables come FIRST, and that order is not cosmetic either:
        // "first entity of a kind" is the identity the run originates as
        // (`run.my_id` is that nodeinfo key's node number) and the one the relay
        // stamps repeats with, so adding an identity is additive. To hand a
        // declared row the run's own identity, turn the legacy table off.
        let mut out: Vec<IdentityEntity> = Vec::new();
        if self.mc_advertise.enabled {
            out.push(self.implicit_entity("mc_advertise"));
        }
        if self.nodeinfo.enabled {
            out.push(self.implicit_entity("nodeinfo"));
        }
        if self.position.enabled {
            out.push(self.implicit_entity("position"));
        }
        out.extend(self.identities.clone());
        out
    }

    /// Whether any MeshCore advert identity is armed — the legacy
    /// `[mc_advertise]` table or an enabled `[[identities]]` row of that kind.
    ///
    /// `[mc_relay] path_hash = "auto"` reads our stamp off whichever advert the
    /// engine arms first, so **both** spellings resolve it. A check that looked
    /// only at the legacy table would have called a file whose MeshCore identity
    /// is a declared entity unarmed — a file that works on air.
    ///
    /// Armed is a coarser question than *stamping*: the engine arms an
    /// advertiser only for an entity a slot **carries**, so an enabled row no
    /// slot references leaves the relay dormant until it is assigned — the
    /// identities route's dormancy warning says exactly that. The stamp
    /// repairs use this check for "is there an identity to derive from", which
    /// is the right granularity for that question.
    pub fn mc_advert_armed(&self) -> bool {
        self.identity_entities()
            .iter()
            .any(|e| e.kind == "mc_advertise" && e.enabled)
    }

    /// Whether **any** MeshCore slot in the plan forwards frames: each MeshCore
    /// slot resolves its own `relay` key, and one that names none inherits the
    /// plan-wide `[mc_relay] enabled` default. This is the question the flood
    /// gate, the unicast responder's gate, the path-hash validation and the
    /// banner all ask — one resolver, so a slot that opts in cannot be told
    /// "relay is off" by the table it overrides, and a table that says on cannot
    /// forward through a slot that said no.
    pub fn any_mc_slot_relaying(&self) -> bool {
        self.scan_plan()
            .iter()
            .filter(|s| s.protocol == "meshcore")
            .any(|s| s.mc_relays(self))
    }

    /// The honest "forward target(s)" count: egress options summed over the
    /// MeshCore slots that are actually relaying. A Meshtastic slot's egress
    /// list is dead code at runtime — a MeshCore frame is only ever heard on
    /// MeshCore air — so summing over the whole plan counted targets that can
    /// never be used, and a `same_slot = false` one-MeshCore-slot plan read as
    /// "1 forward target" while forwarding nothing (the pi-directional round,
    /// 2026-12-20). The startup banner and the dashboard's zero-egress note
    /// read this one number, so they cannot disagree about it.
    pub fn mc_forward_targets(&self) -> usize {
        self.scan_plan()
            .iter()
            .enumerate()
            .filter(|(_, s)| s.protocol == "meshcore" && s.mc_relays(self))
            .map(|(i, _)| self.mc_egress_slots(i).len())
            .sum()
    }

    /// Whether the file **explicitly** asks for relaying somewhere: the table
    /// says `enabled = true`, or a MeshCore slot's own `relay` key says `true`.
    /// The on-by-default state (both keys absent) is not an explicit ask — that
    /// is the fresh-box state a MeshCore identity may not exist for yet, and
    /// [`Config::validate`] lets it start dormant rather than refusing.
    pub fn mc_relay_explicitly_asked(&self) -> bool {
        self.mc_relay.enabled == Some(true)
            || self
                .scan_plan()
                .iter()
                .any(|s| s.protocol == "meshcore" && s.relay == Some(true))
    }

    /// The first entity of a kind, or `None` when the file declares no such
    /// kind and the legacy table is off. This is the "primary" the engine
    /// transmits with and the API derives its `meshtastic`/`meshcore`/`position`
    /// fields from.
    pub fn first_identity_entity(&self, kind: &str) -> Option<IdentityEntity> {
        self.identity_entities()
            .into_iter()
            .find(|e| e.kind == kind)
    }

    /// Index of the slot an identity **entity** leaves on, by its `id`.
    ///
    /// Resolution is by the entity's **kind**: the first slot carrying that
    /// kind — a slot-owning file's `identities` list, else the legacy table's
    /// own `slot` key, else the first slot of the kind's protocol. A planned
    /// per-entity `Slot.identity` would let two entities of one kind sit on
    /// different slots; that field is not added here because it would break the
    /// exhaustive `Slot` literals in `web/slots_api.rs` and the `coverage`/`cad`
    /// test helpers (all out of the editable scope). Until it is, entities of
    /// the same kind share one egress.
    ///
    /// A slot that is gone resolves to `None` (dormant), never an error: an
    /// unassigned entity is a legitimate row a slot picker can assign later.
    pub fn identity_egress_id(&self, id: &str) -> Option<usize> {
        let id = id.trim();
        let entity = self.identity_entities().into_iter().find(|e| e.id == id)?;
        // A slot whose `identities` set (or explicit `identity`) names the entity
        // wins. A slot may carry several ids (a Meshtastic slot can carry both a
        // nodeinfo and the position), but each id lives on at most one slot.
        if let Some(i) = self.scan_plan().iter().position(|s| {
            s.identities
                .as_ref()
                .is_some_and(|v| v.iter().any(|k| k == id))
                || s.identity.as_deref() == Some(id)
        }) {
            return Some(i);
        }
        // A legacy implicit entity (id == kind) keeps the old table-owned
        // resolution. A DECLARED entity with no slot referencing it is dormant:
        // it must not borrow the first slot of its kind.
        if entity.id == entity.kind {
            return self.identity_egress(&entity.kind);
        }
        None
    }

    /// The slot name an identity entity resolves to, for the API and the banner.
    pub fn identity_egress_id_name(&self, id: &str) -> Option<String> {
        self.identity_egress_id(id)
            .map(|i| self.scan_plan()[i].name.clone())
    }

    /// The id of the first **enabled** identity of `kind` that no slot carries
    /// (dormant), or `None` when every enabled entity of that kind is carried
    /// — or none is enabled at all.
    ///
    /// The `not_armed` refusal for an un-armed protocol (`POST /api/advert`,
    /// `rmesh ctl advert`) names this row: "enabled but dormant" and "nothing
    /// enabled" need different remedies. Assigning a slot arms the entity on
    /// the next restart, while "enable the table and restart" is wrong advice
    /// for something the file already enables — advice the operator was given
    /// on 2026-12-20 for a row that was enabled and unassigned.
    pub fn dormant_identity(&self, kind: &str) -> Option<String> {
        self.identity_entities()
            .into_iter()
            .find(|e| e.kind == kind && e.enabled && self.identity_egress_id(&e.id).is_none())
            .map(|e| e.id)
    }

    /// The slot name an identity resolves to, for the API and the banner.
    pub fn identity_slot_name(&self, kind: &str) -> Option<String> {
        self.identity_egress(kind)
            .map(|i| self.scan_plan()[i].name.clone())
    }

    /// The identity kinds one slot carries. In explicit mode this is exactly
    /// what the file says. In a legacy file it is derived from the same names
    /// the old owner columns used, so the slot editor can show — and then take
    /// ownership of — the assignment the file had implicitly.
    pub fn slot_identity_kinds(&self, s: &Slot) -> Vec<String> {
        if let Some(v) = &s.identities {
            return v.clone();
        }
        if self.slots_own_identities() {
            return Vec::new();
        }
        ["mc_advertise", "nodeinfo", "position"]
            .into_iter()
            .filter(|kind| {
                self.identity_egress(kind)
                    .map(|i| self.scan_plan()[i].name == s.name)
                    .unwrap_or(false)
            })
            .map(str::to_string)
            .collect()
    }

    /// Index of a slot by name, in scan-plan order (so `[nodeinfo] slot` and
    /// `[mc_advertise] slot` name the same thing the banner prints).
    pub fn slot_index_named(&self, want: &str) -> Option<usize> {
        self.scan_plan().iter().position(|s| s.name == want.trim())
    }

    /// Every radio in the fabric, primary `[radio]` first. A single-radio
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
            rx_led_pulse_ms: self.radio.rx_led_pulse_ms,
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
                c.slot_identity_mode = self.slots_own_identities();
                c.radio = r.as_radio();
                // `[[radios]]` must not survive: a per-radio config is one
                // radio, and would otherwise spawn a fabric inside the fabric.
                // The fact that it *came from* a fabric is kept, because the
                // MQTT publisher needs it to name its client and topics.
                c.fabric = true;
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
    let mut cfg: Config = toml::from_str(&text).map_err(|e| match upgrade_hint(&e) {
        Some(hint) => anyhow::anyhow!("{e}\n{hint}"),
        None => anyhow::anyhow!(e),
    })?;
    cfg.source = Some(path.display().to_string());
    expand_written_paths(&mut cfg);
    cfg.validate()?;
    if cfg.web.admin_password_in_file() {
        tighten_secret_file_mode(path);
    }
    Ok(cfg)
}

/// Expand a leading `~` in the two paths an operator writes that name a file on
/// disk — `[state] path` and `[capture] path` — once, at load, so every consumer
/// (the state flush, the survey restore, the capture file, and the identity keys
/// that default to living beside the state file) resolves the same way.
///
/// A config file that is meant to be copied between machines has to be able to
/// say "my home directory" without naming anybody's, and the identity `key`
/// paths already honour `~`: a state path that did not would drop a literal `~`
/// directory in whatever directory the daemon was started from. Idempotent, so
/// a derived per-radio config expanding an already-absolute path is a no-op.
fn expand_written_paths(cfg: &mut Config) {
    for p in [&mut cfg.state.path, &mut cfg.capture.path] {
        if let Some(v) = p.as_deref() {
            *p = Some(expand_home(v).to_string_lossy().into_owned());
        }
    }
}

/// One removed key deserves better than serde's field list, because a deployment
/// that ran the old version has it in its file right now and the daemon will not
/// start until it is deleted. `[web] token` / `token_env` were the bearer
/// credential; there is one credential now, so say where the value goes rather
/// than making the operator read a list of surviving keys to work it out.
fn upgrade_hint(e: &toml::de::Error) -> Option<String> {
    let msg = e.message();
    if msg.contains("unknown field `token`") || msg.contains("unknown field `token_env`") {
        return Some(
            "note: `[web] token` and `[web] token_env` are gone — the daemon has one \
             credential now, the admin password. Delete that line and set \
             `[web] admin_password_hash` \
             (`rustrepeater passwd <config.toml>`), or start with `[web] admin_password_env = \
             \"RR_ADMIN_PASSWORD\"` and export it."
                .to_string(),
        );
    }
    None
}

/// A file that carries a cleartext admin password is a secret file whatever mode
/// it arrived in, and the mode is the one protection that exists on a host with
/// no TLS in front of the API. So loading such a file tightens it to `0600` and
/// says so, rather than leaving `0644` in place because a tool only *read* it.
///
/// The warning points at `rustrepeater passwd`, which is what removes the
/// cleartext and makes this unnecessary. A file this process may not chmod (not
/// ours) is reported, not worked around.
fn tighten_secret_file_mode(path: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    let Ok(md) = std::fs::metadata(path) else {
        return;
    };
    let mode = md.permissions().mode() & 0o777;
    if mode & !0o600 == 0 {
        return;
    }
    let hint = "run `rustrepeater passwd <config.toml>` to store an Argon2id hash instead";
    let mut perms = md.permissions();
    perms.set_mode(0o600);
    match std::fs::set_permissions(path, perms) {
        Ok(()) => eprintln!(
            "config: {} holds [web] admin_password in cleartext, so its mode went {mode:04o} → \
             0600; {hint}",
            path.display()
        ),
        Err(e) => eprintln!(
            "config: {} holds [web] admin_password in cleartext and is mode {mode:04o}: I could \
             not tighten it to 0600 ({e}); {hint}",
            path.display()
        ),
    }
}

impl Config {
    /// The TX-capable channel rows, in the order the airframes pick a default:
    /// `[channel]`, then firmware's explicit public `LongFast` row when
    /// `[relay] default_channel` arms it, then `[[mc_channels]]` in file order.
    /// This is what the `/tx` form offers and what `send`'s `channel` is
    /// validated against, so it is the same derivation the scan loop signs
    /// with — not a second table that can drift from it.
    ///
    /// A row whose key will not decode is still listed, with `key_ok: false`:
    /// an operator who typos a PSK should see the channel they meant sitting
    /// there unusable rather than watch it vanish from the list. No key, and no
    /// hash for those rows either — only a decoded key has a hash.
    ///
    /// Two built-in rows, one per airframe: Meshtastic's published `LongFast`
    /// (PSK #1, hash `0x08`) and MeshCore's published `Public` group channel
    /// (hash `0x11`). Both ship in firmware, both are armed for RX by
    /// `[relay] default_channel`, and **both may sign a send** — a key printed
    /// in the project's own docs is not a secret, and a radio that can read the
    /// public air but answers "no channel" when asked to speak on it is a bug,
    /// not a policy. Each is `builtin: true`, so no editor mistakes it for file
    /// content, and each is suppressed when a row of the file already *is* that
    /// key. The MeshCore one is `is_default` only when the file has no
    /// `[[mc_channels]]` row at all: `mc_channels[0]` stays the rule for a file
    /// that has rows, and a row whose key will not decode still earns the
    /// `no_key` refusal that names it rather than a silent switch to the public
    /// air. No file row changes because a built-in row exists.
    pub fn tx_channels(&self) -> Vec<crate::server::ArmedChannel> {
        let mut rows = Vec::new();
        if let Some(c) = &self.channel {
            let (hash, ok) = match c.key() {
                Ok(psk) => (
                    Some(rustmesh_meshtastic::crypto::channel_hash(
                        c.name.as_bytes(),
                        &psk.key,
                    )),
                    true,
                ),
                Err(_) => (None, false),
            };
            rows.push(crate::server::ArmedChannel {
                protocol: "meshtastic",
                name: c.name.clone(),
                hash,
                key_ok: ok,
                is_default: true,
                builtin: false,
            });
        }
        if self.relay.default_channel && !self.configured_is_public_longfast() {
            rows.push(crate::server::ArmedChannel {
                protocol: "meshtastic",
                name: rustmesh_meshtastic::crypto::DEFAULT_PUBLIC_CHANNEL_NAME.to_string(),
                hash: Some(rustmesh_meshtastic::crypto::default_public_channel_hash()),
                key_ok: true,
                // The unnamed default channel is RX-only; this row is a
                // deliberate choice a caller makes by naming `LongFast`.
                is_default: false,
                builtin: true,
            });
        }
        for (i, c) in self.mc_channels.iter().enumerate() {
            let (hash, ok) = match c.secret() {
                Ok(secret) => (
                    Some(rustmesh_meshcore::channel::channel_hash_variants(&secret).0),
                    true,
                ),
                Err(_) => (None, false),
            };
            rows.push(crate::server::ArmedChannel {
                protocol: "meshcore",
                name: c.name.clone(),
                hash,
                key_ok: ok,
                // What `tx_from_socket` signs with when nothing is named: the
                // first row, the rule this file has always had.
                is_default: i == 0,
                builtin: false,
            });
        }
        // MeshCore's built-in `Public` row: the group secret every client
        // ships. Its `is_default` is the *file*'s emptiness, not the row list's
        // — a file that has its own `[[mc_channels]]` keeps `mc_channels[0]` as
        // the egress, exactly the rule this file has always had, and a file with
        // none now has a MeshCore egress instead of an error.
        if self.relay.default_channel && !self.configured_is_public_mc() {
            rows.push(crate::server::ArmedChannel {
                protocol: "meshcore",
                name: rustmesh_meshcore::channel::PUBLIC_CHANNEL_NAME.to_string(),
                hash: Some(rustmesh_meshcore::channel::channel_hash(
                    &rustmesh_meshcore::channel::PUBLIC_SECRET,
                )),
                key_ok: true,
                is_default: self.mc_channels.is_empty(),
                builtin: true,
            });
        }
        rows
    }

    /// True when the file's `[channel]` already **is** the public `LongFast`
    /// channel: the same name (case-insensitive) and firmware's PSK #1. A
    /// second built-in row beside it would put the same hash on air under a
    /// second label, so it is suppressed rather than listed twice.
    pub(crate) fn configured_is_public_longfast(&self) -> bool {
        use rustmesh_meshtastic::crypto;
        self.channel.as_ref().is_some_and(|c| {
            c.name
                .eq_ignore_ascii_case(crypto::DEFAULT_PUBLIC_CHANNEL_NAME)
                && c.key()
                    .is_ok_and(|p| p.key.as_slice() == crypto::DEFAULTPSK.as_slice())
        })
    }

    /// True when a `[[mc_channels]]` row already **is** MeshCore's built-in
    /// `Public` group channel. MeshCore's hash is `sha256(secret)[0]` — the name
    /// never enters it — so a row that answers this hash *is* this key, whatever
    /// it is called, and a second built-in row beside it would put the same byte
    /// on air under a second label. That row is then the egress by the file-order
    /// rule, which is the honest answer.
    pub(crate) fn configured_is_public_mc(&self) -> bool {
        use rustmesh_meshcore::channel::{channel_hash, channel_hash_variants, PUBLIC_SECRET};
        let public = channel_hash(&PUBLIC_SECRET);
        self.mc_channels.iter().any(|c| {
            c.secret().is_ok_and(|s| {
                let (a, full) = channel_hash_variants(&s);
                a == public || full == Some(public)
            })
        })
    }
}

impl Config {
    /// The Meshtastic RX keyring: `[channel]` first, then firmware's published
    /// default key (PSK #1) unless `[relay] default_channel = false`. Pure — it
    /// prints nothing, so the scan loop, `replay` and the HTTP API can all read
    /// the same answer; the banner is the engine's job.
    ///
    /// A configured row that *is* PSK #1 suppresses the built-in row: the
    /// operator has said what that key is called here, and a second, vaguer row
    /// beside it would only invent a label for a frame we already named.
    pub fn mt_keyring(&self) -> anyhow::Result<Vec<MtKey>> {
        use rustmesh_meshtastic::crypto;
        let mut keys = Vec::new();
        if let Some(c) = &self.channel {
            let psk = c.key()?;
            // Gap 10: an AEAD channel answers `hash ^ 0xAE`, so an operator
            // with `use_aead = true` never has to know that rule.
            let hash = if c.use_aead {
                crypto::channel_hash_aead(c.name.as_bytes(), &psk.key)
            } else {
                crypto::channel_hash(c.name.as_bytes(), &psk.key)
            };
            keys.push(MtKey {
                hash,
                name: c.name.clone(),
                psk: psk.key,
                index: psk.index,
                builtin: false,
                note: psk.note,
                use_aead: c.use_aead,
            });
        }
        if self.relay.default_channel {
            let psk = crypto::default_psk(crypto::DEFAULT_PSK_INDEX)
                .expect("index #1 is a key, not \"no encryption\"");
            if !keys.iter().any(|k| k.psk == psk) {
                keys.push(MtKey {
                    hash: crypto::channel_hash(crypto::DEFAULT_CHANNEL_NAME.as_bytes(), &psk),
                    name: format!("default #{}", crypto::DEFAULT_PSK_INDEX),
                    psk: psk.to_vec(),
                    index: Some(crypto::DEFAULT_PSK_INDEX),
                    builtin: true,
                    note: Some("firmware's published default key"),
                    // The published default is a CTR channel: firmware only
                    // sets `use_aead` on a channel the operator configured.
                    use_aead: false,
                });
            }
        }
        Ok(keys)
    }

    /// The rules every slot must satisfy, whether it is in the live plan or parked
    /// in a group waiting to be activated. `where_` names the slot's home in the
    /// message, because `slot "mc"` is not enough information when the slot is in
    /// a group nobody has switched to yet.
    fn check_slot(&self, s: &Slot, where_: &str) -> anyhow::Result<()> {
        match s.protocol.as_str() {
            "meshtastic" | "meshcore" => {}
            other => anyhow::bail!("{where_} {:?}: unknown protocol {other:?}", s.name),
        }
        // A per-slot role is checked against the same list as `[relay] role`,
        // with the slot named, because a typo in one slot would otherwise change
        // that air's rebroadcast window silently — invisible in a log.
        if let Some(r) = s.role.as_deref() {
            if rustmesh_meshtastic::role::Role::parse(r).is_none() {
                anyhow::bail!(
                    "{where_} {:?} role {r:?} unrecognised — want {} (omit the key to take \
                     [relay] role {:?})",
                    s.name,
                    ROLE_CHOICES.join(" | "),
                    self.relay.role
                );
            }
        }
        // The one mistake that makes a slot deaf without any symptom but
        // silence: the SX1262 filters RX on the sync word, so a MeshCore slot on
        // Meshtastic's 0x24B4 (or the reverse) reports no RX-Done, no CRC error
        // and no preamble — and the operator concludes the net is quiet while a
        // peer is visibly repeating frames. `Slot::sync_word` now derives it per
        // protocol, so reaching here means it was written by hand; there is no
        // configuration in which it can receive anything.
        if s.sync_word_is_wrong_for_protocol() {
            anyhow::bail!(
                "{where_} {:?} (protocol {:?}) is armed with sync_word {:#06X}, which cannot \
                 receive its own protocol's frames — MeshCore transmits 0x1424 and Meshtastic 0x24B4, \
                 and the receiver drops everything else in silence. Remove the key to take \
                 the default for the protocol",
                s.name,
                s.protocol,
                s.sync_word()
            );
        }
        Ok(())
    }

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
        // Gap 20's front door. `[device] node_id` is the address this radio
        // transmits as when it has no `[nodeinfo]` key: an unparseable value
        // used to become node 0 through `unwrap_or(0)`, which every receiver
        // drops, so a typo cost the operator a silent run. Now it is refused
        // here, and the callers answer "no node number to send as".
        if let Some(raw) = self.device.node_id.as_deref() {
            if self.node_id().is_none() {
                anyhow::bail!(
                    "[device] node_id {raw:?} is not a hex node number (try \"0xf00d1a2b\") — \
                     this is the address the radio transmits as, so a value that does not parse \
                     would put a sender this net cannot answer on air"
                );
            }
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
        // The RX LED pulse dips the MeshToad's RXEN, which only the CH341
        // backend drives: a spidev hat has no such pin and a simulated
        // board has no LED, so arming the pulse there would be a knob
        // that does nothing while the page says it blinks. Refused, not
        // silently ignored — the same shape as a sync word that cannot
        // receive its own airframe. Every radio in the fabric is checked,
        // not just the primary.
        for r in self.radios() {
            if r.rx_led_pulse_ms > 0 {
                anyhow::ensure!(
                    r.backend == "ch341",
                    "[radio] rx_led_pulse_ms = {} on radio {:?} (backend {:?}): \
                     the RX LED pulse dips RXEN, which only the CH341 \
                     (MeshToad) backend drives — set rx_led_pulse_ms = 0 or \
                     backend = \"ch341\"",
                    r.rx_led_pulse_ms,
                    r.name,
                    r.backend
                );
                anyhow::ensure!(
                    r.rx_led_pulse_ms <= 1000,
                    "[radio] rx_led_pulse_ms = {} on radio {:?} is longer than \
                     a second: a dip that long disconnects the FEM for a \
                     whole frame, which is a blind window, not a pulse",
                    r.rx_led_pulse_ms,
                    r.name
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
        // The originator's flood-path hash size: firmware's `sendFlood`
        // refuses 0 and anything above 3 (mode 3 is reserved), and a value
        // the builder would refuse must not reach a restart.
        anyhow::ensure!(
            (1..=3).contains(&self.mc_relay.path_hash_size),
            "[mc_relay] path_hash_size {} is not 1, 2 or 3 — the bytes per \
             flood-path entry this node declares when it originates a flood",
            self.mc_relay.path_hash_size
        );
        // Wake-slot / idle-probe mode (yayrf's `wake.*`): a variant of the CAD
        // scan in which one slot is received continuously and the named one is
        // probed. Every rule below exists because the mode's shape is fixed —
        // two slots, one probed — and a config that does not match the shape
        // would silently do something other than what it says.
        if let Some(name) = self.relay.wake_slot.as_deref() {
            anyhow::ensure!(
                !self.is_fabric(),
                "[relay] wake_slot {name:?} is refused on a [[radios]] fabric: each radio runs \
                 its own scan loop, and the continuous-main/probe-wake split has not been \
                 carried through the per-radio plans — run wake mode on a single radio"
            );
            anyhow::ensure!(
                self.scan_plan().len() == 2,
                "[relay] wake_slot {name:?} needs a two-slot plan (this one has {}): the named \
                 slot is probed while the other stays in continuous RX, and a plan of any other \
                 size has no unambiguous 'other' slot",
                self.scan_plan().len()
            );
            anyhow::ensure!(
                self.relay.scan == "cad",
                "[relay] wake_slot {name:?} requires scan = \"cad\": wake mode is a CAD-scan \
                 variant (one probe per cadence, RX armed on detection), and a dwell plan would \
                 silently change meaning instead"
            );
            let Some(wake_idx) = self.slot_index_named(name) else {
                let have: Vec<&str> = self.scan_plan().iter().map(|s| s.name.as_str()).collect();
                anyhow::bail!(
                    "[relay] wake_slot {name:?} names no slot in the plan (it has {})",
                    have.join(", ")
                );
            };
            let wake = self.scan_plan()[wake_idx];
            anyhow::ensure!(
                self.relay.wake_probe_ms > 0,
                "[relay] wake_probe_ms must be > 0 (the idle probe cadence of slot {name:?})"
            );
            anyhow::ensure!(
                self.relay.wake_active_ms > 0,
                "[relay] wake_active_ms must be > 0 (the woken probe cadence; 0 would leave the \
                 wake slot probed only at the idle cadence after a wake, which wake mode does not \
                 do — yayrf's `wake.active 0` belongs to its control-slot hold, which has no \
                 counterpart here)"
            );
            // The cadence must span one probe cycle: an interval shorter than
            // the visit itself means the loop probes back to back and never
            // rests on the main slot — the round-robin scan this mode exists to
            // avoid. The visit is priced against the wake slot's own preamble
            // so the message names the budget the probe has to fit.
            let visit = crate::cad::visit_ms(wake, crate::cad::symbols_for(wake.sf));
            anyhow::ensure!(
                (self.relay.wake_probe_ms as f32) >= visit,
                "[relay] wake_probe_ms {} ms is shorter than one probe cycle of slot {name:?} \
                 ({visit:.0} ms — retune, standby, CAD and the 5 ms TCXO start); the cadence has \
                 to span the visit, or the loop never leaves the probe",
                self.relay.wake_probe_ms
            );
        }
        if self.relay.lbt && self.relay.lbt_force_ms == 0 {
            anyhow::bail!(
                "[relay] lbt_force_ms must be > 0 (seconds of continuous busy before the \
                 transmit is forced; yayrf uses 4000)"
            );
        }
        // `[retry]`: every value refused here rather than clamped, because a
        // silently-retuned retry policy is air behaviour the operator did not
        // ask for. `mode = "off"` (the default) makes the rest inert.
        {
            let rt = &self.retry;
            match rt.mode.as_str() {
                "off" | "keymind" | "heard" | "backbone" | "auto" => {}
                "echo" => anyhow::bail!(
                    "[retry] mode \"echo\" is not selectable: the echo window alone (stopped \
                     only by a copy with fewer hops left) gained nothing in simulation for \
                     more airtime — want \"heard\" (any copy after our send stops it), \
                     \"backbone\" (only a backbone neighbour's copy) or \"auto\""
                ),
                other => anyhow::bail!(
                    "[retry] mode {other:?} unknown — want off | keymind | heard | backbone \
                     | auto"
                ),
            }
            if let Some(c) = rt.count {
                anyhow::ensure!(
                    c <= crate::retry::MAX_COUNT,
                    "[retry] count {c} is above the maximum of {}",
                    crate::retry::MAX_COUNT
                );
            }
            if rt.edge != crate::retry::EDGE_OFF {
                anyhow::ensure!(
                    rt.edge <= crate::retry::MAX_COUNT,
                    "[retry] edge {} is above the maximum of {} (or 255 for \"every frame \
                     gets count\")",
                    rt.edge,
                    crate::retry::MAX_COUNT
                );
            }
            if rt.overhear {
                let mc_slots: Vec<&str> = self
                    .scan_plan()
                    .iter()
                    .filter(|s| s.protocol == "meshcore")
                    .map(|s| s.name.as_str())
                    .collect();
                anyhow::ensure!(
                    !mc_slots.is_empty(),
                    "[retry] overhear stands in for MeshCore directed packets, but no slot \
                     has protocol = \"meshcore\": there would be nothing to stand in for"
                );
                let hash = self.mc_relay.parsed_path_hash().is_some()
                    || (self.mc_relay.path_hash_is_auto() && self.mc_advert_armed());
                anyhow::ensure!(
                    hash,
                    "[retry] overhear routes a stand-in by our path hash, but none resolves: \
                     set [mc_relay] path_hash (hex), or path_hash = \"auto\" with a MeshCore \
                     advert on to take it from the identity"
                );
            }
        }
        // `[survey]` is checked whether or not this run ever enters the
        // survey mode: a table that parses but names an impossible frequency
        // would only be discovered the day someone starts `scan`, and the
        // API's candidate check runs the same rule.
        let sv = &self.survey;
        for &f in &sv.freqs {
            anyhow::ensure!(
                (150_000_000..=960_000_000).contains(&f),
                "[survey] freqs entry {} Hz is outside 150_000_000..=960_000_000",
                f
            );
        }
        if let Some(band) = &sv.band {
            anyhow::ensure!(
                band.len() == 2,
                "[survey] band is {} entries — want exactly two: band = \
                 [902_000_000, 928_000_000] (start_hz, end_hz)",
                band.len()
            );
            let (start, end) = (band[0], band[1]);
            for &hz in band {
                anyhow::ensure!(
                    (150_000_000..=960_000_000).contains(&hz),
                    "[survey] band edge {} Hz is outside 150_000_000..=960_000_000",
                    hz
                );
            }
            anyhow::ensure!(
                start < end,
                "[survey] band [{}, {}] must run start_hz → end_hz, low to high",
                start,
                end
            );
        }
        anyhow::ensure!(
            (150_000_000..=960_000_000).contains(&sv.baseline_hz),
            "[survey] baseline_hz {} Hz is outside 150_000_000..=960_000_000",
            sv.baseline_hz
        );
        anyhow::ensure!(
            (50..=500).contains(&sv.step_khz),
            "[survey] step_khz {} kHz is outside 50..=500",
            sv.step_khz
        );
        for &sf in &sv.sfs {
            anyhow::ensure!(
                (5..=12).contains(&sf),
                "[survey] sfs entry {} is outside 5..=12 — the SX1262 demodulates SF5..SF12",
                sf
            );
        }
        for &bw in &sv.bws {
            anyhow::ensure!(
                matches!(bw, 62 | 125 | 250 | 500),
                "[survey] bws entry {} kHz is not one of the chip's bandwidths \
                 (62 | 125 | 250 | 500)",
                bw
            );
        }
        anyhow::ensure!(
            (1..=16).contains(&sv.symbols),
            "[survey] symbols {} is outside 1..=16",
            sv.symbols
        );
        anyhow::ensure!(
            (100..=10_000).contains(&sv.decode_ms),
            "[survey] decode_ms {} ms is outside 100..=10000",
            sv.decode_ms
        );
        crate::spectrum::validate(&self.spectrum).map_err(|e| anyhow::anyhow!(e))?;
        if let Some(listen) = &self.web.listen {
            let port = self.web.port().ok_or_else(|| {
                anyhow::anyhow!("[web] listen {listen:?} is not host:port (try \"127.0.0.1:8080\")")
            })?;
            if self.web.live_capacity == 0 {
                anyhow::bail!("[web] live_capacity must be > 0 (0 drops every live event)");
            }
            // The API serves the config (redacted) and can ask for a transmit, so
            // an operator who wants the listener off-loopback should have a
            // password — but the password is **optional**, because a credential
            // over cleartext authenticates without encrypting and so was never
            // what made a wide bind safe. `Web::open_api_note` is what acts on it:
            // a startup line naming exactly what is open. A hostname we cannot
            // resolve here is treated as non-loopback: the safe reading of "I
            // don't know where that points".
            //
            // What validate does refuse is a credential the file cannot resolve:
            // an empty password, an admin hash that is not a hash, or a plaintext
            // sitting next to its own replacement.
            if let Some(hash) = self.web.admin_password_hash.as_deref() {
                if !hash.trim().is_empty() {
                    crate::auth::AdminSecret::from_hash(hash)
                        .map_err(|e| anyhow::anyhow!("{e:#}"))?;
                }
            }
            if self
                .web
                .admin_password_hash
                .as_deref()
                .is_some_and(|h| !h.trim().is_empty())
                && self.web.admin_password.as_deref().is_some()
            {
                anyhow::bail!(
                    "[web] admin_password_hash and admin_password are both set: the hash wins, so \
                     delete `admin_password` — leaving a cleartext copy of a credential the file \
                     no longer uses is the worst of both"
                );
            }
            if let Some(p) = self.web.admin_password.as_deref() {
                anyhow::ensure!(
                    !p.is_empty(),
                    "[web] admin_password is empty, which would authenticate nobody: put a \
                     password there, or remove the key"
                );
            }
            if self
                .web
                .admin_password_env
                .as_deref()
                .is_some_and(|e| e.trim().is_empty())
            {
                anyhow::bail!("[web] admin_password_env is empty: name the variable to read");
            }
            // `key_edits` only means anything with a listener, and `"any"` is
            // the wider promise: keys over a network. It still needs a credential
            // for the same reason the rest of the API does — a bind is not a
            // credential — and a typo here must not fall back to a *wider*
            // reading than the operator asked for.
            match self.web.key_edits.trim().to_ascii_lowercase().as_str() {
                "loopback" => {}
                "any" if self.web.has_credential() => {}
                "any" => anyhow::bail!(
                    "[web] key_edits = \"any\" accepts channel keys from network peers and this \
                     listener has no password at all. Give the API one (the dashboard's \
                     first-run step, or `rustrepeater passwd` → [web] admin_password_hash), or \
                     leave key_edits = \"loopback\"."
                ),
                other => anyhow::bail!(
                    "[web] key_edits = {other:?} unknown — want \"loopback\" (the default: \
                     key writes only from a loopback peer) | \"any\" (also network peers; \
                     a credential required)"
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
        if rustmesh_meshtastic::role::Role::parse(&self.relay.role).is_none() {
            anyhow::bail!(
                "[relay] role {:?} unrecognised — want client | router | router_late",
                self.relay.role
            );
        }
        // A `[channel]` whose key will not decode is *not* refused here, and that
        // is a decision, not an oversight. `POST /api/config/channels` renames and
        // removes rows without ever carrying a key, and an operator fixing a
        // mistyped PSK does it through that endpoint — refusing the candidate here
        // would lock them out of the only editor that can write one. The key is
        // decoded where it is used: `mt_keyring` at startup (so a run cannot start
        // deaf in silence, fact 30) and `Channel::key` in the API's per-row
        // `key.ok` / `key.error`.
        // Two identity rules, both settled by the picker's shape: one identity
        // kind leaves from one slot (the scheduler has one timer per kind, and
        // the picker moves it instead of refusing), and a slot carries ONE
        // identity entity at all (2026-12-14, the operator's decision) — egress
        // resolves by kind, so two entities of one kind on one slot would share
        // an egress ambiguously, and the single-select editor cannot show them.
        let mut carried_all: Vec<(&str, &str)> = Vec::new();
        for s in self.scan_plan() {
            self.check_slot(s, "slot")?;
            // A slot carries identity entities by id (a legacy kind is also a
            // valid id — the implicit entity's id is its kind). Resolve each
            // value against the entity list, gate it on the slot's air, and keep
            // one carrier per entity across the whole plan.
            let entities = self.identity_entities();
            let mut values: Vec<&str> = Vec::new();
            if let Some(list) = &s.identities {
                values.extend(list.iter().map(|s| s.as_str()));
            }
            if let Some(one) = &s.identity {
                values.push(one.as_str());
            }
            // The one-per-slot rule first, naming both: a draft that also carries
            // a removed id is more useful told "a slot carries one" than told
            // about the id that is no longer there.
            let mut distinct: Vec<&str> = Vec::new();
            for v in &values {
                if !distinct.contains(v) {
                    distinct.push(v);
                }
            }
            if distinct.len() > 1 {
                anyhow::bail!(
                    "slot {:?} carries {} identities ({}) — a slot carries one: \
                     keep one here and move or remove the rest",
                    s.name,
                    distinct.len(),
                    distinct.join(", ")
                );
            }
            for value in values.clone() {
                let entity = entities.iter().find(|e| e.id == value);
                // A bare kind is always a valid reference (the implicit entity's
                // id is its kind); a declared entity id resolves through the list.
                let Some(proto) = identity_protocol(value)
                    .or_else(|| entity.and_then(|e| identity_protocol(&e.kind)))
                else {
                    anyhow::bail!(
                        "slot {:?}: identity {value:?} is not a known identity entity — it \
                         was removed or renamed; pick another for this slot, or add it again \
                         on /identities",
                        s.name
                    );
                };
                if proto != s.protocol {
                    anyhow::bail!(
                        "slot {:?} is a {} slot, but the {} identity is {} — \
                         move it to a {} slot",
                        s.name,
                        s.protocol,
                        identity_label(
                            &entity.map(|e| e.kind.clone()).unwrap_or(value.to_string())
                        )
                        .unwrap_or(value),
                        proto,
                        proto
                    );
                }
                if values.iter().filter(|v| **v == value).count() > 1 {
                    anyhow::bail!("slot {:?}: identity {value:?} is listed twice", s.name);
                }
                if let Some((prev, _)) = carried_all.iter().find(|(k, _)| *k == value) {
                    anyhow::bail!(
                        "identity {value:?} is carried by slot {prev:?} and slot {:?}: one \
                         identity leaves from one slot — the slot picker moves it",
                        s.name
                    );
                }
                carried_all.push((value, s.name.as_str()));
            }
        }
        // Named identity entities (`[[identities]]`). The rules mirror the
        // legacy tables': a known kind, a usable name where the protocol needs
        // one, the per-kind interval floor, and at most one `position` (the
        // position is a property of the radio, not something a node has many
        // of). An entity no slot references is **dormant, not an error** — a
        // slot picker assigns it later, and removing the slot that carried it
        // must not strand the file.
        {
            let mut seen_ids: Vec<&str> = Vec::new();
            // A declared `position` row and an enabled `[position]` table would
            // both be armed now that a declared row does not cover its kind, and
            // one radio broadcasting two fixed positions is two different lies
            // about where it is. Count the legacy table first so the second one
            // is what gets refused.
            let mut position_seen = self.position.enabled;
            for e in &self.identities {
                let id = e.id.trim();
                anyhow::ensure!(
                    !id.is_empty(),
                    "[[identities]] row has no id: every entity needs a stable, unique name"
                );
                // The three kind names are the built-in identities' ids in every
                // view and in `POST /api/config/identities`, so a row that took one
                // would be indistinguishable from the table it sits beside.
                anyhow::ensure!(
                    identity_label(id).is_none(),
                    "[[identities]] id {id:?} is the built-in identity's name: edit that \
                     one, or give this row another id"
                );
                anyhow::ensure!(
                    !seen_ids.contains(&id),
                    "[[identities]] id {id:?} is declared twice — ids must be unique"
                );
                seen_ids.push(id);
                let Some(proto) = identity_protocol(&e.kind) else {
                    anyhow::bail!(
                        "[[identities]] {id:?}: kind {:?} is not one of {} — the three \
                         kinds a slot can carry",
                        e.kind,
                        IDENTITY_CHOICES
                            .iter()
                            .map(|(k, _, _)| *k)
                            .collect::<Vec<_>>()
                            .join(", ")
                    );
                };
                if e.kind == "position" {
                    anyhow::ensure!(
                        !position_seen,
                        "only one fixed position per radio: [[identities]] {id:?} is a second \
                         one ([position] counts) — turn the other off"
                    );
                    position_seen = true;
                }
                if !e.enabled {
                    continue;
                }
                // Per-kind interval floor, the same number the legacy table uses.
                // A `position` entity has no refuse-floor: firmware lifts a
                // stationary cadence to its floor on air (`effective_interval_s`),
                // so the legacy `[position]` accepts any value and so does this.
                let floor = match e.kind.as_str() {
                    "mc_advertise" => ADVERT_MIN_INTERVAL_S,
                    "nodeinfo" => NODEINFO_MIN_INTERVAL_S,
                    _ => 0,
                };
                anyhow::ensure!(
                    e.interval() >= floor,
                    "[[identities]] {id:?} (kind {}) interval_s must be >= {floor} (got {})",
                    e.kind,
                    e.interval()
                );
                match e.kind.as_str() {
                    "mc_advertise" => {
                        anyhow::ensure!(
                            matches!(
                                e.adv_type.to_ascii_lowercase().as_str(),
                                "repeater" | "chat"
                            ),
                            "[[identities]] {id:?}: type {:?} is not \"repeater\" or \"chat\"",
                            e.adv_type
                        );
                        e.advertised_name().map_err(|e| {
                            anyhow::anyhow!("[[identities]] {id:?} (mc_advertise): {e}")
                        })?;
                        if let Some(problem) =
                            rustmesh_meshcore::identity::name_problem(e.advertised_name()?.trim())
                        {
                            anyhow::bail!("[[identities]] {id:?} name: {problem}");
                        }
                    }
                    "nodeinfo" => {
                        anyhow::ensure!(
                            !e.long_name_for(self).is_empty(),
                            "[[identities]] {id:?} (nodeinfo) has no name: set long_name or \
                             [device] name"
                        );
                        anyhow::ensure!(
                            !e.short_name_for(self).is_empty(),
                            "[[identities]] {id:?} (nodeinfo) short_name is empty after defaults"
                        );
                    }
                    _ => {}
                }
                let _ = proto;
            }
        }
        if self.any_mc_slot_relaying() && self.mc_relay.parsed_path_hash().is_none() {
            // No stamp resolves from the table alone. This is a DORMANT
            // state, not a refusal, whoever asked for relaying: the engine
            // will not air a MeshCore copy that has no stamp to carry — the
            // flood path's no-stamp arm and the bridge both drop it — so a
            // relaying run whose identity is missing hears and decodes but
            // repeats nothing, and the startup banner declares it in words.
            //
            // The explicit ask (`enabled = true`, or a slot's `relay = true`)
            // used to be refused here, and that refusal bricked the one flow
            // an operator must be able to finish: removing the MeshCore
            // identity `path_hash = "auto"` resolves from, in order to
            // replace it. Waiting it out is safe and self-healing — the
            // identity write's own restart re-arms the relay the moment a
            // stamp resolves again, which is also how a fresh box arms.
            //
            // A `path_hash` that is neither "auto" nor valid hex is still a
            // refusal: that is a value typed wrong, not a state to wait out.
            let auto = self.mc_relay.path_hash_is_auto();
            if !auto && self.mc_relay_explicitly_asked() {
                anyhow::bail!(
                    "MeshCore relaying is armed (by [mc_relay] or by a slot's relay key) \
                     but path_hash is unset or malformed (want \"auto\", or hex like \
                     \"0x7D1B09\"): a forwarded MeshCore copy must carry our flood-path \
                     hash — a copy without it reads as a fresh zero-hop flood to every \
                     other repeater, which is exactly the storm this section exists to avoid"
                );
            }
        }
        if self.mc_advertise.enabled {
            let name = self.mc_advertise.advertised_name()?;
            // Refused rather than sanitised: `advert_data` strips what MeshCore
            // forbids and truncates what it cannot fit, so a name that trips the
            // rule would make the file and the air disagree about who we are.
            if let Some(problem) = rustmesh_meshcore::identity::name_problem(name) {
                anyhow::bail!("[mc_advertise] name {name:?}: {problem}");
            }
            if !matches!(
                self.mc_advertise.adv_type.to_ascii_lowercase().as_str(),
                "repeater" | "chat"
            ) {
                anyhow::bail!(
                    "[mc_advertise] type {:?} is not \"repeater\" or \"chat\"",
                    self.mc_advertise.adv_type
                );
            }
            if self.mc_advertise.interval_s < ADVERT_MIN_INTERVAL_S {
                anyhow::bail!(
                    "[mc_advertise] interval_s must be >= {ADVERT_MIN_INTERVAL_S} (got {})",
                    self.mc_advertise.interval_s
                );
            }
            // No slot check here: an enabled identity with no slot carrying it
            // is a legitimate dormant row (a slot picker can assign it), and
            // removing the slot that carried it must not make the file invalid.
            // The scheduler simply has nothing to send; explicit slot
            // `identities` lists are airframe-checked above.
        }
        if self.nodeinfo.enabled {
            // A signed nodeinfo is ~130 B (about a second of SF11/250 air), and
            // the reason it is expensive is that it is the payload that makes us
            // visible. The floor is firmware's own router cadence, so this only
            // fires on a file that deliberately out-talks the reference client.
            if self.nodeinfo.interval_s < NODEINFO_MIN_INTERVAL_S {
                anyhow::bail!(
                    "[nodeinfo] interval_s must be >= {NODEINFO_MIN_INTERVAL_S} (got {}): a \
                     signed nodeinfo is a 130-byte frame, and Meshtastic itself re-announces \
                     a router's name no faster than this — below it this is congestion, not \
                     coverage",
                    self.nodeinfo.interval_s
                );
            }
            // The name and short name default from `[device] name`, and firmware
            // rejects a nodeinfo with neither, so this only fires on a name that
            // is all whitespace everywhere.
            if self.nodeinfo.long_name_for(self).is_empty() {
                anyhow::bail!(
                    "[nodeinfo] enabled but no name: set long_name or [device] name (a \
                     peer's onNodeInfoRecv drops a nodeinfo with an empty long_name)"
                );
            }
            if self.nodeinfo.short_name_for(self).is_empty() {
                anyhow::bail!(
                    "[nodeinfo] enabled but short_name is empty after defaults: a peer's \
                     `initials()` has nothing to show for us"
                );
            }
            // Same as `[mc_advertise]`: an unassigned nodeinfo is dormant, not
            // a validation error. A slot that does carry it has already been
            // airframe-checked; a removed slot cannot strand the identity.
            // A nodeinfo is encrypted with the send channel's key, like every
            // other Meshtastic frame: with no channel at all there is no header
            // hash and nothing to sign with, so the frame could only be invented
            // plaintext that no armed channel reads. This check does not read the
            // key file — `validate` runs on every parse and on every API candidate
            // — so it stays a rule about the file's text. Key *usability* is a
            // startup matter, like `mt_keyring`'s: the engine warns about a seed
            // that will not decode or a node_id that disagrees with crc32(pubkey).
            match &self.channel {
                // No `[channel]` at all is a file with nothing for a Meshtastic
                // frame to be signed *with*. It is still legitimate — firmware's
                // own LongFast channel is armed for TX whenever
                // `[relay] default_channel` is on, which is the default and is
                // exactly how a node with no private channel broadcasts — so the
                // rule is "a channel has to exist", not "the operator has to make
                // one", and the message names the fix without contradicting
                // itself about encryption.
                None if self.relay.default_channel => {}
                None => anyhow::bail!(
                    "[nodeinfo] enabled but there is no Meshtastic channel to sign with: \
                     the file has no [channel] and [relay] default_channel is false. Drop a \
                     `[channel]` row in (rustrepeater passwd/the channels page) or leave \
                     default_channel = true, which arms firmware's own LongFast channel"
                ),
                Some(ch) => {
                    ch.key()?;
                }
            }
        }
        // `[position]`: a fixed position an operator typed in. Every rule here is
        // firmware's own, applied on the way in rather than discovered on the air.
        if self.position.enabled {
            let (Some(lat), Some(lon)) = (self.position.lat, self.position.lon) else {
                anyhow::bail!(
                    "[position] enabled but lat/lon are not both set: a fixed position is \
                     those two numbers together, and a broadcast of half of one is not a \
                     place on earth. Set both (`lat = 37.77`, `lon = -122.42`) or clear \
                     enabled"
                );
            };
            anyhow::ensure!(
                (-90.0..=90.0).contains(&lat),
                "[position] lat {lat} is outside -90..=90 degrees"
            );
            anyhow::ensure!(
                (-180.0..=180.0).contains(&lon),
                "[position] lon {lon} is outside -180..=180 degrees"
            );
            // `0,0` is refused, not rounded away. It is firmware's all-zero "no
            // position" and it is open water in the Gulf of Guinea, so a marker
            // there looks like a real place (see `neighbours::Position::new`).
            anyhow::ensure!(
                !(lat == 0.0 && lon == 0.0),
                "[position] lat/lon are both 0, which is firmware's all-zero \"no \
                 position\" (Null Island, not a fix). Put in the real coordinates or \
                 disable the table"
            );
            // Like the two identity frames: an unassigned position is dormant,
            // not invalid. Removing the Meshtastic slot it used to leave on
            // must not refuse the slot write; the scheduler simply has no slot
            // carrying it. An explicit slot list is airframe-checked above.
            // The precision is what peers keep, so it is clamped the way firmware
            // clamps it rather than stored as written: 1 is legal (firmware's
            // minimum), 0 means "send nothing" and has no meaning for a table
            // that exists to send, and anything above 32 is the same as 32.
            anyhow::ensure!(
                (1..=32).contains(&self.position.precision_bits),
                "[position] precision_bits {} is outside 1..=32 (32 = exact, 15 = the cap \
                 on a public channel, 0 would mean \"send no position\" and is not a value \
                 this table can mean)",
                self.position.precision_bits
            );
            // The interval floor is a floor, not a filter: firmware raises a
            // stationary broadcast to 6 h + one dedup tick rather than refusing a
            // smaller configured one (`PositionModule.cpp:589-598`), so this
            // daemon applies the same lift in [`FixedPosition::effective_interval_s`]
            // and refuses only an interval that cannot be honoured at all.
            anyhow::ensure!(
                self.position.interval_s > 0,
                "[position] interval_s must be > 0 (a stationary position is raised to {} \
                 s regardless)",
                POSITION_STATIONARY_FLOOR_S
            );
            // A Meshtastic position frame is encrypted with the same channel every
            // other Meshtastic send uses. Without one and without the built-in
            // LongFast row there is no hash to put in the header.
            match &self.channel {
                None if self.relay.default_channel => {}
                None => anyhow::bail!(
                    "[position] enabled but there is no Meshtastic channel to sign with: \
                     the file has no [channel] and [relay] default_channel is false. Add a \
                     `[channel]` row or leave default_channel = true to arm firmware's own \
                     LongFast channel"
                ),
                Some(ch) => {
                    ch.key()?;
                }
            }
        }

        // `[mqtt]` is checked the way `[web]` is: a table that is on has to be
        // coherent *before* the run starts, because the alternative is a
        // publisher thread that fails once a minute against a broker it was
        // never told how to reach. The password is not resolved here — validate
        // runs on every API candidate too, and a candidate is not this process's
        // environment. `mqtt::start` resolves it at startup.
        if self.mqtt.enabled && !self.mqtt.any_url() {
            anyhow::bail!(
                "[mqtt] is enabled but has no broker URL: set the shared url, a protocol's own \
                 `[mqtt.meshtastic] url` / `[mqtt.meshcore] url`, or set enabled = false"
            );
        }
        if self.mqtt.on() {
            // Every url the file states parses now — the table's and each
            // airframe's own — so a typo is a startup refusal rather than a
            // reconnect loop, including the TLS refusal: this build has no TLS
            // and will not downgrade one silently.
            if self
                .mqtt
                .url
                .as_deref()
                .is_some_and(|u| !u.trim().is_empty())
            {
                self.mqtt.broker()?;
            }
            for air in Air::ALL {
                if self.mqtt.own_url(air).is_some() {
                    self.mqtt.broker_for(air)?;
                }
            }
            // QoS is carried by every publish of one connection, so a slice may
            // state its own. Every value the file states is refused at 2 — the
            // table's and each airframe's — rather than published at 1.
            let mut declared: Vec<(String, u8)> = vec![("[mqtt]".to_string(), self.mqtt.qos)];
            for air in Air::ALL {
                if let Some(q) = self.mqtt.broker_slice(air).qos {
                    declared.push((format!("[mqtt.{}]", air.as_str()), q));
                }
            }
            for (key, qos) in declared {
                if !matches!(qos, 0 | 1) {
                    anyhow::bail!(
                        "{key} qos {qos} is not supported — this publisher sends at 0 (fire and \
                         forget) or 1 (PUBACK); QoS 2 needs the four-way handshake, and quietly \
                         publishing at 1 while claiming 2 would be a weaker guarantee than the \
                         one configured",
                    );
                }
            }
            // The bus shape is derived from the airframe, not stated: the file
            // has no `format` key any more, and a file that still carries one
            // is refused here rather than silently ignored — `deny_unknown_fields`
            // on `Mqtt` would refuse it at parse, but the message has to name
            // the key and where its meaning went.
            // The gateway segment is the last level of every `2/e/` topic and the
            // `gateway_id` of every envelope, so a malformed one is a phantom node
            // on every app's node list. Refused here rather than at the first frame.
            if let Some(gw) = self
                .mqtt
                .meshtastic
                .gateway_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if node_id_form(gw).is_none() {
                    anyhow::bail!(
                        "[mqtt.meshtastic] gateway_id = {gw:?} is not a Meshtastic node number: \
                         write it as `!f00d1a2b` (or bare hex), or drop the key and let the \
                         daemon use the node number this run already transmits as",
                    );
                }
            }
            // Topic names with a wildcard or a `$` prefix are not this run's
            // name to take: a `+` in a root would make every published topic an
            // illegal one (a broker drops those, so the operator sees nothing),
            // and `$SYS/...` is the broker's own namespace. Both slices are
            // checked, because each is the first level of its own tree.
            for (key, root) in [
                (
                    "[mqtt.meshtastic.air]",
                    &self.mqtt.meshtastic.air.topic_root,
                ),
                ("[mqtt.meshcore.air]", &self.mqtt.meshcore.air.topic_root),
            ] {
                let root = root.trim_matches('/');
                if root.is_empty() {
                    anyhow::bail!(
                        "{key} topic_root is empty: it is the first level of every topic this protocol publishes"
                    );
                }
                if root.contains('+') || root.contains('#') {
                    anyhow::bail!(
                        "{key} topic_root {root:?} contains a wildcard: a *published* topic may \
                         not contain `+` or `#` (those are subscription filters), and the broker \
                         rejects the message rather than the config"
                    );
                }
                if root.starts_with('$') {
                    anyhow::bail!(
                        "{key} topic_root {root:?} starts with `$`, which brokers reserve for \
                         their own status topics and generally refuse to accept from a client"
                    );
                }
                if root.contains(char::is_whitespace) || root.contains('\0') {
                    anyhow::bail!("{key} topic_root {root:?} contains whitespace or a NUL");
                }
            }
            if let Some(region) = self
                .mqtt
                .region
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                // The region is a topic level (`msh/<region>`) and a firmware
                // region code, so anything a level cannot carry is refused.
                if region.contains('/') || region.contains('+') || region.contains('#') {
                    anyhow::bail!(
                        "[mqtt] region {region:?} is not a single topic level: it becomes \
                         `msh/<region>`, so it may not contain `/`, `+` or `#`"
                    );
                }
            }
            if self.mqtt.status_interval_s == 0 {
                anyhow::bail!(
                    "[mqtt] status_interval_s must be > 0 (that topic is retained, so it has \
                     to be refreshed on a timer; 30 s is the default)"
                );
            }
            // A slice's cadence is the same rule for one session: the row is
            // retained, so a zero would leave a stale document under a topic this
            // run owns.
            for air in Air::ALL {
                if self.mqtt.broker_slice(air).status_interval_s == Some(0) {
                    anyhow::bail!(
                        "[mqtt.{}] status_interval_s must be > 0 (that topic is retained, so it \
                         has to be refreshed on a timer; 30 s is the default)",
                        air.as_str()
                    );
                }
            }
        }
        // The CoreScope publisher is gated on its own `enabled`, not on
        // `[mqtt] enabled`: it is a second session on the MeshCore broker,
        // and a run may want only the `meshcoretomqtt` feed. It still needs a
        // MeshCore broker to dial, and its topic levels are the same kind of
        // fact as the other roots — a bad one is a startup refusal, not a
        // publisher that connects and is dropped by the broker.
        if self.mqtt.meshcore.corescope.enabled {
            let cs = &self.mqtt.meshcore.corescope;
            let region = cs.region.trim();
            if !(3..=8).contains(&region.len())
                || !region
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_uppercase())
                || !region
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
            {
                anyhow::bail!(
                    "[mqtt.meshcore.corescope] region {region:?} is not a 3–8 character \
                     uppercase code (e.g. \"EWR\"): it is the first level of every \
                     `meshcore/<region>/…` topic"
                );
            }
            let observer = cs.observer_id(&self.radio.name);
            if observer.is_empty()
                || observer.len() > 128
                || observer.contains(['/', '+', '#', '\0'])
                || observer.contains(char::is_whitespace)
            {
                anyhow::bail!(
                    "[mqtt.meshcore.corescope] observer_id {observer:?} is not one topic \
                     level of 1–128 characters: set a stable slug (or the node's 64-hex \
                     public key) that never contains `/`, `+`, `#` or whitespace"
                );
            }
            if cs.origin(&self.radio.name).len() > 128 {
                anyhow::bail!("[mqtt.meshcore.corescope] origin is longer than 128 characters");
            }
            if cs.status_interval_s == Some(0) {
                anyhow::bail!(
                    "[mqtt.meshcore.corescope] status_interval_s must be > 0 (the \
                     non-retained status is the liveness signal; 60 s is the default)"
                );
            }
            if !matches!(self.mqtt.qos_for(Air::Meshcore), 0 | 1) {
                anyhow::bail!(
                    "[mqtt.meshcore.corescope] publishes at the MeshCore session's QoS, \
                     which must be 0 or 1"
                );
            }
            // A URL that does not parse is a refusal here, as for the main
            // sessions; with no URL at all the second session has nowhere to
            // dial, which is the same sentence `[mqtt] enabled` gives.
            if self.mqtt.url_for(Air::Meshcore).is_none() {
                anyhow::bail!(
                    "[mqtt.meshcore.corescope] is enabled but MeshCore has no broker URL: \
                     set [mqtt.meshcore] url or [mqtt] url, or set corescope enabled = false"
                );
            }
            self.mqtt.broker_for(Air::Meshcore)?;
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
                         process cannot claim an adapter twice. `rmesh devices` prints \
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

    /// The default cadence of each scheduled broadcast is **the number the
    /// protocols themselves use**, not a number chosen here, so each is pinned to
    /// its own source: MeshCore's repeater ships a 47 h flood advert
    /// (`examples/simple_repeater/MyMesh.cpp:905`), Meshtastic ships
    /// `default_node_info_broadcast_secs = 3 * 60 * 60` (`src/mesh/Default.h:34`),
    /// and a router's position default is `IF_ROUTER(ONE_DAY / 2, 60 * 60)`
    /// (`Default.h:20`). One test over the three tables, because what matters is
    /// that all three are *traceable*, that each sits inside its own floor (or a
    /// fresh config would be a startup error rather than a working repeater), and
    /// that the served and written defaults — `default_interval_for_kind`, which
    /// `POST /api/config/identities` and `interval_default_s` both read — are the
    /// same numbers `Config` arms.
    #[test]
    fn every_scheduled_broadcast_defaults_to_the_protocols_own_cadence() {
        assert_eq!(
            McAdvertise::default().interval_s,
            MC_ADVERTISE_DEFAULT_INTERVAL_S,
            "`simple_repeater/MyMesh.cpp:905`: `_prefs.flood_advert_interval = 47`"
        );
        assert_eq!(
            NodeInfo::default().interval_s,
            NODEINFO_DEFAULT_INTERVAL_S,
            "`Default.h:34`: `default_node_info_broadcast_secs 3 * 60 * 60`"
        );
        assert_eq!(
            FixedPosition::default().interval_s,
            POSITION_DEFAULT_INTERVAL_S,
            "`Default.h:20`: `default_broadcast_interval_secs IF_ROUTER(ONE_DAY / 2, 60 * 60)`"
        );
        assert_eq!(MC_ADVERTISE_DEFAULT_INTERVAL_S, 47 * 3600);
        assert_eq!(NODEINFO_DEFAULT_INTERVAL_S, 3 * 3600);
        assert_eq!(POSITION_DEFAULT_INTERVAL_S, 12 * 3600);

        // The kind-keyed resolver is what a declared row and the API both read, so
        // it has to agree with the three table defaults rather than be a fourth
        // opinion about what the cadence is.
        assert_eq!(
            default_interval_for_kind("mc_advertise"),
            MC_ADVERTISE_DEFAULT_INTERVAL_S
        );
        assert_eq!(
            default_interval_for_kind("nodeinfo"),
            NODEINFO_DEFAULT_INTERVAL_S
        );
        assert_eq!(
            default_interval_for_kind("position"),
            POSITION_DEFAULT_INTERVAL_S
        );

        // Each default inside its own floor, or a file that merely enables a table
        // would fail `validate`.
        assert!(McAdvertise::default().interval_s >= ADVERT_MIN_INTERVAL_S);
        assert!(NodeInfo::default().interval_s >= NODEINFO_MIN_INTERVAL_S);
        assert!(FixedPosition::default().interval_s >= POSITION_MIN_INTERVAL_S);

        // A declared row that says nothing about cadence resolves **by kind**, which
        // is the whole reason `interval_s` is an `Option` on that struct: one struct
        // stands for three kinds.
        let row = |kind: &str| IdentityEntity {
            id: kind.into(),
            kind: kind.into(),
            ..Default::default()
        };
        assert_eq!(
            row("mc_advertise").interval(),
            MC_ADVERTISE_DEFAULT_INTERVAL_S
        );
        assert_eq!(row("nodeinfo").interval(), NODEINFO_DEFAULT_INTERVAL_S);
        assert_eq!(row("position").interval(), POSITION_DEFAULT_INTERVAL_S);
        let explicit = IdentityEntity {
            id: "fast".into(),
            kind: "mc_advertise".into(),
            interval_s: Some(900),
            ..Default::default()
        };
        assert_eq!(explicit.interval(), 900, "a row that says a number wins");

        // And the default is a fallback, never an override: a file that has been
        // advertising on 900 s keeps doing it. One table is enough to pin the
        // precedence for all three, because all three read the field the same way.
        let file: Config = toml::from_str(&format!(
            "{BASE}[mc_advertise]\nenabled = true\nname = \"x\"\ninterval_s = 900\nkey = \"/tmp/rr-config-test.key\"\n"
        ))
        .expect("parses");
        assert_eq!(
            file.mc_advertise.interval_s, 900,
            "the file outranks the default"
        );
    }

    /// The picker's minimum is a **fourth** number, on purpose, and the relations
    /// between the four are what keep the split honest — pinned as relations rather
    /// than as numbers alone, because `summary` serves
    /// `BROADCAST_MIN_PICKER_S.max(<table's floor>)` and that expression only means
    /// something while the picker sits above every route floor. The picker also has
    /// to reach every default: a cadence a fresh install arms that the menu could
    /// not express would show as an off-menu file value rather than a lit preset.
    /// A file *faster* than the menu stays legal — that is the bench's own 900 s
    /// advert — which is the dead-button failure this project has been asked twice
    /// to stop shipping. The relations are `const` blocks, clippy's own shape for an
    /// assertion on constants, so a constant moving out from under the split fails
    /// the build, not just the dashboard.
    #[test]
    fn the_picker_minimum_is_a_menu_rule_not_a_validation_rule() {
        assert_eq!(
            BROADCAST_MIN_PICKER_S,
            3 * 3600,
            "the operator's fastest offer: 3 hours"
        );
        const {
            // Above every route floor, or the picker would offer a value its own
            // write route refuses and `.max(<floor>)` would be doing this
            // constant's work for it.
            assert!(BROADCAST_MIN_PICKER_S > ADVERT_MIN_INTERVAL_S);
            assert!(BROADCAST_MIN_PICKER_S > NODEINFO_MIN_INTERVAL_S);
            assert!(BROADCAST_MIN_PICKER_S > POSITION_MIN_INTERVAL_S);
            // Up to every default, so what a fresh file arms is something the menu
            // lights up rather than warns about. Nodeinfo lands exactly on it:
            // firmware's nodeinfo default *is* three hours.
            assert!(BROADCAST_MIN_PICKER_S <= MC_ADVERTISE_DEFAULT_INTERVAL_S);
            assert!(BROADCAST_MIN_PICKER_S <= NODEINFO_DEFAULT_INTERVAL_S);
            assert!(BROADCAST_MIN_PICKER_S <= POSITION_DEFAULT_INTERVAL_S);
            assert!(BROADCAST_MIN_PICKER_S == NODEINFO_DEFAULT_INTERVAL_S);
            // Every default inside the ceiling all three routes refuse past.
            assert!(MC_ADVERTISE_DEFAULT_INTERVAL_S <= MAX_INTERVAL_S);
            assert!(NODEINFO_DEFAULT_INTERVAL_S <= MAX_INTERVAL_S);
            assert!(POSITION_DEFAULT_INTERVAL_S <= MAX_INTERVAL_S);
            // The bench's own cadence lives between the advert floor and the
            // picker's minimum: legal to write, never offered.
            assert!(ADVERT_MIN_INTERVAL_S < 900 && 900 < BROADCAST_MIN_PICKER_S);
        };
    }

    fn parse(extra: &str) -> Config {
        let text = format!("{BASE}{extra}");
        let cfg: Config = toml::from_str(&text).expect("parses");
        cfg.validate().expect("validates");
        cfg
    }

    /// The bench's second slot, for the two-slot plans the wake tests need.
    const WAKE_SLOTS: &str = "\
[[slots]]
name = \"meshcore-us\"
protocol = \"meshcore\"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5
";

    /// A config from `BASE` plus the MeshCore slot and a `[relay]` body — the
    /// shape every wake-mode rule is checked against.
    fn wake_cfg(relay: &str) -> Config {
        toml::from_str(&format!("{BASE}{WAKE_SLOTS}[relay]\n{relay}")).expect("parses")
    }

    /// The wake keys default to yayrf's numbers, and a file that never names
    /// them validates exactly as it did before the keys existed.
    #[test]
    fn wake_defaults_are_yayrfs_and_an_absent_key_changes_nothing() {
        let cfg: Config = toml::from_str(BASE).expect("parses");
        assert!(cfg.relay.wake_slot.is_none());
        assert_eq!(cfg.relay.wake_probe_ms, 1000);
        assert_eq!(cfg.relay.wake_timeout_s, 60);
        assert_eq!(cfg.relay.wake_active_ms, 200);
        cfg.validate()
            .expect("a file with no wake keys still validates");
        // The deserialised defaults and the struct's own Default agree, so the
        // two cannot drift.
        let d = Relay::default();
        assert_eq!(d.wake_probe_ms, cfg.relay.wake_probe_ms);
        assert_eq!(d.wake_timeout_s, cfg.relay.wake_timeout_s);
        assert_eq!(d.wake_active_ms, cfg.relay.wake_active_ms);
        assert!(d.wake_slot.is_none());
    }

    /// A valid wake config: two slots, the CAD scan, a name that resolves.
    #[test]
    fn wake_mode_accepts_a_two_slot_cad_plan() {
        let cfg = wake_cfg("scan = \"cad\"\nwake_slot = \"meshcore-us\"\n");
        cfg.validate()
            .expect("a two-slot CAD plan with a resolvable name");
        assert_eq!(cfg.relay.wake_slot.as_deref(), Some("meshcore-us"));
    }

    /// One slot has no unambiguous "other" slot to keep receiving.
    #[test]
    fn wake_slot_needs_two_slots() {
        let err = toml::from_str::<Config>(&format!(
            "{BASE}[relay]\nscan = \"cad\"\nwake_slot = \"longfast\"\n"
        ))
        .expect("parses")
        .validate()
        .unwrap_err();
        assert!(err.to_string().contains("two-slot"), "{err}");
    }

    /// A name the plan does not hold is refused with the names it does.
    #[test]
    fn wake_slot_name_must_resolve() {
        let err = wake_cfg("scan = \"cad\"\nwake_slot = \"nope\"\n")
            .validate()
            .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("names no slot"), "{msg}");
        assert!(msg.contains("meshcore-us"), "{msg}");
    }

    /// Wake mode is a CAD-scan variant: on a dwell plan it would silently
    /// change the meaning of the scan, so it is refused.
    #[test]
    fn wake_slot_requires_the_cad_scan() {
        let err = wake_cfg("scan = \"dwell\"\nwake_slot = \"meshcore-us\"\n")
            .validate()
            .unwrap_err();
        assert!(err.to_string().contains("requires scan"), "{err}");
    }

    /// The receive mechanism's default moved to CAD on 2026-12-22 (yayrf's
    /// shape out of the box): a file that never names `[relay]` inherits it,
    /// an explicit `dwell` is still honoured, and an unknown value is still
    /// refused at validation rather than at the first scan.
    #[test]
    fn the_receive_mechanism_defaults_to_cad_and_dwell_stays_legal() {
        assert_eq!(parse("").relay.scan, "cad");
        assert_eq!(parse("[relay]\nscan = \"dwell\"\n").relay.scan, "dwell");
        // Not through `parse`: it validates, and this one must not.
        let bad: Config =
            toml::from_str(&format!("{BASE}[relay]\nscan = \"telepathy\"\n")).expect("parses");
        let err = bad.validate().unwrap_err();
        assert!(err.to_string().contains("unknown"), "{err}");
    }

    /// A zero cadence probes back to back (or not at all); both are refused
    /// with the reason, not silently clamped.
    #[test]
    fn wake_cadences_must_be_nonzero() {
        let err = wake_cfg("scan = \"cad\"\nwake_slot = \"meshcore-us\"\nwake_probe_ms = 0\n")
            .validate()
            .unwrap_err();
        assert!(err.to_string().contains("wake_probe_ms"), "{err}");
        let err = wake_cfg("scan = \"cad\"\nwake_slot = \"meshcore-us\"\nwake_active_ms = 0\n")
            .validate()
            .unwrap_err();
        assert!(err.to_string().contains("wake_active_ms"), "{err}");
    }

    /// The idle cadence must span one probe cycle of the wake slot: the
    /// MeshCore SF7/62 visit is ~17 ms, so 10 ms is refused and 100 ms is in.
    #[test]
    fn wake_probe_must_span_one_probe_cycle() {
        let err = wake_cfg("scan = \"cad\"\nwake_slot = \"meshcore-us\"\nwake_probe_ms = 10\n")
            .validate()
            .unwrap_err();
        assert!(
            err.to_string().contains("shorter than one probe cycle"),
            "{err}"
        );
        // The default (1000 ms) and a lab-shortened 100 ms both pass.
        wake_cfg("scan = \"cad\"\nwake_slot = \"meshcore-us\"\nwake_probe_ms = 100\n")
            .validate()
            .expect("100 ms spans the ~17 ms visit");
    }

    /// The per-radio plans of a fabric each run their own scan loop; the
    /// continuous-main/probe-wake split has not been carried through them.
    #[test]
    fn wake_mode_is_refused_on_a_fabric() {
        let err = wake_cfg(
            "scan = \"cad\"\nwake_slot = \"meshcore-us\"\n[[radios]]\nname = \"r2\"\nbackend = \"ch341\"\n",
        )
        .validate()
        .unwrap_err();
        assert!(err.to_string().contains("fabric"), "{err}");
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
        // The key absent is the on-by-default state: relaying is asked for,
        // and a run whose stamp cannot resolve starts dormant instead of
        // refusing (see `mc_relay_defaults_to_on_and_goes_dormant_without_an_identity`).
        assert!(parse("").mc_relay.relay_enabled());
        assert_eq!(parse("").mc_relay.enabled, None);
    }

    /// Relaying is **on by default** (operator ask, 2026-12-20): a fresh box
    /// is a repeater out of the box, but only when a stamp can resolve. With
    /// no MeshCore identity it goes **dormant** rather than refusing — a
    /// refusal would be chicken-and-egg with the /identities wizard that
    /// creates the key after the first start, and that write's own restart is
    /// what arms the relay. The explicit states keep their old semantics:
    /// `true` demands a resolvable stamp (a refusal that names the fix),
    /// `false` is off and gets no auto treatment.
    #[test]
    fn mc_relay_defaults_to_on_and_goes_dormant_without_an_identity() {
        let mc = "[[slots]]\nname = \"mc-a\"\nprotocol = \"meshcore\"\nfreq_hz = 910525000\nbw_khz = 62\nsf = 7\ncr = 5\n";
        // The deployed shape (pi-directional, 2026-12-20): a MeshCore slot, an
        // `[[identities]]` row, and no `[mc_relay]` table at all.
        let row = "[[identities]]\nid = \"mc_advertise-2\"\nkind = \"mc_advertise\"\nenabled = true\ninterval_s = 169200\nname = \"bench directional\"\n";

        // No table, no identity: relaying is asked for (the default), the
        // absent key reads as "auto", and with nothing to derive from the run
        // starts dormant — `parse` validates, so reaching here is the proof.
        let dormant = parse(mc);
        assert!(dormant.any_mc_slot_relaying(), "the default is on");
        assert!(!dormant.mc_relay_explicitly_asked());
        assert!(dormant.mc_relay.path_hash_is_auto(), "absent key = auto");
        // And it forwards adverts, because that is what every other repeater on
        // the air does (fact 31's captured `11 01 b4 …` / `11 01 35 …`): the old
        // `false` made our segment a hole in the one mechanism that teaches a
        // distant client a node's name and path. The deployed boxes ran
        // `adverts = false` and logged `mc fwd skip: advert` on every one.
        assert!(dormant.mc_relay.adverts, "advert forwarding is on");
        // An operator who wants the airtime back still can, and that is the
        // only way the skip arm is reachable.
        let no_adverts = parse(&format!("{mc}[mc_relay]\nadverts = false\n"));
        assert!(!no_adverts.mc_relay.adverts);

        // Same file plus an identity: the absent key resolves from it.
        let armed = parse(&format!("{mc}{row}"));
        assert!(armed.mc_advert_armed());
        assert!(armed.validate().is_ok());

        // Explicit `true` with no stamp: still a refusal, and it names the fix.
        let explicit: Config = toml::from_str(&format!(
            "[radio]\nbackend = \"ch341\"\n[slot]\nname = \"mt\"\nprotocol = \"meshtastic\"\n\
             freq_hz = 906875000\nbw_khz = 250\nsf = 11\ncr = 5\n{mc}[mc_relay]\nenabled = true\n"
        ))
        .expect("parses");
        let err = explicit.validate().unwrap_err();
        assert!(err.to_string().contains("path_hash"), "{err}");

        // Explicit `true` + "auto" + an identity: armed, as before.
        let explicit_auto = parse(&format!(
            "{mc}[mc_relay]\nenabled = true\npath_hash = \"auto\"\n{row}"
        ));
        assert!(explicit_auto.mc_relay_explicitly_asked());

        // Explicit `false` stays off — and the default treatment does not leak
        // into it: an explicit off is not "auto", so a slot opting in over it
        // still has to name a stamp.
        let off = parse(&format!("{mc}[mc_relay]\nenabled = false\n"));
        assert!(!off.any_mc_slot_relaying());
        assert!(!off.mc_relay.path_hash_is_auto());
        let opt_over_off: Config = toml::from_str(&format!(
            "[radio]\nbackend = \"ch341\"\n[slot]\nname = \"mt\"\nprotocol = \"meshtastic\"\n\
             freq_hz = 906875000\nbw_khz = 250\nsf = 11\ncr = 5\n{mc}relay = true\n\
             [mc_relay]\nenabled = false\n"
        ))
        .expect("parses");
        assert!(
            opt_over_off.validate().is_err(),
            "a slot over an explicit off still needs a stamp"
        );
    }

    /// The originator's flood-path hash size defaults to 3 bytes (the
    /// companion's `hash_mode` 2), is settable to 1 or 2, and refuses the
    /// sizes firmware's `sendFlood` refuses.
    #[test]
    fn path_hash_size_defaults_to_three_and_refuses_four() {
        assert_eq!(parse("").mc_relay.path_hash_size, 3);
        assert_eq!(
            parse("[mc_relay]\npath_hash_size = 1\n")
                .mc_relay
                .path_hash_size,
            1
        );
        assert_eq!(
            parse("[mc_relay]\npath_hash_size = 2\n")
                .mc_relay
                .path_hash_size,
            2
        );
        let bad: Config =
            toml::from_str(&format!("{BASE}[mc_relay]\npath_hash_size = 4\n")).expect("parses");
        assert!(bad
            .validate()
            .unwrap_err()
            .to_string()
            .contains("path_hash_size"));
        let zero: Config =
            toml::from_str(&format!("{BASE}[mc_relay]\npath_hash_size = 0\n")).expect("parses");
        assert!(zero.validate().is_err());
    }

    /// The relay switch belongs to the slot (operator ask, 2026-12-20): a
    /// MeshCore slot's `relay` overrides `[mc_relay] enabled` in both
    /// directions, and the path-hash requirement follows what actually
    /// relays — a file where nothing relays needs no hash even with the table
    /// on, and a file where a slot opts in needs one even with the table off.
    #[test]
    fn a_slots_relay_key_decides_what_relays_and_what_needs_a_hash() {
        // `parse` prefixes a radio and a Meshtastic primary slot, so the MeshCore
        // slot under test is the second one in the plan.
        let mc = "[[slots]]\nname = \"mc-a\"\nprotocol = \"meshcore\"\nfreq_hz = 910525000\nbw_khz = 62\nsf = 7\ncr = 5\n";
        // The slot opts in while the table is off: relaying, and the hash is required.
        // (`parse` validates, so the refused shape goes through `from_str` on the
        // same base.)
        let opted_in: Config = toml::from_str(&format!(
            "{BASE}{mc}relay = true\n[mc_relay]\nenabled = false\n"
        ))
        .expect("parses");
        assert!(opted_in.any_mc_slot_relaying());
        assert!(opted_in.scan_plan()[1].mc_relays(&opted_in));
        let err = opted_in.validate().unwrap_err();
        assert!(err.to_string().contains("path_hash"), "{err}");
        let with_hash = parse(&format!(
            "{mc}relay = true\n[mc_relay]\nenabled = false\npath_hash = \"0x7D1B09\"\n"
        ));
        with_hash.validate().expect("a named hash validates");

        // The table on, the slot opts out: nothing relays, so no hash is needed.
        let opted_out = parse(&format!("{mc}relay = false\n[mc_relay]\nenabled = true\n"));
        assert!(!opted_out.any_mc_slot_relaying());
        opted_out
            .validate()
            .expect("nothing relays, so no hash is needed");

        // Neither key: the table stays the only answer (the legacy shape).
        let legacy = parse(&format!("{mc}\n[mc_relay]\nenabled = false\n"));
        assert!(!legacy.any_mc_slot_relaying());
        legacy.validate().expect("off by default");
        let legacy_on = parse(&format!(
            "{mc}\n[mc_relay]\nenabled = true\npath_hash = \"0x7D1B09\"\n"
        ));
        assert!(legacy_on.any_mc_slot_relaying());

        // The view answers the resolved value and where it came from; the
        // Meshtastic primary answers none — its forwarding is `[relay] role`'s.
        assert_eq!(
            legacy_on.scan_plan()[1].relay_view(&legacy_on),
            Some((true, false)),
            "resolved from the table"
        );
        assert_eq!(
            with_hash.scan_plan()[1].relay_view(&with_hash),
            Some((true, true)),
            "resolved from the slot"
        );
        assert!(legacy_on.scan_plan()[0].relay_view(&legacy_on).is_none());
    }

    /// `[retry]` defaults to off, and off means off: the resolved config has
    /// no attempts, so no existing run's air behaviour changes. An enabled
    /// mode with no `count` gets the documented default of 2.
    #[test]
    fn retry_defaults_to_off_and_resolves_count_by_mode() {
        let rt = parse("").retry;
        assert_eq!(rt.mode, "off");
        assert_eq!(rt.path, crate::retry::PATH_ANY);
        assert_eq!(rt.edge, crate::retry::EDGE_OFF);
        assert_eq!(rt.client_min, 360);
        assert_eq!(rt.duct, 0);
        assert!(!rt.overhear);
        let c = rt.config();
        assert_eq!(c.mode, crate::retry::RetryMode::Off);
        assert_eq!(c.count, 0, "off resolves to no attempts");
        assert!(!c.eligible(1, 3), "and nothing is ever eligible");

        let heard = parse("\n[retry]\nmode = \"heard\"\n").retry.config();
        assert_eq!(
            (heard.mode, heard.count),
            (crate::retry::RetryMode::Heard, 2)
        );
        let off_explicit = parse("\n[retry]\nmode = \"off\"\ncount = 5\n")
            .retry
            .config();
        assert_eq!(
            off_explicit.count, 5,
            "an explicit count is kept even when off"
        );
        assert!(!off_explicit.eligible(1, 3), "but the mode still gates it");
    }

    /// Unknown values are refused, not clamped — including `echo`, which the
    /// reference could not select either.
    #[test]
    fn retry_refuses_unknown_modes_and_out_of_range_counts() {
        for (extra, want) in [
            ("\n[retry]\nmode = \"echo\"\n", "not selectable"),
            ("\n[retry]\nmode = \"nonsense\"\n", "unknown"),
            ("\n[retry]\ncount = 16\n", "maximum"),
        ] {
            let cfg: Config = toml::from_str(&format!("{BASE}{extra}")).expect("parses");
            let err = cfg.validate().unwrap_err();
            assert!(err.to_string().contains(want), "{extra} -> {err}");
        }
        // An edge above the maximum is refused; 255 (off) is not.
        let cfg: Config =
            toml::from_str(&format!("{BASE}\n[retry]\nmode = \"heard\"\nedge = 16\n"))
                .expect("parses");
        assert!(cfg.validate().unwrap_err().to_string().contains("edge"));
        parse("\n[retry]\nmode = \"heard\"\nedge = 255\n");
    }

    /// Overhear stands in on MeshCore air: it needs a MeshCore slot and a
    /// path hash to route by, and both refusals name the remedy.
    #[test]
    fn retry_overhear_needs_meshcore_air_and_a_path_hash() {
        // No MeshCore slot (BASE is Meshtastic-only).
        let cfg: Config =
            toml::from_str(&format!("{BASE}\n[retry]\noverhear = true\n")).expect("parses");
        let err = cfg.validate().unwrap_err();
        assert!(err.to_string().contains("meshcore"), "{err}");
        // A MeshCore slot but no path hash.
        let mc = |extra: &str| {
            let text = format!(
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
[retry]
overhear = true
{extra}
"#
            );
            let cfg: Config = toml::from_str(&text).expect("parses");
            cfg.validate()
        };
        let err = mc("").unwrap_err();
        assert!(err.to_string().contains("path hash"), "{err}");
        // An explicit hash validates; so does "auto" with the identity armed.
        mc("\n[mc_relay]\npath_hash = \"0x7d1b09\"\n").expect("validates");
        mc("\n[mc_relay]\npath_hash = \"auto\"\n[mc_advertise]\nenabled = true\nname = \"x\"\n")
            .expect("validates");
        // "auto" without the identity is still no hash.
        let err = mc("\n[mc_relay]\npath_hash = \"auto\"\n").unwrap_err();
        assert!(err.to_string().contains("path hash"), "{err}");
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
    fn auto_path_hash_is_the_identity_and_goes_dormant_without_one() {
        // "auto" means our public-key prefix (what a repeater actually stamps),
        // so it resolves only when an identity exists. With none armed the run
        // is DORMANT, not refused: the engine drops every unstamped forward, so
        // the file loads and validates and the startup banner says the relay is
        // dormant. (Refusing here used to brick removing an identity in order to
        // replace it — the /identities remove→generate round-trip.)
        let dormant = relay_with_auto("");
        dormant
            .validate()
            .expect("auto with no identity is dormant, not an error");
        assert!(!dormant.mc_advert_armed(), "nothing is armed to stamp with");
        assert!(
            dormant.any_mc_slot_relaying(),
            "the slot still asks to relay"
        );

        let cfg = relay_with_auto("[mc_advertise]\nenabled = true\nname = \"bench\"\n");
        cfg.validate().expect("auto + an identity validates");
        assert!(cfg.mc_relay.path_hash_is_auto());
        assert!(cfg.mc_advert_armed());
        assert_eq!(
            cfg.mc_relay.parsed_path_hash(),
            None,
            "\"auto\" is a request, not bytes"
        );

        // A DECLARED advert entity arms the stamp too. The engine derives "auto"
        // from whichever advert it arms — a declared row is one — so a file with
        // no legacy table at all is a working MeshCore repeater, and `validate`
        // must not refuse it (it refused every one of these before, which read to
        // the operator as "adding an identity is broken", because every identity
        // write revalidates the whole file).
        let declared = relay_with_auto(
            "[[identities]]\nid = \"mc-main\"\nkind = \"mc_advertise\"\nname = \"bench\"\n",
        );
        declared
            .validate()
            .expect("auto + a declared advert identity validates");
        assert!(declared.mc_advert_armed());

        // A file whose ONLY advert is a declared row that is switched off has no
        // stamp at all: the run is dormant (the startup banner says so) instead
        // of forwarding anonymously or refusing to load.
        let off = relay_with_auto(
            "[[identities]]\nid = \"mc-main\"\nkind = \"mc_advertise\"\nenabled = false\nname = \"bench\"\n",
        );
        assert!(!off.mc_advert_armed());
        off.validate()
            .expect("an off advert leaves the relay dormant, not refused");

        // A declared row that is switched off is inert: it does not cover the kind,
        // so the legacy advert stays armed and the relay keeps its stamp. This is
        // what the identity page's "add it off, then name it" flow depends on — the
        // alternative was a write that silently took `[mc_relay]`'s stamp away.
        let shadowed = relay_with_auto(
            "[mc_advertise]\nenabled = true\nname = \"bench\"\n[[identities]]\nid = \"mc-main\"\nkind = \"mc_advertise\"\nenabled = false\nname = \"other\"\n",
        );
        shadowed
            .validate()
            .expect("an off row does not silence the file's own advert");
        assert!(
            shadowed.mc_advert_armed(),
            "the legacy advert is still the stamp's source"
        );
        assert_eq!(
            shadowed.first_identity_entity("mc_advertise").unwrap().id,
            "mc_advertise"
        );
        // Switching it on adds a **second** MeshCore identity — it does not switch
        // the file's own one off, and it does not become the stamp's source.
        let mut both = shadowed.clone();
        if let Some(row) = both.identities.first_mut() {
            row.enabled = true;
        }
        let armed = both.identity_entities();
        let adverts: Vec<&str> = armed
            .iter()
            .filter(|e| e.kind == "mc_advertise")
            .map(|e| e.id.as_str())
            .collect();
        assert_eq!(
            adverts,
            ["mc_advertise", "mc-main"],
            "both are armed, the file's own first"
        );
        assert_eq!(
            both.first_identity_entity("mc_advertise").unwrap().id,
            "mc_advertise",
            "the stamp still comes from the identity the run already had"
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
            vec![0],
            "the single-radio shape is the default: a repeater floods back the \
             air it heard (operator ask, 2026-12-20 — relay on by default)"
        );
        // `MC_ONE` ends inside `[mc_relay]`, so this lands in that table.
        let no_same = load(&format!("{MC_ONE}same_slot = false\n"));
        assert_eq!(
            no_same.mc_egress_slots(0),
            Vec::<usize>::new(),
            "same_slot = false leaves one MeshCore air with nowhere to forward"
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
        // same_slot now defaults to true, so the default plan hands a MeshCore
        // ingress its own air back plus every other MeshCore air; an explicit
        // `false` forwards only to the others.
        assert_eq!(parse(MC_TWO).mc_egress_slots(1), vec![1, 2]);
        assert_eq!(
            parse(MC_TWO).mc_egress_slots(0),
            vec![1, 2],
            "BASE's slot is Meshtastic, so it is never its own MeshCore egress"
        );
        let no_same = parse(&format!("{MC_TWO}same_slot = false\n"));
        assert_eq!(no_same.mc_egress_slots(1), vec![2]);
        assert_eq!(
            no_same.mc_egress_slots(0),
            vec![1, 2],
            "same_slot only ever re-adds a MeshCore ingress"
        );
    }

    #[test]
    fn forward_targets_count_only_the_meshcore_slots_that_relay() {
        // The number the banner and the dashboard print must be the number a
        // heard MeshCore frame actually has: egress summed over the *relaying
        // MeshCore* slots. The pi-directional shape (2026-12-20) is the case
        // the old all-slots sum lied about — one MeshCore slot, `same_slot =
        // false`, a slot opt-in — where the Meshtastic slot's dead-code egress
        // (a MeshCore frame is never heard on Meshtastic air) made the plan
        // read "1 forward target" while nothing could ever leave.
        const MC_SLOT: &str = "\
[[slots]]
name = \"meshcore-2\"
protocol = \"meshcore\"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5
relay = true
[mc_relay]
enabled = false
same_slot = false
path_hash = \"0xa7c3f1\"
";
        let broken = parse(MC_SLOT);
        assert!(broken.any_mc_slot_relaying(), "the slot opted in");
        assert_eq!(
            broken.mc_forward_targets(),
            0,
            "the shape that forwards nothing reads zero, not the Meshtastic \
             slot's phantom egress"
        );
        let fixed = parse(&MC_SLOT.replace("same_slot = false", "same_slot = true"));
        assert_eq!(
            fixed.mc_forward_targets(),
            1,
            "same_slot hands the air back"
        );

        // A slot that says `relay = false` is not counted, and two relaying
        // MeshCore airs each carry the other.
        let off = parse(&MC_SLOT.replace("relay = true", "relay = false"));
        assert!(!off.any_mc_slot_relaying());
        assert_eq!(off.mc_forward_targets(), 0);
        const TWO_MC: &str = "\
[[slots]]
name = \"mc-a\"
protocol = \"meshcore\"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5
[[slots]]
name = \"mc-b\"
protocol = \"meshcore\"
freq_hz = 911000000
bw_khz = 62
sf = 7
cr = 5
[mc_relay]
enabled = true
same_slot = false
path_hash = \"0xa7c3f1\"
";
        assert_eq!(
            parse(TWO_MC).mc_forward_targets(),
            2,
            "each air forwards the other; the Meshtastic slot still counts nothing"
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
        // `same_slot` now defaults to true: each preset forwards on the air it
        // heard, and never on the same-frequency other-SF sibling.
        let on = parse(MC_SF_SCAN);
        assert_eq!(
            on.mc_egress_slots(1),
            vec![1],
            "SF11 on the same frequency cannot carry an SF7 frame"
        );
        assert_eq!(on.mc_egress_slots(2), vec![2]);
        // A Meshtastic ingress may still be MeshCore's egress: different air.
        assert_eq!(on.mc_egress_slots(0), vec![1, 2]);

        let off = parse(&format!("{MC_SF_SCAN}same_slot = false\n"));
        assert_eq!(
            off.mc_egress_slots(1),
            Vec::<usize>::new(),
            "and with same_slot = false an SF7 frame has nowhere to go"
        );
        assert_eq!(off.mc_egress_slots(2), Vec::<usize>::new());
        assert_eq!(off.mc_egress_slots(0), vec![1, 2]);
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
            rustmesh_radio::Backend::Sim(ref s) => {
                assert_eq!((s.medium.as_str(), s.node, s.speed), ("lab", 3, 20.0));
            }
            ref other => panic!("{other:?}"),
        }
        // Defaults: one board named "bench", in real time.
        let defaults = SIM.replace("medium = \"lab\"\nnode = 3\nspeed = 20\n", "");
        let cfg: Config = toml::from_str(&defaults).expect("parses");
        match cfg.backend() {
            rustmesh_radio::Backend::Sim(ref s) => {
                assert_eq!((s.medium.as_str(), s.node, s.speed), ("bench", 0, 1.0));
            }
            ref other => panic!("{other:?}"),
        }
    }

    /// The RX LED pulse is a CH341-only knob: the green LED is gated by
    /// `RXEN`, which only the MeshToad backend drives. Arming it on any
    /// other backend would be a switch that does nothing while the page
    /// says the LED blinks, so it is refused, not ignored.
    #[test]
    fn the_rx_led_pulse_is_ch341_only_and_bounded() {
        let base = r#"
[radio]
backend = "ch341"

[slot]
name = "s"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5
"#;
        // Absent: the default is off, and the predicate says so.
        let cfg: Config = toml::from_str(base).expect("parses");
        cfg.validate().expect("validates");
        assert_eq!(cfg.radio.rx_led_pulse_ms, 0);
        assert_eq!(cfg.radio.rx_led_pulse(), None);

        let on = base.replace(
            "backend = \"ch341\"",
            "backend = \"ch341\"\nrx_led_pulse_ms = 40",
        );
        let cfg: Config = toml::from_str(&on).expect("parses");
        cfg.validate().expect("validates");
        assert_eq!(cfg.radio.rx_led_pulse(), Some(40));

        // A sim run has no LED to blink.
        let sim = on.replace("backend = \"ch341\"", "backend = \"sim\"");
        let cfg: Config = toml::from_str(&sim).expect("parses");
        let err = cfg.validate().expect_err("sim must refuse the pulse");
        assert!(format!("{err:#}").contains("CH341"), "{err:#}");
        assert_eq!(cfg.radio.rx_led_pulse(), None);

        // A dip past a second is a blind window, not a pulse.
        let long = base.replace(
            "backend = \"ch341\"",
            "backend = \"ch341\"\nrx_led_pulse_ms = 5000",
        );
        let cfg: Config = toml::from_str(&long).expect("parses");
        let err = cfg.validate().expect_err("a 5 s dip must be refused");
        assert!(format!("{err:#}").contains("blind window"), "{err:#}");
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

    /// A config for the `[mqtt]` naming and fabric rules: one MeshCore slot on a
    /// simulated radio, because these tests are about why a run is refused, not
    /// about a radio. The primary radio is named, as in
    /// `examples/config.fabric.toml`: an unnamed one is the default `"a"`, and a
    /// test that read that back would prove nothing about naming.
    const TEST_TOML: &str = r#"
[radio]
name = "up"
backend = "sim"

[radio.sim]
medium = "cfg-test"
node = 0

[slot]
name = "mc"
protocol = "meshcore"
freq_hz = 910_525_000
bw_khz = 62
sf = 7
cr = 5
"#;

    /// `TEST_TOML` with `extra` appended. It parses and asserts nothing else:
    /// these bodies exist to report what `Config::validate` says about a shape,
    /// so a blanket "the base validates" here would fail the very tests that are
    /// asking whether it does. Callers assert the verdict they are about.
    fn test_config(extra: &str) -> Config {
        toml::from_str(&format!("{TEST_TOML}{extra}")).expect("the test config parses")
    }

    /// The second half of the fabric body, in the shape the committed example
    /// uses: a named `[[radios]]` entry with its own `[radios.*]` table, and one
    /// slot that names it.
    const DOWN: &str = r#"
[[radios]]
name = "down"
backend = "sim"

[radios.sim]
medium = "cfg-test"
node = 1

[[slots]]
name = "mc-down"
radio = "down"
protocol = "meshcore"
freq_hz = 915_000_000
bw_khz = 62
sf = 7
cr = 5
"#;

    /// The rules `docs/mqtt.md` states about a second repeater on a bus, kept
    /// honest in code: each member gets its own topic level and its own client id,
    /// so "both publishers are up and neither is heard" cannot be the outcome of a
    /// working deploy (MQTT-3.1.4-2).
    #[test]
    fn a_fabric_member_publishes_under_its_own_name() {
        let solo = test_config("[mqtt]\nenabled = true\nurl = \"mqtt://127.0.0.1:1883\"\n");
        assert!(
            solo.validate().is_ok(),
            "a `[[radios]]`-less config with `[mqtt]` is valid and not a fabric: {:?}",
            solo.validate().err()
        );
        assert_eq!(
            solo.mqtt.meshcore.air.topic_root, "rustrepeater/meshcore",
            "the MeshCore slice keeps this project's own root; Meshtastic's is \
             firmware's `msh`"
        );
        assert_eq!(
            solo.mqtt.root_for("up", false, Air::Meshcore, &solo),
            "rustrepeater/meshcore"
        );
        let solo_id = solo.mqtt.client_id_for("up", false, Air::Meshcore);
        assert!(
            solo_id.starts_with("rustrepeater-up-mc-"),
            "the airframe suffix keeps the two sessions' identifiers apart, and \
             the default now carries a per-run token so two boxes do not collide: {solo_id}"
        );

        let mut doc = DOWN.to_string();
        doc.push_str(
            r#"
[mqtt]
enabled = true
url = "mqtt://127.0.0.1:1883"
"#,
        );
        let fabric = test_config(&doc);
        assert!(
            fabric.validate().is_ok(),
            "two named radios, each with its own `[radios.sim]` node, on one medium: {:?}",
            fabric.validate().err()
        );
        assert!(fabric.is_fabric());
        let members = fabric.per_radio();
        assert_eq!(members.len(), 2, "one member per radio that has slots");
        let (up, down) = (&members[0], &members[1]);
        assert!(up.fabric && down.fabric, "per_radio is what sets this");
        assert!(
            up.radios.is_empty() && down.radios.is_empty(),
            "and it clears the fabric body, so a member cannot spawn a fabric"
        );
        assert_eq!(up.radio.name, "up");
        assert_eq!(down.radio.name, "down");
        // What `mqtt::start` asks for: a fabric member is a shared bus, and the
        // bus is per airframe — two slices per member, each with its own level.
        assert_eq!(
            up.mqtt.root_for("up", up.fabric, Air::Meshcore, up),
            "rustrepeater/meshcore/up"
        );
        assert_eq!(
            down.mqtt.root_for("down", down.fabric, Air::Meshcore, down),
            "rustrepeater/meshcore/down"
        );
        let down_id = down.mqtt.client_id_for("down", down.fabric, Air::Meshcore);
        assert!(
            down_id.starts_with("rustrepeater-down-mc-down-"),
            "a fabric id carries the airframe suffix and the radio level, plus \
             the per-run token: {down_id}"
        );
        assert_ne!(
            up.mqtt.client_id_for("up", up.fabric, Air::Meshcore),
            down.mqtt.client_id_for("down", down.fabric, Air::Meshcore),
            "two connections on one broker sharing an identifier is the broker \
             dropping one of them in a loop, not two publishers"
        );
        assert_ne!(
            up.mqtt.client_id_for("up", up.fabric, Air::Meshtastic),
            up.mqtt.client_id_for("up", up.fabric, Air::Meshcore),
            "one radio's two sessions must not share an identifier either"
        );
    }

    /// What the fabric warning in `mqtt::start` is guarding: a `[[radios]]` entry
    /// with no name cannot be told apart on the bus, which is the silent collision
    /// that warning tells the operator to fix.
    #[test]
    fn an_unnamed_radio_is_refused() {
        let mut doc = DOWN.to_string();
        doc = doc.replace("name = \"down\"\nbackend = \"sim\"", "backend = \"sim\"");
        let cfg: Config = toml::from_str(&format!("{TEST_TOML}{doc}")).expect("parses");
        let err = cfg.validate().unwrap_err().to_string();
        assert!(err.contains("no name"), "{err}");
    }

    /// The per-airframe broker: `[mqtt.<air>] url` overrides `[mqtt] url` for
    /// that protocol's session alone, and a slice's `password`/`password_env`
    /// **shadows** the table's pair — the chain the file states for an airframe
    /// is the chain that airframe resolves, and nothing leaks between them.
    #[test]
    fn an_airframe_can_name_its_own_broker() {
        let cfg = test_config(
            "[mqtt]\nenabled = true\nurl = \"mqtt://mt-broker:1883\"\nusername = \"shared\"\n\
             password = \"shared-pw\"\n\
             [mqtt.meshcore]\nurl = \"mqtt://mc-broker:1884\"\npassword_env = \"RR_MC_PW\"\n",
        );
        assert!(
            cfg.validate().is_ok(),
            "a slice url parses like the table's: {:?}",
            cfg.validate().err()
        );
        // Each session dials the url its own slice resolves to, and the refusal
        // names the key that was read.
        let mt = cfg
            .mqtt
            .broker_for(Air::Meshtastic)
            .expect("the table's broker");
        assert_eq!((mt.host.as_str(), mt.port), ("mt-broker", 1883));
        let mc = cfg
            .mqtt
            .broker_for(Air::Meshcore)
            .expect("the slice's broker");
        assert_eq!((mc.host.as_str(), mc.port), ("mc-broker", 1884));
        // `url` and `username` fall back field by field …
        assert_eq!(cfg.mqtt.username_for(Air::Meshtastic), Some("shared"));
        assert_eq!(
            cfg.mqtt.username_for(Air::Meshcore),
            Some("shared"),
            "the slice names no user, so the table's answers for it"
        );
        assert_eq!(
            cfg.mqtt.own_url(Air::Meshcore),
            Some("mqtt://mc-broker:1884")
        );
        assert_eq!(cfg.mqtt.own_url(Air::Meshtastic), None);
        assert!(cfg.mqtt.own_broker(Air::Meshtastic).is_err());
        // … but the credential shadows the whole chain: the slice named a
        // variable that is not set here and stores no password of its own, so
        // MeshCore's resolution is **no password** — not the table's password,
        // which belongs to the broker the table names. The slice's chain shadowing
        // the table's is the rule; what it resolves to when the variable is unset
        // and no password is stored is now `None`, not a refusal (operator
        // instruction, 2026-12-20: the password is a config field, not an env
        // requirement).
        assert_eq!(
            cfg.mqtt
                .resolve_password_for(Air::Meshcore)
                .unwrap()
                .as_deref(),
            None,
            "the slice's own chain shadows the table's, and it carries no credential"
        );
        assert_eq!(
            cfg.mqtt
                .resolve_password_for(Air::Meshtastic)
                .unwrap()
                .as_deref(),
            Some("shared-pw"),
            "Meshtastic names no chain of its own, so the table's answers"
        );

        // A slice that stores its own password resolves to it, and the table's
        // pair still answers for the other airframe.
        let with_pw = test_config(
            "[mqtt]\nenabled = true\nurl = \"mqtt://mt-broker:1883\"\npassword = \"shared-pw\"\n\
             [mqtt.meshcore]\nurl = \"mqtt://mc-broker:1884\"\npassword = \"mc-pw\"\n",
        );
        with_pw.validate().expect("a slice password validates");
        assert_eq!(
            with_pw
                .mqtt
                .resolve_password_for(Air::Meshcore)
                .unwrap()
                .as_deref(),
            Some("mc-pw")
        );
        assert_eq!(
            with_pw
                .mqtt
                .resolve_password_for(Air::Meshtastic)
                .unwrap()
                .as_deref(),
            Some("shared-pw")
        );

        // `enabled` needs a broker *somewhere*, not everywhere: a slice-only url
        // is a valid file, and the airframe without one answers a row saying so
        // rather than dialling a stranger's broker.
        let only_mc = test_config(
            "[mqtt]\nenabled = true\n[mqtt.meshcore]\nurl = \"mqtt://mc-broker:1884\"\n",
        );
        assert!(
            only_mc.validate().is_ok(),
            "a slice url is a broker url: {:?}",
            only_mc.validate().err()
        );
        assert!(only_mc.mqtt.on());
        assert!(only_mc.mqtt.broker_for(Air::Meshcore).is_ok());
        assert!(
            only_mc.mqtt.broker_for(Air::Meshtastic).is_err(),
            "Meshtastic has no url to dial, and its refusal names both keys"
        );

        // A slice url is held to the table's rules: a TLS scheme is refused
        // with the slice's key named, not the table's.
        let bad = test_config(
            "[mqtt]\nenabled = true\nurl = \"mqtt://ok:1883\"\n\
             [mqtt.meshcore]\nurl = \"mqtts://mc-broker:1884\"\n",
        );
        let err = bad.validate().unwrap_err().to_string();
        assert!(
            err.contains("[mqtt.meshcore] url"),
            "the refusal names the key that was read: {err}"
        );

        // An unknown key under a slice is still refused at parse: the flatten
        // carries `MqttBroker`'s `deny_unknown_fields`, so a typo is a refusal
        // rather than a key the file thinks it wrote.
        let typo = toml::from_str::<Config>(
            "[radio]\nbackend = \"sim\"\n[mqtt]\nenabled = true\n[mqtt.meshcore]\nbogus = 1\n",
        );
        assert!(
            typo.is_err(),
            "a typo under a slice must not deserialize silently"
        );
    }

    /// The CoreScope publisher is opt-in and off by default, and its
    /// topic levels are validated like any other root: a bad region or an
    /// observer id that is not one level is a startup refusal, not a
    /// publisher the broker drops.
    #[test]
    fn corescope_is_off_by_default_and_validates_its_topic_levels() {
        assert!(!MqttCoreScope::default().enabled);
        assert_eq!(MqttCoreScope::default().status_interval_s(), 60);
        assert_eq!(
            MqttCoreScope::default().observer_id("up"),
            "up",
            "an unnamed observer falls back to the radio name, which is stable"
        );
        assert_eq!(
            MqttCoreScope::default().origin("up"),
            "up",
            "and the display name follows the resolved observer id"
        );
        let named = MqttCoreScope {
            enabled: true,
            region: "EWR".into(),
            observer_id: Some("rr-directional".into()),
            origin: Some("rr directional".into()),
            ..Default::default()
        };
        assert_eq!(named.observer_id("up"), "rr-directional");
        assert_eq!(named.origin("up"), "rr directional");
        assert!(
            named
                .client_id_for("up", false)
                .starts_with("rustrepeater-up-corescope-"),
            "the default id carries the corescope suffix and a per-run token"
        );
        assert_ne!(
            named.client_id_for("up", false),
            named.client_id_for("down", false),
            "two radios must not derive the same identifier"
        );

        let good = test_config(
            "[mqtt]\nurl = \"mqtt://127.0.0.1:1883\"\n\
             [mqtt.meshcore.corescope]\nenabled = true\nregion = \"EWR\"\n\
             observer_id = \"rr-directional\"\n",
        );
        assert!(
            good.validate().is_ok(),
            "corescope alone needs no [mqtt] enabled: {:?}",
            good.validate().err()
        );
        for (extra, why) in [
            (
                "[mqtt]\nurl = \"mqtt://127.0.0.1:1883\"\n\
                 [mqtt.meshcore.corescope]\nenabled = true\nregion = \"ewr\"\n",
                "lowercase region",
            ),
            (
                "[mqtt]\nurl = \"mqtt://127.0.0.1:1883\"\n\
                 [mqtt.meshcore.corescope]\nenabled = true\nregion = \"EW\"\n",
                "region too short",
            ),
            (
                "[mqtt]\nurl = \"mqtt://127.0.0.1:1883\"\n\
                 [mqtt.meshcore.corescope]\nenabled = true\nregion = \"EWR/1\"\n",
                "region with a slash",
            ),
            (
                "[mqtt]\nurl = \"mqtt://127.0.0.1:1883\"\n\
                 [mqtt.meshcore.corescope]\nenabled = true\nregion = \"EWR\"\n\
                 observer_id = \"rr/dir\"\n",
                "observer id with a slash",
            ),
            (
                "[mqtt.meshcore.corescope]\nenabled = true\nregion = \"EWR\"\n",
                "no broker url anywhere",
            ),
            (
                "[mqtt]\nurl = \"mqtt://127.0.0.1:1883\"\n\
                 [mqtt.meshcore.corescope]\nenabled = true\nregion = \"EWR\"\n\
                 status_interval_s = 0\n",
                "zero status interval",
            ),
        ] {
            let cfg = test_config(extra);
            let err = cfg.validate().unwrap_err().to_string();
            assert!(
                err.contains("corescope"),
                "{why}: the refusal names the table: {err}"
            );
        }
    }

    /// Slot ownership: in a fabric the identity is assigned by the slot that
    /// carries it. No slot naming it means the advert is dormant, not a file
    /// that refuses to load — the old rule made removing that slot impossible.
    #[test]
    fn an_advert_on_a_fabric_needs_no_slot_name() {
        let mut doc = DOWN.to_string();
        doc.push_str(
            r#"
[mc_advertise]
enabled = true
name = "bench"
key = "/tmp/rr-config-test.key"
"#,
        );
        let cfg = test_config(&doc);
        cfg.validate().unwrap();
    }

    /// An operator upgrading from the version that had a bearer token has
    /// `token = "…"` in their file **right now**, and the daemon will not start
    /// until it is deleted. Serde's field list is technically correct and
    /// practically useless — it never says where the old value goes — so the
    /// loader appends one sentence. Pinned so that note cannot rot: it must name
    /// both spellings, offer the replacement, and stay silent on an unrelated
    /// parse error.
    #[test]
    fn an_old_bearer_token_line_says_how_to_replace_it() {
        let old = r#"
[device]
name = "upgrade"
[radio]
backend = "sim"
[radio.sim]
medium = "m"
[slot]
name = "a"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5
[web]
listen = "127.0.0.1:0"
token = "an-old-bearer-token"
"#;
        let err = toml::from_str::<Config>(old).unwrap_err();
        let hint = upgrade_hint(&err).expect("the removed key earns a hint");
        assert!(
            hint.contains("[web] token") && hint.contains("[web] token_env"),
            "both removed spellings must be named: {hint}"
        );
        assert!(
            hint.contains("admin_password_hash") && hint.contains("rustrepeater passwd"),
            "a hint must name the replacement and the tool that writes it: {hint}"
        );
        // The env spelling is the same accident.
        let env = old.replace(
            "token = \"an-old-bearer-token\"",
            "token_env = \"RR_WEB_TOKEN\"",
        );
        assert_ne!(env, old);
        assert!(upgrade_hint(&toml::from_str::<Config>(&env).unwrap_err()).is_some());
        // And a hint-free failure stays hint-free.
        let unrelated = toml::from_str::<Config>("[radio]\nbackend = 7").unwrap_err();
        assert!(upgrade_hint(&unrelated).is_none());
    }

    /// Every committed config a person is told to copy must parse *and* validate.
    /// These are the docs that get pasted, and a duplicated key inside one of them
    /// is invisible until someone tries to use it — which is exactly how
    /// `config.scan.toml` shipped with a duplicate `dwell_ms` for a while.
    ///
    /// It walks two directories, because the second one is the newer hazard:
    ///   * `crates/rr-daemon/examples/` — the templates and per-shape configs;
    ///   * the repository's `container/` — the two seeds the Dockerfile bakes into
    ///     `/usr/share/rustrepeater`, which `docker compose` runs before the
    ///     operator has seen any of this. A seed that does not parse is worse than
    ///     no seed: the container exits at once. TOML has no hex literals, and the
    ///     first draft of `config.sim.toml` said `sync_word = 0x24B4`.
    #[test]
    fn every_example_config_loads() {
        let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let repo = manifest
            .parent()
            .and_then(|crates| crates.parent())
            .expect("crates/rr-daemon has a repository root");
        let dirs = [manifest.join("examples"), repo.join("container")];
        let mut checked = 0;
        for dir in dirs.iter() {
            let mut entries: Vec<_> = std::fs::read_dir(dir.as_path())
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
                let cfg: Config = toml::from_str(&text)
                    .unwrap_or_else(|e| panic!("{}: parse: {e}", path.display()));
                cfg.validate()
                    .unwrap_or_else(|e| panic!("{}: validate: {e}", path.display()));
                if path.starts_with(&dirs[1]) {
                    assert!(
                        !text.lines().map(str::trim).any(|l| {
                            l.starts_with("psk")
                                || l.starts_with("secret_b64")
                                || l.starts_with("admin_password =")
                                // `*_env` keys name a variable, not a secret;
                                // the value is the name, and printing it is the
                                // point (fact 42's rule for `[mqtt]`).
                                || l.starts_with("token")
                        }),
                        "{}: a container seed must not carry a secret — the image is \
                         redistributable, so the web password comes from the environment and \
                         channel keys from the mounted config",
                        path.display()
                    );
                }
                checked += 1;
            }
        }
        assert!(
            checked >= 6,
            "expected the committed examples and the two container seeds, found {checked}"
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
path = "/tmp/captured.hexl"
"#,
        );
        assert_eq!(cfg.capture.path.as_deref(), Some("/tmp/captured.hexl"));
    }

    #[test]
    fn usb_defaults_to_the_meshtoad_ids_and_no_pin() {
        let cfg = parse("");
        let b = cfg.backend();
        match b {
            rustmesh_radio::Backend::Ch341(m) => {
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
            rustmesh_radio::Backend::Ch341(m) => {
                assert_eq!(m.port.as_deref(), Some("3-2.4"));
                assert_eq!(m.serial.as_deref(), Some("ABC123"));
                assert_eq!(m.bus, None);
            }
            other => panic!("{other:?}"),
        }
        // and through the spec every caller uses
        match cfg.radio_spec().backend {
            rustmesh_radio::Backend::Ch341(m) => assert_eq!(m.port.as_deref(), Some("3-2.4")),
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
en_pins = [12, 13]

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
            rustmesh_radio::Backend::Spi(sp) => {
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
                // The RAK13302's SKY66122 enables ride through to the
                // transport, which drives them high and holds them at open.
                assert_eq!(sp.en_pins, vec![12, 13]);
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
            rustmesh_radio::Backend::Spi(sp) => {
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
            rustmesh_radio::Backend::Ch341(m) => {
                assert!(
                    rustmesh_radio::selector_of(&m).is_open(),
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
    fn symbol_time_is_the_bandwidth_on_air() {
        // `rustmesh_airtime::symbol_us` — the one formula the dwell policy, the
        // CAD planner and the TX path share, so the 16 ms LDRO line means the
        // same thing in all three. SF7/62.5k is 2048 µs there, not the 2064 the
        // integer `bw_khz * 1000` produced: the value 62 programs a 62.5 kHz
        // bandwidth (`fw:src/mesh/MeshRadio.h:166-167`).
        assert_eq!(symbol_us(11, 250), 8192);
        assert_eq!(symbol_us(7, 62), 2048);
        assert_eq!(symbol_us(11, 62), 32_768);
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
            role: None,
            relay: None,
            identities: None,
            identity: None,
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
            role: None,
            relay: None,
            identities: None,
            identity: None,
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
            let m = rustmesh_radio::parse_usb_selector(c).unwrap_or_else(|e| panic!("{c:?}: {e}"));
            let s = rustmesh_radio::selector_of(&m);
            // every form ends up constraining something
            assert!(!s.is_open(), "{c:?} constrains nothing");
        }
        assert!(rustmesh_radio::parse_usb_selector("nonsense").is_err());
        assert!(rustmesh_radio::parse_usb_selector("bus=abc").is_err());
        assert!(rustmesh_radio::parse_usb_selector("mode=3").is_err());
    }

    /// `[web] key_edits` decides whether a channel key may cross a network, so
    /// it is a scope with a wider and a narrower reading — and the failure mode
    /// to prevent is a typo that quietly takes the wider one, not a spelling.
    #[test]
    fn key_edits_is_a_scope_and_a_typo_is_never_the_wider_one() {
        let net = |k: &str| {
            format!(
                "[web]\nlisten = \"0.0.0.0:8080\"\nadmin_password = \"t\"\nkey_edits = \"{k}\"\n"
            )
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
        // And the wider reading is not allowed without a credential: a bind that
        // looks like loopback still gets the password requirement for key writes,
        // because the peer typing a key has to be authenticated by something.
        let cfg: Config = toml::from_str(&format!(
            "{BASE}[web]\nlisten = \"127.0.0.1:8080\"\nkey_edits = \"any\"\n"
        ))
        .unwrap();
        let err = cfg.validate().unwrap_err().to_string();
        assert!(err.contains("key_edits"), "{err}");
        assert!(err.contains("password"), "{err}");
    }

    /// A hostname is not a loopback address: `localhost` resolves to loopback on
    /// this host and could resolve elsewhere on another, so the safe reading is
    /// "not loopback" (the open-API warning fires) rather than the optimistic one.
    #[test]
    fn a_hostname_is_not_treated_as_loopback() {
        let cfg: Config =
            toml::from_str(&format!("{BASE}[web]\nlisten = \"localhost:8080\"\n")).unwrap();
        assert!(!cfg.web.binds_loopback());
        assert!(
            cfg.web.open_api_note().is_some(),
            "a credential-less wide bind says so"
        );
        cfg.validate()
            .expect("auth is optional, so a wide bind warns instead of refusing");
        let cfg: Config =
            toml::from_str(&format!("{BASE}[web]\nlisten = \"[::1]:8080\"\n")).unwrap();
        assert!(
            cfg.web.binds_loopback(),
            "an IPv6 literal loopback is loopback"
        );
    }

    /// The Meshtastic RX keyring: `[channel]`, plus firmware's published default
    /// key, and the rule that decides whether a stranger's frame may be tried
    /// against a key at all.
    ///
    /// This is what makes the public air readable with no configuration: every
    /// frame this bench hears is `ch=08`, which is PSK #1 under the name
    /// `LongFast`, and #1 ships in every firmware binary. What must *not* follow
    /// from that is using an operator's own key as a guess-the-hash oracle, so
    /// the two are separated by `published()`.
    #[test]
    fn the_keyring_arms_the_published_default_key_and_the_configured_one() {
        // No `[channel]` at all: the default key is still armed, marked as what
        // it is (built-in, published, never the egress).
        let bare: Config = toml::from_str(BASE).expect("parses");
        let keys = bare.mt_keyring().expect("nothing to decode");
        assert_eq!(keys.len(), 1, "{keys:?}");
        assert!(keys[0].builtin && keys[0].published());
        assert_eq!(keys[0].index, Some(1));
        assert_eq!(
            keys[0].hash, 0x02,
            "unnamed + #1, from firmware's own bytes"
        );

        // A private `[channel]` first, the built-in after it — and the operator's
        // key is not published, so it is never spent on a hash it does not
        // produce.
        let cfg = parse("[channel]\nname = \"dmb\"\npsk_b64 = \"AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=\"\n");
        let keys = cfg.mt_keyring().expect("a keyring");
        assert_eq!(keys.len(), 2, "{keys:?}");
        assert_eq!(keys[0].name, "dmb");
        assert!(!keys[0].published() && !keys[0].builtin);
        assert!(keys[1].builtin && keys[1].published());

        // Opt out and only the configured row is left: `[relay] default_channel`
        // is the whole switch.
        let off: Config = toml::from_str(&format!(
            "{BASE}[relay]\ndefault_channel = false\n\n[channel]\nname = \"dmb\"\npsk_b64 = \"AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=\"\n"
        ))
        .expect("parses");
        off.validate().expect("validates");
        let keys = off.mt_keyring().expect("a keyring");
        assert_eq!(keys.len(), 1, "{keys:?}");
        assert_eq!(keys[0].name, "dmb");
    }

    /// A `[channel]` that *is* PSK #1 must not get a second, vaguer row beside
    /// it: the operator has said what that key is called here, and labelling a
    /// decoded frame `default #1` when their own name is on the file would be
    /// strictly worse than the truth.
    #[test]
    fn a_configured_default_key_suppresses_the_builtin_row() {
        let cfg = parse("[channel]\nname = \"public\"\npsk_b64 = \"AQ==\"\n");
        let keys = cfg.mt_keyring().expect("a keyring");
        assert_eq!(keys.len(), 1, "{keys:?}");
        assert_eq!(keys[0].name, "public");
        assert_eq!(keys[0].index, Some(1), "a one-byte psk is an index");
        assert!(keys[0].published(), "and a published one at that");
        assert!(
            !keys[0].builtin,
            "this row is the operator's, and the egress"
        );
        // `AQ==` is #1: DEFAULTPSK with the last byte bumped by `index - 1`, so
        // #1 leaves it unchanged and the hash is over *their* name.
        assert_eq!(
            keys[0].psk,
            rustmesh_meshtastic::crypto::DEFAULTPSK.to_vec(),
            "the expanded key is firmware's, unchanged"
        );
        assert_eq!(
            keys[0].hash,
            rustmesh_meshtastic::crypto::channel_hash(b"public", &keys[0].psk)
        );
    }

    /// Both airframes offer firmware's public row beside the file's, not instead
    /// of it: `LongFast` and MeshCore's `Public`, each derived from a published
    /// key, each suppressed only when a file row already *is* that key, and each
    /// leaving a configured row's default alone.
    #[test]
    fn tx_rows_offer_both_public_rows_without_touching_the_file() {
        use rustmesh_meshcore::channel::PUBLIC_CHANNEL_NAME;
        use rustmesh_meshtastic::crypto;

        // No `[channel]`, no `[[mc_channels]]`: the two built-in rows are the
        // only TX rows — and the MeshCore one is the default, because with no row
        // of its own there is nothing else for a MeshCore send to sign with.
        let bare: Config = toml::from_str(BASE).expect("parses");
        let rows = bare.tx_channels();
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert_eq!(rows[0].protocol, "meshtastic");
        assert_eq!(rows[0].name, crypto::DEFAULT_PUBLIC_CHANNEL_NAME);
        assert_eq!(rows[0].hash, Some(0x08));
        assert!(rows[0].key_ok && rows[0].builtin && !rows[0].is_default);
        assert_eq!(rows[1].protocol, "meshcore");
        assert_eq!(rows[1].name, PUBLIC_CHANNEL_NAME);
        assert_eq!(rows[1].hash, Some(0x11), "sha256(secret)[0] of Public");
        assert!(
            rows[1].key_ok && rows[1].builtin && rows[1].is_default,
            "a file with no MeshCore row still has a MeshCore egress"
        );

        // A private file row stays the default on both airs; the built-ins are
        // listed beside them, never above them.
        let cfg = parse(
            "[channel]\nname = \"dmb\"\n\
             psk_b64 = \"AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=\"\n\
             \n[[mc_channels]]\nname = \"lab\"\nsecret_b64 = \"AQIDBAUGBwgJCgsMDQ4PEA==\"\n",
        );
        let rows = cfg.tx_channels();
        let mt: Vec<_> = rows.iter().filter(|r| r.protocol == "meshtastic").collect();
        assert_eq!(mt.len(), 2, "{rows:?}");
        assert!(mt[0].is_default && !mt[0].builtin);
        assert!(mt[1].builtin && !mt[1].is_default);
        assert_eq!(mt[1].hash, Some(0x08));
        let mc: Vec<_> = rows.iter().filter(|r| r.protocol == "meshcore").collect();
        assert_eq!(mc.len(), 2, "{rows:?}");
        assert!(
            mc[0].is_default && !mc[0].builtin,
            "mc_channels[0] keeps the egress: {mc:?}"
        );
        assert!(mc[1].builtin && !mc[1].is_default);
        assert_eq!(mc[1].hash, Some(0x11));

        // A file row that *is* the public channel suppresses the duplicate.
        let public = parse("[channel]\nname = \"LongFast\"\npsk_b64 = \"AQ==\"\n");
        let rows = public.tx_channels();
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert!(!rows[0].builtin && rows[0].is_default);
        assert_eq!(rows[0].hash, Some(0x08), "same channel, operator's label");

        // …and so does a MeshCore row whose secret *is* the published one: the
        // hash is the key alone, so the name cannot make it a different channel.
        let mc_public =
            parse("[[mc_channels]]\nname = \"ours\"\nsecret_b64 = \"izOH6cXN6mrJ5e26oRXNcg==\"\n");
        let rows = mc_public.tx_channels();
        let mc: Vec<_> = rows.iter().filter(|r| r.protocol == "meshcore").collect();
        assert_eq!(mc.len(), 1, "{mc:?}");
        assert_eq!(mc[0].name, "ours", "the operator's label wins");
        assert!(mc[0].is_default && !mc[0].builtin);

        // The switch is `[relay] default_channel`, not a channel write.
        let off: Config =
            toml::from_str(&format!("{BASE}[relay]\ndefault_channel = false\n")).expect("parses");
        assert!(off.tx_channels().is_empty());
    }

    /// The two key shapes firmware itself cannot use — index #0 (plaintext) and
    /// a key longer than 32 bytes — are refused where the key is *used*, so a run
    /// cannot start deaf in silence (fact 30 is that bug class: a run that prints
    /// a happy banner and hears nothing while a peer repeats in plain view).
    ///
    /// `validate` deliberately does not check this: the channel editor renames and
    /// removes rows without carrying a key, and refusing a file whose key is broken
    /// would lock out the only tool that can fix it.
    #[test]
    fn an_unusable_channel_key_refuses_the_run_not_the_file() {
        // #0 = "no encryption": firmware sends plaintext, we do not decode that.
        let zero = parse_err("open", "AA==");
        assert!(
            zero.contains("psk") && zero.contains("encryption"),
            "{zero}"
        );
        // 40 bytes is longer than any key firmware will hold.
        let long = parse_err(
            "bad",
            "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8gISIjJCUmJw==",
        );
        assert!(long.contains("16 or 32"), "{long}");

        // The file itself is still valid — that is what lets the editor write a
        // good key over a bad one.
        for psk in [
            "AA==",
            "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8gISIjJCUmJw==",
        ] {
            let cfg: Config = toml::from_str(&format!(
                "{BASE}[channel]\nname = \"x\"\npsk_b64 = \"{psk}\"\n"
            ))
            .expect("parses");
            cfg.validate()
                .unwrap_or_else(|e| panic!("a bad key must not invalidate the file: {e}"));
        }
    }

    fn parse_err(name: &str, psk: &str) -> String {
        let cfg: Config = toml::from_str(&format!(
            "{BASE}[channel]\nname = \"{name}\"\npsk_b64 = \"{psk}\"\n"
        ))
        .expect("parses");
        cfg.mt_keyring()
            .expect_err("this key cannot be armed")
            .to_string()
    }

    /// A truncated key is *not* refused: firmware pads it, so every peer decrypts
    /// with the padded form and refusing it would make us deaf to a working
    /// channel. What we owe the operator is the sentence, in `note` and in the
    /// banner, because the resulting hash is not the hash of the bytes they typed.
    #[test]
    fn a_truncated_channel_key_is_armed_with_the_padding_said() {
        let cfg = parse("[channel]\nname = \"trunc\"\npsk_b64 = \"AQIDBAU=\"\n");
        let keys = cfg.mt_keyring().expect("a keyring");
        assert_eq!(keys[0].psk.len(), 16, "padded to AES-128, as firmware does");
        assert_eq!(&keys[0].psk[..5], &[1, 2, 3, 4, 5]);
        assert_eq!(keys[0].index, None, "5 bytes is not an index");
        assert!(
            !keys[0].published(),
            "and not a key we may try against strangers' frames"
        );
        assert!(keys[0].note.unwrap().contains("padded"));
    }

    /// `[survey]` absent → defaults, and a partial table keeps the keys it did
    /// not set on theirs: the survey mode is opt-in by run mode, so a file
    /// that never mentions the table must not read as a survey configuration.
    #[test]
    fn survey_defaults_parse() {
        let cfg = parse("");
        assert_eq!(cfg.survey.freqs, Vec::<u32>::new());
        assert_eq!(cfg.survey.band, None);
        assert_eq!(cfg.survey.step_khz, 250);
        assert_eq!(cfg.survey.sfs, vec![7, 9, 11]);
        assert_eq!(cfg.survey.bws, vec![62, 125, 250]);
        assert_eq!(cfg.survey.symbols, 2);
        assert_eq!(cfg.survey.baseline_hz, 920_000_000);
        assert_eq!(cfg.survey.decode_ms, 3_000);

        // A table naming only some keys leaves the rest on their defaults.
        let cfg = parse("[survey]\nfreqs = [915_000_000]\nstep_khz = 100\n");
        assert_eq!(cfg.survey.freqs, vec![915_000_000]);
        assert_eq!(cfg.survey.step_khz, 100);
        assert_eq!(cfg.survey.sfs, vec![7, 9, 11]);
        assert_eq!(cfg.survey.baseline_hz, 920_000_000);

        // Unknown keys are refused like everywhere else in this file.
        let err = toml::from_str::<Config>(&format!("{BASE}\n[survey]\nbogus = 1\n"))
            .expect_err("unknown key");
        assert!(err.to_string().contains("unknown field"), "{err}");
    }

    /// Every bound `validate` enforces, refused with the key named — the
    /// survey table is validated whether or not the run ever enters the mode,
    /// so a typo here is a startup refusal and not a surprise on the day of
    /// the sweep.
    #[test]
    fn survey_validates_bounds() {
        let cases: &[(&str, &str)] = &[
            ("freqs = [100_000_000]", "freqs"),
            ("band = [100_000_000, 200_000_000]", "band"),
            ("baseline_hz = 1_000_000_000", "baseline_hz"),
            ("step_khz = 25", "step_khz"),
            ("step_khz = 501", "step_khz"),
            ("sfs = [13]", "sfs"),
            ("bws = [333]", "bws"),
            ("symbols = 0", "symbols"),
            ("symbols = 17", "symbols"),
            ("decode_ms = 50", "decode_ms"),
            ("decode_ms = 10001", "decode_ms"),
        ];
        for (extra, key) in cases {
            let cfg: Config =
                toml::from_str(&format!("{BASE}[survey]\n{extra}\n")).expect("parses");
            let err = cfg.validate().unwrap_err();
            assert!(err.to_string().contains(key), "{key}: {err}");
        }
        // In-range values are accepted, so the bounds are bounds and not a
        // refusal of the table itself.
        parse("[survey]\nsymbols = 1\ndecode_ms = 100\nstep_khz = 50\nsfs = [5]\nbws = [500]\n");
    }

    /// `band` is a two-entry range, low end first: a one- or three-entry band
    /// is a typo of the bracket list, and a reversed one would sweep a
    /// negative range silently.
    #[test]
    fn survey_band_needs_two_entries() {
        for band in [
            "band = [902_000_000]",
            "band = [902_000_000, 906_000_000, 910_000_000]",
        ] {
            let cfg: Config = toml::from_str(&format!("{BASE}[survey]\n{band}\n")).expect("parses");
            let err = cfg.validate().unwrap_err();
            assert!(err.to_string().contains("two"), "{band}: {err}");
        }
        // Exactly two, low → high, parses and is kept as written.
        let cfg = parse("[survey]\nband = [902_000_000, 928_000_000]\n");
        assert_eq!(cfg.survey.band, Some(vec![902_000_000, 928_000_000]));
        // Reversed is refused rather than swept backwards.
        let cfg: Config = toml::from_str(&format!(
            "{BASE}[survey]\nband = [928_000_000, 902_000_000]\n"
        ))
        .expect("parses");
        let err = cfg.validate().unwrap_err();
        assert!(err.to_string().contains("start_hz"), "{err}");
    }
    /// Gap 11: a transport-scoped flood is relayed only for a scope this node
    /// can resolve — where the wildcard scope counts as resolved, because
    /// `findMatch` maps it to the flood-allowed wildcard region
    /// (`RegionMap.cpp:191`). The default table therefore drops specific
    /// scopes it cannot verify, never the wildcard every stock repeater
    /// relays.
    #[test]
    fn a_transport_flood_is_relayed_only_for_a_known_scope() {
        let mut r = McRelay::default();
        // A plain flood carries no codes: unchanged, exactly as before.
        assert!(r.transport_allowed(None));
        // A specific scope with nothing to resolve it against is dropped.
        assert!(
            !r.transport_allowed(Some([0x1234, 0x5678])),
            "an unresolvable transport code is not forwarded"
        );
        // The wildcard scope (`transport_codes[0] == 0`) is the wildcard
        // region, which ships flood-allowed — refusing it silently broke
        // relay of every currently-scoped client frame.
        assert!(r.transport_allowed(Some([0x0000, 0x0000])));
        assert!(r.transport_allowed(Some([0x0000, 0x1234])));
        // Declare the scope and the same frame becomes relayable.
        r.transport_codes = vec![[0x1234, 0x5678]];
        assert!(r.transport_allowed(Some([0x1234, 0x5678])));
        // `findMatch` matches `transport_codes[0]` alone; code[1] is the
        // sender's return-region hint, so it does not veto the match.
        assert!(r.transport_allowed(Some([0x1234, 0x9999])));
        // A different scope is still refused, so one table entry does not
        // silently admit every region on the mesh.
        assert!(!r.transport_allowed(Some([0x00AB, 0x0000])));
    }
    /// Gap 10's arm/open pair, offline: a `[channel] use_aead = true` row
    /// answers the **AEAD** hash (`^0xAE`), and a frame built under that
    /// channel's own key decrypts — while a frame sealed for another
    /// address does not, because the AAD covers both ends.
    #[test]
    fn an_aead_channel_row_arms_the_aead_hash_and_opens_its_own_frames() {
        use rustmesh_meshtastic::crypto;
        let dir = std::env::temp_dir();
        let _ = dir;
        let cfg = parse(
            r#"
[channel]
name = "dmb"
psk_b64 = "EREREREREREREREREREREQ=="
use_aead = true
"#,
        );
        let keys = cfg.mt_keyring().expect("a keyring");
        let row = keys.iter().find(|k| k.name == "dmb").expect("the row");
        let ctr = crypto::channel_hash(b"dmb", &row.psk);
        assert_eq!(
            row.hash,
            ctr ^ crypto::AEAD_XOR,
            "a use_aead row answers the differentiated hash"
        );
        assert!(row.use_aead);

        // Seal a `Data` for one destination …
        let data = {
            let mut v = vec![0x08, 0x04];
            v.extend_from_slice(&[0x12, 0x03, b's', b'i', b'm']);
            v
        };
        let body =
            crypto::encrypt_channel_aead(&row.psk, 0x11, 0x22, 0x33, &data).expect("16-byte key");
        assert_eq!(
            crypto::decrypt_channel_aead(&row.psk, 0x11, 0x22, 0x33, &body),
            Some(data.clone()),
            "the address the frame was sealed for opens it"
        );
        // … and the *same* frame re-read with another destination must not:
        // the AAD is what makes that difference, and it is the whole reason
        // `to` is in this branch at all.
        assert!(crypto::decrypt_channel_aead(&row.psk, 0x11, 0x99, 0x33, &body).is_none());
    }

    /// The other half: a row that is **not** AEAD keeps the CTR path, so
    /// turning one channel's flag on never changes any other row's bytes.
    #[test]
    fn a_ctr_row_is_unchanged_by_a_neighbours_aead_flag() {
        let cfg = parse(
            r#"
[channel]
name = "dmb"
psk_b64 = "EREREREREREREREREREREQ=="
"#,
        );
        let keys = cfg.mt_keyring().expect("a keyring");
        let row = keys.iter().find(|k| k.name == "dmb").expect("the row");
        assert!(!row.use_aead, "the default is CTR");
        assert_eq!(
            row.hash,
            rustmesh_meshtastic::crypto::channel_hash(b"dmb", &row.psk),
            "no differentiation without the flag"
        );
    }

    /// The inversion in one test: the slot owns the assignment, so deleting the
    /// slot that carried an identity leaves it dormant. The old owner-column
    /// rule refused this exact file (the identity still named the gone slot).
    #[test]
    fn a_slot_owns_its_identities_and_removing_it_is_dormant_not_an_error() {
        let doc = r#"
[radio]
backend = "sim"
[radio.sim]
medium = "identity-slots"

[slot]
name = "longfast"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5
identities = ["nodeinfo"]

[[slots]]
name = "meshcore-us"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5
identities = ["mc_advertise"]

[nodeinfo]
enabled = true
key = "/tmp/rr-id-slot-nodeinfo.key"

[mc_advertise]
enabled = true
name = "bench"
key = "/tmp/rr-id-slot-advert.key"

[position]
enabled = true
lat = 48.85
lon = 2.29
"#;
        let mut cfg: Config = toml::from_str(doc).expect("the slot-owned file parses");
        cfg.validate().expect("explicit slot identities are valid");
        assert_eq!(
            cfg.identity_slot_name("mc_advertise").as_deref(),
            Some("meshcore-us")
        );
        assert_eq!(
            cfg.identity_slot_name("nodeinfo").as_deref(),
            Some("longfast")
        );

        // Remove the MeshCore slot, as the slot editor now allows. The advert
        // definition stays in the file; it just has no carrier.
        cfg.slots.clear();
        cfg.validate()
            .expect("a removed slot must not make the identity invalid");
        assert_eq!(cfg.identity_slot_name("mc_advertise"), None);
        assert_eq!(
            cfg.identity_slot_name("nodeinfo").as_deref(),
            Some("longfast")
        );
    }

    #[test]
    fn one_identity_kind_cannot_be_carried_by_two_slots() {
        let doc = r#"
[radio]
backend = "sim"
[radio.sim]
medium = "identity-duplicate"

[slot]
name = "mc-a"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5
identities = ["mc_advertise"]

[[slots]]
name = "mc-b"
protocol = "meshcore"
freq_hz = 915075000
bw_khz = 62
sf = 7
cr = 5
identities = ["mc_advertise"]
"#;
        let err = toml::from_str::<Config>(doc)
            .unwrap()
            .validate()
            .map(|_| ())
            .unwrap_err()
            .to_string();
        assert!(err.contains("leaves from one slot"), "{err}");
    }

    /// A slot carries ONE identity entity (2026-12-14, the operator's decision):
    /// egress resolves by kind, so two entities of one kind on one slot would
    /// share an egress ambiguously, and the single-select editor cannot show
    /// them. The refusal names both and says where the fix is.
    #[test]
    fn a_slot_carrying_two_identities_is_refused_by_name() {
        let doc = r#"
[radio]
backend = "sim"
[radio.sim]
medium = "identity-two"

[slot]
name = "longfast"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5
identities = ["nodeinfo", "position"]

[nodeinfo]
enabled = true
key = "/tmp/rr-id-two-nodeinfo.key"

[position]
enabled = true
lat = 48.85
lon = 2.29
"#;
        let err = toml::from_str::<Config>(doc)
            .unwrap()
            .validate()
            .map(|_| ())
            .unwrap_err()
            .to_string();
        assert!(err.contains("carries 2 identities"), "{err}");
        assert!(
            err.contains("nodeinfo") && err.contains("position"),
            "{err}"
        );
    }

    /// The operator's failure (2026-12-13 night): a saved slot draft still named
    /// an identity that had since been removed on /identities, and the refusal
    /// said only that the id was unknown. It now says what happened and where to
    /// fix it — the draft is not the file, so the daemon cannot drop the id
    /// silently, but it must not leave the operator guessing either.
    #[test]
    fn a_removed_identity_refusal_names_the_fix() {
        let doc = r#"
[radio]
backend = "sim"
[radio.sim]
medium = "identity-gone"

[slot]
name = "longfast"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5
identities = ["nodeinfo-1"]

[nodeinfo]
enabled = true
key = "/tmp/rr-id-gone-nodeinfo.key"
"#;
        let err = toml::from_str::<Config>(doc)
            .unwrap()
            .validate()
            .map(|_| ())
            .unwrap_err()
            .to_string();
        assert!(err.contains("not a known identity entity"), "{err}");
        assert!(err.contains("removed or renamed"), "{err}");
        assert!(err.contains("/identities"), "{err}");
    }

    /// The `not_armed` refusal names the dormant row (operator report,
    /// 2026-12-20): the legacy table off, a declared row enabled, and the slot
    /// still naming the legacy kind — so the row is enabled but no slot
    /// carries it, and "enable [mc_advertise] and restart" would be advice to
    /// do the one thing the file has already done.
    #[test]
    fn a_dormant_identity_is_named_by_its_id() {
        let doc = r#"
[radio]
backend = "sim"
[radio.sim]
medium = "identity-dormant"

[slot]
name = "meshcore-us"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5
identities = ["mc_advertise"]

[[identities]]
id = "mc_advertise-2"
kind = "mc_advertise"
enabled = true
name = "second bench"

[[identities]]
id = "mc_advertise-3"
kind = "mc_advertise"
enabled = false
name = "off bench"
"#;
        let cfg: Config = toml::from_str(doc).expect("parses");
        cfg.validate()
            .expect("a bare kind is a valid reference even with the table off");
        assert_eq!(
            cfg.dormant_identity("mc_advertise").as_deref(),
            Some("mc_advertise-2"),
            "the enabled row no slot carries is the dormant one; the off row is not"
        );

        // Assigning the row arms it: the slot's list now names a real entity.
        let assigned_doc = doc.replace(
            "identities = [\"mc_advertise\"]",
            "identities = [\"mc_advertise-2\"]",
        );
        let assigned: Config = toml::from_str(&assigned_doc).expect("parses");
        assigned.validate().expect("validates");
        assert_eq!(assigned.dormant_identity("mc_advertise"), None);

        // Every row off: "off" and "dormant" are different states, and the
        // off one needs "enable", never "assign".
        let all_off = doc.replace("enabled = true", "enabled = false");
        let cfg: Config = toml::from_str(&all_off).expect("parses");
        assert_eq!(cfg.dormant_identity("mc_advertise"), None);

        // A legacy file (no slot-owning list anywhere) with the table on: the
        // protocol fallback carries it, so it is armed, not dormant.
        let legacy = r#"
[radio]
backend = "sim"
[radio.sim]
medium = "identity-dormant-legacy"

[slot]
name = "meshcore-us"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5

[mc_advertise]
enabled = true
name = "bench"
"#;
        let cfg: Config = toml::from_str(legacy).expect("parses");
        cfg.validate().expect("validates");
        assert_eq!(cfg.dormant_identity("mc_advertise"), None);
    }

    /// A declared row is **additive**: while the legacy table is on, it stays the
    /// primary, because "first entity of a kind" is the node this radio originates
    /// as (`run.my_id` is that key's node number) and the one
    /// `[mc_relay] path_hash = "auto"` stamps repeats with. Adding a second
    /// identity must not renumber the first one on air, nor move the stamp to a
    /// key file created a second ago.
    #[test]
    fn a_new_identity_does_not_displace_the_one_the_run_originates_as() {
        let doc = r#"
[radio]
backend = "sim"
[radio.sim]
medium = "identity-primary"

[slot]
name = "longfast"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5

[[slots]]
name = "meshcore-us"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5

[mc_advertise]
enabled = true
name = "bench"

[nodeinfo]
enabled = true
long_name = "bench"
short_name = "BCH"

[[identities]]
id = "extra-mt"
kind = "nodeinfo"
long_name = "second"

[[identities]]
id = "extra-mc"
kind = "mc_advertise"
name = "second"
"#;
        let cfg = toml::from_str::<Config>(doc).unwrap();
        cfg.validate().expect("both identities are armed");
        assert_eq!(
            cfg.first_identity_entity("nodeinfo").unwrap().id,
            "nodeinfo",
            "the file's original nodeinfo stays primary"
        );
        assert_eq!(
            cfg.first_identity_entity("mc_advertise").unwrap().id,
            "mc_advertise",
            "the file's original advert stays the stamp's source"
        );
        assert_eq!(
            cfg.identity_entities()
                .iter()
                .map(|e| e.id.as_str())
                .collect::<Vec<_>>(),
            ["mc_advertise", "nodeinfo", "extra-mt", "extra-mc"],
            "every entity, the legacy ones first"
        );

        // Turning the legacy tables off is the migration: the declared rows then
        // carry the run, and `path_hash = "auto"` follows them.
        let mut migrated = cfg.clone();
        migrated.nodeinfo.enabled = false;
        migrated.mc_advertise.enabled = false;
        assert_eq!(
            migrated.first_identity_entity("nodeinfo").unwrap().id,
            "extra-mt"
        );
        assert_eq!(
            migrated.first_identity_entity("mc_advertise").unwrap().id,
            "extra-mc"
        );
        assert!(
            migrated.mc_advert_armed(),
            "the declared advert arms the stamp on its own"
        );
    }

    /// An operator's file names files. `[state] path` and `[capture] path` are
    /// the two that live on disk, and a config meant to be copied between
    /// machines has to be able to say "my home directory" without naming a
    /// person's — so `~` expands, once, at load, for both of them and for
    /// nothing else. Absolute and relative paths are left exactly as written.
    #[test]
    fn a_written_path_may_say_home_and_a_written_absolute_path_is_left_alone() {
        let home = std::env::var("HOME").expect("HOME is set where the tests run");
        let mut cfg = parse(
            r#"
[state]
path = "~/.local/state/rustrepeater/run.json"
[capture]
path = "~/.local/state/rustrepeater/air.hexl"
"#,
        );
        expand_written_paths(&mut cfg);
        assert_eq!(
            cfg.state.path.as_deref(),
            Some(format!("{home}/.local/state/rustrepeater/run.json").as_str()),
            "the state path resolves against this user's home, not a literal `~`"
        );
        assert_eq!(
            cfg.capture.path.as_deref(),
            Some(format!("{home}/.local/state/rustrepeater/air.hexl").as_str()),
            "and so does the capture file: a `~` directory in the working \
             directory would be a silent surprise"
        );

        // Idempotent, because `per_radio()` derives configs from an already
        // loaded one and a second pass must not rewrite anything.
        let once = (cfg.state.path.clone(), cfg.capture.path.clone());
        expand_written_paths(&mut cfg);
        assert_eq!(
            (cfg.state.path.clone(), cfg.capture.path),
            once,
            "expanding an expanded path is a no-op"
        );

        let mut other = parse(
            r#"
[state]
path = "/var/lib/rustrepeater/state.json"
[capture]
path = "air.hexl"
"#,
        );
        expand_written_paths(&mut other);
        assert_eq!(
            other.state.path.as_deref(),
            Some("/var/lib/rustrepeater/state.json"),
            "an absolute path is the operator's, not ours to rewrite"
        );
        assert_eq!(other.capture.path.as_deref(), Some("air.hexl"));
    }
}
