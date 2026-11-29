#!/usr/bin/env bash
# Resolve the USB device node this host's MeshToad is answering right now, in the
# form docker-compose.yml grants it: the node at its canonical libusb path
# (/dev/bus/usb/BBB/DDD), not the udev symlink.
#
# Why a script and not a literal in the compose file: the bus number and device
# address are assigned at enumeration and move on every replug and every reboot,
# and a container's device allow-list is a (major, minor) entry — so the grant is
# a snapshot of a number the kernel re-issues. This script takes that snapshot at
# the moment you create the container, from the stable name the udev rule gives
# the adapter. See container/99-rustrepeater-radio.rules and
# docs/containerization.md#usb-giving-the-container-one-radio.
#
# Usage:
#
#   eval "$(container/radio-node.sh)"     # sets RR_RADIO_NODE + RR_RADIO_NAME
#   docker compose up -d                  # re-resolves on every `up`/`run`
#
#   container/radio-node.sh --show        # human-readable, no eval
#   RR_RADIO_SYMLINK=/dev/rustrepeater-radio-b container/radio-node.sh
#
# Resolution order:
#   1. $RR_RADIO_NODE, if it is already a character device (an explicit answer
#      beats a guess — this is also how you pin a node after a replug by hand).
#   2. $RR_RADIO_SYMLINK (default /dev/rustrepeater-radio), resolved with
#      realpath, which is the same resolution moby's DevicesFromPath does.
#   3. sysfs, by VID:PID — only when exactly one adapter matches. Two adapters
#      and no name is an error, not a coin flip.
#
# Diagnostics go to stderr so stdout stays eval-able.

set -euo pipefail

VID=${RR_RADIO_VID:-1a86}
PID=${RR_RADIO_PID:-5512}
SYMLINK=${RR_RADIO_SYMLINK:-/dev/rustrepeater-radio}
SHOW=0
[ "${1:-}" = "--show" ] && SHOW=1

say() { printf '%s\n' "$*" >&2; }
die() { printf 'radio-node: %s\n' "$*" >&2; exit 1; }

# A USB device node, if the path is one. rusb/libusb opens exactly this kind of
# file; a symlink to anything else is not a radio.
as_node() {
	local path=$1 real
	[ -n "$path" ] || return 1
	real=$(realpath -- "$path" 2>/dev/null) || return 1
	[ -c "$real" ] || return 1
	printf '%s\n' "$real"
}

# /sys/bus/usb/devices/* are named by topology (usb3 = a root hub, 3-2 = the
# device in port 2 of bus 3); a device's own dir carries idVendor/idProduct.
find_by_ids() {
	local dir matches=()
	for dir in /sys/bus/usb/devices/*/; do
		[ -f "${dir}idVendor" ] || continue
		[ "$(cat "${dir}idVendor" 2>/dev/null)" = "$VID" ] || continue
		[ "$(cat "${dir}idProduct" 2>/dev/null)" = "$PID" ] || continue
		[ -f "${dir}dev" ] || continue # a usb_interface child has no node
		matches+=("$(cat "${dir}busnum")/$(cat "${dir}devnum")")
	done
	[ ${#matches[@]} -eq 1 ] || { printf '%s\n' "${matches[@]}" >&2; return 1; }
	printf '%s\n' "${matches[0]}"
}

NODE=""
SOURCE=""

if NODE=$(as_node "${RR_RADIO_NODE:-}"); then
	SOURCE="RR_RADIO_NODE"
elif NODE=$(as_node "$SYMLINK"); then
	SOURCE="symlink $SYMLINK"
else
	PAIR=$(find_by_ids) ||
		die "no unique ${VID}:${PID} adapter found in sysfs (see the list above).
  Plug the radio in, or install the udev rule and name it:
    sudo cp container/99-rustrepeater-radio.rules /etc/udev/rules.d/
    sudo udevadm control --reload-rules && sudo udevadm trigger
  Two adapters? Give each its own SYMLINK= and set RR_RADIO_SYMLINK."
	NODE="/dev/bus/usb/$(printf '%03u/%03u' ${PAIR%%/*} ${PAIR##*/})"
	SOURCE="sysfs ${VID}:${PID}"
	[ -c "$NODE" ] || die "sysfs says ${VID}:${PID} is at $NODE and that node is not there (the device went away mid-scan?)"
fi

# The name inside the container: bus/usb/003/010 for /dev/bus/usb/003/010. This
# is what `udevadm info -q name -n <node>` prints on the host, and it is the
# string the daemon's own port-path selector is built from.
NAME=${NODE#/dev/}
# %t/%T are the major/minor in hex; the cgroup entry moby writes is these two
# numbers, which is why a replug changes the grant even though the path looks alike.
MAJOR_MINOR=$(printf '%d:%d' "0x$(stat -c '%t' "$NODE")" "0x$(stat -c '%T' "$NODE")" 2>/dev/null || echo unknown)

if [ "$SHOW" = 1 ]; then
	printf 'node      %s\n' "$NODE"
	printf 'from      %s\n' "$SOURCE"
	printf 'major:minor %s\n' "${MAJOR_MINOR:-unknown}"
	printf 'in container  /dev/%s\n' "$NAME"
	[ -L "$SYMLINK" ] ||
		say "note: $SYMLINK is not present, so this was resolved without the udev rule. Install it and the name stops moving."
	exit 0
fi

printf 'export RR_RADIO_NODE=%q\n' "$NODE"
printf 'export RR_RADIO_NAME=%q\n' "$NAME"
say "radio-node: ${NODE} (${SOURCE}) -> /${NAME}"
