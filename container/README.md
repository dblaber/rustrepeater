# `container/` — the files that make the container run on a real radio

Four files, two kinds. Two of them are **host-side** and are never copied into the
image (`Dockerfile` says so where it copies the seeds):

| File | Runs where | What it is for |
| --- | --- | --- |
| `99-rustrepeater-radio.rules` | the host's udev | gives the MeshToad a name that does not move |
| `radio-node.sh` | the host's shell, before `up` | prints the device node compose must be granted |
| `config.example.toml` | the container | the radio seed, copied to `./config/config.toml` |
| `config.sim.toml` | the container | the lab seed, baked into the image, no hardware needed |

The design, the measurements and the honest verification status are in
[`docs/containerization.md`](../docs/containerization.md). This file is only the
sequence of commands.

## Install — the short version

```sh
# 0. docker + compose plugin on the host. `up --build` builds the image for the
#    host's own architecture; the image CI publishes to ghcr is a multi-arch
#    manifest list (amd64, arm64, riscv64).

# 1. name the adapter once (udev rule, §1 below)
sudo cp container/99-rustrepeater-radio.rules /etc/udev/rules.d/
sudo udevadm control --reload-rules && sudo udevadm trigger

# 2. seed the config (§3 below) — the secrets you add are yours, never committed
mkdir -p config && cp container/config.example.toml config/config.toml
$EDITOR config/config.toml

# 3. the web credential (§2 below) — .env is read by compose, kept out of the image
{ printf 'RR_ADMIN_PASSWORD=%s\n' "$(openssl rand -base64 24)"; echo COMPOSE_PROFILES=radio; } > .env
chmod 0600 .env

# 4. resolve the radio's device node and build+run (§3 below)
eval "$(container/radio-node.sh)"
docker compose --profile radio up -d --build

# 5. check it (§5 below)
docker compose logs | head -40
curl -s -u "admin:$RR_ADMIN_PASSWORD" localhost:8081/api/status | jq '.data | {now, identity}'
```

Dashboard: `http://127.0.0.1:8081/` (LAN: `RR_WEB_BIND=0.0.0.0`, see the
security notes in §2). No radio on this machine? `docker compose --profile sim
up -d --build` — same dashboard, simulated air, no RF.

The rest of this file is each step in full, with the failure modes.

---

## 1. Name the adapter (once per host)

```sh
sudo cp container/99-rustrepeater-radio.rules /etc/udev/rules.d/
sudo udevadm control --reload-rules && sudo udevadm trigger
ls -l /dev/rustrepeater-radio
```

`ls` should print a symlink ending in something like `../bus/usb/003/010`. That
target is what changes on a replug; the name does not.

Two things worth checking while you are here:

```sh
# which node, and the (major:minor) a container is actually granted for it
udevadm info -q name -n "$(readlink -f /dev/rustrepeater-radio)"   # bus/usb/003/010
udevadm info -q property -n "$(readlink -f /dev/rustrepeater-radio)" | grep -E 'MAJOR|MINOR|ID_SERIAL_SHORT'
```

`minor = (busnum - 1) * 128 + (devnum - 1)` — that arithmetic is why the grant has
to be re-resolved after a replug, and why nothing in this directory pretends
otherwise.

To check the rule *before* installing it, `udevadm test -D` reads rules from any
directory:

```sh
udevadm verify container/99-rustrepeater-radio.rules
udevadm test --action=add -D container /sys/bus/usb/devices/3-2 | grep rustrepeater-radio
```

## 2. Give the web API a credential

The API has one credential: the admin password. The radio seed names
`[web] admin_password_env = "RR_ADMIN_PASSWORD"`, and an `admin_password_env` that names
a variable absent from the environment is a refusal — measured, and its scope is the
listener, so what you get is a run with **no web API**: the log prints
`web API disabled: [web] admin_password_env = "RR_ADMIN_PASSWORD" is set but
RR_ADMIN_PASSWORD is not in the environment`, the radio keeps scanning and the container
still reports `healthy`, because the healthcheck reads the companion socket. That is the
point of naming the variable rather than leaving it out: the alternative is not a locked
dashboard, it is an open one. (A non-loopback bind with **no** credential is allowed
and warned about, not refused — a password over cleartext authenticates without
encrypting, so it was never what made a LAN bind safe. The seed just refuses to let you
land there by accident.)

The bearer token this seed used to name (`[web] token_env = "RR_WEB_TOKEN"`) is gone: the
daemon no longer has a `token` or `token_env` key, and a config file that still carries
one is a startup error rather than an ignored line. Sign in as `admin` (or an empty user)
with the password, and script it as `curl -u admin:…`. The two other spellings of the
same credential are `[web] admin_password_hash` (an Argon2id hash, which
`rustrepeater passwd <config.toml>` writes, and which the dashboard's first-run step
writes too) and `[web] admin_password` in cleartext, which works with a startup warning
and a `0600` file. A hash in the file outranks the variable, so a password set from the
dashboard wins until the hash is deleted. Neither form is required; a listener with
neither answers every request and says so once at startup.

One asymmetry to know before you set a password from the browser: the dashboard's
first-run step writes `admin_password_hash` into the mounted file, and
`Web::resolve_admin_secret` ranks that hash **above** `admin_password_env`. The
browser's password then wins, and keeps winning after a `--force-recreate` that
exports `RR_ADMIN_PASSWORD`. To hand the credential back to the environment, delete
the `admin_password_hash` line from `config/config.toml`.

