# Containerizing rustrepeater

The daemon in a container, and a compose stack with two profiles: one that
drives a real CH341/MeshToad on the host's USB bus, and one that runs the
lab-only `backend = "sim"` board so the dashboard can be driven with no radio
attached.

Files this document describes: `Dockerfile`, `docker-compose.yml`,
`.dockerignore`, the two seed configs it ships (`container/config.example.toml`,
`container/config.sim.toml`) and `.env.example`. There is deliberately **no
`Dockerfile.dev`** — the builder stage *is* the dev image
(`docker build --target builder -t rr-dev .`), and a second file would duplicate
it and drift.

---

## Status: what is verified and what is not

**Docker is installed on this host but this user may not talk to its daemon, so
no image was built and no container was ever run.** The reason is a permission,
not a missing daemon, and it is one command away:

```console
$ docker info
permission denied while trying to connect to the docker API at unix:///var/run/docker.sock
$ ls -l /var/run/docker.sock
srw-rw---- 1 root docker 0 Nov 25 09:01 /var/run/docker.sock
$ id -nG | tr ' ' '\n' | grep -x docker || echo "not a member of the docker group"
not a member of the docker group
```

`usermod -aG docker dmb` plus a new login, or root, is all that is missing.
Everything below about behaviour is derived from reading this tree; everything
about the build is unverified. The project's rule is that unverified things get
labelled, so this section is explicit.

Commands actually run on 2026-11-28, and their real output:

| Command | Result |
| --- | --- |
| `command -v docker` | `/usr/bin/docker` |
| `docker --version` | `Docker version 29.9.0, build f415da838…` |
| `docker info` | `permission denied while trying to connect to the docker API at unix:///var/run/docker.sock` |
| `getent group docker` | `docker:x:48:` — the group has **no members**, and `id` does not list it |
| `docker compose version` | `Docker Compose version v5.6.0` (a CLI plugin; client-side) |
| `docker buildx version` | `docker: unknown command: docker buildx` — no buildx plugin |
| `python3 -c "yaml.safe_load(open('docker-compose.yml'))"` | parses; both anchors resolve, both profiles and both healthchecks read back as expected. **This is a YAML check, not `docker compose config`** — no schema validation, no interpolation |
| `RR_WEB_TOKEN=dummy docker compose --profile radio config` | **exit 0**, and the rendered document carries `image: rustrepeater:local`, `build.context`/`dockerfile`, `device_cgroup_rules: [c 189:* rmw]`, the three bind/named volumes, the literal-port healthcheck and `host_ip: 127.0.0.1` on the published port. Compose's own schema check + interpolation, client-side — it needs no daemon |
| `RR_WEB_TOKEN=dummy docker compose --profile sim config` | **exit 0**, `command: [run, /usr/share/rustrepeater/config.sim.toml]`, no device rules, published `127.0.0.1:8081` |
| `env -u RR_WEB_TOKEN docker compose --profile radio config` | **exit 1**: `error while interpolating services.rustrepeater.environment.RR_WEB_TOKEN: required variable RR_WEB_TOKEN is missing a value: RR_WEB_TOKEN is required - …` — so the mandatory-token claim is observed behaviour, not a reading of the spec |

Re-running `docker compose config` on 2026-11-29 (compose v5.6.0) **found a real
defect**: an `image:` key inside the `x-build` anchor was rejected —
`services.rustrepeater.build additional properties 'image' not allowed` — so
every `docker compose … up` in this document would have failed at that line.
The tag now lives only on each service's own `image:`, which is the key that
both names the build and names what the service runs.

Two more things were measured on 2026-11-29, on the **host** rather than in a
container, because they are the parts of the container story a container would only
obscure:

| Check | Result |
| --- | --- |
| `BROKER=127.0.0.1:18841 tools/mqtt-smoke/run.sh` | **36 checks, 0 failed.** A `backend = "sim"` run on this host: the bus rows graded against `GET /api/status`, the toggles' written file graded on disk, both stop paths graded from the broker's retained copy, the forced leave graded from the log and the exit status, and the bus view graded in the three states a run of its own needs (broker refusing, no `[mqtt]` table, and a start refused before a socket opened) |
| `kill -TERM` a real `backend = "ch341"` monitor run | **252 ms** to exit: `signal 15 — stopping cooperatively…`, then `stopping on request`, `[state]` written. `rr-spike` immediately afterwards: **6× `[PASS]`**, so the stop left the chip usable |
| The same against a simulated run, twice more | 503 ms with the retained `reason:"clean"`; and with a **second** `kill -TERM`, `again — leaving now` and death **by** the signal (`rc` 143) rather than exit 0 — the escape hatch. What is graded there is the forced leave and the exit status, not the state file: the cooperative stop flushes within a few hundred ms, so a file on disk says nothing about which signal won |

