//! The MQTT publisher: a second reader of [`Shared`], beside the HTTP API.
//!
//! Three rules, all of them ones this project already lives by.
//!
//! **The scan loop owns the radio.** This thread never touches it, and it is not
//! handed frames by the loop either: it *polls* the same rings `rmesh ctl` and
//! the dashboard read — the snoop ring for RX, the event ring for TX, the
//! counters, the identity view. That is what makes a broker that is down, slow or
//! firewalled harmless to the air: the worst it can do is fall behind, and falling
//! behind means the bounded ring wraps, which this publisher reports on the bus as
//! a `gap` row rather than passing off as an idle minute.
//!
//! It polls instead of taking a broadcast receiver for a second, blunter reason:
//! [`Shared::attach_live`] and [`Shared::attach_snoop_live`] are one-owner cells
//! already claimed by `web::start`, and a daemon with no `[web] listen` has no
//! fan-out to attach to at all. Polling means the publisher works with or without
//! the API, which is the shape the compose file uses.
//!
//! **Secrets never go on the bus.** `[mqtt]` holds one secret (`password`, or the
//! variable named by `password_env`) and it goes into the CONNECT packet and
//! nowhere else — never a topic, a payload, a log line or an error string. A URL
//! that carries credentials is refused at parse time for the same reason
//! ([`crate::config::Mqtt::broker`]). Decoded message text is published only when
//! `[mqtt] plaintext = true`: the snoop ring keeps plaintext because it is a
//! loopback view of a radio whose whole job is hearing other people's traffic, and
//! a broker that anything can subscribe to `#` on is a different trust domain.
//!
//! **A retained status is a promise about this process.** The online record goes
//! out retained after CONNACK and is refreshed on a timer, the offline record goes
//! out before a clean DISCONNECT, and the broker's Last Will covers everything
//! else — so a subscriber that connects *after* we are gone still learns the truth
//! instead of holding a stale `online`. That is the only reason the retained flag
//! is worth having.
//!
//! In a `[[radios]]` fabric every radio runs its own publisher, with the radio name
//! in its topics and a distinct client id ([`Mqtt::root_for`],
//! [`Mqtt::client_id_for`]): MQTT-3.1.4-2 makes two connections that share an
//! identifier disconnect each other in a loop, and one retained `status` topic for
//! two radios would have each one's `offline` erase the other's `online`.
//!
//! **The bus is per airframe: one `[mqtt]` table, two sessions, two trees.**
//! Meshtastic's slice follows firmware's own contract — a binary
//! `ServiceEnvelope` protobuf per heard frame on `<root>/2/e/<channel>/!<gateway>`,
//! the only shape a stock Meshtastic client, `meshmonitor` or `mesh_web_client`
//! subscribes to — with the same `encryption_enabled` rule the app labels "Send
//! encrypted packets to MQTT": as-heard ciphertext, or the opened payload and
//! *nothing* when we could not open it. MeshCore's slice has **no firmware shape
//! to follow** (the reference tree ships no MQTT at all), so its rows are this
//! project's own JSON: what `mosquitto_sub` reads, and the only place MeshCore
//! frames ever exist. `status`, `tx`, `metrics` and the gap row stay ours on both
//! trees: they describe *this daemon*, and no firmware consumer has a schema for
//! them.

use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::io::{BufReader, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde_json::json;

use crate::config::{Air, BusFormat, Config, Mqtt, MqttAddr};
use crate::engine::Stop;
use crate::mqtt_proto::{self as proto, Packet, Publish};
use crate::server::{BusView, Shared, SnoopEntry, SnoopFilter};
use crate::state::unix_now;
use rustmesh_meshtastic::envelope::{self, AirPayload, Heard};

impl Air {
    /// The bus view's airframe key for this session's airframe.
    pub fn as_bus_air(&self) -> crate::server::BusAir {
        match self {
            Air::Meshtastic => crate::server::BusAir::Meshtastic,
            Air::Meshcore => crate::server::BusAir::Meshcore,
        }
    }
}

/// How long a socket read may block before the loop returns to its own work. The
/// publisher only ever *drains* inbound packets, so a short timeout costs nothing.
const READ_TIMEOUT: Duration = Duration::from_millis(250);

/// How long to wait for a CONNACK: longer than a drain, because a broker on a slow
/// link is normal and a *refusal* is answered immediately.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Reconnect backoff. Follow a broker restart closely; stop hammering one that has
/// been gone for an hour.
const BACKOFF_START: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(120);

/// Unacknowledged QoS 1 publishes before the loop stops queueing and drains. A
/// broker that accepts bytes and never answers PUBACK is not a licence to grow RAM.
const MAX_INFLIGHT: usize = 100;

/// How many Meshtastic packet identities `(from, id)` one session remembers as
/// already offered to the firmware uplink. Firmware's gateway publishes a packet
/// **once per id**, however many copies it hears; the history is bounded so a
/// busy air cannot grow it without limit, and 8192 ids is minutes of the busiest
/// air this daemon has seen.
const UPLINK_DEDUP_CAP: usize = 8192;

/// The loop's cadence, and the granularity of a backoff sleep — so a
/// `ctl shutdown` that lands mid-backoff is served in a fifth of a second.
const TICK: Duration = Duration::from_millis(200);

/// How long the exit path waits for a publisher to say goodbye (see
/// [`Publisher::finish`]).
///
/// Bounded by what the thread can take while it is still making progress: it
/// notices the stop within one [`TICK`], and the goodbye is a publish against a
/// socket whose reads time out at [`READ_TIMEOUT`]. A broker that stalls *two*
/// publishes (the outstanding `status` refresh, then the offline record) will
/// outlast this and the wait reports it — which is the honest answer, because at
/// that point the broker, not the daemon, is what a subscriber is going to hear
/// about. The normal case, a broker on loopback, costs one round trip.
pub const GOODBYE_GRACE: Duration = Duration::from_millis(2800);

/// Most rows taken off each ring per poll. The rings are bounded (`SNOOP_CAP`,
/// `LOG_CAP`), so this is a fairness bound on one write burst, not a memory guard.
const PAGE: usize = 256;

/// The event kinds that mean "this radio put something on the air", and so the
/// only ones the `tx` topic carries.
///
/// The four here are exactly the kinds the engine hands to [`Shared::push_tx`]
/// after a burst: `tx` for any frame that went out (a relay, a companion
/// `ctl send`), `mc-adv`/`nodeinfo`/`position` for the three scheduled
/// broadcasts a run may arm. Failures are excluded (`tx-err`, `tx-refused`,
/// `mc-adv-err`, `nodeinfo-err`, `position-err`): a feed that counted them as
/// transmits would claim traffic
/// that never left the chip, which is the reason fact 32's `TxReport` exists.
///
/// The two easiest to get wrong are `tx-mt` and `tx-mc`, and the first version of
/// this list had both in it — with a test asserting it, which is the failure mode
/// this repository has been bitten by before (fact 27: a test written against the
/// bug). They are not receipts. They are the engine's *decision* lines, `emit()`ed
/// into the same ring: `relay queued slot=…`, `mc fwd ADVERT -> slot …`, and —
/// which settles it — `mc fwd skip: …` and `bridge drop -> slot … (duty budget
/// …)`. Subscribing to `{root}/tx` and counting messages would have counted a
/// transmit for every frame we chose **not** to send. The dashboard's air row
/// applies the same rule (`isTx` in `ui/src/components/AirActivity.tsx`), so the
/// page and the bus answer "what left this radio" with one list.
const ON_AIR_KINDS: &[&str] = &["tx", "mc-adv", "nodeinfo", "position"];

/// Whether an event kind is an on-air receipt. A function, so the feed's filter
/// and the test that pins it share one definition.
fn is_on_air(kind: &str) -> bool {
    ON_AIR_KINDS.contains(&kind)
}

/// Start the publisher when `[mqtt] enabled` names a broker.
///
/// The bus is **per airframe** (AGENTS: one `[mqtt]` table, two publisher
/// sessions, two topic trees), so this starts one session per airframe the
/// plan actually scans — Meshtastic on firmware's `msh/` contract, MeshCore on
/// this project's JSON rows — and pushes one bus row per airframe into
/// `Shared`. An air the plan has no slot for answers a row saying so instead of
/// connecting for nothing.
///
/// Whether this run is one of N publishers on that broker comes from
/// [`Config::fabric`], not from a parameter. The first version asked the scan
/// loop (`run.link.is_some()`, the bridge handle), and a fabric with
/// `[bridge] enabled = false` answered *no*: both radios then connected with the
/// same client id and the broker closed both connections the instant the second
/// one arrived (MQTT-3.1.4-2), which looks like a broken publisher and is not.
///
/// The broker address and the password are resolved **per airframe**, here, on
/// the calling thread: an airframe whose slice names its own `[mqtt.<air>] url`
/// dials that broker with that slice's credential, and the rest inherit
/// `[mqtt]`'s. A malformed broker url is a startup message the operator sees
/// rather than a publisher thread that silently never connects — and it is a
/// refusal for **that airframe's row**, not for both: the other session still
/// starts, because one protocol's broken broker is not the other protocol's
/// silence. The password is a config field, not an env requirement (operator
/// instruction, 2026-12-20): a `password_env` whose variable is unset falls
/// through to the chain's stored password and says so once, and with neither the
/// session simply carries no credential — it starts and connects without one,
/// and a broker that needs a password says so on the bus row.
///
/// Returns `Ok(None)` when `[mqtt]` is off, or when every air this plan scans
/// was refused (each refusal is its own row): both rows are still pushed in the
/// off case (the three kinds of "no bus" are different sentences an operator can
/// act on), and there is nothing to finish either way.
pub fn start(cfg: &Config, shared: Arc<Shared>, stop: Stop) -> Result<Option<Publisher>> {
    if !cfg.mqtt.on() {
        // Still rows, because "the bus shows nothing" has three different causes
        // and the page has to say which. `enabled = false` and `enabled = true`
        // with no URL are different sentences an operator can act on.
        for air in Air::ALL {
            shared.set_bus(
                air.as_bus_air(),
                bus_view_off(&cfg.mqtt, cfg, cfg.fabric, air),
            );
        }
        // The CoreScope publisher is gated on its own `enabled`, not on
        // `[mqtt] enabled`: a run may want only the `meshcoretomqtt` feed.
        // It is still one handle the exit path waits on, so it joins the
        // same `Publisher` shape rather than a second one.
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let mut handles = Vec::new();
        if let Some(handle) = try_spawn_corescope(cfg, &shared, &stop, done_tx) {
            handles.push(handle);
        }
        return Ok((!handles.is_empty()).then_some(Publisher {
            radio: cfg.radio.name.clone(),
            done: done_rx,
            handles,
            sessions: 1,
        }));
    }

    // One entry per session that could resolve a broker and a credential: the
    // session itself, the address its thread dials (this airframe's own when
    // the file names one), and the password that thread carries.
    let mut sessions: Vec<(Session, MqttAddr, Option<String>)> = Vec::new();
    for air in Air::ALL {
        // A session only for an air this plan actually scans: an air with no
        // slot has no hearings to publish, and a second connection to the same
        // broker for nothing is a second thing that can fail.
        let present = match air {
            Air::Meshtastic => cfg.mqtt.has_meshtastic(cfg),
            Air::Meshcore => cfg.mqtt.has_meshcore(cfg),
        };
        if !present {
            shared.set_bus(
                air.as_bus_air(),
                BusView::off(&format!(
                    "No {} slot is configured, so this protocol publishes nothing",
                    match air {
                        Air::Meshtastic => "Meshtastic",
                        Air::Meshcore => "MeshCore",
                    }
                )),
            );
            continue;
        }
        let broker = match cfg.mqtt.broker_for(air) {
            Ok(b) => b,
            Err(e) => {
                // The message names the key that was read — `[mqtt] url` or
                // `[mqtt.<air>] url` — because with per-airframe brokers the
                // first question is which of the two is malformed.
                shared.set_bus(
                    air.as_bus_air(),
                    bus_view_off(&cfg.mqtt, cfg, cfg.fabric, air).with_error(&e.to_string()),
                );
                eprintln!("mqtt[{}]: {e:#}", air.as_str());
                continue;
            }
        };
        let password = match cfg.mqtt.resolve_password_for(air) {
            Ok(p) => p,
            Err(e) => {
                // The message names the variable, never its value, which is why
                // it is safe to put on a status surface at all.
                shared.set_bus(
                    air.as_bus_air(),
                    bus_view_off(&cfg.mqtt, cfg, cfg.fabric, air).with_error(&e.to_string()),
                );
                eprintln!("mqtt[{}]: {e:#}", air.as_str());
                continue;
            }
        };
        // The named variable was not here and a stored password is what the run
        // will carry for this airframe: say so once, plainly. The operator who
        // typed a password on the config screen next to a variable nobody
        // exported deserves to see which credential the run actually uses — and
        // the precedence (env wins when set) means the file's keys can quietly
        // disagree about it.
        if let (Some(name), Some(_)) = (cfg.mqtt.password_env_for(air), password.as_deref()) {
            if std::env::var_os(name).is_none() {
                eprintln!(
                    "mqtt[{}]: password_env {name:?} is not in the environment — using the \
                     file's stored {} password; export {name} to switch back",
                    air.as_str(),
                    cfg.mqtt.credential_label(air)
                );
            }
        }
        let mut ses = Session::new(SessionArgs {
            mqtt: &cfg.mqtt,
            cfg,
            shared: shared.clone(),
            radio: &cfg.radio.name,
            shared_bus: cfg.fabric,
            broker: format!("{}:{}", broker.host, broker.port),
            stop: stop.clone(),
            // Resolved from the whole config, because the fallback chain is
            // `[mqtt.meshtastic] gateway_id` → `[device] node_id` → the node
            // number an existing `[nodeinfo]` key implies, and a publisher thread
            // must never be the thing that creates a private key in order to have
            // an identity to name itself with.
            gateway: cfg.mqtt.gateway_id(cfg),
            air,
        })?;
        // A firmware-shaped uplink with no gateway node id publishes nothing on
        // `2/e/`, and that has to be a sentence the operator reads now rather
        // than a broker that looks idle. Inventing an id is worse: every app on
        // that broker would then list a node that does not exist and cannot be
        // reached.
        if ses.format == BusFormat::Firmware && ses.gateway.is_none() {
            let note = "The Meshtastic MQTT session uses <root>/2/e/<channel>/!<gateway>, but this run has no gateway node id. Set [mqtt.meshtastic] gateway_id, [device] node_id, or an existing [nodeinfo] key. Status, transmit and metrics messages still publish";
            ses.note = Some(note.to_string());
            eprintln!(
                "mqtt[{}] mqtt: firmware shape and no gateway node id — this run \
                 publishes its status, its transmits and its counters, and no heard frames. \
                 Set [mqtt.meshtastic] gateway_id or [device] node_id.",
                air.as_str()
            );
            ses.shared
                .set_bus(air.as_bus_air(), ses.bus_view(false, Some(note)));
        } else {
            ses.shared
                .set_bus(air.as_bus_air(), ses.bus_view(false, None));
        }
        sessions.push((ses, broker, password));
    }

    // One line per session, same words the old single-session banner used —
    // with each session's **own** broker, because two airframes may now dial
    // two different hosts.
    for (ses, _, _) in &sessions {
        let metrics = if ses.cfg.metrics_interval_s > 0 {
            format!(", {}/metrics", ses.root)
        } else {
            String::new()
        };
        let frames = match (&ses.gateway, ses.format) {
            // One topic per heard channel, this node's id as the last level:
            // that is the level a Meshtastic consumer filters on.
            (Some(gw), BusFormat::Firmware) => {
                format!("{}/2/e/<channel>/{gw} as binary ServiceEnvelope", ses.root)
            }
            (None, BusFormat::Firmware) => "no heard frames (no gateway node id)".to_string(),
            (_, BusFormat::Json) => format!("{}/rx", ses.root),
        };
        let clear = match (ses.format, ses.cfg.meshtastic.encryption) {
            (BusFormat::Firmware, true) => "as heard — every frame this daemon decoded goes up \
                                            as the ciphertext it arrived with; one it could not \
                                            open publishes nothing, as firmware does"
                .to_string(),
            (BusFormat::Firmware, false) => {
                "decoded payload only — a frame this daemon cannot open publishes nothing"
                    .to_string()
            }
            (BusFormat::Json, _) if cfg.mqtt.plaintext => {
                "plaintext ON — decoded message text goes on the bus".to_string()
            }
            (BusFormat::Json, _) => "plaintext off (decoded text stays in the daemon)".to_string(),
        };
        println!(
            "mqtt[{}]: publishing to {} as {client:?} — {frames}, {root}/status \
             (retained), {root}/tx{metrics} · qos {qos} · {clear}",
            ses.air.as_str(),
            ses.broker,
            client = ses.client_id,
            frames = frames,
            root = ses.root,
            metrics = metrics,
            qos = ses.cfg.qos,
            clear = clear,
        );
    }

    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let mut handles = Vec::with_capacity(sessions.len() + 1);
    for (ses, broker, password) in sessions {
        let done_tx = done_tx.clone();
        let air = ses.air.as_str().to_string();
        handles.push(
            std::thread::Builder::new()
                .name(format!("rr-mqtt-{air}"))
                .spawn(move || {
                    run(ses, broker, password);
                    // The exit path is waiting on this. Sending is the last thing
                    // the thread does, so "the goodbye is written" and "the thread
                    // is gone" are the same event for whoever is trying to leave.
                    let _ = done_tx.send(());
                })
                .with_context(|| format!("spawning the MQTT publisher thread ({air})"))?,
        );
    }
    // The CoreScope session rides the same handle set: `Publisher::finish`
    // waits for every thread, and a second publisher that outlives the exit
    // path would publish into a process that has already said goodbye.
    if let Some(handle) = try_spawn_corescope(cfg, &shared, &stop, done_tx) {
        handles.push(handle);
    }
    // Every air this plan scans was refused above and no CoreScope session
    // spawned: each refusal is its own row, and there is no goodbye owed on
    // a connection that was never made.
    let sessions = handles.len();
    Ok((sessions > 0).then_some(Publisher {
        radio: cfg.radio.name.clone(),
        done: done_rx,
        handles,
        sessions,
    }))
}

/// Spawn the CoreScope session, if the file arms it and a MeshCore broker
/// resolves. A failure here is a line on stderr, not a refusal of the main
/// sessions: one protocol's broken broker is not the other protocol's
/// silence, and the `meshcoretomqtt` feed is a second reader, not the bus.
///
/// Returns the thread handle, or `None` when nothing was spawned. The
/// caller owns `done_tx`'s original; the spawned thread clones it, so
/// `Publisher::finish` counts this session exactly like a main one.
fn try_spawn_corescope(
    cfg: &Config,
    shared: &Arc<Shared>,
    stop: &Stop,
    done_tx: std::sync::mpsc::Sender<()>,
) -> Option<std::thread::JoinHandle<()>> {
    let cs = &cfg.mqtt.meshcore.corescope;
    if !cs.enabled {
        return None;
    }
    if !cfg.mqtt.has_meshcore(cfg) {
        eprintln!("corescope: no MeshCore slot is configured — the CoreScope publisher stays off");
        return None;
    }
    let broker = match cfg.mqtt.broker_for(Air::Meshcore) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("corescope: {e:#}");
            return None;
        }
    };
    let password = match cfg.mqtt.resolve_password_for(Air::Meshcore) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("corescope: {e:#}");
            return None;
        }
    };
    let radio = if cfg.radio.name.trim().is_empty() {
        shared.radio.clone()
    } else {
        cfg.radio.name.clone()
    };
    let ses = match corescope_session(cfg, shared.clone(), stop.clone(), &radio, &broker) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("corescope: {e:#}");
            return None;
        }
    };
    println!(
        "corescope: publishing to {} as {client:?} — {root}/packet, {root}/status \
         (non-retained, every {interval} s) · qos {qos} · raw frames as heard",
        ses.broker,
        client = ses.client_id,
        root = ses.root,
        interval = ses.status_interval_s,
        qos = ses.qos.as_u8(),
    );
    std::thread::Builder::new()
        .name("rr-mqtt-corescope".to_string())
        .spawn(move || {
            run_corescope(ses, broker, password);
            let _ = done_tx.send(());
        })
        .ok()
}

