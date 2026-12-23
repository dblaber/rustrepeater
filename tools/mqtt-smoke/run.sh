#!/bin/sh
# One live run, three read surfaces graded: the Web API, the MQTT bus, and the
# two scheduled identity broadcasts — on the simulated radio, so this emits no
# RF and is safe to run on a host that is also on air.
#
#   tools/mqtt-smoke/run.sh                        # broker 127.0.0.1:1883, or a throwaway
#   BROKER=192.0.2.10:1883 tools/mqtt-smoke/run.sh   # against your broker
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
cargo build -q -p rr-daemon -p rustmesh-cli
bin=$repo/target/debug/rustrepeater
cli=$repo/target/debug/rmesh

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
# mosquitto's order is `listener <port> [<host>]`; the other way round it
# tries to listen on port 127 and dies with EADDRNOTAVAIL.
listener $broker_port 127.0.0.1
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

# Dwell, explicitly: this script's reload phase grades the *derived dwell* banner
# line and its force-stop phase needs a 4 s dwell to still be unspent when the
# second signal arrives. The default receive mechanism is CAD now, so the pin is
# deliberate, not a leftover.
# Derived dwells (SF11/250 and SF7/62.5k), so no slot is blind at 128 B and the
# coverage table says so.
[relay]
scan = "dwell"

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
status_interval_s = 5
metrics_interval_s = 5

[mqtt.meshtastic.air]
topic_root = "$root/msh"
client_id = "rustrepeater-smoke-mt-$$"

[mqtt.meshcore.air]
topic_root = "$root/mc"
client_id = "rustrepeater-smoke-mc-$$"
EOF
# `stdbuf -oL`: stdout redirected to a file is fully buffered by default, and a
# subscriber killed at script exit loses whatever sits in the buffer — the anon
# session's last few rows went missing from `bus.log` that way while the bus
# row itself said `publishes: 3`. Line buffering makes the log honest at every
# read instant.
stdbuf -oL mosquitto_sub -h "$broker_host" -p "$broker_port" -v -t "$root/#" >"$tmp/bus.log" 2>&1 &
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
	-H 'content-type: application/json' -d '{"action":"disable","restart":false}' >"$tmp/adv.json"

# Staged on purpose (`restart: false`). These phases are a live bus, and a write that
# reloaded the run would end every session and restart the counters underneath them;
# the self-reloading write is its own phase, at the end, where nothing else depends
# on the run staying up. What *this* phase proves is the older rule: a file write
# leaves a run that is already scanning alone, and only a run longer than the
# interval can show that.
if [ "${SMOKE_QUICK:-}" = 1 ]; then
	sleep 6
else
	echo "== waiting out a second advert (60 s) to prove the write left the schedule alone"
	sleep 60
fi

# Second read of the API *before* the stop, so the bus-vs-API comparison is
# between two views of the same live run, not one live and one already flushed.
#
# The forwarded-row count is sampled here, just *before* the status read, so the
# two numbers describe the same instant. Order matters: the publisher counts a row
# when it writes it and the subscriber's log only grows later, so a log sampled
# first can legitimately have fewer rows than the counter sampled after. Sampled
# the other way round, the good-bye PUBLISH that the clean stop sends after this
# read arrives in the log and the daemon looks like it under-counted.
wc -l <"$tmp/bus.log" >"$tmp/bus_rows_at_status"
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
mosquitto_sub -h "$broker_host" -p "$broker_port" -v -t "$root/mc/status" -W 2 >"$tmp/retained.log" 2>&1 || true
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

[[slots]]
name = "meshcore-us"
protocol = "meshcore"
freq_hz = 910525000
sf = 7
bw_khz = 62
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
status_interval_s = 2

[mqtt.meshtastic.air]
topic_root = "$stop_root/msh"
client_id = "rustrepeater-smoke-stop-mt-$$"

[mqtt.meshcore.air]
topic_root = "$stop_root/mc"
client_id = "rustrepeater-smoke-stop-mc-$$"
EOF