So the *daemon's* behaviour under the signal `docker stop` sends is measured; what
is not measured is that docker's stop reaches pid 1 in this image (no init process
is installed, and the daemon is pid 1, so nothing stands between the signal and the
handler — but that is a claim about a container nobody has started).

Because `docker info` fails, `docker build` and every `up`/`run`/`exec` remain
**unrun**. Consequences you should hold onto:

* The image has never been built. The stage layout, the apt package list and
  the base tags are reasoned, not executed.
* `docker-compose.yml` **has** been rendered by compose (both profiles, exit 0),
  so its schema and its interpolation are observed, not inferred — but nothing
  that happens *after* the render is: whether `device_cgroup_rules: c 189:* rmw`
  really admits the CH341, whether the read-only rootfs plus `/tmp` is enough
  for a real run, and whether the healthcheck ever goes green are all still
  claims about behaviour.
* No container has ever touched a radio.

What *was* verified, and how:

* **The runtime library set** — `ldd` on the binaries this workspace already
  builds on the host:

  ```console
  $ ldd target/debug/rustrepeater
      linux-vdso.so.1
      libusb-1.0.so.0 => /usr/lib64/libusb-1.0.so.0
      libgcc_s.so.1  => /usr/lib/gcc/x86_64-pc-linux-gnu/16/libgcc_s.so.1
      libc.so.6      => /usr/lib64/libc.so.6
      /lib64/ld-linux-x86-64.so.2
      libudev.so.1   => /usr/lib64/libudev.so.1
  ```
  `ldd target/debug/rr-cli` is the same set. That is the whole native
  dependency list: **libusb-1.0** (via `rusb` → `libusb1-sys`), which itself
  pulls **libudev**, plus the C runtime and the GCC unwinder. Nothing else in
  the dependency graph (`axum`, `tokio`, `rust-embed`, `ed25519-dalek`,
  `spidev`, `gpio-cdev`) needs a native library.
* **libusb links dynamically here, not vendored.** `libusb1-sys`'s `build.rs`
  probes `pkg-config` for `libusb-1.0` and only compiles its bundled copy when
  that probe fails. The builder stage installs `libusb-1.0-0-dev` +
  `pkg-config`, so the probe succeeds and the binary keeps a `libusb-1.0.so.0`
  dependency — matching the `ldd` above. The runtime stage installs
  `libusb-1.0-0` for it, and the Dockerfile *asserts* the list with
  `ldd … && ! ldd … | grep 'not found'`, so a wrong package list fails the
  build instead of producing an image that dies at `exec`.
* **The base tags exist** (queried the registry tag API, not guessed):
  `rust:1.99.1-slim-bookworm`, `node:26-bookworm-slim`,
  `debian:bookworm-slim`. The versions match the toolchain that builds this
  tree today: `rustc --version` → `1.99.1`, `node --version` → `v26.13.1`.
  Re-checked on 2026-11-29 against the registry's own tag endpoint — all three
  answer `200` with a manifest list (amd64 among them). That check discriminates:
  a tag invented for the control answers `404`.

  ```console
  $ curl -s -o /dev/null -w '%{http_code}\n' \
      https://hub.docker.com/v2/repositories/library/rust/tags/1.99.1-slim-bookworm
  200
  $ curl -s -o /dev/null -w '%{http_code}\n' \
      https://hub.docker.com/v2/repositories/library/rust/tags/1.0.0-slim-bogus-xyz
  404
  ```

  What that does *not* say: that the image builds. A tag existing and a stage
  that compiles against it are different claims, and only `docker build` grades
  the second one.
* **The Debian package names exist in bookworm** — checked against
  packages.debian.org, re-checked there on 2026-11-29. The HTTP status is **not**
  the evidence: that site answers `200` even for a name that is not there (a
  probe for `libusb-9.9.9-nonexistent-xyz` returned `200` with
  `<title>Debian -- Error</title>`). The page title is. A real row names itself
  back, a made-up one does not:

  ```console
  $ curl -s https://packages.debian.org/bookworm/libusb-1.0-0 | grep -o '<title>[^<]*</title>'
  <title>Debian -- Details of package libusb-1.0-0 in bookworm</title>
  $ curl -s https://packages.debian.org/bookworm/libusb-9.9.9-nonexistent-xyz | grep -o '<title>[^<]*</title>'
  <title>Debian -- Error</title>
  ```

  All six in the runtime stage answer their own name that way: `libusb-1.0-0`,
  `libusb-1.0-0-dev`, `libgcc-s1`, `ca-certificates`, `libudev1`, `pkg-config`.