/// The row one airframe's run answers when it is not publishing.
///
/// Three causes, three sentences, because an operator debugging "the bus shows
/// nothing" needs the difference: `[mqtt] enabled = false`, `[mqtt] enabled`
/// with no broker url this airframe can reach (neither `[mqtt] url` nor its own
/// — which `Config::validate` refuses, so this is a hand-built config in a
/// test), and a run that never had the table at all.
///
/// An enabled table also states what it states — broker, identity, topic root,
/// QoS, the plaintext rule — through the same `broker_for()`/`client_id_for()`/
/// `root_for()` calls [`Session::new`] makes, so the row a refused start leaves
/// behind cannot disagree with the row that run would have published. A run
/// refused at `password_env` answers `configured: true`, and a page reading that
/// next to an empty broker prints "no broker was resolved" about a file that
/// names one: the contradiction is in the row, not in the page. A URL that names
/// no host we can use still answers no broker, because there is none.
///
/// The broker is resolved **per airframe**: a slice's own url when the file
/// names one, the table's otherwise — so the row this leaves behind names the
/// broker *this* airframe would have dialled, which is the only one of the two
/// an operator debugging one protocol needs.
///
/// `connected` and `since_epoch` stay `false`/absent for one reason — no
/// publisher thread was ever here to observe a CONNACK.
pub(crate) fn bus_view_off(mqtt: &Mqtt, cfg: &Config, fabric: bool, air: Air) -> BusView {
    if !mqtt.enabled {
        return BusView::off("No [mqtt] table, or [mqtt] is disabled");
    }
    if mqtt.url_for(air).is_none() {
        return BusView::off(&format!(
            "[mqtt] is enabled, but {} has no broker URL: set [mqtt] url or [mqtt.{}] url",
            match air {
                Air::Meshtastic => "Meshtastic",
                Air::Meshcore => "MeshCore",
            },
            air.as_str()
        ));
    }
    BusView {
        broker: mqtt
            .broker_for(air)
            .ok()
            .map(|b| format!("{}:{}", b.host, b.port)),
        client_id: Some(mqtt.client_id_for(&cfg.radio.name, fabric, air)),
        topic_root: Some(mqtt.root_for(&cfg.radio.name, fabric, air, cfg)),
        qos: mqtt.qos_for(air),
        // Same rule as `Session::bus_view`: the switch only ever answers for the
        // JSON-rows session, because the firmware envelope has no field for it.
        plaintext: mqtt.plaintext && air == Air::Meshcore,
        // Both are the table's own words, so an enabled-but-refused start still
        // says what shape it wanted. `gateway` is absent here because the fallback
        // chain reaches into `[device]` and `[nodeinfo]`, which this function
        // cannot see: a row that named no broker *and* no gateway would read as a
        // file that configured neither.
        format: Some(air.format().as_str().to_string()),
        encryption: match air {
            Air::Meshtastic => Some(mqtt.meshtastic.encryption),
            Air::Meshcore => None,
        },
        ..BusView::off("MQTT publishing is not active")
    }
}

/// A running publisher, and the only way to make leaving the process and saying
/// goodbye on the bus happen in the right order.
///
/// The scan loop is the one that stops: `rmesh ctl shutdown` parks the request,
/// the loop leaves at the top of its next iteration, flushes state and returns,
/// and the process is gone. The publisher needs a tick or two to notice the same
/// flag — and a goodbye it never got to write means the broker publishes the Last
/// Will over the run, so a *clean* stop is retained as `connection-lost`. That is
/// not a cosmetic problem: fact 40 is precisely that the retained record is the
/// only offline evidence a subscriber has. So the exit path holds this and waits.
pub struct Publisher {
    radio: String,
    /// One `()` per spawned session thread, all sent on the same channel: the
    /// goodbye is the last act of every session, and the exit path waits for all
    /// of them before the process leaves.
    done: std::sync::mpsc::Receiver<()>,
    /// Kept alive to the end: a detached handle would still join eventually,
    /// but an explicit join reports a session that died without its goodbye.
    #[allow(dead_code)]
    handles: Vec<std::thread::JoinHandle<()>>,
    /// How many sessions were spawned, so `finish` knows how many goodbyes to
    /// wait for.
    sessions: usize,
}

impl Publisher {
    /// Wait up to `grace` for every publisher session to leave the connection.
    /// Returns whether they all made it: `false` means the broker's Will is what
    /// subscribers will read about this run, which is said out loud rather than
    /// left to be discovered later.
    pub fn finish(self, grace: Duration) -> bool {
        let mut ok = true;
        for _ in 0..self.sessions {
            match self.done.recv_timeout(grace) {
                Ok(()) => {}
                Err(_) => {
                    eprintln!(
                        "mqtt: a publisher session for radio `{}` did not finish within {} ms \
                         — the broker's Last Will is what subscribers will hold for this run",
                        self.radio,
                        grace.as_millis()
                    );
                    ok = false;
                    break;
                }
            }
        }
        // Drain whatever is left so the join handles do not outlive the wait.
        while self.done.try_recv().is_ok() {}
        ok
    }
}

/// One publisher session's state: what it publishes, where, and where it is in
/// the rings. One session per airframe — the bus is per airframe — and each has
/// its own root, client id, cursors and connection.
struct Session {
    /// Which airframe this session belongs to.
    air: Air,
    /// The `[mqtt]` table **as this session resolved it**: the four
    /// per-connection tunables (`qos`, `keepalive_s`, `status_interval_s`,
    /// `metrics_interval_s`) carry this airframe's slice's values when it named
    /// them, so every `self.cfg.X` read below is this connection's answer and a
    /// second session dialling a different broker keeps its own numbers. Every
    /// other field is the table's, because it is not per-connection.
    cfg: Mqtt,
    root: String,
    client_id: String,
    /// The CONNECT's username: this airframe's own when the file names one for
    /// its slice, the table's otherwise — resolved once here, because the
    /// session dials one broker and one credential and both are the slice's
    /// question now.
    username: Option<String>,
    /// `host:port`, for the bus state this session reports into `Shared`. Set by
    /// [`start`] rather than parsed here: the URL is resolved once, on the thread
    /// that refuses a bad one out loud.
    broker: String,
    /// The last connect or CONNACK failure, kept through a reconnect on purpose:
    /// a broker that refused us at 03:00 is still the thing an operator wants to
    /// see at 08:00, and `/api/status` is read long after the log scrolled.
    last_error: Option<String>,
    /// This view's radio name, which is also the topic segment in a fabric.
    radio: String,
    shared: Arc<Shared>,
    stop: Stop,
    /// Cursor into the snoop ring. Every consumer of a bounded ring keeps its own
    /// place in it; this one is not the web API's and not the state file's.
    snoop: u64,
    /// Cursor into the event ring, for the TX feed.
    events: u64,
    /// Meshtastic packet identities `(from, id)` already offered to the firmware
    /// uplink. Firmware dedups on that pair before it decodes or uploads, so one
    /// envelope per id is what a stock gateway sends — not one per relayed copy.
    uplinked: HashSet<(u32, u32)>,
    /// FIFO companion to [`Session::uplinked`]; the oldest entry is popped past
    /// [`UPLINK_DEDUP_CAP`].
    uplinked_order: VecDeque<(u32, u32)>,
    next_status: Instant,
    next_metrics: Instant,
    next_ping: Instant,
    qos: proto::Qos,
    /// QoS 1 bookkeeping: identifiers we have sent and not been acknowledged for.
    pid: u16,
    inflight: BTreeSet<u16>,
    /// This session's wire shape, resolved once from its airframe: it decides
    /// what one heard frame *is* on the wire, so it is not a per-row question.
    format: BusFormat,
    /// This gateway's `!<8 hex>` id, the last topic level of a firmware-shaped
    /// uplink and `ServiceEnvelope.gateway_id`. `None` is stated at startup and in
    /// the bus view, because in that shape it means heard frames do not go up.
    gateway: Option<String>,
    /// Firmware-shape frames that could not be uplinked, by reason. A `2/e/` tree
    /// that stays empty is the failure an operator would otherwise have to
    /// diagnose from silence, so the tally goes out on `metrics` with the other
    /// counters. Always empty in the JSON shape, which drops nothing.
    skips: BTreeMap<&'static str, u64>,
    /// The standing sentence about this run's shape, so that a bus view refreshed
    /// later (the status tick pushes one to keep `skipped` current) does not erase
    /// the one true thing said at startup: a firmware run with no gateway id.
    note: Option<String>,
}

/// One call's worth of session parameters: more arguments than one function
/// takes, fewer than a builder is worth for a struct this internal.
struct SessionArgs<'a> {
    mqtt: &'a Mqtt,
    cfg: &'a Config,
    shared: Arc<Shared>,
    radio: &'a str,
    shared_bus: bool,
    broker: String,
    stop: Stop,
    gateway: Option<String>,
    air: Air,
}

impl Session {
    fn new(a: SessionArgs<'_>) -> Result<Self> {
        let radio = if a.radio.is_empty() {
            a.shared.radio.clone()
        } else {
            a.radio.to_string()
        };
        // The table as **this** session's connection resolved it: the four
        // per-connection tunables take this airframe's slice's values when it
        // named them, so `self.cfg.keepalive_s` further down is this socket's
        // keepalive and not the other protocol's.
        let mut mqtt = a.mqtt.clone();
        mqtt.qos = a.mqtt.qos_for(a.air);
        mqtt.keepalive_s = a.mqtt.keepalive_s_for(a.air);
        mqtt.status_interval_s = a.mqtt.status_interval_s_for(a.air);
        mqtt.metrics_interval_s = a.mqtt.metrics_interval_s_for(a.air);
        Ok(Self {
            // `Config::validate` refuses anything but 0 and 1; going through
            // `TryFrom` keeps a hand-built `Mqtt` in a test honest instead of
            // panicking on a QoS 2 that the broker would reject anyway.
            qos: proto::Qos::try_from(mqtt.qos)
                .with_context(|| format!("qos for the {} session", a.air.as_str()))?,
            air: a.air,
            cfg: mqtt,
            root: a.mqtt.root_for(&radio, a.shared_bus, a.air, a.cfg),
            client_id: a.mqtt.client_id_for(&radio, a.shared_bus, a.air),
            username: a.mqtt.username_for(a.air).map(str::to_string),
            broker: a.broker,
            last_error: None,
            radio,
            format: a.air.format(),
            gateway: a.gateway,
            skips: BTreeMap::new(),
            note: None,
            shared: a.shared,
            stop: a.stop,
            snoop: 0,
            events: 0,
            uplinked: HashSet::new(),
            uplinked_order: VecDeque::new(),
            next_status: Instant::now(),
            next_metrics: Instant::now(),
            next_ping: Instant::now(),
            pid: 0,
            inflight: BTreeSet::new(),
        })
    }

    /// Remember that a Meshtastic packet identity `(from, id)` has been offered
    /// to the firmware uplink. FIFO-bounded so a session that runs for a week
    /// cannot grow the set without limit; eviction is invisible because a packet
    /// id this old has already scrolled out of the snoop ring too.
    fn note_uplinked(&mut self, key: (u32, u32)) {
        if self.uplinked.insert(key) {
            self.uplinked_order.push_back(key);
            if self.uplinked_order.len() > UPLINK_DEDUP_CAP {
                if let Some(old) = self.uplinked_order.pop_front() {
                    self.uplinked.remove(&old);
                }
            }
        }
    }

    /// This session's row in `Shared`, for `/api/status` and `ctl status`.
    ///
    /// Every field here is something this thread has *observed* \u2014 the CONNACK, the
    /// connect failure, the DISCONNECT \u2014 and none of it is guessed by a reader that
    /// cannot tell a refused CONNACK from a firewalled port. `publishes` is left
    /// zero because `Shared::bus()` fills it from its own counter, so a row written
    /// minutes ago still answers the true count.
    fn bus_view(&self, connected: bool, note: Option<&str>) -> BusView {
        BusView {
            configured: true,
            connected,
            broker: Some(self.broker.clone()),
            client_id: Some(self.client_id.clone()),
            topic_root: Some(self.root.clone()),
            qos: self.cfg.qos,
            // The switch belongs to the airframe that can carry it: firmware's
            // envelope has no field for decoded text, so a `plaintext = true`
            // table says nothing about the Meshtastic session — answering `true`
            // there would be a row claiming cleartext on a session that publishes
            // none.
            plaintext: self.cfg.plaintext && self.air == Air::Meshcore,
            format: Some(self.format.as_str().to_string()),
            encryption: match self.air {
                Air::Meshtastic => Some(self.cfg.meshtastic.encryption),
                Air::Meshcore => None,
            },
            // The gateway is Meshtastic's own concept: the envelope's `gateway_id`
            // and the `2/e/` topic's last level. A JSON row carries no gateway
            // level, so the MeshCore session says nothing about one.
            gateway: (self.air == Air::Meshtastic)
                .then(|| self.gateway.clone())
                .flatten(),
            since_epoch: connected.then(crate::state::unix_now),
            publishes: 0, // `Shared::bus` overwrites this from the counter
            note: note.map(str::to_string).or_else(|| self.note.clone()),
            last_error: self.last_error.clone(),
            skipped: (!self.skips.is_empty()).then(|| {
                self.skips
                    .iter()
                    .map(|(k, v)| ((*k).to_string(), *v))
                    .collect()
            }),
        }
    }

    fn publish(
        &mut self,
        w: &mut TcpStream,
        r: &mut BufReader<TcpStream>,
        topic: &str,
        payload: &[u8],
        retain: bool,
    ) -> Result<()> {
        if self.qos == proto::Qos::AtLeastOnce && self.inflight.len() >= MAX_INFLIGHT {
            self.drain(w, r, Duration::from_secs(2))?;
            if self.inflight.len() >= MAX_INFLIGHT {
                // Still nothing acked. The broker is taking bytes and not
                // answering; failing the session is the honest answer, and the
                // reconnect resets the queue.
                anyhow::bail!(
                    "broker has not acknowledged {} QoS 1 publishes — reconnecting",
                    self.inflight.len()
                );
            }
        }
        let pid = if self.qos == proto::Qos::AtLeastOnce {
            // §2.3.1 only requires a non-zero identifier that is unique among the
            // outstanding ones, so a plain counter that wraps at u16::MAX is
            // correct, and the cap above bounds any collision a wrap could cause.
            self.pid = if self.pid == u16::MAX {
                1
            } else {
                self.pid + 1
            };
            self.inflight.insert(self.pid);
            self.pid
        } else {
            0
        };
        let bytes = Publish {
            topic,
            payload,
            qos: self.qos,
            retain,
            dup: false,
            pid,
        }
        .encode()
        .with_context(|| format!("encoding {topic}"))?;
        w.write_all(&bytes)
            .with_context(|| format!("publishing to {topic}"))?;
        w.flush().ok();
        // Counted only here, after the write succeeded: `/api/status`'s
        // `mqtt.publishes` is a count of bytes the broker's socket accepted, not
        // of decisions to publish.
        self.shared.note_bus_publish(self.air.as_bus_air());
        Ok(())
    }

