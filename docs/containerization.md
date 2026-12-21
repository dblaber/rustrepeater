# Containerizing rustrepeater

The daemon in a container, and a compose stack with two profiles: one that
drives a real CH341/MeshToad on the host's USB bus, and one that runs the
lab-only `backend = "sim"` board so the dashboard can be driven with no radio
attached.

Files this document describes: `Dockerfile`, `docker-compose.yml`,
`.dockerignore`, the two seed configs it ships (`container/config.example.toml`,
`container/config.sim.toml`), the two host-side files that decide which radio the
container may open (`container/99-rustrepeater-radio.rules`,
`container/radio-node.sh` — `container/README.md` is their command-by-command
runbook), and `.env.example`. There is deliberately **no
`Dockerfile.dev`** — the builder stage *is* the dev image
(`docker build --target builder -t rr-dev .`), and a second file would duplicate
it and drift.

---

## Status: what is verified and what is not

**This host can build images, and the image has been built and run** — on the
deployed bench (the bench host), where a container from it has been up for hours with
a green healthcheck. What was true when this document was written is not true
today, so both states are recorded rather than the second overwriting the first.

**Both halves of the build path are now measured, and they are not one path.** A
development workspace resolves the eight libraries by path, so `tools/build-bins.sh`
takes its `cargo build` branch there; a *published* tree has no library crates in it
at all, so the same script takes the `cargo install --git … --tag …` branch, which
puts `rmesh` on disk where no `cargo build -p` can. On 2026-12-14 the published tree
was cloned from its primary and built with `docker build .` on this host (amd64), and
it finished: the install branch fetched `rustmesh` at tag `v0.1.0` anonymously, and
the runtime image carries `/usr/local/bin/rustrepeater` and `/usr/local/bin/rmesh`,
with `rmesh --help` answering inside the container. What that does **not** cover is
the `arm64` cross-build for the bench, the `sim` profile, and a container with the
CH341 granted to it — see the deploy and profile sections below.

Measured on 2026-12-12 on the dev host:

```console
$ docker version --format '{{.Server.Version}}'
29.9.0
$ ls -l /var/run/docker.sock
srw-rw----+ 1 root docker 0 Dec  7 13:46 /var/run/docker.sock
$ id -nG | tr ' ' '\n' | grep -x docker || echo "not in docker group"
not in docker group
$ docker buildx version
github.com/docker/buildx v0.39.1 …
$ docker buildx ls
default*      docker      running   v0.34.0    linux/amd64 (+4), linux/arm64, linux/386
$ ls /proc/sys/fs/binfmt_misc/ | grep -c qemu-aarch64
1
```

The socket now carries an **ACL** (`+`), which is why an access works while
`id -nG` still omits `docker`: group membership is fixed at login and the ACL
grants this user directly. The 2026-12-09 reading below — same host, before that
ACL — is kept because the rule it recorded is still the rule: without the ACL or
the group, `docker info` fails and every `up`/`run`/`exec` is unrun.

On **the bench host** the picture is the old one: the deploy user is in `sudo` but not
in `docker`, so `docker ps` there answers `permission denied … docker.sock` and
`sudo` wants a password. Load and recreate on that host are root's work (or the
operator's); this document's deploy commands are written that way.

Two build facts from 2026-12-12, both measured the hard way:

* `docker buildx build --platform linux/arm64 --load .` **failed** — buildx tried
  to bootstrap a `buildx_buildx:v0.31.1` builder image and Docker Hub answered
  `toomanyrequests` (anonymous pull limit). The plain daemon build needs no such
  image and is the path that works:
  `docker build --platform linux/arm64 -t rustrepeater:<tag> .`
* Cross-building arm64 works because `qemu-aarch64` is registered in
  `binfmt_misc`; the cargo stage runs under emulation, so it is slow (the last
  build spent **666 s** there) and its output is byte-comparable with the
  amd64 build of the same tree.

What a container has since been **observed** doing on the bench host (2026-12-11 and
-12, `docker ps` and an HTTP request from that host):

| Observation | Meaning for this document |
| --- | --- |
| `rustrepeater:local  Up 9 hours (healthy)  rustrepeater-rustrepeater-1` | the healthcheck goes green — one of the claims below was inference, and is no longer |
| `0.0.0.0:8081->8080/tcp` | the published-port shape in `docker-compose.yml` is what a real run uses |
| `GET :8081/api/status` → `{"ok":false,"error":"no credential: …","auth_methods":["Basic"]}` | the listener answers from inside the container and its one credential is Basic, refused verbatim |
| mounts: `<checkout>/config → /etc/rustrepeater`, named volume → `/var/lib/rustrepeater` | the config mount and the state volume are how a real deployment reads its config and keeps its `[state]` and identity keys across a recreate |
| `docker stop` under compose | fact 41's cooperative stop (measured **305 ms**) ran against the container the supervisor asks politely, so `[state]` flushes and the retained bus status says `reason:"clean"` |

Everything below this section that is **not** in those tables is still reasoning
from the tree — the `sim` profile has never been started, the two-profile port
collision has still never been refused by dockerd, and no container has ever
touched a radio that is not the one bench's adapter.

<details>
<summary>Readings from 2026-12-09, when this host's daemon was not reachable</summary>

```console
$ docker info
permission denied while trying to connect to the docker API at unix:///var/run/docker.sock
$ ls -l /var/run/docker.sock
srw-rw---- 1 root docker 0 Nov 25 09:01 /var/run/docker.sock
$ id -nG | tr ' ' '\n' | grep -x docker || echo "not a member of the docker group"
not a member of the docker group
```

`usermod -aG docker <user>` plus a new login, or root, is all that is missing.
Everything below about behaviour is derived from reading this tree; everything
about the build is unverified. The project's rule is that unverified things get
labelled, so this section is explicit.

</details>