mosquitto_sub -h "$broker_host" -p "$broker_port" -v -t "$stop_root/mc/status" >"$tmp/sig_bus.log" 2>&1 &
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
mosquitto_sub -h "$broker_host" -p "$broker_port" -v -t "$stop_root/mc/status" -W 2 >"$tmp/sig_retained.log" 2>&1 || true

# And the loud version: two signals, and the run must leave now. Its own state path and
# topic root keep it from being confused with the cooperative run above, and its own
# client id is what MQTT-3.1.4-2 requires of a second session anyway. The 4 s dwell is
# what makes it gradeable: the cooperative stop on this bench finishes in ~250 ms, so on
# a default dwell the second signal would arrive after the stop was already over and any
# verdict would be about the poll, not the hatch.
sed -e 's|sigstate.json|sigforce-state.json|' \
	-e 's|^\[slot\]|[slot]\ndwell_ms = 4000|' \
	-e 's|^\[\[slots\]\]|[[slots]]\ndwell_ms = 4000|' \
	-e "s|topic_root = \"$stop_root/msh\"|topic_root = \"$stop_root-force/msh\"|" \
	-e "s|topic_root = \"$stop_root/mc\"|topic_root = \"$stop_root-force/mc\"|" \
	-e "s|client_id = \"rustrepeater-smoke-stop-mt-\$\$\"|client_id = \"rustrepeater-smoke-force-mt-\$\$\"|" \
	-e "s|client_id = \"rustrepeater-smoke-stop-mc-\$\$\"|client_id = \"rustrepeater-smoke-force-mc-\$\$\"|" \
	"$tmp/sig.toml" >"$tmp/sig_force.toml"
"$bin" run "$tmp/sig_force.toml" >"$tmp/sig_force.log" 2>&1 &
daemon=$!
i=0
until curl -sf "http://127.0.0.1:$web_port/api/status" >/dev/null 2>&1; do
	i=$((i + 1))
	[ "$i" -gt 40 ] && break
	sleep 0.5
done
kill -TERM "$daemon"
# Wait for the first handler's own line, then signal again: that is the state an
# operator with a wedged run is actually in — a stop that was asked for and is not
# finishing. The deadline is the cooperative stop's own worst case, so a run that
# never printed is still reached by the escape hatch.
i=0
until grep -q 'stopping cooperatively' "$tmp/sig_force.log" 2>/dev/null; do
	i=$((i + 1))
	[ "$i" -gt 60 ] && break
	sleep 0.1
done
kill -TERM "$daemon" 2>/dev/null || true
i=0
while kill -0 "$daemon" 2>/dev/null; do
	i=$((i + 1))
	[ "$i" -gt 40 ] && break
	sleep 0.25
done
kill -0 "$daemon" 2>/dev/null && echo "a second SIGTERM did not leave" >"$tmp/sig_force_stuck"
force_rc=0
wait "$daemon" 2>/dev/null || force_rc=$?
echo "$force_rc" >"$tmp/sig_force_status"

# --------------------------------------------------------------------------
# What the bus reports about itself. `/api/status`'s `mqtt` block is the
# publisher describing its own connection, and the three ways it can be silent
# are three different sentences — "the file never asked for a bus" is not
# "the broker refused us". A run that only ever sees `connected: false` cannot
# tell an operator which key to touch, so each state is read for what it says.
# --------------------------------------------------------------------------
echo "== the bus view: refused, and absent"
dead_port=1
if port_open 127.0.0.1 "$dead_port"; then
	echo "   (127.0.0.1:$dead_port answered; using 127.0.0.1:18999 instead)"
	dead_port=18999
fi
bus_toml() { # $1 = file, $2 = the [mqtt] block to append (empty for none)
	cat >"$1" <<EOF
[device]
name = "rustrepeater smoke bus"

[radio]
backend = "sim"

[radio.sim]
medium = "smoke-bus-$$"
node = 7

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

[server]
port = $ctl_port

[web]
listen = "127.0.0.1:$web_port"
$2
EOF
}