    /// Read whatever the broker has sent. This client subscribes to nothing, so
    /// that is CONNACK, PINGRESP and PUBACK; anything else is reported, because a
    /// broker that pushes us frames means someone configured a subscription, and
    /// "we did not forward it" should be discoverable.
    ///
    /// A pushed QoS 1 PUBLISH is answered. We never asked for it, but an unanswered
    /// PUBACK is not a silent no-op: the broker keeps retransmitting it with DUP
    /// set, so acknowledging is the cheaper rude answer than ignoring.
    fn drain(
        &mut self,
        w: &mut TcpStream,
        r: &mut BufReader<TcpStream>,
        wait: Duration,
    ) -> Result<()> {
        r.get_mut().set_read_timeout(Some(wait)).ok();
        loop {
            match proto::decode(r) {
                Ok(packet) => match packet {
                    Packet::PubAck(pid) => {
                        self.inflight.remove(&pid);
                    }
                    Packet::PingResp | Packet::ConnAck(_) => {}
                    Packet::Publish(p) => {
                        // §2.4.2: a QoS 1 PUBLISH is not complete until the
                        // receiver has answered with PUBACK. We subscribe to
                        // nothing, so this only happens if the broker was told to
                        // push at us — but an unacked PUBLISH is retransmitted
                        // forever, so answer it and then say we do not consume it.
                        if let Some(pid) = p.pid {
                            w.write_all(&proto::PubAck(pid).encode())
                                .context("acking a broker-pushed PUBLISH")?;
                            w.flush().ok();
                        }
                        eprintln!(
                            "mqtt: broker pushed {} bytes on {:?}; this daemon only publishes",
                            p.payload.len(),
                            p.topic
                        );
                    }
                    // §3.14: a server MUST NOT send DISCONNECT, so `decode` has no
                    // variant for it and it arrives as `Other { kind: 14 }`. It
                    // still means this session is over, which is why it is not
                    // merely logged like the other unexpected types.
                    Packet::Other { kind: 14 } => anyhow::bail!("broker sent DISCONNECT"),
                    // A QoS 2 leg we never started, or a type the spec has not
                    // assigned. One line, and the stream stays framed because
                    // `decode` consumed the body either way.
                    other => {
                        eprintln!("mqtt: unexpected inbound packet type {}", other.kind());
                    }
                },
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    return Ok(())
                }
                Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                    anyhow::bail!("broker closed the connection")
                }
                Err(e) => return Err(e).context("reading from the MQTT broker"),
            }
        }
    }

    /// One tick: drain, then send what is new and what is due. `Ok(false)` means
    /// the operator asked for a clean stop mid-tick.
    fn tick(&mut self, w: &mut TcpStream, r: &mut BufReader<TcpStream>) -> Result<bool> {
        self.drain(w, r, READ_TIMEOUT)?;
        if self.stop.requested() {
            return Ok(false);
        }
        let now = Instant::now();

        // Keepalive on its own timer, whatever the traffic: §3.1.2.1 lets a broker
        // close a connection it has not heard from within the keepalive period, and
        // our publishes are not guaranteed to land inside it. Half the interval, so
        // one lost PINGRESP does not end the session; `keepalive_s = 0` means no
        // heartbeat at all, which is what the CONNECT then asks for too.
        if self.cfg.keepalive_s > 0 && now >= self.next_ping {
            w.write_all(&proto::PingReq.encode())
                .context("sending PINGREQ")?;
            w.flush().ok();
            self.next_ping =
                now + Duration::from_secs(u64::from(self.cfg.keepalive_s) / 2).max(TICK);
        }

        self.publish_rx(w, r)?;
        self.publish_tx(w, r)?;

        if now >= self.next_status {
            // The status tick is also how `GET /api/status` learns this thread's
            // skip tally: the row it stores is a snapshot of the last *connection*
            // change, and a frame that could not be uplinked is not one of those.
            self.shared
                .set_bus(self.air.as_bus_air(), self.bus_view(true, None));
            let body = self.status_json(true);
            let topic = format!("{}/status", self.root);
            self.publish(w, r, &topic, body.as_bytes(), true)?;
            self.next_status = now + Duration::from_secs(self.cfg.status_interval_s.max(1));
        }
        if self.cfg.metrics_interval_s > 0 && now >= self.next_metrics {
            let body = self.metrics_json();
            let topic = format!("{}/metrics", self.root);
            self.publish(w, r, &topic, body.as_bytes(), false)?;
            self.next_metrics = now + Duration::from_secs(self.cfg.metrics_interval_s);
        }
        Ok(true)
    }

    /// The RX feed walks the snoop ring, because "which slot heard it" and "was it
    /// readable" are fields there and prose in the event log. The two formats make
    /// two different claims, which is why they share only the walk:
    ///
    /// * [`BusFormat::Firmware`] puts a binary `ServiceEnvelope` on
    ///   `<root>/2/e/<channel>/!<gateway>` for a **Meshtastic** hearing the daemon
    ///   decoded, one per `(from, id)` however many copies it heard — with the
    ///   payload as heard when `[mqtt] encryption` is on and opened when it is off.
    ///   That is the shape firmware's `MQTT::onSend` produces and the only one a
    ///   stock client or `meshmonitor` subscribes to.
    /// * [`BusFormat::Json`] puts one JSON row per hearing on `<root>/rx`, decoded
    ///   or not, MeshCore included: this project's own diagnostic feed.
    ///
    /// A hearing the first shape cannot carry is **counted** in `skips` (or in the
    /// dedup history), never quietly dropped: `metrics` publishes the tally, so a
    /// `2/e/` tree that stays empty has an explanation instead of a shrug.
    fn publish_rx(&mut self, w: &mut TcpStream, r: &mut BufReader<TcpStream>) -> Result<()> {
        if self.snoop >= self.shared.snoop_count() {
            return Ok(());
        }
        // One session per airframe, so the walk keeps only this airframe's rows:
        // a Meshtastic session publishing a MeshCore hearing would put it on a
        // tree its schema has no name for, and the other way round would put a
        // MeshCore frame under `msh/` where Meshtastic clients look.
        let (rows, cursor, truncated) = self.shared.snoop_rows(&SnoopFilter {
            since: Some(self.snoop),
            n: PAGE,
            protocol: Some(self.air.as_str().to_string()),
            ..Default::default()
        });
        // The cursor is the highest seq the ring *saw*, filtered or not, which is
        // what keeps a filtered walk from stalling on rows it did not return.
        self.snoop = cursor;
        let topic = format!("{}/rx", self.root);
        for row in rows {
            match self.format {
                BusFormat::Json => {
                    let body = rx_payload(&row, self.cfg.plaintext);
                    self.publish(w, r, &topic, body.to_string().as_bytes(), false)?;
                }
                BusFormat::Firmware => {
                    // Firmware's gateway dedups on `(from, id)` *before* it
                    // decodes or uplinks (`PacketHistory::wasSeenRecently`), so
                    // a relayed or duplicate copy of a packet we have already
                    // offered is the same MeshPacket and must not become another
                    // reception on the bus. Publishing every hearing is what made
                    // meshmonitor show one gateway repeating one telemetry frame five
                    // times. `id == 0` is not a floodable id and firmware exempts
                    // it from the history, so it is exempt here too.
                    let key = uplink_key(&row);
                    if key.is_some_and(|k| self.uplinked.contains(&k)) {
                        continue;
                    }
                    if let Some(k) = key {
                        self.note_uplinked(k);
                    }
                    match self.envelope_for(&row) {
                        Ok((topic, bytes)) => self.publish(w, r, &topic, &bytes, false)?,
                        Err(why) => *self.skips.entry(why).or_insert(0) += 1,
                    }
                }
            }
        }
        if truncated {
            // A wrapped ring is a hole in a per-frame feed, and a subscriber
            // counting frames cannot tell one from a quiet minute by itself.
            //
            // In `json` format that gets a row of its own, on the same topic, with
            // its own `kind` — a row-driven consumer sees a row. In the firmware
            // shape it is **counted instead**: a JSON row on `<root>/rx` is a topic
            // firmware never publishes, and on a shared broker every client
            // subscribed to `<root>/#` would then receive a payload its schema has
            // no name for. The wrap is one event of unknown size (the cursor moved
            // past rows we cannot count), so it is a tally, not a frame count.
            if self.format == BusFormat::Firmware {
                *self.skips.entry("ring_wrap").or_insert(0) += 1;
            } else {
                let body = json!({
                    "seq": self.snoop,
                    "ts": unix_now(),
                    "protocol": "daemon",
                    "slot": self.radio,
                    "kind": "gap",
                    "decoded": false,
                    "dup": false,
                    "tried_default": false,
                    "len": 0,
                    "text": Option::<String>::None,
                    "note": "The packet history buffer wrapped before these frames were published; earlier frames were not published",
                })
                .to_string();
                self.publish(w, r, &topic, body.as_bytes(), false)?;
            }
        }
        Ok(())
    }

    /// One heard frame as firmware would put it on the bus: the topic it belongs
    /// to and the encoded `ServiceEnvelope`.
    ///
    /// `Err(reason)` is a frame this shape cannot carry, and every reason here is
    /// a sentence about the config or the frame, counted in [`Session::skips`]:
    ///
    /// * `meshcore` — the firmware envelope is a Meshtastic message. A MeshCore
    ///   frame on a bus a Meshtastic client subscribes to would be a lie about
    ///   what node sent it. `format = "json"` is where those rows go.
    /// * `no_gateway_id` — the topic ends with the publishing node's id and
    ///   `ServiceEnvelope.gateway_id` is the same string. Without one there is no
    ///   truthful topic, and an invented id would list a node that does not exist.
    /// * `no_channel_name` — the topic's channel level is firmware's
    ///   `channels.getGlobalId()`; a frame that is decoded on a channel whose name
    ///   this daemon cannot know (a renamed public channel, an unparsed header)
    ///   has no topic to be put on. A hash is not a channel level a Meshtastic
    ///   client subscribes to.
    /// * `no_ciphertext` — `encryption` is on, so firmware would uplink the bytes
    ///   as heard, and this row has none (a frame with no radio header at all).
    /// * `not_decrypted` — the hearing never opened, and firmware's gateway
    ///   publishes only a hearing it decoded (`Router::perhapsHandleReceived`,
    ///   `decodedState == DECODE_SUCCESS`). This is the one people expect to be
    ///   the other way round: `encryption` chooses *which* variant of a decoded
    ///   hearing goes up — ciphertext or opened payload — not whether a still-
    ///   encrypted broadcast is published. (The one exception, an undecryptable
    ///   PKI DM between two other nodes, is a path this daemon does not answer.)
    fn envelope_for(
        &self,
        row: &SnoopEntry,
    ) -> std::result::Result<(String, Vec<u8>), &'static str> {
        if row.protocol != "meshtastic" {
            return Err("meshcore");
        }
        // Firmware's RX uplink runs only for a hearing it decoded; a broadcast
        // it could not open is not uploaded, with or without `encryption` on.
        // Publishing it anyway put the on-air hash where the channel name
        // belongs — the `0x9E` "invalid channel" meshmonitor showed.
        if !row.decoded {
            return Err("not_decrypted");
        }
        let gateway = self.gateway.as_deref().ok_or("no_gateway_id")?;
        let channel = channel_level(row).ok_or("no_channel_name")?;
        let payload = if self.cfg.meshtastic.encryption {
            AirPayload::Encrypted(row.raw.clone().ok_or("no_ciphertext")?)
        } else {
            AirPayload::Decoded {
                portnum: row.portnum.ok_or("not_decrypted")?,
                payload: row.decoded_payload.clone().ok_or("not_decrypted")?,
            }
        };
        let heard = Heard {
            from: node_num(&row.from).ok_or("no_ciphertext")?,
            to: node_num(&row.to).unwrap_or(u32::MAX),
            id: node_num(&row.id).unwrap_or(0),
            // Firmware's channel *index* is a position in its own channel array.
            // A gateway that holds one key does not know the sender's array, and a
            // made-up index is a fact about a device we are not.
            channel_index: None,
            hop_limit: row.hops,
            hop_start: row.hop_start,
            rx_time: Some(row.ts as u32),
            snr_db: row.snr,
            rssi_dbm: row.rssi.map(i32::from),
            payload,
        };
        let topic = self.cfg.envelope_topic(&self.root, &channel, gateway);
        Ok((topic, envelope::service_envelope(&heard, &channel, gateway)))
    }

    /// The TX feed: this radio's own transmits, read out of the event ring.
    fn publish_tx(&mut self, w: &mut TcpStream, r: &mut BufReader<TcpStream>) -> Result<()> {
        if self.events >= self.shared.event_count() {
            return Ok(());
        }
        let (rows, truncated) = self.shared.events_after(self.events, PAGE, None);
        let topic = format!("{}/tx", self.root);
        for ev in rows {
            // The cursor moves over every row, not only the published ones: the
            // feed is filtered, the walk is not.
            self.events = self.events.max(ev.seq);
            if !is_on_air(&ev.kind) {
                continue;
            }
            let body = tx_payload(&self.radio, &ev).to_string();
            self.publish(w, r, &topic, body.as_bytes(), false)?;
        }
        if truncated {
            let body = json!({
                "seq": self.events,
                "ts": unix_now(),
                "kind": "gap",
                "radio": self.radio,
                "line": "the daemon's event ring wrapped before this publisher read it",
            })
            .to_string();
            self.publish(w, r, &topic, body.as_bytes(), false)?;
        }
        Ok(())
    }
    /// The retained `status` document. A subscriber may sit on this value for
    /// hours, so every number in it is cumulative or absolute — `next_epoch` is a
    /// Unix second, never a countdown, exactly as `/api/status` does it, so what
    /// was true when we wrote it stays true while it is held.
    fn status_json(&self, online: bool) -> String {
        let shared = &*self.shared;
        let stats = shared.stats();
        let id = shared.identity();
        let (used, budget) = shared.duty_total();
        json!({
            "online": online,
            "ts": unix_now(),
            "radio": self.radio,
            "airframe": self.air.as_str(),
            "client_id": self.client_id,
            "monitor": shared.is_monitor(),
            // Its own bit, not folded into `monitor`: a survey run refuses a
            // transmit for a different reason (it builds no queue at all) and a
            // subscriber that has to tell "RX-only because monitoring" from
            // "RX-only because scanning a grid" cannot recover that from one
            // boolean. `/api/status` carries the same pair.
            "survey": shared.is_survey(),
            // The transport's own state: a subscriber reading this topic must be
            // able to tell "the daemon is up and the air is gone" from "the air
            // is gone". Pushed by the scan loop, same rule as `/api/status`.
            "radio_link": shared.radio_link(),
            "uptime_s": unix_now().saturating_sub(shared.started),
            "rx": stats.rx,
            "mc_raw": stats.mc_raw,
            "mc_dup": stats.mc_dup,
            "mc_fwd": stats.mc_fwd,
            "dup": stats.dup,
            "skip": stats.skip,
            "relayed": stats.relayed,
            "tx_err": stats.tx_err,
            "crc_err": stats.crc_err,
            "hdr_err": stats.hdr_err,
            "budget_drops": stats.budget_drops,
            "slot_switches": stats.slot_switches,
            // A gauge: the count at the instant this was written. Not a rate —
            // the reason `/api/metrics` says the same thing about `neighbours`.
            "neighbours": shared.neighbours().len(),
            "snoop_retained": shared.snoop_retained(),
            "duty": { "used_ms": used, "budget_ms": budget },
            "slots": shared.slots().iter().map(|s| json!({
                "name": s.name,
                "protocol": s.protocol,
                "freq_hz": s.freq_hz,
                "sf": s.sf,
                "bw_khz": s.bw_khz,
                "sync_word": s.sync_word,
                "rx": s.rx,
                "tx": s.tx,
                "tx_ms": s.tx_ms,
                "role": s.role,
                "role_source": s.role_source,
            })).collect::<Vec<_>>(),
            "identity": {
                "meshcore": side(&id.meshcore),
                "meshtastic": side(&id.meshtastic),
            },
        })
        .to_string()
    }

    /// The periodic counter snapshot: the engine's since-start counters, plus the
    /// gauges, per slot and in total. The identity `/api/metrics` publishes holds
    /// here too — `rx` counts every hearing the PHY reported, so a PHY failure is
    /// a term of its own and MeshCore frames also appear in `mc_raw`.
    fn metrics_json(&self) -> String {
        let shared = &*self.shared;
        let stats = shared.stats();
        let id = shared.identity();
        let (used, budget) = shared.duty_total();
        json!({
            "ts": unix_now(),
            "radio": self.radio,
            "uptime_s": unix_now().saturating_sub(shared.started),
            "counters": {
                "rx": stats.rx,
                "mc_raw": stats.mc_raw,
                "mc_dup": stats.mc_dup,
                "mc_fwd": stats.mc_fwd,
                "dup": stats.dup,
                "skip": stats.skip,
                "relayed": stats.relayed,
                "tx_err": stats.tx_err,
                "crc_err": stats.crc_err,
                "hdr_err": stats.hdr_err,
                "budget_drops": stats.budget_drops,
                "slot_switches": stats.slot_switches,
                "bridge_offer": stats.bridge_offer,
                "bridge_tx": stats.bridge_tx,
                "bridge_drop": stats.bridge_drop,
            },
            "gauge": {
                "neighbours": shared.neighbours().len(),
                "snoop_retained": shared.snoop_retained(),
                "events_retained": shared.events_retained(),
                "duty_used_ms": used,
                "duty_budget_ms": budget,
            },
            "slots": shared.slots().iter().map(|s| json!({
                "name": s.name,
                "rx": s.rx,
                "tx": s.tx,
                "tx_ms": s.tx_ms,
                "duty_used_ms": s.duty_used_ms,
                "duty_budget_ms": s.duty_budget_ms,
            })).collect::<Vec<_>>(),
            "identity": {
                "meshcore": { "sent": id.meshcore.sent, "next_epoch": id.meshcore.next_epoch },
                "meshtastic": { "sent": id.meshtastic.sent, "next_epoch": id.meshtastic.next_epoch },
            },
            // What this publisher is doing with what it reads, and what it could
            // not put on the bus. A `2/e/` tree that stays empty is otherwise
            // indistinguishable from a quiet air — this is the difference between
            // "nothing was heard" and "it was heard and this shape cannot carry it".
            "bus": {
                "airframe": self.air.as_str(),
                "format": self.format.as_str(),
                "encryption": match self.air {
                    Air::Meshtastic => Some(self.cfg.meshtastic.encryption),
                    Air::Meshcore => None,
                },
                "gateway": self.gateway,
                "topics": if self.format == BusFormat::Firmware { "2/e" } else { "rx" },
                "skipped": self.skips.iter().map(|(why, n)| (why.to_string(), json!(*n))).collect::<serde_json::Map<_, _>>(),
            },
        })
        .to_string()
    }
}

/// The channel level of a firmware-shaped topic, and of `ServiceEnvelope.channel_id`
/// (they must be the same string — `MQTT.cpp:815` builds the topic out of the very
/// `channelId` it puts in the envelope).
///
/// Firmware's value is `channels.getGlobalId(chIndex)`: the channel's configured
/// **name**. Ours is the name of the row whose key opened the frame, resolved by
/// the scan loop — including firmware's own preset name for a published default
/// key (`0x08 → LongFast`), because that hash can only be PSK #1 under that name.
///
/// A channel level must be a legal MQTT topic level. When this daemon has no
/// truthful name — an unparsed header, a renamed channel opened by the published
/// key, our own built-in `default #1` label — it returns `None` and the hearing is
/// skipped as `no_channel_name`, not published under `0x<hh>`. A hash identifies
/// a channel; it is not a channel a Meshtastic client subscribes to, and putting
/// it in the topic made meshmonitor list an "invalid channel" beside every stock gateway.
fn channel_level(row: &crate::server::SnoopEntry) -> Option<String> {
    row.channel
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty() && n.chars().all(topic_safe))
        .map(str::to_string)
}