```sh
{ printf 'RR_ADMIN_PASSWORD=%s\n' "$(openssl rand -base64 24)"; echo COMPOSE_PROFILES=radio; } > .env
chmod 0600 .env
```

`.env` is read by compose automatically and `.dockerignore` keeps it out of the
image. Compose does not enforce the variable — a `${VAR:?…}` in one service breaks the
other profile too, because compose interpolates every service before it applies profiles
(measured, see `docs/containerization.md`) — so the refusal is the daemon's, at startup.
Fail fast before you wait for a build:

```sh
: "${RR_ADMIN_PASSWORD:?run: set -a; . ./.env; set +a first}"
```

## 3. Seed the config, then resolve the node

```sh
mkdir -p config
cp container/config.example.toml config/config.toml
$EDITOR config/config.toml          # channel PSK, slot plan, what to publish

eval "$(container/radio-node.sh)"   # -> RR_RADIO_NODE=/dev/bus/usb/003/010
docker compose --profile radio up -d --build
```

`radio-node.sh --show` prints the same thing for a human, and `RR_RADIO_SYMLINK`
picks which named adapter to resolve when the host has two.

If you would rather not `eval` on every `up`, put the resolved path in `.env` —
and remember it goes stale on a replug:

```sh
echo "RR_RADIO_NODE=$(container/radio-node.sh --show | awk '/^node/{print $2}')" >> .env
```

## 4. The MQTT password, if this run should publish

The broker password lives in the config file: set it on the config screen and it
writes `[mqtt] password` into `config/config.toml` at `0600`, never served back,
and that write removes a `password_env` name this host never exported (a dead
name would otherwise sit in the chain beside the fresh credential). `password_env`
remains as an optional override — uncomment it in the seed, export the variable,
and it wins while it is set and non-empty. The chain **never refuses** (operator
instruction, 2026-12-20): with no stored password and no variable, the session
simply connects anonymously, the run keeps scanning, and a broker that requires a
credential says so on `GET /api/status`'s `mqtt` block (`connected: false` with
the broker's own refusal as `last_error`) — the credential's absence surfaces
where you look for it, not as a daemon that will not boot.

```sh
printf 'RR_MQTT_PASSWORD=%s\n' "$BROKER_PASSWORD" >> .env    # optional override
docker compose --profile radio exec rustrepeater \
  sh -c 'test -n "${RR_MQTT_PASSWORD+set}" && echo "set" || echo "unset"'
```

The `sim` profile ships `[mqtt] enabled = false` and passes no broker credential,
so a lab run cannot put frames on the shared broker by accident.

## 5. Check it

```sh
docker compose --profile radio logs | head -40      # banner, coverage table, mqtt line
docker compose --profile radio exec rustrepeater rmesh ctl --port 7790 status
curl -s -u "admin:$RR_ADMIN_PASSWORD" localhost:8081/api/status | jq '.data | {now, identity, mqtt}'
```

The banner is the part to read: it names the adapter it opened, the sync word per
slot, the coverage table, and whether the bus is publishing. A run that opened
nothing says `no CH341 adapter matched 0x1a86:0x5512` — that is the message you
get when `RR_RADIO_NODE` was unset (compose granted `/dev/null`) or pointed at a
node the radio is not answering on any more.

## 6. After a replug

The container keeps the node it was created with; the kernel hands out a new one.

```sh
eval "$(container/radio-node.sh)" && docker compose --profile radio up -d --force-recreate
```

## SPI hat instead of USB

No udev rule and no node resolution: an SPI hat's `/dev/spidevX.Y` and
`/dev/gpiochipN` do not move. Set `backend = "spidev"` and the hat's pin map
(`[radio.spi]` — the worked RAK6421 + RAK13302 example is
`crates/rr-daemon/examples/config.spidev.toml`; front-end boards like the
RAK13302 need `en_pins`, driven high by the daemon at open) in
`config/config.toml`, then start with the override instead of `radio-node.sh`:

```sh
docker compose -f docker-compose.yml -f docker-compose.spi.yml --profile radio up -d --build
```

`RR_SPI_DEVICE`/`RR_SPI_CHIP` in `.env` pick the nodes (defaults: slot 1's
`/dev/spidev0.0` + `/dev/gpiochip0`). The pin table, the `en_pins` rule and the
TX-power caveat for switched front ends are in
[`docs/hardware.md`](../docs/hardware.md#spi-boards).

## The lab profile, when there is no radio

```sh
docker compose --profile sim up -d --build
# dashboard: http://127.0.0.1:8081/   sign in as admin with $RR_ADMIN_PASSWORD,
# which compose defaults to the public literal sim-dev-password-not-a-secret
```

No udev rule, no device, no config dir, no RF (`rustmesh-sim` emits none; the banner
prints `SIMULATED`). Both profiles default to host port `127.0.0.1:8081`, so
running both at once needs `RR_SIM_PORT=8082` on one of them.

---

## What has not been verified here

The image has never been built or run on this host: the docker daemon is reachable
only to root and the `docker` group, and `docker info` answers `permission denied
while trying to connect to the docker API`. What *was* checked, and how, is listed
in `docs/containerization.md#status-what-is-verified-and-what-is-not` — including
the udev rule (`udevadm verify`, `udevadm test -D` against the live device), the
one-node grant's behaviour in a mount namespace with the system libusb, and
`docker compose config` for both profiles.