bus_view() { # $1 = toml, $2 = where to write /api/status
	"$bin" run "$1" >"$tmp/$(basename "$2" .json).log" 2>&1 &
	daemon=$!
	i=0
	until curl -sf "http://127.0.0.1:$web_port/api/status" >/dev/null 2>&1; do
		i=$((i + 1))
		[ "$i" -gt 40 ] && break
		sleep 0.5
	done
	# Long enough for a connect attempt and the first retry, so the refused run has
	# actually failed by the time we read it.
	sleep 3
	curl -sS "http://127.0.0.1:$web_port/api/status" >"$2"
	"$cli" ctl --port "$ctl_port" shutdown >/dev/null 2>&1 || true
	i=0
	while kill -0 "$daemon" 2>/dev/null; do
		i=$((i + 1))
		[ "$i" -gt 40 ] && break
		sleep 0.25
	done
	wait "$daemon" 2>/dev/null || true
	daemon=''
}

bus_toml "$tmp/dead.toml" "[mqtt]
enabled = true
url = \"mqtt://127.0.0.1:$dead_port\"

[mqtt.meshtastic.air]
topic_root = \"$root-msh\"

[mqtt.meshcore.air]
topic_root = \"$root-mc\""
bus_toml "$tmp/nobus.toml" ""
# A start that USED to be refused before a socket opened, and is not any more
# (operator instruction, 2026-12-20: the broker password is a config field, not
# an env requirement). The file wants a bus, names a broker, and names a
# `password_env` that is not in the environment with no stored password to fall
# back to — the session now carries no credential and connects anonymously to
# this auth-free smoke broker. The roots sit under `$root/` so the retained
# status line lands in the subscriber's log: the row must say `connected`, and
# the bus must carry a frame published with no credential.
bus_toml "$tmp/nostart.toml" "[mqtt]
enabled = true
url = \"mqtt://$BROKER\"
password_env = \"RR_SMOKE_PW_UNSET\"

[mqtt.meshtastic.air]
topic_root = \"$root/anon-msh\"

[mqtt.meshcore.air]
topic_root = \"$root/anon-mc\""
bus_view "$tmp/dead.toml" "$tmp/bus_dead.json"
bus_view "$tmp/nobus.toml" "$tmp/bus_nobus.json"
# The main `$root/#` subscriber died after its own phase (line ~250), so the anon
# session's rows need a subscriber of their own, alive for exactly this run.
stdbuf -oL mosquitto_sub -h "$broker_host" -p "$broker_port" -v -t "$root/#" >"$tmp/bus_anon.log" 2>&1 &
anonsub=$!
sleep 0.5
bus_view "$tmp/nostart.toml" "$tmp/bus_nostart.json"
kill "$anonsub" 2>/dev/null || true

# --------------------------------------------------------------------------
# The write that applies itself. Every config route parks the run's own
# cooperative reload by default, and the proof worth having on a live run is not
# the answer's `restarting` (that is a field the route sets) but the run that
# comes back **armed from the file it was just given**: `matches_running` moves
# from false to true and `events_this_run` — a per-process counter — starts
# again. The exec keeps the PID, so the same process is still there afterwards.
# A `[[radios]]` fabric is the case that refuses, and that one is graded offline,
# where a second board can be simulated.
#
# The write is a slot plan with one SF moved: no secret, no identity key, no
# broker, and the change is visible in the view that describes the **armed run**
# (`GET /api/config/effective`, `GET /api/status`'s slot rows) rather than only in
# the file. That is the whole claim: the radio comes back tuned to what was
# written.
# --------------------------------------------------------------------------
echo "== a write that reloads the run it just wrote"
bus_toml "$tmp/reload.toml" ""
"$bin" run "$tmp/reload.toml" >"$tmp/reload.log" 2>&1 &
daemon=$!
i=0
until curl -sf "http://127.0.0.1:$web_port/api/status" >/dev/null 2>&1; do
	i=$((i + 1))
	[ "$i" -gt 40 ] && { echo "FAIL: the reload run never answered"; tail -20 "$tmp/reload.log"; exit 1; }
	sleep 0.5