/// Whether a character may appear in one MQTT topic level (§4.7: a level is any
/// UTF-8 string with no `/` and no wildcard, and a NUL would end the C string this
/// codec writes).
fn topic_safe(c: char) -> bool {
    !matches!(c, '/' | '#' | '+' | '\0') && !c.is_whitespace()
}

/// The header's node number out of the snoop row's hex string (`"40893FB6"`).
///
/// The row stores hex because that is what the console and `/api/snoop` print; the
/// envelope needs the number, and `from`/`to`/`id` are exactly the three values a
/// protobuf `fixed32` carries.
fn node_num(text: &Option<String>) -> Option<u32> {
    u32::from_str_radix(text.as_deref()?, 16).ok()
}

/// The Meshtastic packet identity the firmware uplink dedups on: `(from, id)`.
///
/// `PacketHistory::wasSeenRecently` returns false for `id == 0` ("not a
/// floodable message ID"), so a hearing with no id is exempt from the dupe gate
/// and every one of them is uplinked — this returns `None` for it rather than
/// collapsing them onto `(from, 0)`.
fn uplink_key(row: &SnoopEntry) -> Option<(u32, u32)> {
    match (node_num(&row.from), node_num(&row.id)) {
        (Some(from), Some(id)) if id != 0 => Some((from, id)),
        _ => None,
    }
}

/// One heard frame as it goes on the bus.
///
/// The plaintext is the private part, and it is the only thing here that is not
/// already on the air in the clear: slot, channel hash, length and levels are all
/// in a frame anyone with an antenna can record. `plaintext = true` puts the text
/// on the bus anyway, which is the operator's call, not ours. Two other fields are
/// decoded from the opened bytes and follow the same rule: `preview`, and a
/// Meshtastic `NODEINFO_APP` `name`. A MeshCore advert's `name` is on-air data and
/// stays: the advert is not encrypted.
fn rx_payload(row: &crate::server::SnoopEntry, plaintext: bool) -> serde_json::Value {
    let mut body = serde_json::to_value(row).unwrap_or_else(|_| json!({}));
    if !plaintext {
        if let Some(obj) = body.as_object_mut() {
            obj.remove("text");
            obj.remove("preview");
            if row.protocol == "meshtastic" {
                obj.remove("name");
            }
        }
    }
    body
}

/// This radio's own transmit, as it goes on the bus.
///
/// Only the `on air` receipts reach here (`ON_AIR_KINDS`); a failure is reported
/// by `tx_err` in the status and metrics documents and by the `tx-err` event the
/// console already shows, never as a transmit.
fn tx_payload(radio: &str, ev: &crate::server::LogEvent) -> serde_json::Value {
    let mut body = json!({
        "seq": ev.seq,
        "ts": ev.ts,
        "kind": ev.kind,
        "radio": radio,
        // Verbatim from the daemon's event ring — the same text `ctl packets` and
        // the console show, so a bus subscriber and a person reading the page see
        // one account of the transmit. Every path that puts one of these three on
        // the air ends in `emit_frame`, which appends the chip's own receipt
        // (`mode=0x20 irq=0x0001`, fact 32) after what the path sent, so this is
        // the whole account: `tx mt ch="lab" hash=6F id=… "hi" len=33
        // airtime=277ms mode=0x20 irq=0x0001`.
        "line": ev.line,
    });
    if let Some(chip) = chip_receipt(&ev.line) {
        body.as_object_mut().unwrap().insert("chip".into(), chip);
    }
    body
}

/// The chip's receipt, out of the line, as `{mode, irq}` hex strings exactly as
/// the daemon printed them.
///
/// Deliberately a *text* copy of what the line says rather than parsed numbers:
/// `0x0000` means "no IRQ latched in the window" and `0x0001` means TxDone, and
/// those are the driver's words, not ours to reinterpret on a bus where nobody
/// can see the register. Returns `None` when the line carries neither field — no
/// on-air path writes one today (`emit_frame` appends it for all three kinds), so
/// an absent `chip` means a line from a path that read no register, and printing
/// `"0x0000"` there would be a fabricated fact about a register nobody read.
fn chip_receipt(line: &str) -> Option<serde_json::Value> {
    let field = |key: &str| {
        line.split_whitespace()
            .find_map(|tok| tok.strip_prefix(&format!("{key}=")))
            .map(|v| v.to_string())
    };
    let mode = field("mode")?;
    let irq = field("irq")?;
    Some(json!({ "mode": mode, "irq": irq }))
}

/// The `status` topic's two offline records: the Last Will the broker publishes on
/// our behalf, and the goodbye we write ourselves before DISCONNECT.
///
/// A subscriber must not have to work out which of the two wrote the retained
/// value it is holding, so both are this. They are deliberately **minimal**: the
/// retained document may be read hours later, and a counter frozen at an arbitrary
/// point of the run would be read as current. `online: true` is never written here
/// — that is [`Session::status_json`], the full document, whose own `online` is the
/// live one.
fn offline_status(radio: &str, client_id: &str, ts: u64, why: Why) -> String {
    let (reason, note) = match why {
        Why::Will => (
            "connection-lost",
            "the broker published this: the daemon's connection ended without DISCONNECT",
        ),
        Why::Clean => (
            "clean",
            "the daemon published this before it stopped, and cleared its own will",
        ),
    };
    json!({
        "online": false,
        "ts": ts,
        "radio": radio,
        "client_id": client_id,
        "reason": reason,
        "note": note,
    })
    .to_string()
}

#[derive(Clone, Copy)]
enum Why {
    Will,
    Clean,
}

/// One identity side, or `null` when that airframe has nothing configured — so a
/// blank means "not configured" and never looks like a value we failed to read.
///
/// The `[mc_advertise] key` / `[nodeinfo] key` **path** is deliberately absent:
/// `/api/status` answers it because a token-gated loopback reader is the one
/// fixing a permissions problem on it, and a broker on another host is not.
fn side(s: &crate::server::IdentitySide) -> serde_json::Value {
    if !s.enabled {
        return serde_json::Value::Null;
    }
    json!({
        "armed": s.armed,
        "node_id": s.node_id,
        "name": s.name,
        "short_name": s.short_name,
        "interval_s": s.interval_s,
        "sent": s.sent,
        "next_epoch": s.next_epoch,
        "slot": s.slot,
        // Which air it goes out on, and where that came from. A path is not a key,
        // and no `key` field is ever published: the same rule `/api/status`'s
        // `identity` block holds, tightened because a broker may be another host.
        "slot_source": s.slot_source,
        "channel": s.channel,
        "channel_hash": s.channel_hash,
        "role": s.role,
        "key_configured": s.key.is_some(),
        "public_key": s.public_key,
    })
}

/// Connect, serve, and reconnect with backoff until the run stops.
fn run(mut ses: Session, broker: MqttAddr, password: Option<String>) {
    let mut backoff = BACKOFF_START;
    loop {
        if ses.stop.requested() {
            return;
        }
        let began = Instant::now();
        match session(&mut ses, &broker, password.as_deref()) {
            // `Ok` comes only from the clean-stop path: DISCONNECT was written.
            Ok(()) => return,
            Err(e) => {
                if ses.stop.requested() {
                    return;
                }
                // A broker that drops the connection within its first seconds has
                // almost always answered the CONNECT rather than lost the socket.
                // The one we hit for real is MQTT-3.1.4-2 — a second client with
                // the same identifier — and "broker closed the connection" alone
                // sends an operator to check the network instead of the config.
                let hint = match began.elapsed() < Duration::from_secs(5) {
                    true => {
                        " (a drop this soon after CONNECT is usually the identifier: another \
                             run is already connected under this [mqtt] client_id)"
                    }
                    false => "",
                };
                // The rings keep rolling while the bus is down, and the relay does
                // too. Once per episode on the console *and* in the event ring, so
                // `ctl packets` shows the publisher is gone without a broker that
                // has been dead since yesterday producing a line every second.
                // Both fields, because they answer different questions: `note` is
                // "what is it doing now" and `last_error` is "what did the broker
                // actually say", and the second is the one that survives the log.
                ses.last_error = Some(format!("{e:#}"));
                ses.shared.set_bus(
                    ses.air.as_bus_air(),
                    ses.bus_view(
                        false,
                        Some(&format!(
                            "disconnected — retrying in {} s",
                            backoff.as_secs()
                        )),
                    ),
                );
                ses.shared.push(
                    "mqtt",
                    &format!(
                        "publisher: {e:#}{hint} — reconnecting in {} s",
                        backoff.as_secs()
                    ),
                );
                eprintln!(
                    "mqtt: {e:#}{hint} — reconnecting in {} s",
                    backoff.as_secs()
                );
                if sleep_until_stop(&ses.stop, backoff) {
                    return;
                }
                backoff = (backoff * 2).min(BACKOFF_MAX);
            }
        }
    }
}

/// Sleep through `wait`, waking early when the operator asks for a stop. Sliced
/// rather than one long sleep, so a shutdown during a 120 s backoff is prompt.
fn sleep_until_stop(stop: &Stop, wait: Duration) -> bool {
    let until = Instant::now() + wait;
    loop {
        if stop.requested() {
            return true;
        }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return false;
        }
        std::thread::sleep(left.min(TICK));
    }
}

/// One connection: CONNECT, the retained online record, the tick loop, the
/// retained offline record and DISCONNECT.
fn session(ses: &mut Session, broker: &MqttAddr, password: Option<&str>) -> Result<()> {
    let (mut writer, mut reader) = connect(ses, broker, password)?;
    let status_topic = format!("{}/status", ses.root);

    while ses.tick(&mut writer, &mut reader)? {
        std::thread::sleep(TICK);
    }

    // Goodbye, said *before* DISCONNECT so the broker does not publish the Will on
    // top of our own statement of what just happened.
    let offline = offline_status(&ses.radio, &ses.client_id, unix_now(), Why::Clean);
    let _ = ses.publish(
        &mut writer,
        &mut reader,
        &status_topic,
        offline.as_bytes(),
        true,
    );
    let _ = writer.write_all(&proto::Disconnect.encode());
    let _ = writer.flush();
    ses.shared.set_bus(
        ses.air.as_bus_air(),
        ses.bus_view(
            false,
            Some("the run stopped, and the good-bye reached the broker"),
        ),
    );
    ses.shared.push("mqtt", "publisher: disconnected cleanly");
    Ok(())
}

/// The half of [`session`] that ends with a live session: the socket, the CONNACK,
/// the retained `online` record, and both ring cursors parked at the newest row.
///
/// It is a separate function so a test can stand between the handshake and the
/// loop — push a hearing into `Shared` *after* the cursors were parked and drive
/// one [`Session::tick`]. That is the only way to grade what one frame becomes on
/// the wire, which is the whole question the two formats differ on. `session` is
/// still the only caller in production, so the order cannot drift.
fn connect(
    ses: &mut Session,
    broker: &MqttAddr,
    password: Option<&str>,
) -> Result<(TcpStream, BufReader<TcpStream>)> {
    let stream = TcpStream::connect((broker.host.as_str(), broker.port))
        .with_context(|| {
            format!(
                "connecting to the MQTT broker at {}:{}",
                broker.host, broker.port
            )
        })
        .map_err(|e| match e.downcast_ref::<std::io::Error>() {
            // The two failures an operator can act on without reading the source.
            Some(io) if io.kind() == std::io::ErrorKind::ConnectionRefused => {
                anyhow::anyhow!(
                    "{}:{} refused the connection — is the broker running?",
                    broker.host,
                    broker.port
                )
            }
            _ => e,
        })?;
    stream.set_nodelay(true).ok();
    // Two handles to one socket: reads get a timeout, writes must not inherit one
    // that would turn a slow broker into a spurious framing error.
    let mut writer = stream.try_clone().context("cloning the MQTT socket")?;
    let mut reader = BufReader::new(stream);

    let status_topic = format!("{}/status", ses.root);
    // The Last Will has to ride in the CONNECT packet: it is what the *broker*
    // publishes when this socket dies without DISCONNECT. Same topic and same
    // shape as the clean-stop record, because a subscriber must not have to work
    // out which of the two wrote the value it is reading.
    let will_body = offline_status(&ses.radio, &ses.client_id, unix_now(), Why::Will);
    let connect = proto::Connect {
        client_id: &ses.client_id,
        keep_alive_s: ses.cfg.keepalive_s,
        // A clean session, always: our QoS 1 publishes are point-in-time
        // telemetry, and a broker that redelivered yesterday's RX rows after a
        // restart would put a stale account of the air on the bus.
        clean_session: true,
        username: ses.username.as_deref(),
        password,
        will: Some(proto::Will {
            topic: &status_topic,
            payload: will_body.as_bytes(),
            qos: ses.qos,
            retain: true,
        }),
    };
    reader
        .get_mut()
        .set_read_timeout(Some(CONNECT_TIMEOUT))
        .ok();
    writer
        .write_all(&connect.encode()?)
        .context("sending CONNECT")?;
    writer.flush().ok();
    let ack = match proto::decode(&mut reader).context("waiting for CONNACK")? {
        Packet::ConnAck(ack) => ack,
        other => anyhow::bail!("broker answered CONNECT with packet type {}", other.kind()),
    };
    if ack.code != proto::ConnCode::Accepted {
        // `explain` is the broker's return code in words, and it names no
        // credentials: a refused connect must never echo the password back.
        anyhow::bail!(
            "broker refused the connection: {} (code {})",
            ack.code.explain(),
            ack.code.as_u8()
        );
    }
    // The row before the first PUBLISH: a subscriber that reads `/api/status`
    // while this run is still behind a broker that only just came back should
    // see the connection it now has, and the error it survived.
    ses.shared
        .set_bus(ses.air.as_bus_air(), ses.bus_view(true, None));
    ses.shared.push(
        "mqtt",
        &format!("publisher: connected to {}:{}", broker.host, broker.port),
    );

    // Both cursors start at the rings' newest row. Republishing the last few
    // thousand hearings as though they had just happened would be a second, wrong
    // account of the air: history is `/api/snoop`'s job, on request.
    ses.snoop = ses.shared.snoop_count();
    ses.events = ses.shared.event_count();
    ses.inflight.clear();
    ses.pid = 0;
    ses.next_status = Instant::now();
    ses.next_metrics = Instant::now();
    ses.next_ping =
        Instant::now() + Duration::from_secs(u64::from(ses.cfg.keepalive_s) / 2).max(TICK);

    // The retained online record, before any rows: a subscriber learning we are
    // back should not have to wait for the first frame to arrive.
    let body = ses.status_json(true);
    ses.publish(
        &mut writer,
        &mut reader,
        &status_topic,
        body.as_bytes(),
        true,
    )?;
    Ok((writer, reader))
}

// ─── CoreScope (`meshcoretomqtt`) ───────────────────────────────────────────
//
// A second, parallel publisher for the MeshCore airframe, in the wire format
// CoreScope's Go ingestor reads: one JSON object per heard frame on
// `meshcore/<REGION>/<OBSERVER_ID>/packet` carrying the complete frame as hex,
// and a non-retained `…/status` every `status_interval_s` (default 60 s) that
// marks the observer alive. It reuses the MeshCore session's broker,
// credential, QoS and keepalive and dials with its own client id; it never
// touches the `rustrepeater/meshcore/*` JSON feed, never dedupes (CoreScope
// dedupes transmissions itself and stores per-observer observations), and
// never publishes anything that was not on the air — no plaintext, no keys,
// no decoded text.
//
// Like the main publisher it is a *reader*: it polls the snoop ring on its
// own cursor, so a broker that is down costs the scan loop nothing. The
// difference from [`Session`] is only the shape: there is no retained
// status, no Last Will and no `tx`/`metrics` tree here, because CoreScope's
// liveness is a fresh non-retained status and its packet feed is raw bytes.

/// One CoreScope session's state: where it publishes, and where it is in the
/// snoop ring.
struct CoreScopeSession {
    root: String,
    client_id: String,
    username: Option<String>,
    broker: String,
    radio: String,
    origin: String,
    status_interval_s: u64,
    keepalive_s: u16,
    shared: Arc<Shared>,
    stop: Stop,
    snoop: u64,
    next_status: Instant,
    next_ping: Instant,
    qos: proto::Qos,
    pid: u16,
    inflight: BTreeSet<u16>,
}

/// Build the CoreScope session for one run. Resolution happens here, on the
/// calling thread, exactly as [`Session::new`] does for the main sessions:
/// the broker and credential come from [`Air::Meshcore`]'s chain, the topic
/// levels from the resolved `region`/`observer_id`.
fn corescope_session(
    cfg: &Config,
    shared: Arc<Shared>,
    stop: Stop,
    radio: &str,
    broker: &MqttAddr,
) -> Result<CoreScopeSession> {
    let cs = &cfg.mqtt.meshcore.corescope;
    Ok(CoreScopeSession {
        root: format!("meshcore/{}/{}/", cs.region.trim(), cs.observer_id(radio))
            .trim_end_matches('/')
            .to_string(),
        client_id: cs.client_id_for(radio, cfg.fabric),
        username: cfg.mqtt.username_for(Air::Meshcore).map(str::to_string),
        broker: format!("{}:{}", broker.host, broker.port),
        radio: radio.to_string(),
        origin: cs.origin(radio),
        status_interval_s: cs.status_interval_s(),
        keepalive_s: cfg.mqtt.keepalive_s_for(Air::Meshcore),
        shared,
        stop,
        snoop: 0,
        next_status: Instant::now(),
        next_ping: Instant::now(),
        qos: proto::Qos::try_from(cfg.mqtt.qos_for(Air::Meshcore))
            .with_context(|| "qos for the corescope session")?,
        pid: 0,
        inflight: BTreeSet::new(),
    })
}

