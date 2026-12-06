# Device migration capture — 2026-12-06

Everything machine-local that the bench host knew about the MeshToad, captured
while it was still attached (bus 3, address 10, `ID_PATH=pci-0000:11:00.0-usb-0:2`).
None of this is in git — `.gitignore` excludes `config/*` and the identity keys.

## Contents

| File | From | What it is |
| --- | --- | --- |
| `bench-hw.toml` | `config/bench-hw.toml` | the live bench config: two slots (MT 906.875/SF11/250 + MC 910.525/SF7/62), `[survey]` grid, `[web]` admin hash, `[mc_advertise]` |
| `bench-hw.toml.bak` | `config/bench-hw.toml.bak` | identical except an older `admin_password_hash` (superseded by the current one in `bench-hw.toml`) |
| `mc-identity.key` | `~/.config/rustrepeater/mc-identity.key` | the MeshCore ed25519 identity — **node `7d1b09`**, the name peers already show as "rustrepeater bench". The key IS the node; losing it makes this a different node to every peer |
| `mt-identity.key` | `config/mt-identity.key` | the Meshtastic nodeinfo identity key (bench-hw.toml's `[nodeinfo]` currently omits its `key` path — point it here explicitly on the new host) |

## What is NOT in this bundle

- **The state file** (`config/bench-hw.state.json`, 716 KB: seen-cache, event
  tail, 256 neighbours, 14 relays, advert/nodeinfo `last_ts`, 2689 survey
  rows). It lives beside the running daemon and is rewritten every flush;
  copying it while the daemon runs races the flush, and most of it decays
  (seen-cache TTL 600 s, event ring 100 rows). The only parts worth carrying
  are `advert.last_ts`/`nodeinfo.last_ts` — if the new host restarts within
  two hours of the old one's last advert, peers drop the re-advert as a replay
  (fact 23). Grab them with:
  `python3 -c "import json;d=json.load(open('config/bench-hw.state.json'));print(d['advert'],d['nodeinfo'])"`
  immediately before the cutover.

Timestamps at capture time (2026-12-06 12:16 EST): `advert.last_ts =
1796575222` (11:40:22 EST, sent=33), `advert.next_epoch = 1796582422`
(13:40:22 EST — the 2 h timer); nodeinfo carries no `last_ts` yet (sent=17).
If the new host starts before 13:40 EST, its first advert must carry a
**strictly newer** timestamp than 1796575222 or peers drop it as a replay
(fact 23). Restoring `bench-hw.state.json` on the new host makes the daemon
enforce that itself; without it, the new host advertises from `now` — also
newer, so safe, just without the neighbours/survey history.

- **The radio chip itself.** Its SRAM survives a soft reset (fact 18) but
  nothing here can prove a clean handoff; the new host's first act after
  bring-up should be `rr-spike` (expect 6× `[PASS]`) — that also rewrites the
  gain/errata registers the bring-up sequence owns.

## On the new (ARM) host

1. Install per [`../container/README.md`](../container/README.md) (docker
   compose, `--profile radio`; the image is multi-arch — amd64+arm64 manifests
   verified against the registry, but no container has been built or run yet on
   ANY host, so expect the first build to be the verification).
2. Replace `config/config.toml` with this `bench-hw.toml`, adjusting:
   - `[radio.usb] port = "3-2"` → the new host's port path
     (`rr-cli devices --all-usb`; the bus number will differ).
   - `[state] path` → wherever the config lives on the new host.
   - `[mc_advertise] key` → the copied `mc-identity.key` (keep mode 0600), or
     move it to `~/.config/rustrepeater/` and keep the path as-is.
   - `[nodeinfo] key` → add it, pointing at `mt-identity.key` (same 0600 rule).
   - The `listen`/`admin_password_hash` lines survive as-is if you want the
     same credential shape; otherwise `rustrepeater passwd` writes a fresh hash.
3. **Do not run both hosts against the air at once** with the same identity:
   two nodes stamping as `7d1b09` is a confusing mesh. Stop the old daemon
   (`rr-cli ctl shutdown` — cooperative, flushes state, fact 40/41) before the
   new one starts advertising.
4. First run on the new host: `rr-spike` (6× `[PASS]`), then the daemon; the
   banner should show both slots armed (`sw=0x24B4` and `sw=0x1424`).