* **Both seed configs parse *and* validate.** `config::tests::every_example_config_loads`
  walks `crates/rr-daemon/examples/` **and** `container/`, so the two files the
  image ships (`container/config.example.toml` →
  `/usr/share/rustrepeater/config.example.toml`, and `config.sim.toml`) go
  through `toml::from_str` and `Config::validate` on every `cargo test`, and the
  test also refuses a seed that carries a `psk` or a literal `token`. This is why
  they are repo files that the Dockerfile `COPY`s instead of a `printf` block
  inside it: a seed written in a shell string is text nobody loads until the
  operator copies it out. (An earlier draft of this document claimed the `printf`
  version had been broken by `sync_word = 0x24B4` because "TOML has no hex
  literals". That was wrong, and the tree disproves it: TOML *does* have
  `0x`-prefixed integers — `examples/config.sim-fabric.toml` is committed with
  `sync_word = 0x24B4` and passes the same loader. The seeds here are written
  `9396` to match the decimal style of most of the examples, not because hex
  fails.) Keys are checked the same way:
  `ServerConf` has exactly one key (`port`) and `Neighbours` two
  (`capacity`, `ttl_s`), both `deny_unknown_fields`, so an invented key in a seed
  is a test failure here instead of a startup failure there.
* **Every config key used by the seed files exists in `Config`** (which is
  `#[serde(deny_unknown_fields)]`, so a typo is a startup error, not a
  silently ignored line). The keys came from reading
  `crates/rr-daemon/src/config.rs`, not from memory: `[device] name/node_id`,
  `[radio] backend/name/sf_bias/usb/sim`, `[radio.sim] medium/node/speed`,
  `[slot]`/`[[slots]] name/protocol/freq_hz/bw_khz/sf/cr/preamble/sync_word`,
  `[duty] window_s/budget_pct`, `[relay] role/backoff_ms/seen_ttl_s/rx_timeout_s`,
  `[server] port`, `[web] listen/token/token_env/live_capacity/key_edits`,
  `[state] path`.
* **Neither seed config declares `[[radios]]`**, so both run the single-radio
  dispatch and the `--usb`/`--spi` overrides are available (`main.rs` refuses
  those flags only for a fabric config). A fabric is still runnable — see the
  two-board recipe above — it just cannot be combined with a device selector.
