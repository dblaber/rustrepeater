#!/bin/sh
# One live run, three read surfaces graded: the Web API, the MQTT bus, and the
# two scheduled identity broadcasts — on the simulated radio, so this emits no
# RF and is safe to run on a host that is also on air.
#
#   tools/mqtt-smoke/run.sh                        # broker 127.0.0.1:1883, or a throwaway
#   BROKER=10.0.1.9:1883 tools/mqtt-smoke/run.sh   # against your broker
#   SMOKE_QUICK=1 tools/mqtt-smoke/run.sh          # ~35 s, skip the second advert
#
# Every check grades an artefact — the HTTP reply, the file on disk, or the
# broker's copy of what we published — never the source. A `[FAIL]` here is
# about the running daemon. The point of running the three together is that they
# read the same `Shared`: if the bus and the API disagree about `sent`, one of
# them is inferring instead of being told.
#
# Needs `mosquitto_sub` (and `mosquitto` only to start a throwaway broker when
# the port is closed). Missing that client prints SKIP and exits 0: it is not a
# failure of the daemon.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../.." && pwd)

BROKER=${BROKER:-127.0.0.1:1883}
broker_host=${BROKER%:*}
broker_port=${BROKER##*:}
web_port=${SMOKE_WEB_PORT:-18098}
ctl_port=${SMOKE_CTL_PORT:-18798}
# Unique per run: two publishers on one root make every count here the sum of two
# daemons, which is a number about nothing.
root=${SMOKE_ROOT:-rr-smoke-$$}
tmp=$(mktemp -d)
daemon=''
sub=''
own_broker=''

cleanup() {
	[ -n "$sub" ] && kill "$sub" 2>/dev/null || true
	# Wait for it: a run that ends on a FAIL must not leave a publisher connected
	# to somebody's broker publishing onto their topic root.
	if [ -n "$daemon" ] && kill -0 "$daemon" 2>/dev/null; then
		kill "$daemon" 2>/dev/null || true
		n=0
		while kill -0 "$daemon" 2>/dev/null && [ "$n" -lt 40 ]; do
			n=$((n + 1))
			sleep 0.25
		done
		kill -9 "$daemon" 2>/dev/null || true
	fi
	[ -n "$own_broker" ] && kill "$own_broker" 2>/dev/null || true
	rm -rf "$tmp"
}
trap cleanup EXIT INT TERM

if ! command -v mosquitto_sub >/dev/null 2>&1; then
	echo "SKIP: no mosquitto_sub on PATH; the bus half of this check cannot be graded."
	exit 0
fi

echo "== build"
cargo build -q -p rr-daemon -p rr-cli
bin=$repo/target/debug/rustrepeater
cli=$repo/target/debug/rr-cli

port_open() {
	python3 - "$1" "$2" <<'PY'
import socket, sys
s = socket.socket()
s.settimeout(0.4)
try:
    s.connect((sys.argv[1], int(sys.argv[2])))
except OSError:
    sys.exit(1)
sys.exit(0)
PY
}

# Refuse to grade somebody else's daemon. A second publisher on one topic root is
# worse than no check at all: every count becomes the sum of two runs, and the
# broker evicts one of two clients that share an identifier (MQTT-3.1.4-2), which
# reads exactly like "the bus published nothing".
for p in "$web_port" "$ctl_port"; do
	if port_open 127.0.0.1 "$p"; then
		echo "FAIL: 127.0.0.1:$p is already answered — another daemon, or another"
		echo "      smoke run, is up. Stop it first, or pick other ports:"
		echo "      SMOKE_WEB_PORT=18198 SMOKE_CTL_PORT=18898 tools/mqtt-smoke/run.sh"
		exit 1
	fi
done

# A broker we start ourselves, on loopback only, bound to a port we picked: the
# check must not silently publish onto somebody else's bus with `allow_anonymous`
# on an interface they did not choose.
if port_open "$broker_host" "$broker_port"; then
	echo "== broker: using the one already listening on $BROKER"
else
	command -v mosquitto >/dev/null 2>&1 || {
		echo "FAIL: nothing on $BROKER and no mosquitto to start one"
		exit 1
	}
	cat >"$tmp/mosquitto.conf" <<EOF
listener 127.0.0.1 $broker_port
allow_anonymous true
persistence false
log_dest stderr
EOF
	mosquitto -c "$tmp/mosquitto.conf" >"$tmp/broker.log" 2>&1 &
	own_broker=$!
	i=0
	until port_open 127.0.0.1 "$broker_port"; do
		i=$((i + 1))
		[ "$i" -gt 40 ] && { echo "FAIL: throwaway broker never listened"; exit 1; }
		sleep 0.25
	done
	echo "== broker: started a throwaway on 127.0.0.1:$broker_port (its own, loopback only)"
	BROKER=127.0.0.1:$broker_port
fi

mkdir -p "$tmp/keys"
cat >"$tmp/smoke.toml" <<EOF
[device]
name = "rustrepeater-smoke"

[radio]
backend = "sim"

[radio.sim]
medium = "smoke"
node = 4

# Derived dwells (SF11/250 and SF7/62.5k), so no slot is blind at 128 B and the
# coverage table says so.
[slot]
name = "longfast-us"
protocol = "meshtastic"
freq_hz = 906875000
sf = 11
bw_khz = 250
cr = 5

[[slots]]
name = "meshcore-us"
protocol = "meshcore"
freq_hz = 910525000
sf = 7
bw_khz = 62
cr = 5

# A placeholder PSK, deliberately not the published default: the last check looks
# for this exact string on the bus and must not find it.
[channel]
name = "smoke"
psk_b64 = "AQIDBAUGBwgJCgsMDQ4PEA=="

[mc_advertise]
enabled = true
name = "rustrepeater smoke"
type = "repeater"
interval_s = 60
slot = "meshcore-us"
key = "$tmp/keys/mc.key"

[nodeinfo]
enabled = true
long_name = "rustrepeater smoke"
short_name = "SMK"
interval_s = 3600
slot = "longfast-us"
key = "$tmp/keys/mt.key"

[server]
port = $ctl_port

[web]
listen = "127.0.0.1:$web_port"

[mqtt]
enabled = true
url = "mqtt://$BROKER"
topic_root = "$root"
client_id = "rustrepeater-smoke-$$"
qos = 1
status_interval_s = 5
metrics_interval_s = 5
EOF

mosquitto_sub -h "$broker_host" -p "$broker_port" -v -t "$root/#" >"$tmp/bus.log" 2>&1 &
sub=$!
sleep 1
"$bin" run "$tmp/smoke.toml" >"$tmp/daemon.log" 2>&1 &
daemon=$!

echo "== daemon up; waiting for the API and the first advert"
i=0
until curl -fsS -o /dev/null "http://127.0.0.1:$web_port/api/status" 2>/dev/null; do
	i=$((i + 1))
	[ "$i" -gt 60 ] && { echo "FAIL: /api/status never answered"; tail -20 "$tmp/daemon.log"; exit 1; }
	sleep 0.5
done
sleep 6
curl -sS "http://127.0.0.1:$web_port/api/status" >"$tmp/status.json"
curl -sS "http://127.0.0.1:$web_port/api/config" >"$tmp/config.json"
curl -sS -X POST "http://127.0.0.1:$web_port/api/config/adverts" \
	-H 'content-type: application/json' -d '{"action":"disable"}' >"$tmp/adv.json"

# The toggles are a *file* write. A second advert after it is the proof the write
# did not retune the run that is already scanning — which is the whole contract
# these routes are built on, and only a run longer than the interval can show it.
if [ "${SMOKE_QUICK:-}" = 1 ]; then
	sleep 6
else
	echo "== waiting out a second advert (60 s) to prove the write left the schedule alone"
	sleep 60
fi

# Second read of the API *before* the stop, so the bus-vs-API comparison is
# between two views of the same live run, not one live and one already flushed.
curl -sS "http://127.0.0.1:$web_port/api/status" >"$tmp/status2.json"
curl -sS "http://127.0.0.1:$web_port/api/metrics?minutes=10" >"$tmp/metrics.json"

"$cli" ctl --port "$ctl_port" shutdown >"$tmp/ctl.log" 2>&1 || true
i=0
while kill -0 "$daemon" 2>/dev/null; do
	i=$((i + 1))
	[ "$i" -gt 60 ] && { echo "FAIL: the daemon did not leave on request"; break; }
	sleep 0.5
done
sleep 2
kill "$sub" 2>/dev/null || true
sub=''
mosquitto_sub -h "$broker_host" -p "$broker_port" -v -t "$root/status" -W 2 >"$tmp/retained.log" 2>&1 || true
cp "$tmp/smoke.toml" "$tmp/written.toml"

# --------------------------------------------------------------------------
# Stopping the way a supervisor does. The checks above stop the run through
# the socket; `docker stop` and `systemctl stop` send SIGTERM, and the whole
# point of the cooperative stop (state flushed, good-bye on the bus before the
# disconnect) is lost if that signal is not taken. A second signal must still
# leave now: an operator with a wedged run needs the escape hatch.
# --------------------------------------------------------------------------
echo "== stop by signal (what docker stop does)"
stop_root="rr-smoke-stop-$$"
cat >"$tmp/sig.toml" <<EOF
[device]
name = "rustrepeater smoke stop"

[radio]
backend = "sim"

[radio.sim]
medium = "smoke-stop-$$"
node = 1

[slot]
name = "longfast-us"
protocol = "meshtastic"
freq_hz = 906875000
sf = 11
bw_khz = 250
cr = 5

[state]
path = "$tmp/sigstate.json"

[server]
port = $ctl_port

[web]
listen = "127.0.0.1:$web_port"

[mqtt]
enabled = true
url = "mqtt://$BROKER"
topic_root = "$stop_root"
client_id = "rustrepeater-smoke-stop-$$"
status_interval_s = 2
EOF

mosquitto_sub -h "$broker_host" -p "$broker_port" -v -t "$stop_root/status" >"$tmp/sig_bus.log" 2>&1 &
sub=$!
sleep 0.5
"$bin" run "$tmp/sig.toml" >"$tmp/sig.log" 2>&1 &
daemon=$!
i=0
until curl -sf "http://127.0.0.1:$web_port/api/status" >/dev/null 2>&1; do
	i=$((i + 1))
	[ "$i" -gt 40 ] && break
	sleep 0.5
done
sleep 2
start_ms=$(date +%s%3N)
kill -TERM "$daemon"
i=0
while kill -0 "$daemon" 2>/dev/null; do
	i=$((i + 1))
	[ "$i" -gt 40 ] && break
	sleep 0.25
done
end_ms=$(date +%s%3N)
echo $((end_ms - start_ms)) >"$tmp/sig_exit_ms"
kill -0 "$daemon" 2>/dev/null && echo "still up 10 s after SIGTERM" >"$tmp/sig_stuck"
# The report tick that flushes state is every 30 s and this run is shorter than
# that, so a state file here can only be the one the exit path wrote.
test -f "$tmp/sigstate.json" && echo yes >"$tmp/sig_state_written" ||
	echo no >"$tmp/sig_state_written"
wait "$daemon" 2>/dev/null || true
sleep 1
kill "$sub" 2>/dev/null || true
sub=''
mosquitto_sub -h "$broker_host" -p "$broker_port" -v -t "$stop_root/status" -W 2 >"$tmp/sig_retained.log" 2>&1 || true

# And the loud version: two signals, and the run must not wait for the flush.
"$bin" run "$tmp/sig.toml" >"$tmp/sig_force.log" 2>&1 &
daemon=$!
i=0
until curl -sf "http://127.0.0.1:$web_port/api/status" >/dev/null 2>&1; do
	i=$((i + 1))
	[ "$i" -gt 40 ] && break
	sleep 0.5
done
kill -TERM "$daemon"
kill -TERM "$daemon" 2>/dev/null || true
i=0
while kill -0 "$daemon" 2>/dev/null; do
	i=$((i + 1))
	[ "$i" -gt 40 ] && break
	sleep 0.25
done
kill -0 "$daemon" 2>/dev/null && echo "a second SIGTERM did not leave" >"$tmp/sig_force_stuck"
wait "$daemon" 2>/dev/null || true

python3 - "$tmp" "$root" "$web_port" <<'PY'
import json, os, re, sys

tmp, root, web = sys.argv[1], sys.argv[2], sys.argv[3]
reads = lambda n: open(f"{tmp}/{n}", encoding="utf-8", errors="replace").read()

fails = 0


def check(name, ok, detail=""):
    global fails
    print(f"[{'PASS' if ok else 'FAIL'}] {name}" + (f" — {detail}" if detail else ""))
    if not ok:
        fails += 1


bus = reads("bus.log")
rows = {}
for line in bus.splitlines():
    m = re.match(rf"^{re.escape(root)}/([a-z]+) (.*)$", line)
    if not m:
        continue
    rows.setdefault(m.group(1), []).append(m.group(2))

status = json.loads(reads("status.json"))["data"]
# Read again just before the stop: the bus rows and this one describe the same
# live run, so a count that disagrees between them is a real disagreement.
status2 = json.loads(reads("status2.json"))["data"]
conf = json.loads(reads("config.json"))["data"]
adv = json.loads(reads("adv.json"))
idm = status["identity"]
mc, mt = idm["meshcore"], idm["meshtastic"]

check("GET /api/status answers the daemon's own clock", isinstance(status.get("now"), int),
      f"now={status.get('now')}")
check("both identity sides are answered, armed", mc["armed"] and mt["armed"])
check("the MeshCore advert went out (sent >= 1, timer set)",
      mc["sent"] >= 1 and bool(mc["next_epoch"]), f"sent={mc['sent']} next={mc['next_epoch']}")
check("node_id is derived from the key, not configured",
      mc["node_id"] and mt["node_id"] and mt["node_id"].startswith("!"),
      f"mc={mc['node_id']} mt={mt['node_id']}")

tx = []
for raw in rows.get("tx", []):
    try:
        tx.append(json.loads(raw))
    except json.JSONDecodeError:
        pass
kinds = {r.get("kind") for r in tx}
check("<root>/tx carries the advert receipt", "mc-adv" in kinds, f"kinds={sorted(kinds)}")
check("every tx row is an on-air receipt (tx / mc-adv / nodeinfo)",
      kinds <= {"tx", "mc-adv", "nodeinfo"} and kinds != set(),
      f"kinds={sorted(kinds)}")
check("each tx row carries the chip readback, not a zeroed guess",
      bool(tx) and all(r.get("chip", {}).get("mode") and r.get("chip", {}).get("irq") for r in tx),
      f"{len(tx)} row(s)")
check("the API and the bus agree about what left this radio",
      len([r for r in tx if r.get("kind") == "mc-adv"]) == status2["identity"]["meshcore"]["sent"],
      f"bus says {len([r for r in tx if r.get('kind') == 'mc-adv'])} mc-adv, "
      f"status says sent={status2['identity']['meshcore']['sent']}")

check("status and metrics are both on the bus",
      bool(rows.get("status")) and bool(rows.get("metrics")),
      f"{len(rows.get('status', []))} status, {len(rows.get('metrics', []))} metrics")
metrics = [json.loads(r) for r in rows.get("metrics", [])]
check("a metrics row carries counters, a gauge, per-slot rows and the identity",
      bool(metrics) and all({"counters", "gauge", "slots", "identity"} <= set(m) for m in metrics),
      f"{len(metrics)} sample(s), keys={sorted(metrics[0]) if metrics else '-'}")
counters = [m["counters"] for m in metrics]
check("counters on the bus are since-start totals, never deltas",
      all(a[k] <= b[k] for a, b in zip(counters, counters[1:]) for k in ("rx", "slot_switches")),
      f"{counters[0]['slot_switches']} -> {counters[-1]['slot_switches']} slot switches"
      if len(counters) > 1 else "one sample")
check("the bus's identity count is the one this run answers",
      bool(metrics)
      and metrics[-1]["identity"]["meshcore"]["sent"] == status2["identity"]["meshcore"]["sent"],
      f"last bus sample {metrics[-1]['identity']['meshcore']['sent'] if metrics else '-'}, "
      f"api {status2['identity']['meshcore']['sent']}")
check("the gauges are the daemon's own ring depths and duty, inside their caps",
      all(0 <= m["gauge"]["events_retained"] <= 200
          and 0 <= m["gauge"]["snoop_retained"] <= 5000
          and m["gauge"]["duty_used_ms"] <= m["gauge"]["duty_budget_ms"] for m in metrics),
      f"{metrics[-1]['gauge']}" if metrics else "")

# The stacked identity belongs to /api/metrics' summary, where the per-minute
# buckets live; the bus publishes the same counters without bucketing them.
msum = json.loads(reads("metrics.json"))["data"]["summary"]
check("/api/metrics keeps the identity its own docs claim (frames == mt + mc + crc)",
      msum["frames"] == msum["mt"] + msum["mc"] + msum["crc"],
      f"frames={msum['frames']} mt={msum['mt']} mc={msum['mc']} crc={msum['crc']}")

ni = conf["effective"]["nodeinfo"]
check("/api/config and /api/status answer the same identity (one view, two routes)",
      ni["long_name"] == mt["name"] and ni["interval_s"] == mt["interval_s"],
      f"{ni['long_name']!r} / {mt['name']!r}")

note = (adv.get("data") or {}).get("note") or ""
check("the note describes THIS run, from the state the loop published",
      "this run" in note, note)
check("a disable does not claim the schedule stopped (the loop keeps its own copy)",
      "until restart" in note and "disabled" not in note, note)

adata = adv.get("data") or {}
written = reads("written.toml")
check("POST /api/config/adverts writes the file and asks for a restart",
      adv.get("ok") and adata.get("changed") and adata.get("restart_required"),
      f"changed={adata.get('changed')} restart_required={adata.get('restart_required')}")
check("the written file says enabled = false under [mc_advertise]",
      re.search(r"\[mc_advertise\][^[]*enabled = false", written, re.S) is not None)

retained = reads("retained.log")
check("a clean stop beat process exit: the retained status says reason clean",
      '"reason":"clean"' in retained.replace(" ", ""), retained.split(" ", 1)[0])

if not os.environ.get("SMOKE_QUICK"):
    check("the schedule kept firing after the toggle (a write is not a retune)",
          len([r for r in tx if r.get("kind") == "mc-adv"]) >= 2,
          f"{len([r for r in tx if r.get('kind') == 'mc-adv'])} advert(s) in one run")

# Stopping the way a supervisor stops a service. The socket stop above is the
# operator's path; `docker stop` and `systemctl stop` send SIGTERM, and the
# container story depends on that being the same cooperative exit — the flush,
# and the good-bye before the disconnect. A signal nobody handles ends the
# process in ~100 ms and the broker records a crash instead.
sig_log = reads("sig.log")
try:
    sig_ms = int(reads("sig_exit_ms").strip() or "0")
except ValueError:
    sig_ms = 10**9
sig_ret = reads("sig_retained.log")
sig_force = reads("sig_force.log")
check("SIGTERM is taken as a request to leave, not a kill",
      "stopping cooperatively" in sig_log and not os.path.exists(f"{tmp}/sig_stuck"),
      f"{sig_ms} ms to exit")
check("a stop by signal leaves inside docker's default 10 s grace", sig_ms < 10_000,
      f"{sig_ms} ms")
check("a stop by signal still writes the state file",
      os.path.exists(f"{tmp}/sigstate.json"), f"{tmp}/sigstate.json")
check("a stop by signal still beats process exit to the good-bye",
      '"reason":"clean"' in sig_ret.replace(" ", ""), sig_ret.split(" ", 1)[0] if sig_ret else "")
check("a second signal leaves now: the escape hatch is still there",
      "again" in sig_force and not os.path.exists(f"{tmp}/sig_force_stuck"),
      [l for l in sig_force.splitlines() if "signal" in l][-1][:80:] if "signal" in sig_force else "")

leaks = [w for w in ("AQIDBAUGBwgJCgsMDQ4PEA==", "psk", "token", f"{tmp}/keys") if w in bus]
check("nothing secret reached the bus", leaks == [], f"found={leaks}")

print()
print(f"{fails} failed.")
sys.exit(1 if fails else 0)
PY