Commands actually run on 2026-12-09 against the current compose file, and their
real output (the same six commands were first run on 2026-11-28; the credential
variable they name changed with the bearer token's removal, and the results below
are today's):

| Command | Result |
| --- | --- |
| `command -v docker` | `/usr/bin/docker` |
| `docker --version` | `Docker version 29.9.0, build f415da838…` |
| `docker info` | `permission denied while trying to connect to the docker API at unix:///var/run/docker.sock` |
| `getent group docker` | `docker:x:48:` — the group has **no members**, and `id` does not list it |
| `docker compose version` | `Docker Compose version v5.6.0` (a CLI plugin; client-side) |
| `docker buildx version` | `docker: unknown command: docker buildx` — no buildx plugin |
| `python3 -c "yaml.safe_load(open('docker-compose.yml'))"` | parses; both anchors resolve, both profiles and both healthchecks read back as expected. **This is a YAML check, not `docker compose config`** — no schema validation, no interpolation |
| `RR_ADMIN_PASSWORD=dummy docker compose --profile radio config` | **exit 0**, and the rendered document carries `image: rustrepeater:local`, `build.context`/`dockerfile`, the two bind/named volumes, the literal-port healthcheck and `host_ip: 127.0.0.1`, `published: "8081"`, `target: 8080` on the published port, and `RR_ADMIN_PASSWORD: dummy` in the service's environment. Compose's own schema check + interpolation, client-side — it needs no daemon |
| `RR_ADMIN_PASSWORD=dummy docker compose --profile sim config` | **exit 0**, `command: [run, /usr/share/rustrepeater/config.sim.toml]`, no `devices:` at all, published `127.0.0.1:8081`, `RR_ADMIN_PASSWORD: dummy` |
| `docker compose --profile sim config` (no `RR_ADMIN_PASSWORD` at all) | **exit 0**, rendering `RR_ADMIN_PASSWORD: sim-dev-password-not-a-secret` — and this is a fix, not a baseline. It used to fail: see the defect below |
| `RR_ADMIN_PASSWORD=d RR_RADIO_NODE=/dev/bus/usb/003/010 docker compose --profile radio config` | `devices:` renders as source == target == that path, so the node is granted **at its canonical libusb path**, which is the whole point (see [USB](#usb-giving-the-container-exactly-one-radio)) |
| `RR_ADMIN_PASSWORD=d docker compose --profile radio config` (no `RR_RADIO_NODE`) | `devices: [{source: /dev/null, …}]` — the inert default. The container starts, the daemon prints `no CH341 adapter matched 0x1a86:0x5512` and exits |
| `docker compose --profile radio --profile sim config` | **exit 0**, both services published on `127.0.0.1:8081`. Compose does *not* reject the duplicate at model time, so the collision is dockerd's to refuse at create time — **now measured**: `Bind for 127.0.0.1:8081 failed: port is already allocated` (see the 2026-12-14 table) |

Re-running `docker compose config` on 2026-11-29 (compose v5.6.0) **found a real
defect**: an `image:` key inside the `x-build` anchor was rejected —
`services.rustrepeater.build additional properties 'image' not allowed` — so
every `docker compose … up` in this document would have failed at that line.
The tag now lives only on each service's own `image:`, which is the key that
both names the build and names what the service runs.

A second defect, found the same way on the same day and **caused by this
document's own earlier claim about the mandatory credential**. The radio service
used to spell its credential `${RR_WEB_TOKEN:?RR_WEB_TOKEN is required…}`, and the
claim was that this made *radio* commands fail until it was set. It did that, and
it also broke the other profile — the measured output, from when the variable this
block passed through was still the bearer token:

```console
$ docker compose --profile sim config
error while interpolating services.rustrepeater.environment.[]: required variable
RR_WEB_TOKEN is missing a value: RR_WEB_TOKEN is required - …
```

Compose interpolates **every service in the file before it applies profiles**, so
a required variable in a service that is not selected still has to resolve. A lab
run on a laptop with no radio should not need a production password, so the radio
service now passes the variable through (`- RR_ADMIN_PASSWORD`, sequence form —
compose rejects a block that mixes the sequence and mapping spellings) and the
refusal lives with the rule that needs it, in the daemon at startup
(`Web::resolve_admin_secret`, `config.rs`):

```text
[web] admin_password_env = "RR_ADMIN_PASSWORD" is set but RR_ADMIN_PASSWORD is not in the environment: export the admin password, or drop the key and use admin_password_hash
[web] admin_password_env = "RR_ADMIN_PASSWORD" resolved to an empty password
```

Both of those are the daemon's own text (`config.rs`), and they cover unset *and*
set-but-empty, which is the case a `${VAR:-}` default would have turned into an
empty password. `container/README.md` shows the one-line shell pre-flight for
anyone who wants the failure before the build.

What changed on 2026-11-29 is *why* a credential is wanted here. `Config::validate`
no longer refuses a non-loopback bind with no credential — a password over
cleartext authenticates without encrypting, so it was never what made a LAN bind
safe, and the daemon now prints a warning instead of refusing. The container is
still authenticated, and it is authenticated by the **seed**, not by validate: the
seed names `[web] admin_password_env = "RR_ADMIN_PASSWORD"`, and a named variable
that is absent stops the web API — measured 2026-12-14, the run prints
`web API disabled: …is not in the environment` and keeps scanning. It is a refusal
whose scope is the listener, not the daemon; see
[the measured container run](#the-two-no-credential-cases-are-opposite-and-a-healthy-container-can-have-no-dashboard).
The bearer token the seed used to name is
gone, so there is no second credential to choose between: the three spellings left
are the same password — the passed-through variable, `[web] admin_password_hash`
(what `rustrepeater passwd` and the dashboard's first-run step write), or
`[web] admin_password` in cleartext. Precedence is hash, then env, then file, so a
hash written into the mounted config **outranks** the variable and survives a
`--force-recreate`; delete `admin_password_hash` to hand the credential back to
`RR_ADMIN_PASSWORD`. See [Secrets, honestly](#secrets-honestly).

Two more things were measured on 2026-11-29, on the **host** rather than in a
container, because they are the parts of the container story a container would only
obscure:

| Check | Result |
| --- | --- |
| `BROKER=127.0.0.1:18841 tools/mqtt-smoke/run.sh` | **36 checks, 0 failed.** A `backend = "sim"` run on this host: the bus rows graded against `GET /api/status`, the toggles' written file graded on disk, both stop paths graded from the broker's retained copy, the forced leave graded from the log and the exit status, and the bus view graded in the three states a run of its own needs (broker refusing, no `[mqtt]` table, and a start refused before a socket opened) |
| `kill -TERM` a real `backend = "ch341"` monitor run | **252 ms** to exit: `signal 15 — stopping cooperatively…`, then `stopping on request`, `[state]` written. `rspike` immediately afterwards: **6× `[PASS]`**, so the stop left the chip usable |
| The same against a simulated run, twice more | 503 ms with the retained `reason:"clean"`; and with a **second** `kill -TERM`, `again — leaving now` and death **by** the signal (`rc` 143) rather than exit 0 — the escape hatch. What is graded there is the forced leave and the exit status, not the state file: the cooperative stop flushes within a few hundred ms, so a file on disk says nothing about which signal won |

So the *daemon's* behaviour under the signal `docker stop` sends is measured; what
is not measured is that docker's stop reaches pid 1 in this image (no init process
is installed, and the daemon is pid 1, so nothing stands between the signal and the
handler — but that is a claim about a container nobody has started).

Because `docker info` used to fail on this host, `docker build` and every
`up`/`run`/`exec` were recorded here as **unrun**. That is no longer the state of
the world (see the 2026-12-12 readings above: the image is built, and a container
of it has run for hours on the deployed bench), so the list below is now *what is
still* inference rather than *what was all* inference:

* The image **has** been built, for `linux/arm64`, and the stage layout, the apt
  package list and the base tags have therefore been executed — the amd64 build
  of this tree is still unrun here.
* `docker-compose.yml` **has** been rendered by compose (both profiles, exit 0),
  so its schema and its interpolation are observed, not inferred — and the radio
  profile has been *started* on the deployed bench, so its config mount, its
  state volume and its published port are observed too. What is still not
  observed is the `sim` profile at all, and whether granting one node under
  `devices:` really admits the CH341 on a host where the operator has not already
  done that by hand. What is *not* inference any more is the two halves
  those claims rest on, and both were measured rather than asserted — see
  [USB: giving the container exactly one radio](#usb-giving-the-container-exactly-one-radio).
* **A container has touched a radio**: the deployed bench runs the radio profile
  and its frames are the ones the operator's apps see. What has *not* happened is
  a container started on this dev host, or one given a `rustmesh-spidev` node.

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
  `ldd target/debug/rmesh` is the same set. That is the whole native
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
  test also refuses a seed that carries a `psk`, a literal `token` line (kept as a
  guard after the bearer token's removal) or a cleartext `admin_password =`. This is why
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
  `[server] port`, `[web] listen/admin_password_hash/admin_password_env/admin_password/live_capacity/key_edits`
  (`Web` is `deny_unknown_fields` and no longer has `token`/`token_env`, so an old
  seed that still names one is a startup error naming the keys it does accept),
  `[state] path`, and — added 2026-11-29 — `[mc_advertise]
  enabled/name/interval_s/key/slot`, `[nodeinfo]
  enabled/long_name/short_name/interval_s/slot/key`, `[mqtt]
  enabled/url/topic_root/username/password_env/qos/format/encryption`
  (`gateway_id`/`client_id` documented but commented out).
  Because `cargo` was off-limits while other agents had the tree open, the check
  was done without it: a script that parses the `pub struct X { … }` bodies out of
  `config.rs` (honouring `#[serde(rename = "…")]`, which is why
  `[mc_advertise] type` is a legal key for the `adv_type` field) and compares them
  to the keys each TOML actually uses. Run over all 23 committed configs — both
  seeds and every example — it reports nothing, which is the result that makes it
  worth anything: the same script flags `[mc_advertise] adv_type` when the rename
  is ignored, so it is not simply passing everything.
* **The udev rule does what the file says**, checked without installing it.
  `udevadm verify` (v261) is a syntax and name-resolution check; `udevadm test -D
  <dir>` is the one that answers "does it match *this* device", because it loads
  rules from any directory and runs them against a real syspath:

  ```console
  $ udevadm verify container/99-rustrepeater-radio.rules
  1 udev rules files have been checked.
    Success: 1
    Fail:    0
  $ mkdir -p /tmp/extrarules && cp container/99-rustrepeater-radio.rules /tmp/extrarules/
  $ udevadm test --action=add -D /tmp/extrarules /sys/bus/usb/devices/3-2
  3-2: /tmp/extrarules/99-rustrepeater-radio.rules:1 SYMLINK+="rustrepeater-radio":
       Added device node symlink "rustrepeater-radio".
  ```

  The same run is what decided the rule's final shape. Before the file was added,
  the live device already had `GROUP="usb"` from `/usr/lib/udev/rules.d/40-gentoo.rules`
  and `MODE="0664"` from `50-udev-default.rules` — so the first draft of this rule,
  which set `GROUP="plugdev", MODE="0660"` (the Debian idiom), *removed* access the
  host was already granting. The shipped rule adds only the name. A
  serial-matched variant (`ATTR{serial}=="20003089"`, the number this adapter
  reports as `ID_SERIAL_SHORT`) was tested the same way: it fires, and the same
  rule with a non-matching serial does not.
* **One node, granted at its canonical path, is enough for libusb** — measured on
  this host with the system `libusb-1.0` (`/usr/lib64/libusb-1.0.so.0.5.0`, the
  same one the image links) inside `unshare -rm`, with `/dev/bus/usb` replaced by a
  tmpfs holding exactly one node bind-mounted at its own path:

  | `/dev/bus/usb` inside the namespace | `libusb_get_device_list` | `libusb_open` on the one present | on the others |
  | --- | --- | --- | --- |
  | the host's, unchanged (control) | 18 devices | OK | OK |
  | one node, at `/dev/bus/usb/003/008` | 18 devices | **OK** | `No such device (it may have been disconnected)` |

  Three things follow, and all three shaped the compose file. Enumeration comes
  from **sysfs**, not from `/dev` and not from the udev database — hiding
  `/run/udev` entirely (which is what a container does; docker does not mount it)
  changed nothing, `udev_enumerate_scan_devices` still returned 0 while libusb
  still listed 18 devices with their VID:PID. The node must exist at
  `/dev/bus/usb/%03u/%03u`, because that is the path libusb builds in
  `get_usbfs_fd` — a symlink name is not it. And a device whose node is absent is
  *enumerated and unopenable*, which is the failure mode an operator sees when
  `RR_RADIO_NODE` points at a stale node: `rmesh devices` lists the adapter,
  opening it fails.
* **What the container runtime does with a `devices:` entry**, read from the two
  sources that decide it rather than from a blog post. moby's
  `daemon/pkg/oci/devices_linux.go` `DevicesFromPath` `Lstat`s the host path,
  follows it with `filepath.EvalSymlinks` if it is a symlink, and builds one
  `specs.LinuxDevice` plus one `LinuxDeviceCgroup{Allow, Type, Major, Minor,
  Access}` from the major:minor it stat()s — so the allow-list is a
  **(major, minor) pair**, and the node is created in the container at
  `pathInContainer`. runc's `libcontainer/rootfs_linux.go` `createDeviceNode`
  calls `pathrs.MkdirAllParentInRoot` before the mknod, so `/dev/bus/usb/003/` is
  created for the node and no bind mount of the tree is needed.
* **The minor arithmetic**, from `udevadm info -q property` on live devices:
  `minor = (busnum - 1) * 128 + (devnum - 1)` — `usb3` (bus 3, devnum 1) is
  `189:256`, the MeshToad (bus 3, devnum 10) is `189:265`, bus 1 devnum 7 is
  `189:6`. `container/radio-node.sh` prints the same pair from `stat -c '%t/%T'`
  and agrees with udev, which is the cross-check that the formula is not a
  reading of a header file. This is why the grant cannot be a constant.
* **Neither seed config declares `[[radios]]`**, so both run the single-radio
  dispatch and the `--usb`/`--spi` overrides are available (`main.rs` refuses
  those flags only for a fabric config). A fabric is still runnable — see the
  two-board recipe above — it just cannot be combined with a device selector.
* **`/api/status` is inside the credential-gated route group** (`web.rs`:
  `.route("/status", get(status))` is registered on `api_routes`, which gets
  `require_credential` — the middleware that checks the one credential). That is why the
  healthcheck probes the companion socket instead of HTTP — see
  [Healthcheck](#healthcheck).
* **`rmesh` is the real binary name** (`crates/rustmesh-cli/Cargo.toml`:
  `[[bin]] name = "rmesh"`), so the healthcheck's `rmesh` and the
  `--entrypoint /usr/local/bin/rmesh` in the build test both resolve.
* **`--entrypoint` is a `docker run`/`docker create` flag, not part of the
  image** (`docker --help` lists it under both), so the `docker run --rm
  --entrypoint /usr/local/bin/rmesh … --help` test below exercises the flag, not
  an image assumption.

Once this user may reach the daemon (`usermod -aG docker` and a new login, as quoted
above), the first honest test is, and the first command is the assertion this whole
file rests on: a binary in a slim image that finds every library it needs:

```sh
docker build -t rustrepeater:local .          # the ldd assertion is the check
docker compose --profile sim up --build
```

### Run on 2026-12-14, against a daemon, from the published tree

Both of those have now been executed — on this host, amd64, from a **clone of the
published repository** rather than this working tree. That distinction is the reason
the run is worth recording: a published tree contains no library crates, so
`tools/build-bins.sh` took its `cargo install --git … --tag …` branch, which had never
run anywhere before.

| Command | Result |
| --- | --- |
| `docker build -t rr-pair-check:local .` | **exit 0**; the install branch fetched `rustmesh` at tag `v0.1.0` anonymously and the image was written |
| `docker run --rm --entrypoint ls … -l /usr/local/bin` | `rustrepeater` 8.6 MB and `rmesh` 1.7 MB — the tool's binary is in the image, which is what the `cargo install` branch exists to achieve |
| `docker run --rm --entrypoint rmesh … --help` | prints its usage: the slim runtime resolves every library it needs |
| `cp container/config.sim.toml config/config.toml && docker compose --profile sim up -d` | **`Up (healthy)`**; banner `… — SIMULATED, no radio hardware is in use`, the coverage table, and `t=0.000s mc advert node=… mode=0x20 irq=0x0001` |
| `curl -o /dev/null -w '%{http_code}' http://127.0.0.1:8081/api/status` | `401` — the lab password genuinely gates the API |
| `curl -u admin:<lab password> …/api/status` | the status document; `… -H 'Accept: text/html' …/` → `200` and `<!doctype html>`: the embedded SPA is served from inside the image |
| that same config under the **radio** service, `RR_ADMIN_PASSWORD` unset | `web API disabled: …`, the run continues, `docker ps` says `healthy`, and the published port answers `Connection reset by peer` — see [The two "no credential" cases](#the-two-no-credential-cases-are-opposite-and-a-healthy-container-can-have-no-dashboard) |
| the radio profile while a sim container held port 8081 | `Bind for 127.0.0.1:8081 failed: port is already allocated`, the first container unaffected |
| the radio profile with the radio seed, on this host | reached the hardware and printed `Error: opening CH341` (retried): this host's adapter was not available to that container, so **the device-grant path is still ungraded** |

What that still does not cover: the `arm64` cross-build the bench actually runs (the
deploy section below has those measurements), `--profile radio` on a host where the
adapter is present and granted, `[mqtt]` publishing from a container, and the `sim`
dashboard **rendered** in a browser — here the SPA was read over HTTP, not painted.

---

## The image

Three stages, one output binary pair.

| Stage | Base | Produces |
| --- | --- | --- |
| `ui` | `node:26-bookworm-slim` | `/ui/dist` from `npm ci && npm run build` (`ui/package.json`: `build` = `tsc -b && vite build`) |
| `builder` | `rust:1.99.1-slim-bookworm` | `/artifacts/bin/{rustrepeater,rmesh}`, written by `tools/build-bins.sh` |
| `runtime` | `debian:bookworm-slim` | `/usr/local/bin/{rustrepeater,rmesh}` + `libusb-1.0-0`, `libgcc-s1`, `ca-certificates` |

`tools/build-bins.sh` is what keeps one Dockerfile valid in both published trees.
In the development workspace both binaries are workspace members, so it runs one
`cargo build --release --locked`. In the application-only tree the library crates
are a git dependency, and `cargo build -p rustmesh-cli` cannot reach a
dependency's binary at all — `cargo install --git … --tag … rustmesh-cli --bin rmesh` can (the package is required: a `--git` source holds two packages with binaries, and cargo refuses to guess), and
it takes the URL and tag from the `ARG LIBS_URL` / `ARG LIBS_TAG` lines, which the
generator fills with the same values the root `Cargo.toml` names. The script then
asserts both binaries exist and answer `--help`, because the compose healthcheck
runs `rmesh ctl` and a missing `rmesh` marks a healthy daemon unhealthy forever.
A *private* library repository would additionally need a deploy key and
`CARGO_NET_GIT_FETCH_WITH_CLI=true` in this stage.
**The UI is built before cargo, and that ordering is load-bearing.**
`crates/rr-daemon/build.rs` copies `<workspace>/ui/dist` into `OUT_DIR/dist`
and `web/assets.rs` embeds it with `rust-embed` (`#[folder = "$OUT_DIR/dist"]`).
If `ui/dist` is missing it writes a *"Dashboard not built"* placeholder page and the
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
docker run --rm --entrypoint /usr/local/bin/rmesh rustrepeater:local --help
```

No BuildKit-only syntax is used (no `# syntax=` line, no heredocs, no
`--mount=type=cache`), so `docker build` and `docker buildx build` both work — and
on 2026-12-12 only the plain `docker build` did, because `buildx` wanted to pull a
builder image from Docker Hub and the anonymous pull limit refused it.

## Architecture: amd64, arm64, riscv64

The image is built for three architectures and published as one multi-arch
manifest list, so any pull resolves to the image for the reader's architecture.
The tag decides *what* resolves: `master` is the rolling build of `main`,
`latest` is the newest **release** (moved only by a release tag — see
`publishing.md`'s *Releasing*), `v<version>` is an immutable release, and
`dev-<branch>` is a feature branch published on purpose (`publishing.md`'s
*Feature branches in public*). Each
architecture is built its own way, and the shape of
each build is the interesting part:

| arch | how it is built | emulation | Dockerfile |
| --- | --- | --- | --- |
| amd64 | native on `ubuntu-latest` | none | `Dockerfile` |
| arm64 | native on `ubuntu-24.04-arm` (free arm64 runner for public repos) | none | `Dockerfile` |
| riscv64 | cross-compiled on `ubuntu-latest`; runtime stage is COPY-only | **none to build**; qemu only to *run* the smoke test | `Dockerfile.riscv64` |

The first two share the plain `Dockerfile`, which pins no platform: every `FROM`
resolves the base image for the host the build runs on, so an arm64 runner
produces an arm64 image with no `--platform` flag and no qemu. The riscv64 build
is the one that needs care, and it is a separate file for that reason — see
below.

### Why the plain Dockerfile is arm64-capable

All three of its bases publish a **linux/arm64** manifest — queried from the
registry's own tag API on 2026-12-06, the same check that verified the tags
exist above:

```console
$ curl -s https://hub.docker.com/v2/repositories/library/rust/tags/1.99.1-slim-bookworm \
    | jq -c '.images[] | select(.os=="linux") | {architecture, variant}'
{"architecture":"amd64","variant":null}
{"architecture":"ppc64le","variant":null}
{"architecture":"386","variant":null}
{"architecture":"arm","variant":"v7"}
{"architecture":"arm64","variant":"v8"}
$ curl -s https://hub.docker.com/v2/repositories/library/node/tags/26-bookworm-slim \
    | jq -c '.images[] | select(.os=="linux") | {architecture, variant}'
{"architecture":"amd64","variant":null}
{"architecture":"arm64","variant":null}
{"architecture":"ppc64le","variant":null}
$ curl -s https://hub.docker.com/v2/repositories/library/debian/tags/bookworm-slim \
    | jq -c '.images[] | select(.os=="linux") | {architecture, variant}'
{"architecture":"amd64","variant":null}
{"architecture":"arm","variant":"v7"}
{"architecture":"arm64","variant":"v8"}
{"architecture":"ppc64le","variant":null}
{"architecture":"386","variant":null}
```

What that establishes: the build is *schedulable* on an aarch64 host — no
x86-only step, no `--platform` pin, and nothing in the dependency graph needs an
x86 assembler; the `ldd` assertion in the runtime stage runs per-architecture and
grades whatever the host resolved. CI now exercises this on a real arm64 runner
rather than leaving it as schedulability.

### riscv64: a cross-compiled image, built without emulation

`Dockerfile.riscv64` exists because the build host (amd64 on CI) is not the
architecture the image runs on. It re-shapes the same three stages:

- **Stages 1 and 2 are pinned `--platform=$BUILDPLATFORM`**, so npm and cargo run
  *natively* on the build host. Stage 2 cross-compiles both binaries for
  `riscv64gc-unknown-linux-musl`.
- **Stage 3 is `debian:trixie-slim` pinned to `linux/riscv64` and holds no `RUN`
  step at all** — only `COPY`. A COPY-only stage needs no emulation, so this image
  builds on any Docker host with BuildKit and **no binfmt/qemu registered**. The
  build was verified on the dev host (docker 29.9.3, no qemu handlers) with a bare
  `docker build -f Dockerfile.riscv64`: it produced `arch=riscv64` with both
  binaries confirmed `UCB RISC-V … static-pie linked, stripped`. qemu is needed
  only to *run* the result, which is what CI's smoke step registers it for.

Three facts make this work, each earned the hard way:

**Why trixie and not bookworm.** Debian made riscv64 an official release
architecture in trixie (13), and `debian:trixie-slim` publishes a riscv64
manifest; bookworm — what the sibling Dockerfile's runtime uses — has none. The
version skew across the three images is forced, not chosen. The base is *not*
`scratch`, because the compose healthcheck is `CMD-SHELL rmesh ctl … status`,
which needs `/bin/sh`; trixie-slim carries one, so the riscv64 image keeps the
same healthcheck as the other two. (A shell also means `docker exec … sh` still
works for debugging.)

**Why the binaries are static.** The cross target has no system libusb to link
against, so libusb1-sys (via rusb) compiles its vendored copy — the sibling
Dockerfile documents both link paths, and this is the other one. The payoff is
that the runtime stage installs **no packages at all**: no libusb-1.0-0, no
libgcc-s1, no `ldd` assertion (a static binary has no dynamic loader to resolve),
and no ca-certificates — nothing in the dependency graph makes an outbound TLS
connection. One caveat worth knowing: hostname resolution is musl's own resolver
(it reads `/etc/resolv.conf` and queries it directly, fine inside a container,
but no nsswitch.conf and no TCP fallback for truncated answers).

**Why zig, and why the wrapper is a rewriter.** zig is the C compiler and linker
for the cross target: `zig cc -target riscv64-linux-musl` is a complete clang +
bundled musl toolchain, so no distro cross-gcc package (which would be glibc-only
anyway) is needed. Version and checksum are pinned in the Dockerfile
(`ZIG_VERSION=0.17.1`, `ZIG_SHA256=3581863e…`) — a linker is part of the build,
and "this image is this source" has to cover it. The wrapper
(`cross/riscv64-linux-musl-gcc.sh`, copied to `/usr/local/bin/riscv64-linux-musl-gcc`)
is a **rewriter, not a prepend**: cc-rs and rustc pass the Rust-style triple
(`--target=riscv64-unknown-linux-musl`), zig's target parser rejects it
(`UnknownOperatingSystem` — no `unknown` vendor position), and zig honours the
**last** `--target`, so a prepended `-target riscv64-linux-musl` would be silently
overridden by cc-rs's flag. The wrapper rewrites every `riscv64*` `--target` (in
both `--target=X` and `--target X` forms) to zig's `riscv64-linux-musl`, and adds
one when the invocation carries none (rustc's link step need not pass a target).
`tools/build-bins.sh` wires it in through cargo's `CARGO_TARGET_<TRIPLE>_LINKER`
via `RR_CROSS_LINKER`, and its cross-architecture check asserts each artifact is
an ELF **of the machine the target implies** (`file`'s `RISC-V`), not merely an
ELF — a cross build that silently produced a host binary would be ELF too.

One BuildKit advisory is expected and **documented, not silenced**: the constant
`FROM --platform=linux/riscv64` trips `FromPlatformFlagConstDisallowed` (a lint
*preference* that the platform be a variable). The constant is the point — this
Dockerfile exists to produce a riscv64 image on any host, so the platform must not
be overridable by accident — and silencing it would need a `# syntax=` directive
(this repo ships none, on purpose). The build exits 0.

### CI: three builds, one manifest

`.github/workflows/ci.yml` (GitHub mirror only — the GitLab primary has no Docker
executor) builds the three architectures as one matrix, smoke-tests each, and then
merges the per-architecture tags into the single tag a reader pulls:

1. a `plan` job decides **once** what the ref publishes — `latest` for `main`, the
   `v*` tag itself for a tag push, nothing for a PR or a dispatch — and that
   decision gates every push step and the manifest job;
2. the `image` matrix builds each architecture (amd64 and arm64 with the plain
   `Dockerfile`, riscv64 with `Dockerfile.riscv64` + qemu for the smoke run only)
   and pushes `<tag>-<arch>` when the plan publishes;
3. the `image-manifest` job runs `docker buildx imagetools create` to merge the
   three per-arch tags into `<tag>`, then reads the manifest back and fails if any
   of `linux/amd64`, `linux/arm64`, `linux/riscv64` is missing.

Building each architecture on a native or cross runner and merging afterwards is
what keeps this fast and emulation-free — a single `buildx --platform` build would
run every `RUN` step under qemu, minutes slower, and would need qemu for amd64 and
arm64 as well. **What is verified and what is not:** the riscv64 image *builds*
(verified on the dev host, and in CI on every push) and its binaries are asserted
to be RISC-V ELFs; the CI smoke run executes them under qemu. What is **not**
claimed is a run on real riscv64 hardware — no such board is on this bench, and
qemu is not the same as a board.

**The first publish run, and the fix it forced (2026-12-18).** The first run of
this job built and pushed all three architectures, created the merged manifest,
and then failed its own verify step: `latest` held two `linux/amd64` entries and
no `linux/riscv64`. The build and the binaries were not at fault — the pushed
riscv64 image's own config carried `architecture: riscv64` and the right label —
but the manifest *list* the default docker-driver builder publishes alongside the
image. With attestation/provenance on, that builder wraps a foreign-arch build in
an index whose entry is attributed to the **build host's** platform, so the
riscv64 image built on an amd64 runner was pushed as `linux/amd64`, and
`imagetools create` merged that wrong attribution. The fix is `--provenance=false`
on the build step: the image is published as a plain single manifest, and
`imagetools create` reads each platform from the image config, which was already
correct. amd64 and arm64 build on their own architecture, where host == image, and
were never affected; only the cross-built riscv64 was. The workflow's own verify
step is the re-check, and it fails again if any of the three is still missing.

**The published image now names its own commit (2026-12-21).** A container built
here answers `commit: null` on `/api/status` unless the build identity is passed,
because `.dockerignore` keeps `.git` out of the context — and the reader of a
pulled image is exactly the person who cannot see the repository it came from.
That was measured on a deployed box running `ghcr.io/...:latest`: healthy,
relaying, and unable to say which build it was. Two changes fix it, and the third
proves it. The build step passes `RR_BUILD_COMMIT` (the first seven of
`github.sha`), `RR_BUILD_COMMIT_FULL` and `RR_BUILD_TAG` — the tag only on a `v*`
push, because `latest` is a branch and not a version. `Dockerfile.riscv64` had no
such `ARG`/`ENV` block at all, so even a passing arg would have been dropped on
the cross-built architecture; it now declares the same four as the sibling. And
the smoke step greps the short commit out of the installed binary, so an image
that silently loses its stamp fails the pipeline instead of shipping.

**The stamp names the *published* repository's commit, not the dev tree's** —
which is correct, and not a mismatch to chase. The two trees are generated and
each has its own history, so an image built from repo B answers `commit:
fa6980a` while the change that produced it is `3f36cf4` in the checkout that
generated it. Neither hash is wrong: `fa6980a` resolves on gitlab.com and its
GitHub mirror, which is the repository an image reader can see, and the dev hash
resolves nowhere off this machine. Verified against the pushed image itself
(`grep -ao fa6980a /usr/local/bin/rustrepeater` answers it), and the CI smoke
step is that same grep — so this is measured, not assumed.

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

### 1. Give the web API a credential, before anything else

`[web] admin_password_env = "RR_ADMIN_PASSWORD"` in the seed, so you will not get a
dashboard without it — not because a `0.0.0.0` bind is refused unauthenticated (it is
allowed, with a startup warning), but because an `admin_password_env` that names a
variable which is not
in the environment is a refusal, and the case the seed puts you in is the one where
that refusal takes away the **listener** rather than the run: the log prints
`web API disabled: …`, the radio keeps scanning and the container reads `healthy`. See
[The two "no credential" cases](#the-two-no-credential-cases-are-opposite-and-a-healthy-container-can-have-no-dashboard).
Compose passes the variable through; it does
not enforce it, because a required variable in one service breaks the *other*
profile too (measured, and explained in [Status](#status-what-is-verified-and-what-is-not)).
So say it yourself, once, before you wait for a build:

```sh
: "${RR_ADMIN_PASSWORD:?the radio profile will not start without it}"
```

Put it in `./.env` next to `docker-compose.yml` (compose reads that file
automatically; `.dockerignore` excludes `.env*` so it can never enter the
image). `COMPOSE_PROFILES` goes in the same file so you do not have to repeat
`--profile radio` on every command:

```sh
{ printf 'RR_ADMIN_PASSWORD=%s\n' "$(openssl rand -base64 24)"; echo COMPOSE_PROFILES=radio; } > .env
chmod 0600 .env
```

The seed's credential can be handed back to the file at any time: the dashboard's
first-run step (`POST /api/config/password`) writes `admin_password_hash`, and
`Web::resolve_admin_secret` ranks the hash **above** `admin_password_env`. So a
password set from a browser outranks this variable and survives a
`--force-recreate` with `RR_ADMIN_PASSWORD` exported — delete `admin_password_hash`
from the mounted `config/config.toml` to give the credential back to the
environment.

Both services are behind a profile, so without `COMPOSE_PROFILES` every
`exec`/`logs`/`run`/`stop` command needs `--profile radio` (or `--profile sim`)
in front of it, or compose says the service does not exist. Every command below
assumes `COMPOSE_PROFILES` is set in `./.env`; if it is not, add the flag.

### 2. Name the adapter, once per host

The grant in `docker-compose.yml` is resolved from a name, so give the adapter one:

```sh
sudo cp container/99-rustrepeater-radio.rules /etc/udev/rules.d/
sudo udevadm control --reload-rules && sudo udevadm trigger
ls -l /dev/rustrepeater-radio          # -> ../bus/usb/003/010
```

Skip it and nothing is broken — `container/radio-node.sh` falls back to scanning
sysfs by VID:PID, and refuses to guess if two adapters match. What you lose is the
thing the whole design rests on: a name that survives a replug, so the resolution
step below has something stable to resolve. `ls` printing a target under
`/dev/bus/usb/` is the point — that path is what changes, and the rule is what
stops you having to care about it. See
[USB](#usb-giving-the-container-exactly-one-radio) for what the rule can and cannot
do, and `container/README.md` for the two-adapter variant.

### 3. Seed the host config dir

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
`/etc/rustrepeater/config.toml` and `./config` is mounted at
`/etc/rustrepeater`, so this file must be `config.toml` — any other name leaves
the container with no config and an exit at once.)

The seed is `container/config.example.toml` in the repository, copied into the
image at build time rather than generated by the Dockerfile, so the file you get
is the file that is tested — see [Status](#status-what-is-verified-and-what-is-not).

Edit it: add your `[channel]`/`[[mc_channels]]` rows, set `[device] node_id`,
and if a second adapter is attached, name the port path (below). The seed has
no secrets in it, so `0600` is for the file you turn it into. Three things in it are
deliberately not what you might expect:

* **`[nodeinfo] enabled = false`.** Not a default left alone — a rule. A signed
  nodeinfo is encrypted to the TX egress, so `Config::validate` refuses
  `[nodeinfo]` without `[channel]`, `[channel]` requires `psk_b64`, and
  `every_example_config_loads` refuses any line in `container/*.toml` that starts
  with `psk`. A secret-free seed therefore cannot enable it, and no committed
  config in this repo does. To run with an identity, add the `[channel]` row to
  *your* `config/config.toml` (gitignored, not scanned) and flip the flag; the
  seed's comment block is the exact snippet.
* **`[mc_advertise] enabled = false`.** An enabled identity table mints its
  signing key on the first armed run, and the key IS the node — a seed that
  armed one would make every peer know this radio as a node the operator never
  chose, ahead of the dashboard's own identity flow (`/identities` → Generate
  identity). The first run is therefore receive-only, and the identity is
  created where you choose to create it. The seed's comment block says what
  turning it on costs and what it buys (MeshCore peers attributing your
  repeats to a named node).
* **`[mc_relay]` ships on by default.** MeshCore flood relaying is the one
  behaviour a repeater exists for, and the seed states it the way a single-radio
  repeater actually runs: `path_hash = "auto"` (the stamp is this node's own
  identity prefix) and `same_slot = true` (a forward leaves by the air it
  arrived on). Until a MeshCore identity exists **and is carried by a slot** the
  relay is **dormant** — the run starts, hears and decodes, repeats nothing, and
  the startup banner says so — and generating the identity on `/identities` and
  assigning it to a MeshCore slot are what arm it, because those writes restart
  the run. No key is minted by the seed itself: the dormant state follows the
  same "the operator chooses when to be a node" rule the advert table follows.
* **`[mqtt] enabled = false`.** The seed's broker url is a placeholder, and its
  topic roots and default client ids are shared by every deployment that ships
  them — two deployments connecting under one identifier disconnect each other
  in a loop (MQTT-3.1.4-2). The bus goes on when the broker, the credential and
  the per-host names are yours to choose. The password is a config field: set it
  on the config screen (it lands in the protocol's own table at `0600`), or name
  a variable with `password_env` as an optional override. The chain never
  refuses — with neither, the session connects anonymously and a broker that
  needs a credential says so on the `mqtt` status block; see
  [Secrets](#secrets-honestly) and `docs/mqtt.md`.

### 4. Resolve the node, and start

```sh
eval "$(container/radio-node.sh)"          # RR_RADIO_NODE=/dev/bus/usb/003/010
docker compose --profile radio up -d --build
docker compose logs -f rustrepeater
```

`radio-node.sh --show` prints the same resolution for a human, including the
major:minor the cgroup will be granted. Without it, `RR_RADIO_NODE` is unset and
the compose file grants `/dev/null`: the container starts, the daemon prints
`no CH341 adapter matched 0x1a86:0x5512` and exits. That inert default is on
purpose — the alternative was a grant covering every USB device on the host.

The default command names no mode: the daemon starts in **monitor** (RX-only)
until the operator confirms relaying from the dashboard, and remembers that
choice in its `[state]` file — every restart after the confirmation resumes
relaying, until it is flipped back. That is the confirm-once gate: this drives
a transmitter, and a fresh deploy should not key it on a frequency the operator
has not confirmed is legal where they are. `monitor` really is RX-only (the
header prints `[monitor]` and every slot's `tx` stays 0), which is how you prove
it to yourself. To pin a box to one mode regardless of the memory — a configured
relay, say — set `command: ["run", "/etc/rustrepeater/config.toml"]` on the
service, as `docs/systemd/rustrepeater.service` shows.

### 5. Check it

```sh
docker compose exec rustrepeater rmesh ctl --port 7790 status
# The one credential, in the shape a script sends. Both spellings below expand in
# the shell before exec, so the password is visible in `ps` and in history either
# way; where that matters, keep it out of argv with a curl config file
# (`curl -K <(printf 'user = "admin:%s"\n' "$RR_ADMIN_PASSWORD") …`).
curl -s -u "admin:$RR_ADMIN_PASSWORD" http://127.0.0.1:8081/api/status | head
curl -s -H "Authorization: Basic $(printf 'admin:%s' "$RR_ADMIN_PASSWORD" | base64 -w0)" \
     http://127.0.0.1:8081/api/status | head
```

Then open `http://127.0.0.1:8081/`. The SPA itself is not credential-gated (`/` and
`/openapi.json` are public so the page can render its own gate); every
`/api/*` call it makes carries one — the admin password in `sessionStorage` for the
tab — and the gate stays up until the daemon
accepts what it is given. `8081` is the host side; the container listens on `8080`, and
both are variables — see [Ports](#ports-and-why-the-companion-socket-is-not-published).

### An SPI hat instead of the USB adapter

The USB path above grants one bus node resolved at `up` time. An SPI hat needs
no USB node at all — its `/dev/spidevX.Y` and the `/dev/gpiochipN` carrying the
control lines are fixed per board (device tree / HAT+ EEPROM), so there is no
udev rule and no resolution step. The repo ships the override:

```sh
# config/config.toml: backend = "spidev" + [radio.spi] pins — the RAK6421 +
# RAK13302 wiring is the worked example
# (crates/rr-daemon/examples/config.spidev.toml); the pin table and the
# en_pins rule for front-end boards are in docs/hardware.md#spi-boards.
RR_SPI_DEVICE=/dev/spidev0.0 RR_SPI_CHIP=/dev/gpiochip0   # the defaults; set in .env to differ

docker compose -f docker-compose.yml -f docker-compose.spi.yml --profile radio up -d --build
```

`docker-compose.spi.yml` appends those two grants to the radio service's
device list (compose merges `devices:` by concatenation, so the inert
`/dev/null` default of the USB grant shows up in `config` beside them and costs
nothing). The container runs as root and the grant is a device-cgroup entry, so
host node permissions do not matter inside it. Two things this path does not
yet claim: nobody on this bench has clocked a byte through a container to an
SPI radio (the RAK6421 + RAK13302 field bring-up was bare metal), and TX
conducted power through a switched front end is uncalibrated — see
[`hardware.md`](hardware.md#spi-boards). A monitor-first start is the honest
one for either reason.

### Deploying to an SBC bench from this host (what the bench actually runs)

> **On the SBC itself, pulling is usually the better path.** CI publishes
> `ghcr.io/dblaber/rustrepeater` as a multi-arch manifest list within minutes of
> a push to `main`, so on a 2 GB-class Pi — where a native build is slow enough
> to be painful — `docker pull ghcr.io/dblaber/rustrepeater:master` is the
> recommended install for the newest development build, and the same pull
> without `:master` (`latest`) for the newest **release**. The build-and-load
> recipe below is for the bench this repo is
> developed on (an air-gapped arm64 host with no registry route), and it stamps
> the build identity the pulled image also carries.

The bench is an `aarch64` host with the radio on it, and the image is
built here and *loaded* there — there is no registry. These are the commands as
run on 2026-12-12, and they are the ones to reach for again. `<bench-host>` is the
bench's hostname and `<checkout>` the repo's directory on it:

```sh
# 1. Build for arm64 on this host. Plain `docker build`, not `buildx`: the buildx
#    CLI wants to bootstrap its own builder image and the anonymous Docker Hub
#    limit answers `toomanyrequests`. qemu-aarch64 is registered in binfmt_misc,
#    so the cargo stage runs here under emulation — about 11 minutes.
#    Do not run two of these at once: same Dockerfile, same BuildKit vertices, so
#    killing one client cancels the other's solve and a cancelled build can still
#    leave its shell reporting exit 0. Check the image exists before shipping it.
#    The build args stamp the build identity into the binary — the short and
#    full commits the dashboard and `/api/status` report — because
#    `.dockerignore` keeps `.git` out of the context. The tag arg failing on an
#    untagged HEAD is the normal case, hence the `2>/dev/null`; without the
#    commit args the build logs a `cargo:warning` and answers `commit: null`.
docker build --platform linux/arm64 \
  --build-arg RR_BUILD_COMMIT=$(git rev-parse --short=7 HEAD) \
  --build-arg RR_BUILD_COMMIT_FULL=$(git rev-parse HEAD) \
  --build-arg RR_BUILD_TAG=$(git describe --tags --exact-match HEAD 2>/dev/null) \
  -t rustrepeater:arm64-$(date +%Y%m%d) .
docker image inspect rustrepeater:arm64-$(date +%Y%m%d) --format '{{.Architecture}}'

# 2. Check the new binary can read the deployed file BEFORE anything restarts: the
#    file is the operator's, and a config error discovered after a recreate is an
#    outage discovered by the operator.
ssh root@<bench-host> 'cat <checkout>/config/config.toml' > /tmp/dep.toml
./target/debug/rustrepeater devices /tmp/dep.toml      # loads + validates, then lists

# 3. Ship it. `docker load` from a stream; the tarball never lands on disk.
docker save rustrepeater:arm64-$(date +%Y%m%d) | ssh root@<bench-host> docker load

# 4. Keep a rollback tag, move `local`, recreate. If the bench's docker socket is
#    root-only (the deploy user is not in the group), go through ssh root.
ssh root@<bench-host> 'cd <checkout> \
  && docker tag rustrepeater:local rustrepeater:prev \
  && docker tag rustrepeater:arm64-<tag> rustrepeater:local \
  && docker compose up -d'
```

`docker compose up -d` recreates on its own when `rustrepeater:local` moves to a new
image id, so `--force-recreate` is not needed. The restart is the cooperative one —
SIGTERM parks `engine::Stop`, `[state]` flushes, the bus gets its retained
`reason:"clean"` before DISCONNECT — so the rollback is only about the binary, never
about state: `docker tag rustrepeater:prev rustrepeater:local && docker compose up -d`
comes back to the same `[state]`, the same node ids, the same monotonic advert
timestamps.

**What is actually running**, read from the container rather than assumed:

```sh
# Per-protocol bus rows, the identity pair, and the CAD adaptivity, over the
# companion socket (no web credential needed inside the container).
ssh root@<bench-host> 'docker exec rustrepeater-rustrepeater-1 rmesh ctl --port 7790 status' \
  | jq '.data | {mode, slots: [.slots[].name], bus: .mqtt | {meshtastic, meshcore}, id: .identity}'

# The dashboard the daemon embeds, compared by hash — not by which URL you happened
# to curl. `assets/index-*.js` and the CSS are public; /api/* is not.
curl -s -H 'accept: text/html' http://<bench-host>:8081/ | grep -o '/assets/[^"]*\.js'
sha256sum ui/dist/assets/index-*.js        # must match the served bytes
```

The two airframes publish under their own client ids (`rustrepeater-a-mt`,
`rustrepeater-a-mc`), so the log prints one `mqtt[<protocol>]: publishing to …` line
each — that is the shortest check that the per-protocol broker wiring is live. A
broker capture taken with the file's own credentials (`-u <broker-user> -P …`) answers the
same thing from the other side: `msh/US/NY/2/e/LongFast/!<node-id>` for Meshtastic,
`rustrepeater/meshcore/{status,tx,rx}` for MeshCore.

What a redeploy does **not** change is the credential. The mounted file carries
`[web] admin_password_hash`, which outranks `[web] admin_password_env` and therefore
outranks whatever `RR_ADMIN_PASSWORD` the supervisor happens to export, and the
broker's password is in the file too (`[mqtt] password`, which
`Mqtt::resolve_password()` falls back to when a `password_env` names a variable the
container never got). Both survive a recreate because both live in the bind-mounted
`config/`, not in the image.


The bench's adapter is **VID:PID `1a86:5512`** (MeshToad / bare CH341). libusb
needs to *open and ioctl* the device node, which means both that a node is
reachable inside the container at the path libusb will ask for and that the
container's cgroup is allowed to read/write it.

What ships is one `devices:` entry naming one node, resolved at create time:

```yaml
    devices:
      - "${RR_RADIO_NODE:-/dev/null}"
```

and no `device_cgroup_rules`, no `/dev/bus/usb` bind, no `privileged`. The three
facts that make that the only shape worth shipping:

1. **The allow-list is a (major, minor) pair, and both numbers move.** moby builds
   the cgroup entry from the major:minor it stat()s off the host path, and for a
   USB node `minor = (busnum - 1) * 128 + (devnum - 1)` (measured above). Bus
   number and device address are assigned at enumeration, so they change on every
   replug and every reboot. "This radio, forever" is therefore not expressible as
   a constant in a file — which is the sentence that kills both the wildcard rule
   and the pinned path.
2. **libusb opens `/dev/bus/usb/%03u/%03u`, built from those same two numbers**
   (`os/linux_usbfs.c`, `get_usbfs_fd`). A node that exists inside the container
   only under a udev `SYMLINK=` name is a node libusb enumerates and cannot open —
   measured, see the table in [Status](#status-what-is-verified-and-what-is-not).
   So the grant names the canonical path, and the symlink's job is to be a stable
   *name to resolve*, not the thing that is mounted.
3. **Enumeration needs neither `/dev/bus/usb` nor the udev database.** It comes
   from sysfs. Hiding `/run/udev` — which is what a container does, docker does not
   bind-mount it — changed nothing in the measurement. So there is no
   `/dev/bus/usb` bind here any more, and its absence is not a missing piece.

The alternatives, and why each one lost:

| Approach | What it actually grants | Why it is not here |
| --- | --- | --- |
| ~~`device_cgroup_rules: ["c 189:* rmw"]` + a `/dev/bus/usb` bind~~ (what this file shipped until 2026-11-29) | The cgroup entry `c 189:* rmw` — **every USB character device on the host** — plus a bind mount that makes all of their nodes visible. | It is not "the radio", it is the bus. Keyboards, FTDI serial ports, webcams, storage: any of them can be opened from inside a container whose only job is one LoRa radio, and the bind mount hands over the directory libusb enumerates, so nothing narrows the choice afterwards. The config's `[radio.usb] port` then decides *which one to talk to*, which is an application-level courtesy, not an isolation boundary. |
| `devices: ["/dev/bus/usb/003/007"]` (a literal) | Exactly one node. Correct, and stale the next time the radio is touched. | Fact 1 above. It also fails in a way that looks like a hardware fault: the node exists (it is a bind of whatever the kernel allocated at create time), the adapter answers on a different one, and the daemon says `no CH341 adapter matched`. Pin a path only on a host where that pinning is the point. |
| `device_cgroup_rules: ["c 189:265 rmw"]` (one minor, no bind) | One (major, minor), no node visible. | Neither half works alone: without the node at the canonical path libusb has nothing to open, and the minor is the number that moves. This is the row that makes the trade-off explicit — the narrow *rule* and the usable *grant* are different things. |
| A udev rule alone (`SYMLINK=`, `GROUP=`, `MODE=`) | A stable name and sane host permissions. Nothing at all inside the container. | udev runs on the host; a rule cannot create a node in a container that is not privileged, and it cannot add a cgroup entry. The rule here is a *name service*, not the grant — and the docs used to imply the grant came from somewhere automatic. It does not. |
| `privileged: true` | All devices, `CAP_SYS_ADMIN`, no seccomp/apparmor default. | It works, and it is the fastest way to find out whether your problem is USB at all. Not how this ships. |
| `--device-cgroup-rule` + a `tmpfs` on `/dev/bus/usb` with one node bind-mounted into it | One node, and a `/dev/bus/usb` tree that contains only it. | This is what the namespace measurement above actually modelled, and it is the right experiment, but as a compose stack it means three lines of `tmpfs` + `volumes` gymnastics to arrive at what `devices:` states in one — and `devices:` also creates the parent directories for you (runc's `MkdirAllParentInRoot`). |

So the grant is resolved, not hardcoded, and the resolution is one command:

```sh
eval "$(container/radio-node.sh)"     # RR_RADIO_NODE=/dev/bus/usb/003/010
docker compose --profile radio up -d
```

`container/radio-node.sh` prefers the udev name (`/dev/rustrepeater-radio`,
override with `RR_RADIO_SYMLINK`), falls back to `RR_RADIO_NODE` if you already
know the path, and only then scans sysfs by VID:PID — and it refuses to guess when
two adapters match. `--show` prints the same thing for a human, including the
major:minor.

**A replug means re-resolving and re-creating.** A running container keeps the node
it was created with; pull the adapter and the daemon loses the device, and the node
it holds is a stale (major:minor) that now belongs to nothing:

```sh
eval "$(container/radio-node.sh)" && docker compose --profile radio up -d --force-recreate
```

Nothing in this file can do that from the inside, and pretending otherwise is what
the old wildcard rule was papering over. If you want the container to survive
replugs without operator action, that is a different design — an autosetup-style
label, or a privileged helper that re-creates the container on a udev event — and
neither is in this stack.

**The selector rule, from AGENTS.md and worth repeating here:** bus/address move
on every replug and reboot, so the stable way to say *which* adapter is the
**physical port path** — `[radio.usb] port = "3-2"` (or `port = "3-2.4"` behind
a hub), or `--usb port=3-2` on the command line. Inside a container:

```sh
docker compose exec rustrepeater rmesh devices              # what is here, and its port path
docker compose exec rustrepeater rmesh devices --all-usb    # every USB device, CH34x ids annotated
docker compose exec rustrepeater rmesh probe                # reset each chip and read GetStatus twice
```

`rmesh probe` is the one that answers "is the chip answering" — healthy is
`0x2a` (STBY_RC) → `0x32` (STBY_XOSC) after the TCXO nudge; `0x00`/`0xFF` means
MISO is stuck, unchanged means the TCXO is not powered and TX would be ignored.

If the container says no devices matched `0x1a86:0x5512`, check the host first:
`lsusb`, and `ls /sys/bus/usb/devices/`. A radio that vanished from the bus
while nothing was touching it is a cable/power/hub problem, not a container
problem (AGENTS.md fact 26).

### Running as non-root

The container runs as root, and that is a deliberate choice rather than an
oversight: `/dev/bus/usb/<bus>/<addr>` is `root:<usbgroup>` on most hosts, so a
non-root container user cannot open it for the ioctls libusb needs. To run
unprivileged you need all three of:

1. a host udev rule making the node group-writable for a group the container will
   also be in — on this bench that is already true without writing anything
   (`40-gentoo.rules` gives every USB device `GROUP="usb"`, `50-udev-default.rules`
   gives it `MODE="0664"`), which is exactly why the shipped rule does **not** set
   `GROUP=`/`MODE=`: a rule numbered 99 wins over both and would move the node to
   `plugdev` at `0660`, taking away access an operator already had. On a host that
   leaves the node root-only, add them — `container/99-rustrepeater-radio.rules`
   carries the line to copy;
2. `user: "<uid>:<gid>"` matching that group, plus `group_add` for the GID;
3. the state volume and the config dir pre-owned by that uid/gid (a fresh named
   volume is root-owned, so the state write fails on first run).

`cap_drop: [ALL]` and `no-new-privileges` are kept in both profiles; root
inside the container still opens the device node through ordinary owner
permissions, so no capability is needed. Note that the node's mode is *preserved*
by the grant — the container sees the same `crw-rw-r--` the host has — so step 1
is a host-side decision that the compose file cannot override, in either
direction.

---

## Run the lab profile (no radio, no RF)

```sh
docker compose --profile sim up --build
# dashboard: http://127.0.0.1:8081/   sign in as admin with $RR_ADMIN_PASSWORD,
# which compose defaults to the public literal sim-dev-password-not-a-secret
docker compose --profile sim exec rustrepeater-sim rmesh ctl --port 7799 status
```

This runs `backend = "sim"` (`rustmesh-sim`): an in-process simulated SX1262 on a
named in-process medium. **It opens no radio and puts nothing on air** — `rustmesh-sim`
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
admin_password_env = "RR_ADMIN_PASSWORD"

[state]
path = "/var/lib/rustrepeater/fabric.json"
```

and run it with the image directly — each radio gets its own API and companion
socket at `port + i`, so both need publishing:

```sh
docker run -d --name rr-fabric \
  -e RR_ADMIN_PASSWORD=sim-dev-password-not-a-secret \
  -p 127.0.0.1:8082:8082 -p 127.0.0.1:8083:8083 \
  -v "$PWD/config:/etc/rustrepeater" \
  -v rr-fabric-state:/var/lib/rustrepeater \
  --read-only --tmpfs /tmp \
  rustrepeater:local run /etc/rustrepeater/sim-fabric.toml

docker exec rr-fabric rmesh ctl --port 7792 status        # radio "up"
docker exec rr-fabric rmesh ctl --port 7793 status        # radio "down"
docker exec rr-fabric rmesh ctl --port 7792 send "hello"  # up TX -> down hears -> bridge shifts back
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
| *not a mount:* `devices: ["$RR_RADIO_NODE"]` | `/dev/bus/usb/003/010` (whatever the adapter answers on at create time) | One USB device node, created inside the container at its canonical path by runc, with one `(major, minor)` added to the device cgroup. This replaces the `/dev/bus/usb` bind + `device_cgroup_rules: ["c 189:* rmw"]` this stack used to ship, which together admitted every USB device on the host. Enumeration does not need the directory — it comes from sysfs — so nothing is lost by not mounting it. | n/a (a device grant, not a filesystem; the node keeps the mode the host's udev gave it) |
| `rustrepeater-state` (named volume) | `/var/lib/rustrepeater` | `[state] path`: the seen-cache and the event-log tail, flushed atomically and restored at start — which is what lets the API's `?since=` cursor survive a restart. | must be writable |
| `tmpfs` | `/tmp` | The rootfs is read-only; this is the one scratch path. Nothing in the daemon needs it today; it is cheap insurance. | writable |

The rootfs itself is `read_only: true`. Nothing in the daemon writes anywhere
else: the companion socket is TCP on 127.0.0.1, not a unix socket in `/run`, and
the dashboard is compiled into the binary.

**The state volume holds a private key if you enable identity features.**
`[mc_advertise] key` and `[nodeinfo] key` default to *beside* `[state] path`
(`mc-identity.key` / `mt-identity.key`), created `0600` and never overwritten —
and both container seeds name those paths explicitly
(`/var/lib/rustrepeater/mc-identity.key`, `/var/lib/rustrepeater/mt-identity.key`),
so the location does not depend on anyone remembering how the default is derived.
The radio seed ships `[mc_advertise]` enabled, so `mc-identity.key` appears in the
volume on first run; `mt-identity.key` appears only once you enable `[nodeinfo]`
(and `[channel]`, which it requires — see step 3 above).
So `rustrepeater-state` is not disposable cache: `docker compose down -v`
destroys the node id that container created, and the next run advertises as a
different node — which, on a real MeshCore net, means a new node appearing in
every peer's list. Back the volume up, or pin the keys to the config dir with an
explicit `key = "/etc/rustrepeater/mc-identity.key"`. (A fabric derives one state
file per radio — `fabric-up.json`, `fabric-down.json` — while the identity key
beside them stays a single file, so the fabric has one node id. On a fabric,
the slot owns the identity assignment: put `mc_advertise` on exactly one
radio's slot, or leave it with no carrier — dormant, not advertised per
radio.)

---

## Ports, and why the companion socket is not published

| Surface | Inside the container | In compose | Reachable from the host at |
| --- | --- | --- | --- |
| HTTP/WS API (`[web] listen`) | `0.0.0.0:8080` (radio) / `0.0.0.0:8081` (sim) | published on the **host loopback** by default | `127.0.0.1:8081` for both, by default |
| Companion socket (`[server] port`) | `127.0.0.1:7790` / `127.0.0.1:7799` | **not published** | nowhere outside the container |

**The host side is a variable, and its default is `8081` for both profiles**
(`RR_WEB_BIND`/`RR_WEB_PORT` for the radio, `RR_SIM_BIND`/`RR_SIM_PORT` for the
lab). It used to be `8080`, which is the port the daemon listens on *inside* the
container and also a port a lot of other dashboards want: this repo's own bench
has open-webui on `127.0.0.1:8080`, so `docker compose up` as documented would
have failed with "port is already allocated" on the machine the docs were written
on. Two consequences worth knowing:

* The container-side and host-side numbers are **different on purpose** for the
  radio profile (`8080` inside, `8081` outside). `[web] listen` in the seed is the
  container's address; `RR_WEB_PORT` is the host's. Changing one does not change
  the other, and the healthcheck reads neither (it probes the companion socket).
* Both profiles defaulting to `8081` means **both profiles at once collide**.
  Compose does not catch it at model time (`docker compose --profile radio
  --profile sim config` renders both on `127.0.0.1:8081` — checked), so the
  refusal comes from dockerd when the second container is created. Move one:
  `RR_SIM_PORT=8082`.

The daemon binds the companion socket to `127.0.0.1` in code
(`server.rs`: `TcpListener::bind(("127.0.0.1", port))`). In a bridge network
that address belongs to the container's own namespace, so a published port for
it would forward to nothing — publishing it would be theatre. It stays
unpublished and you reach it the way the daemon's threat model expects:

```sh
docker compose exec rustrepeater rmesh ctl --port 7790 status
docker compose exec rustrepeater rmesh ctl --port 7790 nodes --n 20
docker compose exec rustrepeater rmesh ctl --port 7790 shutdown
```

**If you genuinely want it on the host loopback** (so `rmesh ctl` from your
shell and `ssh -L` work unchanged), use host networking instead of publishing:

```yaml
services:
  rustrepeater:
    network_mode: host
    # ports: removed — the daemon binds what the config says, on the host's
    # stack. Set [web] listen = "127.0.0.1:8080" and [server] port = 7790.
```

That is a real change in shape, and two of its consequences are good ones:
`[web] listen` can go back to `127.0.0.1:8080` (a loopback bind needs no credential to
be defensible — though keeping one costs nothing), and a browser reaching the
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
   refuses it without a credential (the admin password — any of its three forms
   counts, and no credential is required for anything else), and the daemon prints a startup
   warning, because a credential authenticates without encrypting: a key typed into a
   browser over a cleartext path is readable by anything that can read that path.

Option 2 with no TLS in front is a decision to accept that risk on a trusted
network. The daemon has no TLS of its own.

---

## Healthcheck

```yaml
test: ["CMD-SHELL", "rmesh ctl --port 7790 status > /dev/null 2>&1"]
```

It runs the daemon's own companion-socket client, which is already in the image
because operators need `rmesh` anyway.

* **Why not `curl /api/status`?** Two reasons, both verified in this tree. The
  image has no curl (and installing one just for a probe is a bigger attack
  surface than the probe is worth), and — checked against `web.rs` — `status` is
  registered **inside the credential-gated `api_routes` group**, so with any
  credential configured `/api/status` answers **401** to a request that carries
  none. (A listener with no credential at all answers 200 and ignores what it is
  offered — but a healthcheck cannot count on that, because the seed this stack
  ships does configure a credential.) A naive
  `curl -f` healthcheck would mark a perfectly healthy container unhealthy
  forever. There is no unauthenticated HTTP route to probe: `/openapi.json` and
  the SPA are open, but they answer "the HTTP thread is up", not "the daemon is".
* **Why a literal port and not `$RR_CTL_PORT`?** Because the companion socket is
  the only thing this probe can reach, a wrong port is not a harmless fallback —
  it is a permanently unhealthy container. `RR_CTL_PORT` is still exported into
  the container for the operator's own `rmesh ctl` invocations; the healthcheck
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
* **If you disable `[server]` in your config**, this healthcheck fails — with a
  credential configured there is
  then no unauthenticated surface left to probe. (A listener with no credential
  answers `/api/status` to anyone, but that is a dashboard open to the LAN, not a
  healthcheck design.) Either keep the companion socket
  on (it is loopback-only inside the container), or install curl in the runtime
  stage and probe the API with the credential the config names. The password has to
  be in the container's environment for that to work, which is exactly what
  `[web] admin_password_env = "RR_ADMIN_PASSWORD"` does:

  ```sh
  curl -fsS -u "admin:$RR_ADMIN_PASSWORD" http://127.0.0.1:8080/api/status
  ```


---

## The two "no credential" cases are opposite, and a `healthy` container can have no dashboard

Two states both mean "this API has no password" and the outcomes are the opposite of
each other. They were conflated in this document until a container run measured them
on 2026-12-14, so here is what each one does, from a build of the **published** tree.

**A `[web]` table that names no credential at all:** the listener opens, answers every
request, and says once at startup that the API is open. `Config::validate` only warns
about a non-loopback bind in that state, deliberately — a password over cleartext
authenticates without encrypting, so a credential was never what made a LAN bind safe.

**An `[web] admin_password_env` naming a variable that is not in the environment:**
`Web::resolve_admin_secret()` refuses, `web::start` therefore fails, and the scan loop
prints the refusal and **carries on**:

```console
rustrepeater-1 | [radio] sim medium "compose-lab" node 0 speed 20 — SIMULATED, no radio hardware is in use
rustrepeater-1 | companion socket: 127.0.0.1:7790 (newline-JSON)
rustrepeater-1 | web API disabled: [web] admin_password_env = "RR_ADMIN_PASSWORD" is set but
               |     RR_ADMIN_PASSWORD is not in the environment: export the admin password,
               |     or drop the key and use admin_password_hash
```

That is the whole difference between this document's older claim and the behaviour: the
refusal is real, and **its scope is the listener, not the daemon**. The radio is armed,
the companion socket answers, and the container stays up — `docker ps` reported
`healthy` for four straight minutes while `curl` against the published dashboard port
answered `Connection reset by peer`. The healthcheck cannot see this, and that is by
design (it reads the companion socket, because with a credential configured every HTTP
route answers `401` to a probe that carries none — see [the healthcheck](#healthcheck)).

Three consequences for whoever is standing in front of this:

* **The tell is the log line, not the status.** `grep 'web API disabled'` in
  `docker compose logs` before diagnosing a network, a firewall or a wrong port.
* **The two profiles differ here on purpose.** The `sim` service supplies a lab
  password (`RR_ADMIN_PASSWORD: ${RR_ADMIN_PASSWORD:-sim-dev-password-not-a-secret}`) so
  `--profile sim up` has a dashboard out of the box; the `radio` service passes the
  variable through with **no** fallback, because a repeater on real air should not get a
  published dashboard guarded by a string printed in a repository.
* **A container that does have a credential is genuinely gated.** Measured with the lab
  password: `/api/status` without a credential answered `401` with
  `{"auth_methods":["Basic"], "error":"no credential: …"}`, and the same URL with
  `curl -u admin:…` served the SPA.

## Secrets, honestly

* **The web password has a real env-var path.** `[web] admin_password_env =
  "RR_ADMIN_PASSWORD"` is a supported config key (`config.rs`,
  `Web::admin_password_env`), and `Web::resolve_admin_secret()` reads it at startup.
  A named variable that is *not* in
  the environment is a **refusal**, not a silent downgrade to no auth, and an empty
  value is a refusal too — but the refusal's scope is the listener: the run prints
  `web API disabled: …` and keeps scanning with **no HTTP port at all**, which is the
  opposite of a `[web]` table that names no credential and therefore opens the API to
  anyone who can route to it. One is a closed port you have to fix, the other an open
  port you did not mean to have; the second case is why this seed names the variable at
  all. So the container story is: the
  config file names the variable, compose supplies it (from `./.env` or your
  secret store), and no secret is in the image, in the compose file, or in a
  layer. `[web] admin_password_hash` (the hash in the mounted file) works if you
  would rather keep the credential there — then that file must be `0600`, for the
  reason in the next bullet, and it **outranks** the variable. The `[web] token` /
  `token_env` pair this document used to describe is removed: `Web` is
  `deny_unknown_fields`, so a seed that still names one fails to load.
* **The admin password has three forms, and two of them suit a container.**
  `[web] admin_password_hash` holds an Argon2id PHC string — what
  `rustrepeater passwd <config.toml>` prints, and what it writes into the file when
  it is given one (removing a cleartext `admin_password` it replaces).
  `[web] admin_password_env` names an environment variable, which is the container
  shape: the config names the variable, compose passes it through from `./.env`, and
  no value enters the image or the compose file. `[web] admin_password` (cleartext in
  the file) is accepted so a bare-metal operator can start without a ceremony; the
  run warns about it at startup and tightens the file to `0600`, and inside a
  container that file is a host bind mount, so its mode is the host's business.
  Precedence is hash, then env, then plaintext, and a file holding both a hash and a
  cleartext password is a startup error rather than a coin toss. That password is the
  API's only credential — the bearer token that used to open the same door on its own
  is removed — and a listener with no password at all answers every request and says
  once, at startup, that the API is open.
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
* **`references/` never enters the image.** It is ~305 MB of reference clones
  plus a python venv on the host, no part of which a Rust build reads.
* **The image is GPL-3.0-or-later software, so publishing it is distributing
  binaries.** GPL §6 then requires the Corresponding Source to go with it; the
  simplest compliant form is to name the public repository and the commit the
  image was built from in the image's label or description, and to keep that
  commit reachable. `docs/third-party-licenses.md` lists the third-party notices
  that accompany the distribution alongside it.
* **No TLS in the daemon.** Terminate TLS in a reverse proxy, or use
  `ssh -L`. A Basic password over cleartext authenticates and does
  not encrypt.
* **The dashboard's CSP** (`script-src 'self'`, no inline script) is set by the
  daemon, not by the container, so it survives containerization unchanged.

---

## Stopping, restart policy, and the state flush

`restart: unless-stopped` is what a repeater wants. Two things follow.

**`docker compose stop` is a cooperative stop.** `docker stop` sends SIGTERM and
waits `stop_grace_period` (default **10 s**) before SIGKILL. The daemon installs a
SIGTERM/SIGINT handler that parks the same `engine::Stop` that `rmesh ctl shutdown`
parks, so the loop leaves at the top of its next iteration, writes the state file,
and lets the MQTT publisher finish its good-bye. Measured on this host: **305 ms**
from `kill -TERM` to the process being gone, against docker's 10 s — the flush and
the good-bye both happen well inside the grace.

```sh
docker compose stop rustrepeater        # SIGTERM: flush + good-bye, then gone
docker compose exec rustrepeater rmesh ctl --port 7790 shutdown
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
* **`rustmesh-spidev` in a container is rendered but not run here.** The crate
  had no hardware bring-up on this bench until the RAK6421 + RAK13302 field
  report (2026-12-20, bare metal — RX verified, TX uncalibrated), and no
  container has been pointed at an SPI radio yet. The override exists
  (`docker-compose.spi.yml`, above) and `docker compose … config` renders its
  grants; mechanically it is the same path-based `devices:` form the USB
  profile uses, with no USB node to resolve. What is still not claimed is the
  byte clocked through the container.
* **No realtime scheduling.** `docs/systemd/rustrepeater.service` sets
  `CPUSchedulingPolicy=fifo` + priority 10 to help the 1 ms DIO1 poll loop on a
  loaded host. Compose has no equivalent that survives `cap_drop: [ALL]`
  (`CAP_SYS_NICE` and `--sysctl kernel.sched_rt_runtime_us=-1` both want more
  privilege). On a quiet host this is invisible; on a loaded one, a missed busy
  edge is a plausible failure and this stack cannot rule it out.
* **Single architecture on this host, three in CI.** The dev host builds whatever
  arch it is (amd64 here); there is no buildx manifest built locally. The
  multi-arch image (amd64 + arm64 + riscv64 merged into one manifest list) is
  built and published by the GitHub workflow — see
  [Architecture](#architecture-amd64-arm64-riscv64). The riscv64 image is built
  without emulation and its binaries are asserted to be RISC-V ELFs, but a run on
  real riscv64 hardware is not claimed: no such board is on this bench, and CI's
  smoke run executes the binaries under qemu, which is not the same as a board.
* **A `[[radios]]` fabric offsets both listeners** — `[server] port + i` and
  `[web] listen + i` — so a two-radio config in one container needs two
  published ports and two companion sockets. The compose file publishes one of
  each, for the single-radio shape it was written for.
* **`[capture] path`** (raw air-frame capture) must point inside the writable
  volume, or the append fails on the read-only rootfs.
* **The `sim` profile's fallback password is public**
  (`sim-dev-password-not-a-secret` is in this repo). It is only ever published on
  the host loopback; override `RR_ADMIN_PASSWORD` if you change `RR_SIM_BIND`. It
  is a credential, not a placeholder: it guards the dashboard and every write
  endpoint, and it authenticates without encrypting.