* **`/api/status` is inside the token-gated route group** (`web.rs`:
  `.route("/status", get(status))` is registered on `api_routes`, which gets
  `require_token`). That is why the healthcheck probes the companion socket
  instead of HTTP — see [Healthcheck](#healthcheck).
* **`rr-cli` is the real binary name** (`crates/rr-cli/Cargo.toml`:
  `[[bin]] name = "rr-cli"`), so the healthcheck's `rr-cli` and the
  `--entrypoint /usr/local/bin/rr-cli` in the build test both resolve.
* **`--entrypoint` is a `docker run`/`docker create` flag, not part of the
  image** (`docker --help` lists it under both), so the `docker run --rm
  --entrypoint /usr/local/bin/rr-cli … --help` test below exercises the flag, not
  an image assumption.

Once this user may reach the daemon (`usermod -aG docker` and a new login, as quoted
above), the first honest test is, and the first command is the assertion this whole
file rests on: a binary in a slim image that finds every library it needs:

```sh
docker build -t rustrepeater:local .          # the ldd assertion is the check
docker compose --profile sim up --build
```

---

## The image

Three stages, one output binary pair.

| Stage | Base | Produces |
| --- | --- | --- |
| `ui` | `node:26-bookworm-slim` | `/ui/dist` from `npm ci && npm run build` (`ui/package.json`: `build` = `tsc -b && vite build`) |
| `builder` | `rust:1.99.1-slim-bookworm` | `target/release/rustrepeater` and `target/release/rr-cli` |
| `runtime` | `debian:bookworm-slim` | `/usr/local/bin/{rustrepeater,rr-cli}` + `libusb-1.0-0`, `libgcc-s1`, `ca-certificates` |

**The UI is built before cargo, and that ordering is load-bearing.**
`crates/rr-daemon/build.rs` copies `<workspace>/ui/dist` into `OUT_DIR/dist`
and `web/assets.rs` embeds it with `rust-embed` (`#[folder = "$OUT_DIR/dist"]`).
If `ui/dist` is missing it writes a *"UI not built"* placeholder page and the
build **succeeds** — so a silently missing dashboard is a real failure mode,
not a hypothetical one. Two defences: `.dockerignore` excludes the host's
`ui/dist` (a stale bundle would otherwise be baked into a binary that claims to
match this commit), and the Dockerfile `test -f ui/dist/index.html` after
copying the freshly built one in.

`ca-certificates` is **not** needed by the daemon — nothing in the dependency
graph makes an outbound TLS connection. It is there so an operator debugging
inside the container can reach a TLS endpoint.

`curl` is deliberately **not** installed, which is why the healthcheck does not
use it (see [Healthcheck](#healthcheck)).

Build:

```sh
docker build -t rustrepeater:local .
docker run --rm --entrypoint /usr/local/bin/rr-cli rustrepeater:local --help
```

No BuildKit-only syntax is used (no `# syntax=` line, no heredocs, no
`--mount=type=cache`), because this host's docker has no buildx plugin.

**No dependency-cache layer, on purpose.** A `cargo fetch` layer would need one
`COPY` line per crate manifest (a glob like `COPY crates/*/Cargo.toml crates/`
flattens the directory structure and breaks path deps), and a workspace that
gains a crate would silently lose the cache. If build time matters to you, add
a registry cache mount — it needs BuildKit.

`cargo build --release --locked` uses `Cargo.lock` as-is. If a dependency is
added without updating the lockfile, the image build fails with cargo's own
message rather than quietly resolving something new.

---

## Run it with a radio

### 1. Give the web API a token, before anything else

`RR_WEB_TOKEN` is required by the compose file itself (`${RR_WEB_TOKEN:?…}`),
so every `docker compose` command on the `radio` service fails until it
exists. Put it in `./.env` next to `docker-compose.yml` (compose reads that
file automatically; `.dockerignore` excludes `.env*` so it can never enter the
image). `COMPOSE_PROFILES` goes in the same file so you do not have to repeat
`--profile radio` on every command:

```sh
{ printf 'RR_WEB_TOKEN=%s\n' "$(openssl rand -hex 24)"; echo COMPOSE_PROFILES=radio; } > .env
chmod 0600 .env
```

Both services are behind a profile, so without `COMPOSE_PROFILES` every
`exec`/`logs`/`run`/`stop` command needs `--profile radio` (or `--profile sim`)
in front of it, or compose says the service does not exist. Every command below
assumes `COMPOSE_PROFILES` is set in `./.env`; if it is not, add the flag.

### 2. Seed the host config dir

The container reads its config from a bind mount, because that file carries
PSKs and identity-key paths and has no business being in an image layer:

```sh
mkdir -p config
docker run --rm --entrypoint cat rustrepeater:local \
    /usr/share/rustrepeater/config.example.toml > config/config.toml
chmod 0600 config/config.toml
```

(Plain `docker run`, not `docker compose run`, so step 1 is not a prerequisite
for step 2. The name matters: the image's `CMD` is
`run /etc/rustrepeater/config.toml` and `./config` is mounted at
`/etc/rustrepeater`, so this file must be `config.toml` — any other name leaves
the container with no config and an exit at once.)

The seed is `container/config.example.toml` in the repository, copied into the
image at build time rather than generated by the Dockerfile, so the file you get
is the file that is tested — see [Status](#status-what-is-verified-and-what-is-not).

Edit it: add your `[channel]`/`[[mc_channels]]` rows, set `[device] node_id`,
and if a second adapter is attached, name the port path (below). The seed has
no secrets in it, so `0600` is for the file you turn it into.

### 3. Start it

```sh
docker compose --profile radio up -d --build
docker compose logs -f rustrepeater
```

The default command is `run` (relay), matching `docs/systemd/rustrepeater.service`.
For a passive capture, set `command: ["monitor", "/etc/rustrepeater/config.toml"]`
on the service — `monitor` really is RX-only (the header prints `[monitor]` and
every slot's `tx` stays 0), which is how you prove it to yourself.

### 4. Check it

```sh
docker compose exec rustrepeater rr-cli ctl --port 7790 status
curl -s -H "Authorization: Bearer $(sed 's/RR_WEB_TOKEN=//' .env)" \
     http://127.0.0.1:8080/api/status | head
```

Then open `http://127.0.0.1:8080/` (the SPA itself is not token-gated; every
`/api/*` call it makes asks for the token and the page shows the token gate
until you paste it).

### USB: the three ways, and which to use

The bench's adapter is **VID:PID `1a86:5512`** (MeshToad / bare CH341). libusb
needs to *open and ioctl* the device node, which means both that the node is
visible inside the container and that the container's cgroup is allowed to
read/write it.

| Approach | What it is | Trade-off |
| --- | --- | --- |
| **`device_cgroup_rules: ["c 189:* rmw"]` + a `/dev/bus/usb` bind** (the default here) | The rule grants the cgroup the USB character-device class (major 189); the bind mount is what makes the nodes *visible*, because libusb enumerates by reading `/dev/bus/usb`. Neither alone works. | Covers **every** USB device on the host, so "which radio" is decided by the config, not by the compose file. This is the right shape for this project, because of the replug rule below. Narrow the rule to one device (`c 189:<minor> rmw`, minor = `bus*256 + address`) only if you also accept that it changes on replug. |
| `devices: ["/dev/bus/usb/003/007"]` | Bind one node and grant its cgroup access. | Narrowest, and **breaks on every replug and reboot**: bus number and device address are assigned at enumeration. Use it only where that pinning is the point. |
| `privileged: true` | Turns off isolation: all devices, `CAP_SYS_ADMIN`, no seccomp/apparmor default. | It works, and it is the fastest way to find out whether your problem is USB at all. It is not how this stack ships. |

**The selector rule, from AGENTS.md and worth repeating here:** bus/address move
on every replug and reboot, so the stable way to say *which* adapter is the
**physical port path** — `[radio.usb] port = "3-2"` (or `port = "3-2.4"` behind
a hub), or `--usb port=3-2` on the command line. Inside a container:

```sh
docker compose exec rustrepeater rr-cli devices              # what is here, and its port path
docker compose exec rustrepeater rr-cli devices --all-usb    # every USB device, CH34x ids annotated
docker compose exec rustrepeater rr-cli probe                # reset each chip and read GetStatus twice
```

`rr-cli probe` is the one that answers "is the chip answering" — healthy is
`0x2a` (STBY_RC) → `0x32` (STBY_XOSC) after the TCXO nudge; `0x00`/`0xFF` means
MISO is stuck, unchanged means the TCXO is not powered and TX would be ignored.

If the container says no devices matched `0x1a86:0x5512`, check the host first:
`lsusb`, and `ls /sys/bus/usb/devices/`. A radio that vanished from the bus
while nothing was touching it is a cable/power/hub problem, not a container
problem (AGENTS.md fact 26).

### Running as non-root

The container runs as root, and that is a deliberate choice rather than an
oversight: `/dev/bus/usb/<bus>/<addr>` is `root:root` on most hosts, so a
non-root container user cannot open it for the ioctls libusb needs. To run
unprivileged you need all three of:

1. a host udev rule making the node group-writable, e.g.
   `SUBSYSTEM=="usb", ATTR{idVendor}=="1a86", ATTR{idProduct}=="5512", MODE="0660", GROUP="plugdev"`;
2. `user: "<uid>:<gid>"` matching that group, plus `group_add` for the GID;
3. the state volume and the config dir pre-owned by that uid/gid (a fresh named
   volume is root-owned, so the state write fails on first run).

`cap_drop: [ALL]` and `no-new-privileges` are kept in both profiles; root
inside the container still opens the device node through ordinary owner
permissions, so no capability is needed.

---

## Run the lab profile (no radio, no RF)

```sh
docker compose --profile sim up --build
# dashboard: http://127.0.0.1:8081/   token: sim-dev-token-not-a-secret (or your RR_WEB_TOKEN)
docker compose --profile sim exec rustrepeater-sim rr-cli ctl --port 7799 status
```

This runs `backend = "sim"` (`rr-sim`): an in-process simulated SX1262 on a
named in-process medium. **It opens no radio and puts nothing on air** — `rr-sim`
emits no RF at all, nothing auto-detects it, a config has to name it, and the run
banner prints `SIMULATED`. It exists so the dashboard, the websocket streams, the
REST API and the config endpoints can be driven on a machine with no MeshToad
attached, and it is never a fallback for a missing radio.

What you get on the dashboard: the scan loop, the coverage table, per-slot
counters, the event console, `/metrics` buckets filling up, `/config` and
`/slots` and `/channels` all live. What you do **not** get: decoded RX rows.
This config has one simulated board, and a half-duplex radio is deaf while it
transmits, so a `ctl send` produces a TX event and an air-pulse mark but no
echo — there is no second board on the medium to hear it.

To watch frames actually cross a bridge, run the two-board fabric instead. Save
this as `config/sim-fabric.toml` (it is the in-image sim config plus a second
radio, on the same air so they can hear each other):

```toml
[device]
name = "rustrepeater-sim-fabric"
node_id = "0xDEADBEEF"

[radio]
backend = "sim"
name = "up"
[radio.sim]
medium = "compose-lab"
node = 0
speed = 20

[[radios]]
name = "down"
backend = "sim"
[radios.sim]
medium = "compose-lab"
node = 1
speed = 20

[slot]
name = "sim-up"
protocol = "meshtastic"
freq_hz = 906_875_000
bw_khz = 500
sf = 7
cr = 5
preamble = 16
sync_word = 0x24B4
radio = "up"

[[slots]]
name = "sim-down"
protocol = "meshtastic"
freq_hz = 906_875_000
bw_khz = 500
sf = 7
cr = 5
preamble = 16
sync_word = 0x24B4
radio = "down"

[bridge]
enabled = true
mt_shift = true
mt_repeats = 0
mt_hop_cost = 1

[duty]
window_s = 3600
budget_pct = 30

[relay]
backoff_ms = 100
seen_ttl_s = 600

[server]
port = 7792          # per radio: up 7792, down 7793

[web]
listen = "0.0.0.0:8082"   # per radio: up 8082, down 8083
token_env = "RR_WEB_TOKEN"

[state]
path = "/var/lib/rustrepeater/fabric.json"
```

and run it with the image directly — each radio gets its own API and companion
socket at `port + i`, so both need publishing:

```sh
docker run -d --name rr-fabric \
  -e RR_WEB_TOKEN=sim-dev-token-not-a-secret \
  -p 127.0.0.1:8082:8082 -p 127.0.0.1:8083:8083 \
  -v "$PWD/config:/etc/rustrepeater" \
  -v rr-fabric-state:/var/lib/rustrepeater \
  --read-only --tmpfs /tmp \
  rustrepeater:local run /etc/rustrepeater/sim-fabric.toml

docker exec rr-fabric rr-cli ctl --port 7792 status        # radio "up"
docker exec rr-fabric rr-cli ctl --port 7793 status        # radio "down"
docker exec rr-fabric rr-cli ctl --port 7792 send "hello"  # up TX -> down hears -> bridge shifts back
docker rm -f rr-fabric
```

`speed = 20` compresses the wall clock only; airtime is still computed and
still gated. The dashboard for this run is on `127.0.0.1:8082` (radio `up`) and
`127.0.0.1:8083` (radio `down`) — one API per radio, by design.

---

## Mounts

| Mount | Where | Why it is there | Read-only? |
| --- | --- | --- | --- |
| `./config` | `/etc/rustrepeater` | The operator's config: PSKs, channel rows, node id. Never in the image. | **No, if you use the web editors.** `config_api::write_toml` writes `<file>.bak` beside the config and stages the new text in `<file>.rr-new` there before renaming it over the target (so `.rr-new` does not persist, but it does have to be creatable), which means `POST /api/config/apply`, `/api/config/slots` and `/api/config/channels` all fail on a `:ro` mount. Mount it `:ro` deliberately and those three endpoints become errors — everything else keeps working. |
| `/dev/bus/usb` | `/dev/bus/usb` | Makes the USB device nodes visible to libusb. Paired with `device_cgroup_rules`. | rw (a device node's mode is about opening it, not the directory) |
| `rustrepeater-state` (named volume) | `/var/lib/rustrepeater` | `[state] path`: the seen-cache and the event-log tail, flushed atomically and restored at start — which is what lets the API's `?since=` cursor survive a restart. | must be writable |
| `tmpfs` | `/tmp` | The rootfs is read-only; this is the one scratch path. Nothing in the daemon needs it today; it is cheap insurance. | writable |

The rootfs itself is `read_only: true`. Nothing in the daemon writes anywhere
else: the companion socket is TCP on 127.0.0.1, not a unix socket in `/run`, and
the dashboard is compiled into the binary.

**The state volume holds a private key if you enable identity features.**
`[mc_advertise] key` and `[nodeinfo] key` default to *beside* `[state] path`
(`mc-identity.key` / `mt-identity.key`), created `0600` and never overwritten.
So `rustrepeater-state` is not disposable cache: `docker compose down -v`
destroys the node id that container created, and the next run advertises as a
different node — which, on a real MeshCore net, means a new node appearing in
every peer's list. Back the volume up, or pin the keys to the config dir with an
explicit `key = "/etc/rustrepeater/mc-identity.key"`. (A fabric derives one state
file per radio — `fabric-up.json`, `fabric-down.json` — while the identity key
beside them stays a single file, so the fabric has one node id. On a fabric,
`[mc_advertise]` must also name `slot`, or one identity gets advertised once per
radio.)

---

## Ports, and why the companion socket is not published

| Surface | Inside the container | In compose | Reachable from the host at |
| --- | --- | --- | --- |
| HTTP/WS API (`[web] listen`) | `0.0.0.0:8080` (radio) / `0.0.0.0:8081` (sim) | published on the **host loopback** by default | `127.0.0.1:8080` / `127.0.0.1:8081` |
| Companion socket (`[server] port`) | `127.0.0.1:7790` / `127.0.0.1:7799` | **not published** | nowhere outside the container |

The daemon binds the companion socket to `127.0.0.1` in code
(`server.rs`: `TcpListener::bind(("127.0.0.1", port))`). In a bridge network
that address belongs to the container's own namespace, so a published port for
it would forward to nothing — publishing it would be theatre. It stays
unpublished and you reach it the way the daemon's threat model expects:

```sh
docker compose exec rustrepeater rr-cli ctl --port 7790 status
docker compose exec rustrepeater rr-cli ctl --port 7790 nodes --n 20
docker compose exec rustrepeater rr-cli ctl --port 7790 shutdown
```

**If you genuinely want it on the host loopback** (so `rr-cli ctl` from your
shell and `ssh -L` work unchanged), use host networking instead of publishing:

```yaml
services:
  rustrepeater:
    network_mode: host
    # ports: removed — the daemon binds what the config says, on the host's
    # stack. Set [web] listen = "127.0.0.1:8080" and [server] port = 7790.
```

That is a real change in shape, and two of its consequences are good ones:
`[web] listen` can go back to `127.0.0.1:8080` (so `Config::validate` no longer
demands a token — though keeping one costs nothing), and a browser reaching the
API over an SSH forward presents as a genuine loopback peer, which makes
`key_edits` work as designed. The cost is that the container is on the host's
network stack: no port mapping, no network isolation, and whatever the config
binds is bound on the host.

### `key_edits` in bridge mode — read this before the first key write

`[web] key_edits` defaults to `"loopback"`: `POST /api/config/channels` refuses
a request whose **peer address** is not loopback. In bridge network mode a
browser's request arrives from the docker bridge gateway, not from `127.0.0.1`,
so key writes are refused with `403 not_loopback` **even when you are sitting at
the host's own loopback-published port**. Two honest remedies:

1. **`network_mode: host` + `ssh -L 8090:127.0.0.1:8090 <host>`** — the peer
   really is loopback, the default stays, nothing widens. This is what the
   project's own docs recommend for a LAN.
2. **`[web] key_edits = "any"`** — network peers may write keys. `validate`
   refuses it without a token, and the daemon prints a startup warning, because
   a token authenticates without encrypting: a key typed into a browser over a
   cleartext path is readable by anything that can read that path.

Option 2 with no TLS in front is a decision to accept that risk on a trusted
network. The daemon has no TLS of its own.

---

## Healthcheck

```yaml
test: ["CMD-SHELL", "rr-cli ctl --port 7790 status > /dev/null 2>&1"]
```

It runs the daemon's own companion-socket client, which is already in the image
because operators need `rr-cli` anyway.

* **Why not `curl /api/status`?** Two reasons, both verified in this tree. The
  image has no curl (and installing one just for a probe is a bigger attack
  surface than the probe is worth), and — checked against `web.rs` — `status` is
  registered **inside the token-gated `api_routes` group**, so with a token
  configured `/api/status` answers **401** to an unauthenticated request. A naive
  `curl -f` healthcheck would mark a perfectly healthy container unhealthy
  forever. There is no unauthenticated HTTP route to probe: `/openapi.json` and
  the SPA are open, but they answer "the HTTP thread is up", not "the daemon is".
* **Why a literal port and not `$RR_CTL_PORT`?** Because the companion socket is
  the only thing this probe can reach, a wrong port is not a harmless fallback —
  it is a permanently unhealthy container. `RR_CTL_PORT` is still exported into
  the container for the operator's own `rr-cli ctl` invocations; the healthcheck
  just does not depend on it. (Compose also interpolates `${…}` in the file
  itself, so a `$` there needs `$$` to reach the container's shell at all —
  another way for a variable-based probe to silently test the wrong thing.)
* **What it proves:** the process is alive and its companion-socket thread
  accepts a connection and answers `status`.
* **What it does not prove:** that the radio is present, armed, or hearing
  anything. `open_radio()` runs *before* `web::start()` in the scan loop
  (`engine.rs`), so a missing adapter means the process exits before either
  surface exists — with `restart: unless-stopped` that is a crash loop, and
  `docker compose logs` is where you see why. A wedged scan loop with a live
  status thread would also still pass. For air liveness, look at
  `ctl status`'s per-slot `rx` counters or the dashboard's air-activity row.
* **If you disable `[server]` in your config**, this healthcheck fails — there is
  then no unauthenticated surface left to probe. Either keep the companion socket
  on (it is loopback-only inside the container), or install curl in the runtime
  stage and probe the API with the token the config names, which works only
  because `token_env` puts it in the container's environment:

  ```sh
  curl -fsS -H "Authorization: Bearer $RR_WEB_TOKEN" http://127.0.0.1:8080/api/status
  ```


---

## Secrets, honestly

* **The web token has a real env-var path.** `[web] token_env = "RR_WEB_TOKEN"`
  is a supported config key (`config.rs`, `Web::token_env`), and
  `Web::resolve_token()` reads it at startup. A named variable that is *not* in
  the environment is a **hard startup error**, not a silent downgrade to no
  auth, and an empty value is an error too. So the container story is: the
  config file names the variable, compose supplies it (from `./.env` or your
  secret store), and no secret is in the image, in the compose file, or in a
  layer. `[web] token` (the literal key) still works if you would rather keep
  it in the mounted file — then that file must be `0600`, for the reason in the
  next bullet.
* **The config file is the secret.** It carries `[channel] psk_b64` and
  `[[mc_channels]] secret_b64`, and `/api/config` serves the file back over
  HTTP. Keep it `0600` on the host. The API redacts by key-name substring and
  then **refuses to round-trip its own redacted document** (`409 secret_loss`),
  so do not try to manage the config by reading `/api/config` and writing it
  back — paste a candidate TOML, or edit the file.
* **Nothing secret is in the build context.** `.dockerignore` excludes
  `**/*.local*.toml` (the gitignored bench configs with real PSKs), `**/*.key`
  (identity seeds), `.env` and `.env.*`. The two configs baked into the image
  (`/usr/share/rustrepeater/config.example.toml`, `config.sim.toml`) contain no
  keys — the sim one uses a test node id and no channel row at all.
* **`references/` never enters the image.** It is ~305 MB of GPL clones plus a
  python venv on the host, no part of which a Rust build reads; the
  MIT/Apache-2.0 image does not carry GPL sources.
* **No TLS in the daemon.** Terminate TLS in a reverse proxy, or use
  `ssh -L`. A bearer token over cleartext authenticates and does not encrypt.
* **The dashboard's CSP** (`script-src 'self'`, no inline script) is set by the
  daemon, not by the container, so it survives containerization unchanged.

---

## Stopping, restart policy, and the state flush

`restart: unless-stopped` is what a repeater wants. Two things follow.

**`docker compose stop` is a cooperative stop.** `docker stop` sends SIGTERM and
waits `stop_grace_period` (default **10 s**) before SIGKILL. The daemon installs a
SIGTERM/SIGINT handler that parks the same `engine::Stop` that `rr-cli ctl shutdown`
parks, so the loop leaves at the top of its next iteration, writes the state file,
and lets the MQTT publisher finish its good-bye. Measured on this host: **305 ms**
from `kill -TERM` to the process being gone, against docker's 10 s — the flush and
the good-bye both happen well inside the grace.

```sh
docker compose stop rustrepeater        # SIGTERM: flush + good-bye, then gone
docker compose exec rustrepeater rr-cli ctl --port 7790 shutdown
                                        # same stop, but the API/socket path
```

Both are honest; the socket verb exists because it can be asked for *remotely* and
because it answers what the run reported before it left. The one order to respect:
after a socket `shutdown` the process exits 0, and `unless-stopped` brings it back
up (and re-opens the radio). Use `docker compose stop` or `down` to take it down for
good. A **second** signal is taken as "now, not politely" and exits immediately
without the flush — Ctrl-C twice if a run is wedged — and `kill -9` is the same with
no chance to object. What that costs is documented in
[mqtt.md](./mqtt.md): the broker's retained Last Will replaces our own statement of
why we left, so a killed run is recorded as `reason: "connection-lost"` rather than
`"clean"`.

**A bounded unattended capture** uses the daemon's own deadline, not
`timeout(1)`, so the flush still happens:

```sh
docker compose run --rm --service-ports rustrepeater \
    monitor /etc/rustrepeater/config.toml --seconds 3600
```

`--service-ports` is there because `docker compose run` does **not** publish the
service's `ports:` unless you ask (or set `compose.interpose_run`), so without it
the dashboard is unreachable for the whole capture.

One thing to know about profiles and `./.env`: `COMPOSE_PROFILES` is read
**host-side** to choose which services are active (the Compose reference lists it
as a pre-defined *CLI* variable, alongside `COMPOSE_PROJECT_NAME` and
`COMPOSE_FILE`). Whether `docker compose run` also injects it into the
container's own environment is a docker-runtime claim this host cannot check with
no daemon, so it is not asserted here — and nothing in this stack reads it inside
the container anyway. The practical point is the collision, not the injection: a
variable named `radio` or `sim` in `./.env` and a profile named `radio` or `sim`
are the same namespace to Compose, so keep profile names out of your env file.

---

## Limitations, and what is not claimed

* **Nothing here has been executed.** No image built, no container run, no
  compose file rendered by compose. See [Status](#status-what-is-verified-and-what-is-not).
* **`rr-spidev` in a container is not claimed to work.** The crate itself is
  labelled UNTESTED on hardware in this repo, so "container + spidev works"
  would be two unverified things stacked. Mechanically you would add
  `devices: ["/dev/spidev0.0", "/dev/gpiochip0"]` (and whichever `gpiochipN`
  the hat's lines are on) and keep `c 189:* rmw` out of it, but nobody has
  clocked a byte that way here.
* **No realtime scheduling.** `docs/systemd/rustrepeater.service` sets
  `CPUSchedulingPolicy=fifo` + priority 10 to help the 1 ms DIO1 poll loop on a
  loaded host. Compose has no equivalent that survives `cap_drop: [ALL]`
  (`CAP_SYS_NICE` and `--sysctl kernel.sched_rt_runtime_us=-1` both want more
  privilege). On a quiet host this is invisible; on a loaded one, a missed busy
  edge is a plausible failure and this stack cannot rule it out.
* **Single architecture.** No buildx on this host, so no manifest list is
  built. The image is whatever arch built it; an SBC target needs an explicit
  `--platform` and a builder that can do it.
* **A `[[radios]]` fabric offsets both listeners** — `[server] port + i` and
  `[web] listen + i` — so a two-radio config in one container needs two
  published ports and two companion sockets. The compose file publishes one of
  each, for the single-radio shape it was written for.
* **`[capture] path`** (raw air-frame capture) must point inside the writable
  volume, or the append fails on the read-only rootfs.
* **The `sim` profile's fallback token is public** (`sim-dev-token-not-a-secret`
  is in this repo). It is only ever published on the host loopback; override
  `RR_WEB_TOKEN` if you change `RR_SIM_BIND`.