impl CoreScopeSession {
    /// Same write discipline as [`Session::publish`]: QoS 1 is capped at
    /// [`MAX_INFLIGHT`] unacknowledged publishes, and a publish counts only
    /// once the broker's socket has taken the bytes. Unlike the main
    /// sessions it does not bump a `BusView` counter — there is no
    /// CoreScope row on `/api/status` to keep honest.
    fn publish(
        &mut self,
        w: &mut TcpStream,
        r: &mut BufReader<TcpStream>,
        topic: &str,
        payload: &[u8],
        retain: bool,
    ) -> Result<()> {
        if self.qos == proto::Qos::AtLeastOnce && self.inflight.len() >= MAX_INFLIGHT {
            self.drain(w, r, Duration::from_secs(2))?;
            if self.inflight.len() >= MAX_INFLIGHT {
                anyhow::bail!(
                    "broker has not acknowledged {} QoS 1 publishes — reconnecting",
                    self.inflight.len()
                );
            }
        }
        let pid = if self.qos == proto::Qos::AtLeastOnce {
            self.pid = if self.pid == u16::MAX {
                1
            } else {
                self.pid + 1
            };
            self.inflight.insert(self.pid);
            self.pid
        } else {
            0
        };
        let bytes = Publish {
            topic,
            payload,
            qos: self.qos,
            retain,
            dup: false,
            pid,
        }
        .encode()
        .with_context(|| format!("encoding {topic}"))?;
        w.write_all(&bytes)
            .with_context(|| format!("publishing to {topic}"))?;
        w.flush().ok();
        Ok(())
    }

    /// Drain inbound packets. This client subscribes to nothing, so that is
    /// CONNACK, PINGRESP and PUBACK; a broker-pushed QoS 1 PUBLISH is
    /// acknowledged and reported, as in [`Session::drain`].
    fn drain(
        &mut self,
        w: &mut TcpStream,
        r: &mut BufReader<TcpStream>,
        wait: Duration,
    ) -> Result<()> {
        r.get_mut().set_read_timeout(Some(wait)).ok();
        loop {
            match proto::decode(r) {
                Ok(packet) => match packet {
                    Packet::PubAck(pid) => {
                        self.inflight.remove(&pid);
                    }
                    Packet::PingResp | Packet::ConnAck(_) => {}
                    Packet::Publish(p) => {
                        if let Some(pid) = p.pid {
                            w.write_all(&proto::PubAck(pid).encode())
                                .context("acking a broker-pushed PUBLISH")?;
                            w.flush().ok();
                        }
                        eprintln!(
                            "corescope: broker pushed {} bytes on {:?}; this daemon only publishes",
                            p.payload.len(),
                            p.topic
                        );
                    }
                    Packet::Other { kind: 14 } => anyhow::bail!("broker sent DISCONNECT"),
                    other => {
                        eprintln!("corescope: unexpected inbound packet type {}", other.kind());
                    }
                },
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    return Ok(())
                }
                Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                    anyhow::bail!("broker closed the connection")
                }
                Err(e) => return Err(e).context("reading from the MQTT broker"),
            }
        }
    }

    /// One tick: drain, keep the connection alive, publish what the ring
    /// gained, and re-publish the non-retained status when due.
    fn tick(&mut self, w: &mut TcpStream, r: &mut BufReader<TcpStream>) -> Result<bool> {
        self.drain(w, r, READ_TIMEOUT)?;
        if self.stop.requested() {
            return Ok(false);
        }
        let now = Instant::now();
        if self.keepalive_s > 0 && now >= self.next_ping {
            w.write_all(&proto::PingReq.encode())
                .context("sending PINGREQ")?;
            w.flush().ok();
            self.next_ping = now + Duration::from_secs(u64::from(self.keepalive_s) / 2).max(TICK);
        }
        self.publish_packets(w, r)?;
        if now >= self.next_status {
            let body = corescope_status_payload(&self.shared, &self.origin, &self.radio);
            self.publish(
                w,
                r,
                &format!("{}/status", self.root),
                body.as_bytes(),
                false,
            )?;
            self.next_status = now + Duration::from_secs(self.status_interval_s.max(1));
        }
        Ok(true)
    }

    /// Every MeshCore hearing since the cursor, one `packet` publish each.
    /// No dedup, no decoded-only gate: a duplicate hearing is a second
    /// observation CoreScope wants, and an encrypted frame is still a raw
    /// frame on the air. Rows without retained bytes (a ring row written
    /// before raw retention, or a hand-built one) are skipped rather than
    /// published with an invented `raw`.
    fn publish_packets(&mut self, w: &mut TcpStream, r: &mut BufReader<TcpStream>) -> Result<()> {
        if self.snoop >= self.shared.snoop_count() {
            return Ok(());
        }
        let (rows, cursor, _truncated) = self.shared.snoop_rows(&SnoopFilter {
            since: Some(self.snoop),
            n: PAGE,
            protocol: Some("meshcore".to_string()),
            ..Default::default()
        });
        self.snoop = cursor;
        for row in rows {
            if let Some(body) = corescope_packet_payload(&row, &self.origin) {
                self.publish(
                    w,
                    r,
                    &format!("{}/packet", self.root),
                    body.as_bytes(),
                    false,
                )?;
            }
        }
        Ok(())
    }
}

/// One heard MeshCore frame, in the `meshcoretomqtt` shape.
///
/// `raw` is the complete frame as received — header byte, transport code,
/// path and payload — hex-encoded and otherwise untouched. `timestamp` is
/// RFC 3339 UTC (epoch integers are not accepted by the ingestor). `snr` and
/// `rssi` are present only when the chip measured them; a failed status read
/// is absent, never `0`. Returns `None` for a non-MeshCore row or a row
/// whose bytes were not retained.
fn corescope_packet_payload(row: &SnoopEntry, origin: &str) -> Option<String> {
    if row.protocol != "meshcore" {
        return None;
    }
    let raw = row.raw.as_ref()?;
    let mut body = json!({
        "raw": crate::hex::encode(raw),
        "timestamp": rfc3339_utc(row.ts),
        "origin": origin,
    });
    if let Some(snr) = row.snr {
        body.as_object_mut()?.insert("snr".into(), json!(snr));
    }
    if let Some(rssi) = row.rssi {
        body.as_object_mut()?.insert("rssi".into(), json!(rssi));
    }
    Some(body.to_string())
}

/// The observer status document, in the `meshcoretomqtt` shape.
///
/// Non-retained and refreshed on a timer, so a fresh `timestamp` is the
/// liveness signal; `status` is always `"online"` while this thread runs.
/// Stats are only what this daemon measures: MeshCore-only packet and
/// airtime counts from the slot rows, `packets_recv` as every MeshCore
/// frame the PHY reported, `recv_errors` as the total PHY-failure counter
/// (the same mapping the MeshCore `RepeaterStats` reply uses), and a
/// `noise_floor` only when a MeshCore slot's idle-air `GetRssiInst` median
/// exists. `rx_air_secs` and `battery_mv` are omitted: the condition rings
/// hold only a window, not a cumulative total, and this daemon has no
/// battery sensor — a guessed value would be read as a measurement.
fn corescope_status_payload(shared: &Shared, origin: &str, radio: &str) -> String {
    let stats = shared.stats();
    let slots = shared.slots();
    let mc: Vec<&crate::server::SlotRow> = slots
        .iter()
        .filter(|s| s.protocol.eq_ignore_ascii_case("meshcore"))
        .collect();
    let mut stats_obj = json!({
        "uptime_secs": unix_now().saturating_sub(shared.started),
        "recv_errors": stats.crc_err,
        "packets_sent": mc.iter().map(|s| s.tx).sum::<u64>(),
        "packets_recv": stats.mc_raw,
        "tx_air_secs": mc.iter().map(|s| s.tx_ms).sum::<u64>() / 1000,
    });
    if let Some(floor) = corescope_noise_floor(shared) {
        stats_obj
            .as_object_mut()
            .unwrap()
            .insert("noise_floor".into(), json!(floor));
    }
    json!({
        "origin": origin,
        "model": "rustrepeater",
        "firmware": crate::buildinfo::VERSION,
        "client_version": crate::buildinfo::VERSION,
        "radio": radio,
        "role": if shared.is_monitor() {
            "monitor"
        } else if shared.is_survey() {
            "survey"
        } else {
            "repeater"
        },
        "status": "online",
        "timestamp": rfc3339_utc(unix_now()),
        "stats": stats_obj,
    })
    .to_string()
}

/// The first MeshCore slot's idle-air floor, when one was measured.
///
/// Only an `rssi_inst` floor counts: a `heard_frames` floor is a
/// distribution of frames that arrived, not a measurement of the idle air,
/// and CoreScope's `noise_floor` is the idle-air value (0 means
/// uncalibrated there, which is why absence is preferred to a guess).
fn corescope_noise_floor(shared: &Shared) -> Option<i64> {
    shared
        .condition_view(300)
        .slots
        .iter()
        .filter(|s| s.protocol.eq_ignore_ascii_case("meshcore"))
        .find_map(|s| {
            (s.noise.source == "rssi_inst")
                .then_some(s.noise.floor_dbm?)
                .map(i64::from)
        })
}

/// Unix seconds to an RFC 3339 UTC string (`…Z`), no clock dependency.
///
/// Howard Hinnant's civil-from-days algorithm; the epoch is a `u64`, so the
/// day count is never negative and the era branch below is only a guard.
fn rfc3339_utc(epoch: u64) -> String {
    let days = (epoch / 86_400) as i64;
    let secs = epoch % 86_400;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    if month <= 2 {
        year += 1;
    }
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60
    )
}

/// Connect, serve, and reconnect with backoff until the run stops. A
/// failure here is a stderr line, not a `BusView` overwrite: the MeshCore
/// row on `/api/status` belongs to the main session.
fn run_corescope(mut ses: CoreScopeSession, broker: MqttAddr, password: Option<String>) {
    let mut backoff = BACKOFF_START;
    loop {
        if ses.stop.requested() {
            return;
        }
        match corescope_run(&mut ses, &broker, password.as_deref()) {
            // `Ok` comes only from the clean-stop path: DISCONNECT was written.
            Ok(()) => return,
            Err(e) => {
                if ses.stop.requested() {
                    return;
                }
                eprintln!("corescope: {e:#} — reconnecting in {} s", backoff.as_secs());
                if sleep_until_stop(&ses.stop, backoff) {
                    return;
                }
                backoff = (backoff * 2).min(BACKOFF_MAX);
            }
        }
    }
}

/// One connection: the tick loop, then DISCONNECT. A clean stop needs no
/// goodbye: the status is non-retained, so liveness expires on its own.
fn corescope_run(
    ses: &mut CoreScopeSession,
    broker: &MqttAddr,
    password: Option<&str>,
) -> Result<()> {
    let (mut writer, mut reader) = corescope_session_connect(ses, broker, password)?;
    while ses.tick(&mut writer, &mut reader)? {
        std::thread::sleep(TICK);
    }
    let _ = writer.write_all(&proto::Disconnect.encode());
    let _ = writer.flush();
    Ok(())
}