done
curl -sS "http://127.0.0.1:$web_port/api/config/slots" >"$tmp/reload_slots_before.json"
curl -sS "http://127.0.0.1:$web_port/api/config/effective" >"$tmp/reload_effective_before.json"
python3 - "$tmp" <<'BODY'
import json, sys

tmp = sys.argv[1]
slots = json.load(open(f"{tmp}/reload_slots_before.json"))["data"]["slots"]
plan = [s["draft"] for s in slots]
plan[0]["sf"] = 10
json.dump({"slots": plan}, open(f"{tmp}/reload_slots_body.json", "w"))
BODY
curl -sS -X POST "http://127.0.0.1:$web_port/api/config/slots" \
	-H 'content-type: application/json' --data-binary @"$tmp/reload_slots_body.json" \
	>"$tmp/reload_write.json"

# Then wait for the new process to arm the file. `matches_running` cannot be the
# signal here — it is true before the write (the file said what the run was armed
# from) and true again after the reload, and the gap between them is shorter than
# one poll on a fast host. The armed plan is the fact: the view that describes the
# run answers the new SF only once the re-exec'd process has loaded the file.
i=0
armed=0
while [ "$armed" = 0 ]; do
	i=$((i + 1))
	if [ "$i" -gt 60 ]; then
		armed=1
	else
		armed=$(curl -sf "http://127.0.0.1:$web_port/api/config/effective" |
			python3 -c 'import json,sys
try:
    d = json.load(sys.stdin)["data"]["slots"]
except Exception:
    print(0); raise SystemExit
print(1 if d and d[0].get("sf") == 10 else 0)' 2>/dev/null || echo 0)
		sleep 0.5
	fi
done
echo "   (back up after ~$((i / 2)) s, or the wait gave up)"
kill -0 "$daemon" 2>/dev/null && echo alive >"$tmp/reload_same_pid" || echo gone >"$tmp/reload_same_pid"
curl -sS "http://127.0.0.1:$web_port/api/config" >"$tmp/reload_config_after.json"
curl -sS "http://127.0.0.1:$web_port/api/config/effective" >"$tmp/reload_effective_after.json"
curl -sS "http://127.0.0.1:$web_port/api/status" >"$tmp/reload_status_after.json"
cp "$tmp/reload.toml" "$tmp/reload_written.toml"
"$cli" ctl --port "$ctl_port" shutdown >/dev/null 2>&1 || true
i=0
while kill -0 "$daemon" 2>/dev/null; do
	i=$((i + 1))
	[ "$i" -gt 40 ] && break
	sleep 0.25
done
wait "$daemon" 2>/dev/null || true
daemon=''

python3 - "$tmp" "$root" "$web_port" "$BROKER" <<'PY'
import json, os, re, sys

tmp, root, web, broker = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4]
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
    m = re.match(rf"^{re.escape(root)}/mc/([a-z]+) (.*)$", line)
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
check("a metrics row carries counters, a gauge, per-slot rows, the identity and the bus block",
      bool(metrics) and all({"counters", "gauge", "slots", "identity", "bus"} <= set(m) for m in metrics),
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
# Staged, so the clause describes what the pending restart will do, and the
# countdown inside it comes from `Shared::identity()` — the view `/api/status`
# answers. A run with a schedule armed says when its next frame is due, and that
# number is the proof the note was built from the loop's published state rather
# than from a template. (Both checks are phrased on the 2026-12-11 note wording;
# the clause used to say "this run" and "until restart", and neither survives.)
check("the note is a staged clause carrying this run's own countdown",
      note.startswith("restart to ") and "next frame goes out in" in note, note)
check("a disable does not claim the schedule stopped (the loop keeps its own copy)",
      "disabled" not in note and "already" not in note, note)

adata = adv.get("data") or {}
written = reads("written.toml")
check("POST /api/config/adverts writes the file, staged",
      adv.get("ok") and adata.get("changed") and adata.get("restart_required")
      and adata.get("restarting") is False,
      f"changed={adata.get('changed')} restart_required={adata.get('restart_required')} "
      f"restarting={adata.get('restarting')}")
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
# Two things, each true only of the escape hatch. A bare `"again" in sig_force` would
# pass on the FIRST handler's hint ("Ctrl-C again to force"), which is how this check was
# vacuously green; the forced leave's own line is the string. And a cooperative stop
# returns 0 while a re-raised signal dies 128+15, with a 4 s dwell still unspent.
# The state file is deliberately NOT asserted: the flush is the first thing the
# cooperative path does, so on a run that stops in 250 ms a late second signal finds it
# already written — grading that measures the poll, not the hatch.
try:
    force_rc = int(reads("sig_force_status").strip() or "-1")
except ValueError:
    force_rc = -1
forced = [l for l in sig_force.splitlines() if "leaving now" in l]
check("a second signal prints the forced leave, not just the first hint",
      bool(forced) and not os.path.exists(f"{tmp}/sig_force_stuck"),
      forced[0][:80] if forced else "no forced-leave line")
check("the second signal leaves by dying of the signal, which a cooperative stop never does",
      force_rc == 128 + 15, f"exit status {force_rc} (143 = killed by SIGTERM)")

# The bus describing itself. `[mqtt]` in the config file answers what the file asks
# for; this block answers whether rows are actually flowing, in the publisher's own
# words — which is the only way a page can show "the file wants a bus and has none".
# The bus is per airframe, so the view is keyed by airframe and both trees get a row.
allviews = status2.get("mqtt") or {}
bview = allviews.get("meshcore") or {}
mtview = allviews.get("meshtastic") or {}
check("/api/status answers the bus the publisher reported (not the config file)",
      bview.get("configured") is True and bview.get("connected") is True, json.dumps(bview))
check("both airframes answer their own bus row",
      mtview.get("configured") is True and mtview.get("connected") is True, json.dumps(mtview))
check("the bus view names this run's root and never the credential fields",
      bview.get("topic_root") == f"{root}/mc"
      and mtview.get("topic_root") == f"{root}/msh"
      and not ({"password", "password_env", "token", "key"} & set(bview)),
      f"topic_root={bview.get('topic_root')} keys={sorted(bview)}")
# The counter is ours, so it is the thing most likely to be wrong: it must be at
# least what the same subscriber had already been shown at the instant it was read.
# The subscriber above logs the whole `$root/#`, which is BOTH trees now, so its
# count is the sum — compare it against the two rows' publishes added together,
# the same instant's worth of writes.
fwd = int(reads("bus_rows_at_status").strip() or 0)
check("what we count as written is at least what the subscriber had been shown",
      isinstance(bview.get("publishes"), int) and isinstance(mtview.get("publishes"), int)
      and bview["publishes"] + mtview["publishes"] >= fwd > 0,
      f"publishes mc={bview.get('publishes')} mt={mtview.get('publishes')}, forwarded by then={fwd}")

# The two silent states, each read from a run of its own: `connected: false` alone
# is not actionable, so the sentence is the thing under test.
dead_view = (json.loads(reads("bus_dead.json"))["data"].get("mqtt") or {}).get("meshcore") or {}
nobus_view = (json.loads(reads("bus_nobus.json"))["data"].get("mqtt") or {}).get("meshcore") or {}
check("a broker that refuses us says so, and keeps retrying",
      dead_view.get("configured") is True and dead_view.get("connected") is False
      and bool(dead_view.get("last_error")) and "retrying" in (dead_view.get("note") or ""),
      f"last_error={dead_view.get('last_error')!r} note={dead_view.get('note')!r}")
check("a run with no [mqtt] says the file never asked, rather than a bare false",
      nobus_view.get("configured") is False and "[mqtt]" in (nobus_view.get("note") or ""),
      f"note={nobus_view.get('note')!r}")
# The third silence, reworked: this file used to be the refused start, and now
# it is the proof that the credential chain never refuses. An unset `password_env`
# with no stored password carries no credential and connects anonymously; the row
# must say `connected` with a `since_epoch` (the thread ran), and the identity the
# file named has to be in it — the same rule the refused row had: a page that
# prints "no broker is configured" about a file that names mqtt://broker.lan:1883
# sends the operator to the wrong key.
nostart_views = json.loads(reads("bus_nostart.json"))["data"].get("mqtt") or {}
nostart_view = nostart_views.get("meshtastic") or {}
check("an unset password_env with no stored password no longer refuses the start",
      nostart_view.get("configured") is True and nostart_view.get("connected") is True
      and "since_epoch" in nostart_view,
      f"view={json.dumps(nostart_view)}")
check("the anonymous session still names the broker and root the file asked for",
      nostart_view.get("broker") == broker
      and nostart_view.get("topic_root") == f"{root}/anon-msh",
      f"broker={nostart_view.get('broker')} "
      f"topic_root={nostart_view.get('topic_root')}")
check("the credential-less session published to the bus",
      f"{root}/anon-msh" in reads("bus_anon.log"),
      f"root={root}/anon-msh absent from its own subscriber log")


# --------------------------------------------------------------------------
# The write that applied itself: the answer said `restarting`, and what came back
# is a process armed from the file the write left. Two kinds of evidence, because
# a field the route sets is not proof of a behaviour: the API's view of the ARMED
# plan, and the run's own log showing a second startup on the new one.
# --------------------------------------------------------------------------
wr = json.loads(reads("reload_write.json"))
wdata = wr.get("data") or {}
check("POST /api/config/slots reloaded the run without being asked",
      wr.get("ok") and wdata.get("changed") and wdata.get("restarting") is True
      and wdata.get("restart_required") is True and wdata.get("note") == "restarting",
      f"changed={wdata.get('changed')} restarting={wdata.get('restarting')} "
      f"note={wdata.get('note')!r}")

written = reads("reload_written.toml")
eff_before = json.loads(reads("reload_effective_before.json"))["data"]
eff_after = json.loads(reads("reload_effective_after.json"))["data"]
cfg_after = json.loads(reads("reload_config_after.json"))["data"]
after_status = json.loads(reads("reload_status_after.json"))["data"]
st_view = after_status.get("config") or {}
sf_before = (eff_before.get("slots") or [{}])[0].get("sf")
sf_after = (eff_after.get("slots") or [{}])[0].get("sf")
check("the file the run was given says the new thing",
      wdata.get("backup") and "sf = 10" in written and "[[slots]]" in written,
      f"backup={wdata.get('backup')}")
check("the ARMED run's plan is the new one, not the one it booted with",
      sf_before != sf_after and sf_after == 10 and cfg_after.get("matches_running") is True,
      f"sf {sf_before} -> {sf_after}, matches_running={cfg_after.get('matches_running')}")
check("/api/status's config block says the file is applied again",
      st_view.get("pending") is False and str(st_view.get("path", "")).endswith("reload.toml"),
      f"config={st_view}")
# Two coverage tables in one log file means one process armed and then another
# process armed — the exec in place, from the argv the first one was started with.
dwells = re.findall(r"longfast-us \| airtime=\d+ms dwell=(\d+)ms", reads("reload.log"))
check("the run's own log shows a second startup, on the plan it was just given",
      len(dwells) >= 2 and dwells[0] != dwells[-1], f"dwells={dwells}")
check("the exec kept the process, so the supervisor saw no restart",
      reads("reload_same_pid").strip() == "alive")

bus_all = bus + reads("bus_dead.json") + reads("bus_nobus.json") + reads("bus_nostart.json")
leaks = [w for w in ("AQIDBAUGBwgJCgsMDQ4PEA==", "psk", "token", f"{tmp}/keys") if w in bus_all]
check("nothing secret reached the bus", leaks == [], f"found={leaks}")

print()
print(f"{fails} failed.")
sys.exit(1 if fails else 0)
PY