/// One connection: CONNECT (clean session, no Last Will — the non-retained
/// status is the liveness signal), CONNACK, the cursor parked at the
/// newest row, and one status before any frames.
fn corescope_session_connect(
    ses: &mut CoreScopeSession,
    broker: &MqttAddr,
    password: Option<&str>,
) -> Result<(TcpStream, BufReader<TcpStream>)> {
    let stream = TcpStream::connect((broker.host.as_str(), broker.port))
        .with_context(|| {
            format!(
                "connecting to the MQTT broker at {}:{}",
                broker.host, broker.port
            )
        })
        .map_err(|e| match e.downcast_ref::<std::io::Error>() {
            Some(io) if io.kind() == std::io::ErrorKind::ConnectionRefused => {
                anyhow::anyhow!(
                    "{}:{} refused the connection — is the broker running?",
                    broker.host,
                    broker.port
                )
            }
            _ => e,
        })?;
    stream.set_nodelay(true).ok();
    let mut writer = stream.try_clone().context("cloning the MQTT socket")?;
    let mut reader = BufReader::new(stream);
    let connect = proto::Connect {
        client_id: &ses.client_id,
        keep_alive_s: ses.keepalive_s,
        clean_session: true,
        username: ses.username.as_deref(),
        password,
        will: None,
    };
    reader
        .get_mut()
        .set_read_timeout(Some(CONNECT_TIMEOUT))
        .ok();
    writer
        .write_all(&connect.encode()?)
        .context("sending CONNECT")?;
    writer.flush().ok();
    let ack = match proto::decode(&mut reader).context("waiting for CONNACK")? {
        Packet::ConnAck(ack) => ack,
        other => anyhow::bail!("broker answered CONNECT with packet type {}", other.kind()),
    };
    if ack.code != proto::ConnCode::Accepted {
        anyhow::bail!(
            "broker refused the connection: {} (code {})",
            ack.code.explain(),
            ack.code.as_u8()
        );
    }
    // The one observable connection fact this session reports: the event
    // ring, like the main sessions' `publisher: connected` line. There is
    // no CoreScope `BusView` row, and a caller that wants to know the
    // session is up reads this instead of guessing from a sleep.
    ses.shared.push(
        "mqtt",
        &format!("corescope: connected to {}:{}", broker.host, broker.port),
    );
    // History is not republished as though it had just happened, exactly as
    // the main sessions park their cursors at the newest row.
    ses.snoop = ses.shared.snoop_count();
    ses.inflight.clear();
    ses.pid = 0;
    ses.next_status = Instant::now();
    ses.next_ping = Instant::now() + Duration::from_secs(u64::from(ses.keepalive_s) / 2).max(TICK);
    let body = corescope_status_payload(&ses.shared, &ses.origin, &ses.radio);
    ses.publish(
        &mut writer,
        &mut reader,
        &format!("{}/status", ses.root),
        body.as_bytes(),
        false,
    )?;
    // The status just went out, so the next one is one interval away — not
    // the next tick, which would publish the same document twice.
    ses.next_status = Instant::now() + Duration::from_secs(ses.status_interval_s.max(1));
    Ok((writer, reader))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The three ways a run ends up with no bus are not interchangeable, and a
    /// subscriber reading `/api/status` cannot tell them apart from `false, false`.
    #[test]
    fn a_run_with_no_bus_says_which_kind_of_no_it_is() {
        let disabled = Mqtt {
            enabled: false,
            ..mqtt("mqtt://127.0.0.1:1883")
        };
        let row = bus_view_off(&disabled, &test_cfg("primary"), false, Air::Meshtastic);
        assert!(!row.configured && !row.connected);
        assert!(
            row.broker.is_none() && row.client_id.is_none() && row.topic_root.is_none(),
            "a bus the file switched off does not advertise the one it named: {row:?}"
        );
        assert!(
            row.note.as_deref().unwrap().contains("disabled"),
            "the sentence names the key to change: {:?}",
            row.note
        );
        assert!(row.last_error.is_none(), "a disabled bus is not an error");

        let no_url = Mqtt {
            url: None,
            ..mqtt("")
        };
        let row = bus_view_off(&no_url, &test_cfg("primary"), false, Air::Meshtastic);
        assert!(
            row.note.as_deref().unwrap().contains("URL"),
            "enabled with no broker is its own answer: {:?}",
            row.note
        );

        // The refused start: the file *did* ask, so `configured` is true, the
        // reason is the whole value of the row — and the row still carries the
        // identity that run would have used. A page reading `configured: true` next
        // to an empty broker has to print something that contradicts the file.
        let mut wants = mqtt("mqtt://broker:1883");
        wants.qos = 1;
        wants.plaintext = true;
        let refused = bus_view_off(&wants, &test_cfg("up"), true, Air::Meshtastic)
            .with_error("[mqtt] password_env = \"RR_MQTT_PASS\" is not in the environment");
        assert!(refused.configured && !refused.connected);
        assert_eq!(refused.broker.as_deref(), Some("broker:1883"));
        assert!(
            refused
                .client_id
                .as_deref()
                .is_some_and(|id| id.starts_with("rustrepeater-up-mt-up-")),
            "a fabric id carries the radio level too, after the airframe suffix \
             (plus the per-run token): {:?}",
            refused.client_id
        );
        assert_eq!(refused.topic_root.as_deref(), Some("msh/up"));
        assert_eq!(refused.qos, 1);
        assert!(
            !refused.plaintext,
            "plaintext answers only for the JSON-rows session; the firmware envelope \
             has no field for it"
        );
        assert!(
            refused.since_epoch.is_none(),
            "nothing connected, so nothing has been up since: {refused:?}"
        );
        assert_eq!(
            refused.last_error.as_deref(),
            Some("[mqtt] password_env = \"RR_MQTT_PASS\" is not in the environment")
        );

        // A url that names no host we can use answers no broker, because there is
        // none to name; the refusal is the whole value of that row.
        let junk = bus_view_off(
            &mqtt("nope://broker:1883"),
            &test_cfg("primary"),
            false,
            Air::Meshtastic,
        )
        .with_error("[mqtt] url has an unsupported scheme");
        assert_eq!(junk.broker, None, "{junk:?}");
        assert!(junk.configured && !junk.connected);
    }

    /// A file that names a broker for MeshCore only: the MeshCore row answers
    /// that broker, and the Meshtastic row says there is no url for *it* — the
    /// two sentences an operator debugging one protocol needs kept apart, since
    /// with per-airframe brokers "no broker" is no longer one fact about the run.
    #[test]
    fn a_slice_only_url_answers_the_row_of_the_airframe_that_named_it() {
        let cfg: Config = toml::from_str(
            r#"
[radio]
name = "primary"
backend = "sim"

[radio.sim]
medium = "mqtt-view-test"
node = 0

[slot]
name = "mc"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5

[mqtt]
enabled = true

[mqtt.meshcore]
url = "mqtt://mc-broker:1884"
"#,
        )
        .expect("the test config parses");
        let mc = bus_view_off(&cfg.mqtt, &cfg, false, Air::Meshcore);
        assert_eq!(mc.broker.as_deref(), Some("mc-broker:1884"));
        let mt = bus_view_off(&cfg.mqtt, &cfg, false, Air::Meshtastic);
        assert_eq!(
            mt.broker, None,
            "Meshtastic names no broker, of its own or shared"
        );
        assert!(
            mt.note
                .as_deref()
                .is_some_and(|n| n.contains("no broker URL")
                    && n.contains("[mqtt.meshtastic] url")
                    && n.contains("[mqtt] url")),
            "the row names both keys that could answer for it: {:?}",
            mt.note
        );
    }

    /// Two airframes, two brokers, end to end through [`start`]: each session
    /// dials the url its own slice names — proven by each stub's socket seeing
    /// the CONNACK — each row answers its own broker, and a clean stop leaves
    /// both with their goodbye. One session's broker being unreachable would be
    /// that session's row; the other still publishes, which is the whole point
    /// of per-airframe brokers.
    #[test]
    fn each_airframe_dials_the_broker_its_own_slice_names() {
        let l_mt = std::net::TcpListener::bind("127.0.0.1:0").expect("a free port");
        let p_mt = l_mt.local_addr().expect("its address").port();
        let l_mc = std::net::TcpListener::bind("127.0.0.1:0").expect("a free port");
        let p_mc = l_mc.local_addr().expect("its address").port();
        let mt_broker = stub_broker(l_mt);
        let mc_broker = stub_broker(l_mc);

        let cfg: Config = toml::from_str(&format!(
            r#"
[radio]
name = "primary"
backend = "sim"

[radio.sim]
medium = "mqtt-split-test"
node = 0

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

[mqtt]
enabled = true
url = "mqtt://127.0.0.1:{p_mt}"

[mqtt.meshcore]
url = "mqtt://127.0.0.1:{p_mc}"
"#
        ))
        .expect("the test config parses");

        let shared = Arc::new(Shared::new("primary", Vec::new()));
        let stop = Stop::default();
        let publisher = crate::mqtt::start(&cfg, shared.clone(), stop.clone())
            .expect("a start that resolves both brokers")
            .expect("a publisher: both airs have a broker");

        // `connected` is only ever set through a CONNACK on that session's own
        // socket, so both rows being up is the proof each stub was dialled.
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let mt = shared.bus(crate::server::BusAir::Meshtastic);
            let mc = shared.bus(crate::server::BusAir::Meshcore);
            if mt.connected && mc.connected {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the two sessions did not connect: mt={mt:?} mc={mc:?}"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(
            shared
                .bus(crate::server::BusAir::Meshtastic)
                .broker
                .as_deref(),
            Some(format!("127.0.0.1:{p_mt}").as_str()),
            "the Meshtastic row names the table's broker"
        );
        assert_eq!(
            shared
                .bus(crate::server::BusAir::Meshcore)
                .broker
                .as_deref(),
            Some(format!("127.0.0.1:{p_mc}").as_str()),
            "the MeshCore row names its slice's broker"
        );

        stop.request();
        assert!(publisher.finish(GOODBYE_GRACE), "both goodbyes landed");
        // Each stub ended on its own DISCONNECT — the right socket, not a
        // cross-wired one: a session that dialled the other port would have
        // left this stub waiting.
        assert!(mt_broker.join().expect("the mt stub").saw_disconnect);
        assert!(mc_broker.join().expect("the mc stub").saw_disconnect);
    }

    fn mqtt(url: &str) -> Mqtt {
        Mqtt {
            enabled: true,
            url: Some(url.into()),
            ..Mqtt::default()
        }
    }

    /// A minimal config for the bus rows: one radio named `primary`, no slots,
    /// so the Meshtastic root derivation falls back to plain `msh`.
    fn test_cfg(radio: &str) -> Config {
        toml::from_str(&format!(
            r#"
[radio]
name = "{radio}"
backend = "sim"

[radio.sim]
medium = "mqtt-test"
node = 0

[slot]
name = "mc"
protocol = "meshcore"
freq_hz = 910_525_000
bw_khz = 62
sf = 7
cr = 5
"#
        ))
        .expect("the test config parses")
    }

    fn snoop_row(text: Option<&str>) -> crate::server::SnoopEntry {
        crate::server::SnoopEntry {
            seq: 7,
            ts: 1_750_000_007,
            protocol: "meshtastic".into(),
            slot: "longfast-us".into(),
            kind: "text".into(),
            decoded: text.is_some(),
            dup: false,
            tried_default: text.is_none(),
            len: 38,
            channel: text.map(|_| "dmb".into()),
            channel_hash: Some(0x78),
            from: Some("40893fb6".into()),
            to: Some("ffffffff".into()),
            id: Some("1a2b3c4d".into()),
            portnum: text.map(|_| 1),
            text: text.map(String::from),
            rssi: Some(-55),
            snr: Some(12.5),
            hops: Some(5),
            hop_start: Some(7),
            // The two fields the API never serves, filled because the firmware
            // shape is what reads them: the bytes as heard, and the bytes a key
            // opened them to.
            raw: Some(vec![0xa7, 0x11, 0x00, 0x42, 0xff, 0x01]),
            decoded_payload: text.map(|t| t.as_bytes().to_vec()),
            decoded_data: None,
            ..Default::default()
        }
    }

    /// Firmware's channel id is the channel **name** (`channels.getGlobalId`,
    /// `MQTT.cpp:815`). A frame heard on the public air is `LongFast`; the engine
    /// names it from the header hash (`presets::channel_name_for_hash`), not from
    /// the local default key's `default #1` label, so this topic level and
    /// `ServiceEnvelope.channel_id` match every stock gateway instead of a
    /// `0x08` channel no Meshtastic client subscribes to.
    #[test]
    fn a_named_public_channel_is_the_topic_level() {
        let mut row = snoop_row(Some("public air"));
        row.channel = Some(rustmesh_meshtastic::crypto::DEFAULT_PUBLIC_CHANNEL_NAME.into());
        row.channel_hash = Some(rustmesh_meshtastic::crypto::default_public_channel_hash());
        assert_eq!(channel_level(&row).as_deref(), Some("LongFast"));
    }

    #[test]
    fn the_private_part_of_a_heard_frame_stays_off_the_bus() {
        // Everything else in the row is already on the air in the clear; the
        // decrypted text is the one field that is not, and `[mqtt] plaintext` is
        // the operator's permission to put it there — never a default.
        let quiet = rx_payload(&snoop_row(Some("the ping")), false);
        assert_eq!(quiet["text"], serde_json::Value::Null);
        assert!(quiet.get("text").is_none(), "the key must be gone");
        assert_eq!(quiet["channel_hash"], json!(120));
        assert_eq!(quiet["snr"], json!(12.5));
        assert_eq!(quiet["kind"], json!("text"));

        let loud = rx_payload(&snoop_row(Some("the ping")), true);
        assert_eq!(loud["text"], json!("the ping"));

        // A frame no key opened carries no text either way, and says so.
        let none = rx_payload(&snoop_row(None), true);
        assert_eq!(none["decoded"], json!(false));
        assert_eq!(none["tried_default"], json!(true));
        assert_eq!(none["text"], serde_json::Value::Null);
    }

    /// The firmware shape's routing and its refusals, with no socket involved.
    ///
    /// The **bytes** are pinned where they belong — `rustmesh-meshtastic::envelope`'s own
    /// tests grade them against the official python `mqtt_pb2`. What this module
    /// owns, and what is asserted here, is which topic a hearing goes to and which
    /// hearings must not be put there at all.
    #[test]
    fn a_firmware_uplink_names_the_channel_and_refuses_what_it_cannot_carry() {
        let fw = |encryption: bool, gateway: Option<&str>| {
            let cfg = Mqtt {
                meshtastic: crate::config::MqttMeshtastic {
                    broker: Default::default(),
                    encryption,
                    air: crate::config::MqttAir {
                        topic_root: "shape".into(),
                        client_id: None,
                    },
                    gateway_id: None,
                },
                ..mqtt("tcp://127.0.0.1:1883")
            };
            Session::new(SessionArgs {
                mqtt: &cfg,
                cfg: &test_cfg("primary"),
                shared: Arc::new(Shared::new("primary", Vec::new())),
                radio: "primary",
                shared_bus: false,
                broker: "127.0.0.1:1883".into(),
                stop: Stop::default(),
                gateway: gateway.map(String::from),
                air: Air::Meshtastic,
            })
            .expect("a session")
        };
        let sealed = fw(true, Some("!f00d1a2b"));
        let heard = snoop_row(Some("cad scan alpha"));
        let raw = heard.raw.clone().expect("the bytes as heard");

        // `MQTT.cpp:406` builds `<root>/2/e/` and `:815` appends the channel id and
        // the gateway's node id — with the *name*, because that is what
        // `channels.getGlobalId()` returns.
        let (topic, bytes) = sealed
            .envelope_for(&heard)
            .expect("a frame this shape carries");
        assert_eq!(topic, "shape/2/e/dmb/!f00d1a2b");
        assert_eq!(bytes[0], 0x0a, "field 1 (`packet`), length-delimited");
        assert!(
            bytes.windows(3).any(|w| w == b"dmb"),
            "the channel id is in the envelope too: {bytes:02x?}"
        );
        assert!(
            bytes.windows(9).any(|w| w == b"!f00d1a2b"),
            "and so is the gateway id: {bytes:02x?}"
        );
        assert!(
            bytes.windows(raw.len()).any(|w| w == raw),
            "`encryption` on means the ciphertext goes up exactly as it was heard"
        );

        // A hearing no key opened is never uplinked — with `encryption` on or
        // off. Firmware's gateway publishes only a hearing it **decoded**
        // (`Router.cpp:1667-1692`, `decodedState == DECODE_SUCCESS`); the
        // encrypted variant chooses *which* payload a decoded hearing carries,
        // not whether a still-encrypted broadcast is published. Publishing it
        // anyway put the on-air hash in the channel level — the `0x9E` "invalid
        // channel" meshmonitor listed beside every stock `LongFast`.
        let deaf = snoop_row(None);
        assert_eq!(sealed.envelope_for(&deaf).err(), Some("not_decrypted"));

        // …and with `encryption` off the opened payload is what goes up.
        let open = fw(false, Some("!f00d1a2b"));
        let (topic, bytes) = open.envelope_for(&heard).expect("the decoded variant");
        assert_eq!(topic, "shape/2/e/dmb/!f00d1a2b");
        assert!(
            !bytes.windows(raw.len()).any(|w| w == raw),
            "the ciphertext is not what went up: {bytes:02x?}"
        );
        let text = "cad scan alpha";
        assert!(
            bytes.windows(text.len()).any(|w| w == text.as_bytes()),
            "the opened payload is: {bytes:02x?}"
        );

        // Three refusals, each a sentence the skip tally prints.
        let mut mc = heard.clone();
        mc.protocol = "meshcore".into();
        assert_eq!(
            sealed.envelope_for(&mc).err(),
            Some("meshcore"),
            "a MeshCore frame in a tree a Meshtastic client subscribes to would \
             lie about who sent it"
        );
        assert_eq!(
            fw(true, None).envelope_for(&heard).err(),
            Some("no_gateway_id"),
            "no id, no truthful topic"
        );
        let mut headerless = heard.clone();
        headerless.raw = None;
        assert_eq!(
            sealed.envelope_for(&headerless).err(),
            Some("no_ciphertext")
        );

        // A name that cannot be one topic level has **no** channel level: a hash
        // identifies a channel but is not one a Meshtastic client subscribes to.
        // `#` is a wildcard to every subscriber, and our own built-in row is
        // labelled `default #1`, so this is not hypothetical.
        let mut weird = heard.clone();
        weird.channel = Some("default #1".into());
        assert_eq!(sealed.envelope_for(&weird).err(), Some("no_channel_name"));
        let mut blank = heard;
        blank.channel = Some("  ".into());
        assert_eq!(sealed.envelope_for(&blank).err(), Some("no_channel_name"));
    }

    /// What one hearing becomes on the wire, in each format.
    ///
    /// The stub broker is the instrument because the question is *bytes and topic*,
    /// and the connection is split from the loop ([`connect`]) so the hearing can
    /// arrive **after** the cursors were parked — the real order, and the only way
    /// a frame reaches the wire in a test.
    #[test]
    fn one_hearing_is_an_envelope_in_the_firmware_shape_and_a_row_in_json() {
        for air in Air::ALL {
            let format = air.format();
            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a free port");
            let port = listener.local_addr().expect("its address").port();
            let broker = stub_broker(listener);

            let shared = Arc::new(Shared::new("primary", Vec::new()));
            let cfg = Mqtt {
                meshtastic: crate::config::MqttMeshtastic {
                    air: crate::config::MqttAir {
                        topic_root: "shape".into(),
                        client_id: None,
                    },
                    ..Default::default()
                },
                meshcore: crate::config::MqttMeshcore {
                    air: crate::config::MqttAir {
                        topic_root: "shape".into(),
                        client_id: None,
                    },
                    ..Default::default()
                },
                ..mqtt(&format!("127.0.0.1:{port}"))
            };
            let mut ses = Session::new(SessionArgs {
                mqtt: &cfg,
                cfg: &test_cfg("primary"),
                shared: shared.clone(),
                radio: "primary",
                shared_bus: false,
                broker: format!("127.0.0.1:{port}"),
                stop: Stop::default(),
                gateway: Some("!f00d1a2b".into()),
                air,
            })
            .expect("a session");
            let (mut writer, mut reader) = connect(
                &mut ses,
                &crate::config::MqttAddr {
                    host: "127.0.0.1".into(),
                    port,
                },
                None,
            )
            .expect("a connection");

            shared.push_snoop(snoop_row(Some("cad scan alpha")));
            if air == Air::Meshcore {
                // The walk keeps this airframe's rows, so the MeshCore iteration
                // needs a MeshCore hearing.
                let mut row = snoop_row(Some("cad scan beta"));
                row.protocol = "meshcore".into();
                row.slot = "meshcore-us".into();
                shared.push_snoop(row);
            }
            ses.tick(&mut writer, &mut reader).expect("one tick");
            writer
                .write_all(&proto::Disconnect.encode())
                .expect("the test ends the session");
            writer.flush().ok();

            let told = broker.join().expect("the stub broker");
            // The two periodic rows are the same in both formats and are not what
            // this grades, so they are out of the way of the one row that is.
            let frames: Vec<&(String, bool, Vec<u8>)> = told
                .published
                .iter()
                .filter(|(topic, ..)| !topic.ends_with("/status") && !topic.ends_with("/metrics"))
                .collect();
            assert_eq!(
                frames.len(),
                1,
                "{air:?}: exactly one row for one hearing: {:?}",
                told.published.iter().map(|(t, ..)| t).collect::<Vec<_>>()
            );
            let (topic, retain, payload) = (&frames[0].0, frames[0].1, &frames[0].2);
            match air {
                Air::Meshtastic => {
                    assert_eq!(topic, "shape/2/e/dmb/!f00d1a2b");
                    // Firmware publishes the envelope with retain=false (`MQTT.cpp`
                    // hands `false` for every queue entry): a stale frame that a
                    // late subscriber received on connect would be read as fresh
                    // traffic on the air.
                    assert!(!retain, "a heard frame is never retained");
                    assert_eq!(payload[0], 0x0a, "a protobuf, not JSON");
                }
                Air::Meshcore => {
                    assert_eq!(topic, "shape/rx");
                    assert!(!retain);
                    let row: serde_json::Value =
                        serde_json::from_slice(payload).expect("our own JSON row");
                    assert_eq!(row["text"], serde_json::Value::Null, "no key asked");
                    assert_eq!(row["seq"], 2, "the snoop ring's own cursor");
                    assert_eq!(row["protocol"], "meshcore");
                }
            }
            assert!(
                told.text("shape/status")
                    .iter()
                    .any(|(retain, body)| *retain && body.contains("\"online\":true")),
                "the retained online record is ours in both shapes: {:?}",
                told.text("shape/status")
            );
            // And the periodic counter row describes the shape it is riding with,
            // so an operator reading either one learns which tree to subscribe to.
            let metrics = told.text("shape/metrics");
            let row: serde_json::Value =
                serde_json::from_str(&metrics[0].1).expect("the metrics row");
            assert_eq!(row["bus"]["format"], format.as_str());
            assert_eq!(
                row["bus"]["topics"],
                if format == BusFormat::Firmware {
                    "2/e"
                } else {
                    "rx"
                }
            );
        }
    }

    /// One MeshPacket identity is one envelope per gateway, however many copies
    /// of it the radio heard. Firmware dedups on `(from, id)` before it decodes
    /// (`PacketHistory::wasSeenRecently`), so a relayed or duplicate copy is
    /// never uploaded again — without this, meshmonitor showed one gateway repeating
    /// one telemetry frame five times under the same mesh packet id.
    #[test]
    fn a_reheard_meshtastic_packet_is_uplinked_once_per_gateway() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a free port");
        let port = listener.local_addr().expect("its address").port();
        let broker = stub_broker(listener);
        let shared = Arc::new(Shared::new("primary", Vec::new()));
        let cfg = Mqtt {
            meshtastic: crate::config::MqttMeshtastic {
                air: crate::config::MqttAir {
                    topic_root: "shape".into(),
                    client_id: None,
                },
                ..Default::default()
            },
            ..mqtt(&format!("127.0.0.1:{port}"))
        };
        let mut ses = Session::new(SessionArgs {
            mqtt: &cfg,
            cfg: &test_cfg("primary"),
            shared: shared.clone(),
            radio: "primary",
            shared_bus: false,
            broker: format!("127.0.0.1:{port}"),
            stop: Stop::default(),
            gateway: Some("!f00d1a2b".into()),
            air: Air::Meshtastic,
        })
        .expect("a session");
        let (mut writer, mut reader) = connect(
            &mut ses,
            &crate::config::MqttAddr {
                host: "127.0.0.1".into(),
                port,
            },
            None,
        )
        .expect("a connection");

        // The first hearing and the relayed copy carry the same `from`/`id`, so
        // only the first reaches the bus.
        shared.push_snoop(snoop_row(Some("first hearing")));
        let mut relayed = snoop_row(Some("relayed copy"));
        relayed.dup = true;
        shared.push_snoop(relayed);
        ses.tick(&mut writer, &mut reader).expect("one tick");
        writer
            .write_all(&proto::Disconnect.encode())
            .expect("the test ends the session");
        writer.flush().ok();

        let told = broker.join().expect("the stub broker");
        let frames: Vec<_> = told
            .published
            .iter()
            .filter(|(topic, ..)| !topic.ends_with("/status") && !topic.ends_with("/metrics"))
            .collect();
        assert_eq!(
            frames.len(),
            1,
            "one MeshPacket id must go up once per gateway: {:?}",
            told.published.iter().map(|(t, ..)| t).collect::<Vec<_>>()
        );
        assert_eq!(frames[0].0, "shape/2/e/dmb/!f00d1a2b");
    }

    /// The dedup key is the firmware pair exactly: `(from, id)`, with `id == 0`
    /// exempt because `PacketHistory` treats it as not floodable.
    #[test]
    fn the_uplink_dedup_key_is_the_firmware_pair_and_exempts_id_zero() {
        let mut row = snoop_row(Some("hello"));
        assert_eq!(uplink_key(&row), Some((0x4089_3FB6, 0x1a2b_3c4d)));
        row.id = Some("00000000".into());
        assert_eq!(
            uplink_key(&row),
            None,
            "firmware exempts id 0 from PacketHistory, so it is never deduped here"
        );
        row.id = None;
        assert_eq!(uplink_key(&row), None, "no id, no dedup key");
    }

    /// A still-encrypted broadcast is counted, never published under its header
    /// hash. Firmware uploads only a hearing it decoded (`Router.cpp:1667-1692`);
    /// the `0x9E` channel meshmonitor showed was our publisher uploading an unopened
    /// frame with the hash where the channel name belongs.
    #[test]
    fn a_still_encrypted_broadcast_is_counted_not_published() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a free port");
        let port = listener.local_addr().expect("its address").port();
        let broker = stub_broker(listener);
        let shared = Arc::new(Shared::new("primary", Vec::new()));
        let cfg = Mqtt {
            meshtastic: crate::config::MqttMeshtastic {
                air: crate::config::MqttAir {
                    topic_root: "shape".into(),
                    client_id: None,
                },
                ..Default::default()
            },
            ..mqtt(&format!("127.0.0.1:{port}"))
        };
        let mut ses = Session::new(SessionArgs {
            mqtt: &cfg,
            cfg: &test_cfg("primary"),
            shared: shared.clone(),
            radio: "primary",
            shared_bus: false,
            broker: format!("127.0.0.1:{port}"),
            stop: Stop::default(),
            gateway: Some("!f00d1a2b".into()),
            air: Air::Meshtastic,
        })
        .expect("a session");
        let (mut writer, mut reader) = connect(
            &mut ses,
            &crate::config::MqttAddr {
                host: "127.0.0.1".into(),
                port,
            },
            None,
        )
        .expect("a connection");

        shared.push_snoop(snoop_row(None));
        ses.tick(&mut writer, &mut reader).expect("one tick");
        writer
            .write_all(&proto::Disconnect.encode())
            .expect("the test ends the session");
        writer.flush().ok();

        let told = broker.join().expect("the stub broker");
        let frames: Vec<_> = told
            .published
            .iter()
            .filter(|(topic, ..)| !topic.ends_with("/status") && !topic.ends_with("/metrics"))
            .collect();
        assert!(
            frames.is_empty(),
            "an unopened broadcast has no channel name: {:?}",
            told.published.iter().map(|(t, ..)| t).collect::<Vec<_>>()
        );
        assert_eq!(
            ses.skips.get("not_decrypted"),
            Some(&1),
            "the skip tally is where an unopened hearing is counted"
        );
    }

    /// A firmware-shaped run with nothing to say publishes nothing on `2/e/` and
    /// says why in its own metrics row — the difference between a quiet air and a
    /// shape that cannot carry what was heard.
    #[test]
    fn the_skips_that_keep_2e_empty_are_counted_not_dropped() {
        let shared = Arc::new(Shared::new("primary", Vec::new()));
        let cfg = Mqtt {
            meshtastic: crate::config::MqttMeshtastic {
                air: crate::config::MqttAir {
                    topic_root: "quiet".into(),
                    client_id: None,
                },
                ..Default::default()
            },
            ..mqtt("tcp://127.0.0.1:1883")
        };
        let mut ses = Session::new(SessionArgs {
            mqtt: &cfg,
            cfg: &test_cfg("primary"),
            shared: shared.clone(),
            radio: "primary",
            shared_bus: false,
            broker: "127.0.0.1:1883".into(),
            stop: Stop::default(),
            // A run whose file names no `[device] node_id`, `[mqtt] gateway_id` or
            // existing `[nodeinfo]` key: `start()` resolves that chain and hands
            // the answer here, and this is the `None` it hands.
            gateway: None,
            air: Air::Meshtastic,
        })
        .expect("a session");
        assert_eq!(ses.format, BusFormat::Firmware, "the Meshtastic shape");
        assert!(ses.gateway.is_none(), "a default config names no node id");

        // Every reason in one walk, so the tally is the whole story.
        ses.skips.insert("no_gateway_id", 4);
        ses.skips.insert("meshcore", 2);
        let row: serde_json::Value =
            serde_json::from_str(&ses.metrics_json()).expect("our own metrics row");
        assert_eq!(row["bus"]["format"], "firmware");
        assert_eq!(row["bus"]["encryption"], true);
        assert_eq!(row["bus"]["topics"], "2/e");
        assert_eq!(row["bus"]["gateway"], serde_json::Value::Null);
        assert_eq!(row["bus"]["skipped"]["no_gateway_id"], 4);
        assert_eq!(row["bus"]["skipped"]["meshcore"], 2);
    }

    /// The RFC 3339 conversion the ingestor requires (epoch integers are
    /// not accepted), pinned on known epochs including a leap day.
    #[test]
    fn rfc3339_utc_names_the_right_day() {
        assert_eq!(rfc3339_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339_utc(1_704_067_200), "2024-01-01T00:00:00Z");
        assert_eq!(rfc3339_utc(1_709_164_800), "2024-02-29T00:00:00Z");
        assert_eq!(rfc3339_utc(1_767_225_600), "2026-01-01T00:00:00Z");
        assert_eq!(rfc3339_utc(1_764_400_000), "2025-11-29T07:06:40Z");
    }

    /// A MeshCore snoop row becomes the `meshcoretomqtt` packet document:
    /// the complete frame as hex, an RFC 3339 timestamp, and the measured
    /// levels — nothing decoded, nothing invented.
    #[test]
    fn a_meshcore_row_becomes_a_raw_hex_packet() {
        let mut row = SnoopEntry {
            seq: 9,
            ts: 1_767_225_600,
            protocol: "meshcore".into(),
            slot: "meshcore-us".into(),
            kind: "text".into(),
            decoded: true,
            dup: false,
            tried_default: false,
            len: 5,
            rssi: Some(-93),
            snr: Some(-5.25),
            text: Some("plaintext must not ride along".into()),
            raw: Some(vec![0x15, 0x01, 0x4d, 0xaa, 0xbb]),
            ..Default::default()
        };
        let body: serde_json::Value =
            serde_json::from_str(&corescope_packet_payload(&row, "rr-directional").unwrap())
                .unwrap();
        assert_eq!(body["raw"], json!("15014daabb"));
        assert_eq!(body["timestamp"], json!("2026-01-01T00:00:00Z"));
        assert_eq!(body["rssi"], json!(-93));
        assert_eq!(body["snr"], json!(-5.25));
        assert_eq!(body["origin"], json!("rr-directional"));
        assert!(
            body.get("text").is_none() && body.get("seq").is_none(),
            "the packet document carries no decoded or snoop fields: {body}"
        );
        // Unmeasured levels are absent, never zero.
        row.rssi = None;
        row.snr = None;
        let body: serde_json::Value =
            serde_json::from_str(&corescope_packet_payload(&row, "rr-directional").unwrap())
                .unwrap();
        assert!(body.get("rssi").is_none() && body.get("snr").is_none());
        // A row without retained bytes, or a Meshtastic row, is not a packet.
        row.raw = None;
        assert!(corescope_packet_payload(&row, "rr-directional").is_none());
        row.raw = Some(vec![0x15]);
        row.protocol = "meshtastic".into();
        assert!(corescope_packet_payload(&row, "rr-directional").is_none());
    }

    /// The status document says only what the daemon measures: no battery,
    /// no cumulative RX airtime (the condition rings hold a window only),
    /// and `status: "online"` with a fresh RFC 3339 timestamp.
    #[test]
    fn the_corescope_status_says_only_what_is_measured() {
        let shared = Arc::new(Shared::new("primary", Vec::new()));
        let body: serde_json::Value = serde_json::from_str(&corescope_status_payload(
            &shared,
            "rr-directional",
            "primary",
        ))
        .unwrap();
        assert_eq!(body["origin"], json!("rr-directional"));
        assert_eq!(body["status"], json!("online"));
        assert_eq!(body["role"], json!("repeater"));
        assert_eq!(body["radio"], json!("primary"));
        assert_eq!(body["model"], json!("rustrepeater"));
        assert!(body["firmware"].as_str().is_some_and(|v| !v.is_empty()));
        assert!(
            body["timestamp"].as_str().is_some_and(|t| t.ends_with('Z')),
            "{body}"
        );
        assert_eq!(body["stats"]["packets_recv"], json!(0));
        assert_eq!(body["stats"]["packets_sent"], json!(0));
        assert_eq!(body["stats"]["tx_air_secs"], json!(0));
        assert!(body["stats"].get("battery_mv").is_none());
        assert!(body["stats"].get("rx_air_secs").is_none());
        assert!(
            body["stats"].get("noise_floor").is_none(),
            "no idle-air measurement yet, so no floor is claimed: {body}"
        );
    }

    /// End to end through a stub broker: two hearings of the same frame —
    /// a duplicate, which the main MeshCore session would dedup — both go
    /// out as `packet` publishes, non-retained, and the status goes out
    /// non-retained too. The client id is the corescope one, not `…-mc`.
    #[test]
    fn corescope_publishes_every_hearing_and_a_non_retained_status() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a free port");
        let port = listener.local_addr().expect("its address").port();
        let broker = stub_broker(listener);
        let shared = Arc::new(Shared::new("primary", Vec::new()));
        let cfg: Config = toml::from_str(&format!(
            r#"
[radio]
name = "primary"
backend = "sim"

[radio.sim]
medium = "corescope-test"
node = 0

[slot]
name = "meshcore-us"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5

[mqtt]
url = "mqtt://127.0.0.1:{port}"

[mqtt.meshcore.corescope]
enabled = true
region = "EWR"
observer_id = "rr-directional"
"#
        ))
        .expect("the test config parses");
        let addr = crate::config::MqttAddr {
            host: "127.0.0.1".into(),
            port,
        };
        let mut ses = corescope_session(&cfg, shared.clone(), Stop::default(), "primary", &addr)
            .expect("a corescope session");
        assert!(
            ses.client_id.starts_with("rustrepeater-primary-corescope-"),
            "its own client id, distinct from the -mc session: {}",
            ses.client_id
        );
        assert_eq!(ses.root, "meshcore/EWR/rr-directional");
        let (mut writer, mut reader) =
            corescope_session_connect(&mut ses, &addr, None).expect("a connection");

        let hearing = |dup: bool| {
            let mut row = SnoopEntry {
                seq: 1,
                ts: 1_767_225_600,
                protocol: "meshcore".into(),
                slot: "meshcore-us".into(),
                kind: "text".into(),
                decoded: false,
                dup,
                tried_default: false,
                len: 5,
                rssi: Some(-93),
                snr: Some(-5.25),
                raw: Some(vec![0x15, 0x01, 0x4d, 0xaa, 0xbb]),
                ..Default::default()
            };
            if dup {
                row.ts += 1;
            }
            row
        };
        shared.push_snoop(hearing(false));
        shared.push_snoop(hearing(true));
        ses.tick(&mut writer, &mut reader).expect("one tick");
        writer
            .write_all(&proto::Disconnect.encode())
            .expect("the test ends the session");
        writer.flush().ok();

        let told = broker.join().expect("the stub broker");
        let packets: Vec<_> = told
            .published
            .iter()
            .filter(|(topic, ..)| topic == "meshcore/EWR/rr-directional/packet")
            .collect();
        assert_eq!(
            packets.len(),
            2,
            "every hearing, duplicates included: {:?}",
            told.published.iter().map(|(t, ..)| t).collect::<Vec<_>>()
        );
        assert!(
            packets.iter().all(|(_, retain, _)| !retain),
            "packets are never retained"
        );
        let first: serde_json::Value =
            serde_json::from_slice(&packets[0].2).expect("a packet document");
        assert_eq!(first["raw"], json!("15014daabb"));
        let status = told.text("meshcore/EWR/rr-directional/status");
        assert_eq!(status.len(), 1, "the connect-time status only");
        assert!(!status[0].0, "the status is non-retained");
        assert!(
            status[0].1.contains("\"status\":\"online\""),
            "{}",
            status[0].1
        );
        assert!(
            told.published
                .iter()
                .all(|(topic, ..)| !topic.starts_with("rustrepeater/")),
            "nothing under the existing feed's tree: {:?}",
            told.published.iter().map(|(t, ..)| t).collect::<Vec<_>>()
        );
    }

    /// `start()` with `[mqtt]` off but corescope on still spawns the one
    /// session: the opt-in is its own gate, and the existing feed stays
    /// silent. Proven by the stub seeing a status and a DISCONNECT and
    /// nothing else.
    #[test]
    fn start_spawns_corescope_alone_when_the_main_bus_is_off() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a free port");
        let port = listener.local_addr().expect("its address").port();
        let broker = stub_broker(listener);
        let cfg: Config = toml::from_str(&format!(
            r#"
[radio]
name = "primary"
backend = "sim"

[radio.sim]
medium = "corescope-alone-test"
node = 0

[slot]
name = "meshcore-us"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5

[mqtt]
enabled = false
url = "mqtt://127.0.0.1:{port}"

[mqtt.meshcore.corescope]
enabled = true
region = "EWR"
observer_id = "rr-alone"
"#
        ))
        .expect("the test config parses");
        let shared = Arc::new(Shared::new("primary", Vec::new()));
        let stop = Stop::default();
        let publisher = crate::mqtt::start(&cfg, shared.clone(), stop.clone())
            .expect("a start")
            .expect("a publisher: the corescope session alone");
        // Wait until the thread has actually connected (its event-ring
        // line) before stopping: stopping first would leave the stub
        // waiting in `accept()` for a connection that never comes.
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let (rows, _) = shared.events_after(0, 256, Some("mqtt"));
            if rows.iter().any(|e| e.line.contains("corescope: connected")) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the corescope session never connected"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        stop.request();
        assert!(publisher.finish(GOODBYE_GRACE), "the session ended");
        let told = broker.join().expect("the stub broker");
        assert!(told.saw_disconnect);
        assert_eq!(
            told.published.len(),
            1,
            "only the connect-time status: {:?}",
            told.published.iter().map(|(t, ..)| t).collect::<Vec<_>>()
        );
        assert_eq!(told.published[0].0, "meshcore/EWR/rr-alone/status");
        assert!(!told.published[0].1, "non-retained");
    }

    /// What a stub broker saw, in the order it arrived on the wire.
    struct Told {
        /// `(topic, retain, payload)` for every PUBLISH, oldest first. The payload
        /// is bytes, not a `String`: in the firmware shape a PUBLISH's payload is a
        /// protobuf, and a `from_utf8_lossy` on the way in would replace the very
        /// bytes the test exists to grade.
        published: Vec<(String, bool, Vec<u8>)>,
        /// The CONNECT's own bytes, because our codec is a client's and does not
        /// parse one (§2.2.1 has `decode` report it as `Other { kind: 1 }`).
        connect: Vec<u8>,
        saw_disconnect: bool,
    }

    impl Told {
        /// One publish's payload as text, for the rows that are JSON.
        fn text(&self, topic: &str) -> Vec<(bool, String)> {
            self.published
                .iter()
                .filter(|(t, ..)| t == topic)
                .map(|(_, retain, bytes)| (*retain, String::from_utf8_lossy(bytes).into_owned()))
                .collect()
        }
    }

    /// A broker that does nothing but listen: answer the CONNECT, record every
    /// PUBLISH, acknowledge QoS 1, and stop at the DISCONNECT.
    ///
    /// It reads the CONNECT's bytes by hand (header, length varint, body) for the
    /// reason in [`Told::connect`]: the one thing worth asserting about that packet
    /// is what it *carries*, and the Will is in its payload. Everything after it is
    /// decoded with our own codec, which is the same framing the real brokers speak.
    fn stub_broker(listener: std::net::TcpListener) -> std::thread::JoinHandle<Told> {
        std::thread::spawn(move || {
            use std::io::{BufReader, Read, Write};
            let (stream, _) = listener.accept().expect("a connection");
            stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .expect("a read timeout");
            let mut reader = BufReader::new(stream.try_clone().expect("a second handle"));
            let mut writer = stream;
            let mut told = Told {
                published: Vec::new(),
                connect: Vec::new(),
                saw_disconnect: false,
            };

            reader.read_exact(&mut [0u8; 1]).expect("a fixed header");
            let mut len = 0usize;
            for shift in 0..4 {
                let mut byte = [0u8; 1];
                reader.read_exact(&mut byte).expect("a length byte");
                len |= ((byte[0] & 0x7f) as usize) << (7 * shift);
                if byte[0] & 0x80 == 0 {
                    break;
                }
            }
            let mut body = vec![0u8; len];
            reader.read_exact(&mut body).expect("a CONNECT");
            told.connect = body;
            // `20 02 00 00`: CONNACK, no session resumed, accepted (§3.2.2).
            writer
                .write_all(&[0x20, 0x02, 0x00, 0x00])
                .expect("CONNACK");
            writer.flush().ok();

            loop {
                match proto::decode(&mut reader) {
                    Ok(Packet::Publish(p)) => {
                        if let Some(pid) = p.pid {
                            writer
                                .write_all(&proto::PubAck(pid).encode())
                                .expect("PUBACK");
                            writer.flush().ok();
                        }
                        told.published.push((p.topic, p.retain, p.payload));
                    }
                    // §3.14: only a client sends DISCONNECT, so an unnamed type 14
                    // is the session ending on purpose rather than on the floor.
                    Ok(other) if other.kind() == 14 => {
                        told.saw_disconnect = true;
                        return told;
                    }
                    Ok(_) => {}
                    Err(e) => panic!("the publisher stopped mid-session: {e}"),
                }
            }
        })
    }

    /// The ordering the clean-stop mechanism exists for (fact 40).
    ///
    /// The retained `online:false` has to reach the broker **before** the
    /// DISCONNECT: a broker told the session is over does not accept a later write
    /// for that topic, so a daemon that stopped politely would be *remembered* as
    /// one that died, with its Last Will (`connection-lost`) as the only offline
    /// evidence anyone has. A real broker is the only instrument for that, so the
    /// test is the broker. The stop is parked before the session runs, which makes
    /// the whole question about order rather than about a clock.
    #[test]
    fn a_clean_stop_publishes_the_goodbye_before_it_disconnects() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a free port");
        let port = listener.local_addr().expect("its address").port();
        let broker = stub_broker(listener);

        let stop = Stop::default();
        let shared = std::sync::Arc::new(Shared::new("primary", Vec::new()));
        let cfg = Mqtt {
            // QoS 1, so "published" means the broker took the bytes and answered
            // with a PUBACK, not merely that our socket accepted them.
            qos: 1,
            meshcore: crate::config::MqttMeshcore {
                air: crate::config::MqttAir {
                    topic_root: "gbye".into(),
                    client_id: None,
                },
                ..Default::default()
            },
            ..mqtt(&format!("127.0.0.1:{port}"))
        };
        let mut ses = Session::new(SessionArgs {
            mqtt: &cfg,
            cfg: &test_cfg("primary"),
            shared,
            radio: "primary",
            shared_bus: false,
            broker: format!("127.0.0.1:{port}"),
            stop: stop.clone(),
            // JSON shape on purpose: this test is about the order of the goodbye,
            // and the JSON rows are the shape that publishes something for every
            // hearing, so a `2/e/` skip could not be mistaken for the ordering
            // under test.
            gateway: None,
            air: Air::Meshcore,
        })
        .expect("session");
        stop.request();
        session(
            &mut ses,
            &crate::config::MqttAddr {
                host: "127.0.0.1".into(),
                port,
            },
            None,
        )
        .expect("a session that ends in a clean stop");

        let told = broker.join().expect("the stub broker");
        assert!(told.saw_disconnect, "the DISCONNECT ended the session");
        let connect = String::from_utf8_lossy(&told.connect).into_owned();
        assert!(
            connect.contains("gbye/status") && connect.contains("connection-lost"),
            "the CONNECT pinned its Last Will on the status topic: {connect}"
        );

        let status = told.text("gbye/status");
        assert_eq!(
            status.len(),
            2,
            "an online record and a goodbye: {status:?}"
        );
        // Both retained: this topic *is* the answer to "is it up", asked at any
        // moment, including after the run is over (fact 40).
        assert!(status[0].0 && status[1].0, "both status rows are retained");
        assert!(
            status[0].1.contains("\"online\":true"),
            "the first says online: {}",
            status[0].1
        );
        assert!(
            status[1].1.contains("\"online\":false")
                && status[1].1.contains("\"reason\":\"clean\""),
            "the goodbye is the clean record, not the Will's wording: {}",
            status[1].1
        );
        // And it is the last thing said: nothing may follow the goodbye, because
        // anything that does has raced past the DISCONNECT into a closed session.
        assert_eq!(
            told.published.last().map(|(topic, ..)| topic.as_str()),
            Some("gbye/status"),
            "the goodbye was the final publish: {:?}",
            told.published
        );
    }

    /// The chip's receipt is carried when the line has one and *absent* when it
    /// does not, in both cases exactly as the daemon wrote it (fact 32).
    #[test]
    fn the_tx_row_carries_the_chip_receipt_when_its_line_has_one() {
        let row = |line: &str| crate::server::LogEvent {
            seq: 7,
            ts: 1_750_000_007,
            kind: "tx".into(),
            line: line.into(),
        };
        let relay = tx_payload(
            "primary",
            &row("  on air slot meshcore-us MC len=38 prio=Relay airtime=760ms mode=0x20 irq=0x0001 f=15017d")
        );
        assert_eq!(relay["chip"]["mode"], "0x20");
        assert_eq!(relay["chip"]["irq"], "0x0001");
        assert_eq!(
            relay["line"],
            "  on air slot meshcore-us MC len=38 prio=Relay airtime=760ms mode=0x20 irq=0x0001 f=15017d"
        );

        // A refused transmit keeps its own fingerprint rather than being dropped:
        // `irq=0x0000` against a cleared register is the whole point of fact 32.
        let refused = tx_payload(
            "primary",
            &row("  on air slot a len=1 mode=0x50 irq=0x0000 f=00"),
        );
        assert_eq!(refused["chip"]["mode"], "0x50");
        assert_eq!(refused["chip"]["irq"], "0x0000");

        // A line that carries no receipt gets no field: absent, not zero, not
        // "0x0000". No on-air path writes such a line today — `emit_frame` appends
        // the receipt for all three kinds — so this is the shape a future
        // receipt-less line must keep, and it is why the field is `Option`.
        let send = tx_payload(
            "primary",
            &row("  tx mt ch=\"lab\" hash=6F id=14F3429D \"hi\""),
        );
        assert_eq!(send["kind"], json!("tx"));
        assert!(send.get("chip").is_none(), "{send}");
    }

    #[test]
    fn the_tx_feed_is_on_air_receipts_and_nothing_else() {
        let ev = |kind: &str| crate::server::LogEvent {
            seq: 12,
            ts: 1_750_000_012,
            kind: kind.into(),
            line: "on air slot meshcore-us len=38 mode=0x20 irq=0x0001".into(),
        };
        let body = tx_payload("primary", &ev("tx"));
        assert_eq!(body["kind"], json!("tx"));
        assert_eq!(body["radio"], json!("primary"));
        assert_eq!(body["seq"], json!(12));

        // Receipts: the four kinds `push_tx` emits after a burst.
        assert_eq!(ON_AIR_KINDS, ["tx", "mc-adv", "nodeinfo", "position"]);
        for on in ON_AIR_KINDS {
            assert!(is_on_air(on), "{on} is a receipt");
        }

        // And everything else stays off the topic. The failures first: a transmit
        // means bits left the chip (fact 32). Then the decisions — `tx-mt` and
        // `tx-mc` were in this list once, and both kinds include lines that are
        // explicitly a *refusal*: "mc fwd skip: path full" and
        // "bridge drop -> slot … (duty budget …)".
        for not in [
            "tx-err",
            "tx-refused",
            "mc-adv-err",
            "nodeinfo-err",
            // The third scheduled branch's failure kind. Emitted as `tx-err` in
            // the `Ok`-arm's `Err` today *and* as `position-err` when the frame
            // never got built, so both spellings must stay off the bus.
            "position-err",
            "tx-mt",
            "tx-mc",
            "bridge",
            "mt-err",
            "mc-err",
            "rx",
            "state",
            "warn",
        ] {
            assert!(!is_on_air(not), "{not} is not an on-air receipt");
        }
    }

    #[test]
    fn the_offline_status_says_only_what_is_true_about_a_dead_process() {
        let will: serde_json::Value = serde_json::from_str(&offline_status(
            "up",
            "rustrepeater-up",
            1_750_000_000,
            Why::Will,
        ))
        .unwrap();
        let clean: serde_json::Value = serde_json::from_str(&offline_status(
            "up",
            "rustrepeater-up",
            1_750_000_010,
            Why::Clean,
        ))
        .unwrap();
        assert_eq!(will["online"], json!(false));
        assert_eq!(clean["online"], json!(false));
        assert_eq!(will["reason"], json!("connection-lost"));
        assert_eq!(clean["reason"], json!("clean"));
        assert_eq!(will["ts"], json!(1_750_000_000));
        assert_eq!(will["radio"], json!("up"));
        assert_eq!(will["client_id"], json!("rustrepeater-up"));

        // Both are retained and may be read hours later. A counter in them would
        // be frozen at an arbitrary instant of the run and read as current.
        for key in [
            "rx",
            "tx",
            "relayed",
            "neighbours",
            "duty",
            "slots",
            "stats",
        ] {
            assert!(will.get(key).is_none(), "the will carries {key}");
            assert!(clean.get(key).is_none(), "the clean record carries {key}");
        }
    }

    #[test]
    fn an_identity_side_on_the_bus_never_names_a_file() {
        let id = crate::server::IdentitySide {
            enabled: true,
            armed: true,
            node_id: Some("f00d1a2b".into()),
            name: Some("bench".into()),
            short_name: Some("BEN".into()),
            interval_s: 10_800,
            sent: 2,
            last_epoch: Some(1_749_900_000),
            next_epoch: Some(1_750_000_000),
            slot: Some("longfast-us".into()),
            slot_source: Some("plan".into()),
            channel: Some("dmb".into()),
            channel_hash: Some(0x78),
            role: Some(3),
            key: Some("/var/lib/rustrepeater/mt-identity.key".into()),
            public_key: Some("aa55…".into()),
            id: None,
            kind: None,
        };
        let body = side(&id);
        assert_eq!(body["node_id"], json!("f00d1a2b"));
        assert_eq!(body["role"], json!(3));
        assert_eq!(body["slot_source"], json!("plan"));
        assert_eq!(body["next_epoch"], json!(1_750_000_000));
        // `/api/status` answers the path because the reader there is the operator
        // fixing its permissions. A broker on another host is not.
        assert!(body.get("key").is_none(), "a path is not for the bus");

        assert_eq!(side(&crate::server::IdentitySide::default()), json!(null));
    }

    #[test]
    fn a_shared_bus_names_everything_per_radio_and_per_airframe() {
        // MQTT-3.1.4-2: one identifier on two connections is a disconnect loop,
        // and one retained `status` topic on two radios is a document that lies.
        // The bus is per airframe, so both dimensions get their own level.
        let m = mqtt("mqtt://127.0.0.1:1883");
        let solo = test_cfg("primary");
        assert_eq!(
            m.root_for("up", true, Air::Meshcore, &solo),
            "rustrepeater/meshcore/up"
        );
        assert_eq!(
            m.root_for("down", true, Air::Meshcore, &solo),
            "rustrepeater/meshcore/down"
        );
        assert!(
            m.client_id_for("up", true, Air::Meshcore)
                .starts_with("rustrepeater-up-mc-up-"),
            "a fabric id carries the airframe suffix and the radio level, plus \
             the per-run token"
        );
        assert!(m
            .client_id_for("down", true, Air::Meshcore)
            .starts_with("rustrepeater-down-mc-down-"));
        // The normal deployment — one radio — gets no extra topic level.
        assert_eq!(
            m.root_for("primary", false, Air::Meshcore, &solo),
            "rustrepeater/meshcore"
        );
        // And the Meshtastic session's root is firmware's `msh`, not the
        // project's own root: a stock client subscribes under `msh/`.
        assert_eq!(m.root_for("primary", false, Air::Meshtastic, &solo), "msh");
    }

    #[test]
    fn tls_is_refused_rather_than_downgraded() {
        // The failure this prevents is a remote broker silently becoming cleartext
        // because this build has no TLS.
        for scheme in ["mqtts", "ssl", "tls"] {
            let err = mqtt(&format!("{scheme}://broker.example:8883"))
                .broker()
                .unwrap_err()
                .to_string();
            assert!(err.contains("TLS"), "{scheme}: {err}");
        }
        let ok = mqtt("mqtt://broker.example:1883").broker().unwrap();
        assert_eq!((ok.host.as_str(), ok.port), ("broker.example", 1883));
    }

    #[test]
    fn the_url_forms_the_publisher_accepts() {
        let cases = [
            ("mqtt://127.0.0.1:1883", ("127.0.0.1".to_string(), 1883)),
            ("tcp://localhost", ("localhost".to_string(), 1883)),
            ("  127.0.0.1:1884 ", ("127.0.0.1".to_string(), 1884)),
            ("mqtt://[::1]:1883/", ("::1".to_string(), 1883)),
        ];
        for (url, want) in cases {
            let got = mqtt(url).broker().unwrap_or_else(|e| panic!("{url}: {e}"));
            assert_eq!((got.host, got.port), want, "{url}");
        }
    }

    #[test]
    fn credentials_in_the_url_are_refused_not_stripped() {
        // Stripping them would still put them in the run log and in every error
        // line that quotes the URL, which is why `[mqtt] username`/`password`
        // and `password_env` exist instead.
        let err = mqtt("mqtt://sue:hunter2@broker:1883")
            .broker()
            .unwrap_err()
            .to_string();
        assert!(err.contains("password_env"), "{err}");
        assert!(
            !err.contains("hunter2"),
            "the refusal must not repeat the secret: {err}"
        );
    }

    /// A named variable that is not set is **not** an error any more (operator
    /// instruction, 2026-12-20: the password is a config field, not an env
    /// requirement). With no stored password either, the run simply carries no
    /// credential — it starts and connects without one, and a broker that needs a
    /// password says so on the bus row rather than the daemon refusing to boot.
    #[test]
    fn a_named_password_env_that_is_unset_resolves_to_no_password() {
        let mut m = mqtt("mqtt://127.0.0.1:1883");
        m.password_env = Some("RR_MQTT_PASSWORD_DEFINITELY_UNSET".into());
        assert_eq!(m.resolve_password().unwrap(), None);
    }

    /// The same, with a stored password beside the unset name: the stored
    /// password is what the run carries. The env name is an optional override,
    /// not a requirement.
    #[test]
    fn an_unset_password_env_with_a_stored_password_uses_the_stored_one() {
        let mut m = mqtt("mqtt://127.0.0.1:1883");
        m.password_env = Some("RR_MQTT_PASSWORD_DEFINITELY_UNSET".into());
        m.password = Some("file-stored-secret".into());
        assert_eq!(
            m.resolve_password().unwrap().as_deref(),
            Some("file-stored-secret")
        );
    }

    /// The file's own key: `password` alone is the credential, with no env name.
    #[test]
    fn a_stored_password_resolves_without_an_env_name() {
        let mut m = mqtt("mqtt://127.0.0.1:1883");
        m.password = Some("file-stored-secret".into());
        assert_eq!(
            m.resolve_password().unwrap().as_deref(),
            Some("file-stored-secret")
        );
    }

    /// The environment outranks the file when its variable is set — fact 42's
    /// design: the variable's *name* is the only credential the API may print,
    /// so it is also the credential the run prefers.
    #[test]
    fn the_environment_outranks_the_stored_password() {
        // A name no other test can collide with, removed again so a failing
        // assert does not leak it into the next test.
        let name = "RR_MQTT_OUTRANKS_TEST_ONLY";
        std::env::set_var(name, "env-secret");
        let mut m = mqtt("mqtt://127.0.0.1:1883");
        m.password_env = Some(name.into());
        m.password = Some("file-stored-secret".into());
        let got = m.resolve_password();
        std::env::remove_var(name);
        assert_eq!(got.unwrap().as_deref(), Some("env-secret"));
    }

    /// The ticket's shape: the file names a variable the service manager never
    /// exported, and a stored password is what the run carries instead of a dead
    /// bus. The route keeps this combination from being *written* (a password
    /// write removes the dead name), but a file that already holds both must not
    /// stay down because of it.
    #[test]
    fn a_stored_password_is_the_fallback_when_the_named_variable_is_unset() {
        let mut m = mqtt("mqtt://127.0.0.1:1883");
        m.password_env = Some("RR_MQTT_PASSWORD_DEFINITELY_UNSET".into());
        m.password = Some("file-stored-secret".into());
        assert_eq!(
            m.resolve_password().unwrap().as_deref(),
            Some("file-stored-secret")
        );
    }

    #[test]
    fn an_off_publisher_has_no_business_connecting() {
        assert!(!Mqtt::default().on());
        // Enabled with no URL is not "on": `validate` refuses it, and `on()` is
        // what the engine asks, so a half-written table cannot start a thread.
        // Enabled with no URL is not "on": `validate` refuses it, and `on()` is
        // what the engine asks, so a half-written table cannot start a thread.
        let mut m = Mqtt {
            enabled: true,
            ..Default::default()
        };
        assert!(!m.on());
        m.url = Some("   ".into());
        assert!(!m.on());
    }

    #[test]
    fn the_on_air_kinds_are_the_receipts_the_engine_pushes() {
        // Read from the engine rather than restating a list: the first version of
        // this test asserted `tx-mt` and `tx-mc` belonged on the topic, which is
        // exactly how a wrong filter survives — the expectation is copied from the
        // constant instead of from the thing that produces the rows.
        let src = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/engine.rs"))
            .expect("engine.rs is a sibling module");
        let mut pushed = std::collections::BTreeSet::new();
        let mut at = 0;
        while let Some(i) = src[at..].find("push_tx(\"") {
            let start = at + i + "push_tx(\"".len();
            let rest = &src[start..];
            let end = rest.find('"').expect("a closed literal");
            pushed.insert(rest[..end].to_string());
            at = start + end;
        }
        assert!(
            pushed.len() >= 6,
            "expected the receipts and failures: {pushed:?}"
        );
        // Every published kind is one the engine really pushes after a burst.
        for k in ON_AIR_KINDS {
            assert!(pushed.contains(*k), "{k} is published but never pushed");
        }
        // And every kind it pushes that is not a failure is published: a receipt
        // the bus does not carry would be a silent hole in the feed.
        for k in &pushed {
            let failure = k.ends_with("-err") || k == "tx-refused";
            if !failure {
                assert!(is_on_air(k), "the engine pushed `{k}` and the bus drops it");
            }
        }
        // A feed that counted the failures as transmits would claim traffic that
        // never left the chip (fact 32).
        for k in ["tx-err", "tx-refused", "mc-adv-err", "nodeinfo-err"] {
            assert!(!is_on_air(k), "{k} is a failure, not a TX");
        }
    }

    #[test]
    fn a_disabled_side_is_null_not_a_blank_row() {
        // `[nodeinfo]` off must not render as a node with an empty name.
        let v = side(&crate::server::IdentitySide::default());
        assert!(v.is_null());
        let v = side(&crate::server::IdentitySide {
            enabled: true,
            armed: true,
            node_id: Some("7d1b09".into()),
            name: Some("rustrepeater bench".into()),
            interval_s: 900,
            ..Default::default()
        });
        assert_eq!(v["node_id"], "7d1b09");
        assert_eq!(v["interval_s"], 900);
        // MeshCore adverts have no roles, and that stays absent rather than 0.
        assert!(v.get("role").is_some());
        assert_eq!(v["role"], serde_json::Value::Null);
    }
}
