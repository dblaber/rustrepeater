#!/usr/bin/env bash
# Restore all third-party reference material used by this project.
# Idempotent: safe to re-run. Everything lands under references/ (gitignored).
#
#   ./scripts/get-references.sh
#
# GPL/mesh reference repos are cloned (never vendored — ideas only, see
# AGENTS.md). SHAs below are what Phase-0 verification was done against.
set -euo pipefail
cd "$(dirname "$0")/.."
REF=references
mkdir -p "$REF"

clone_pinned() { # name url sha
  local name=$1 url=$2 sha=$3
  if [ -d "$REF/$name/.git" ]; then
    echo "== $name: present ($(git -C "$REF/$name" rev-parse --short HEAD))"
  else
    echo "== $name: cloning"
    git clone "$url" "$REF/$name"
  fi
  # keep the pinned revision discoverable even after upstream moves
  git -C "$REF/$name" fetch origin "$sha" --quiet 2>/dev/null || true
}

clone_pinned firmware   https://github.com/meshtastic/firmware   f584291
clone_pinned meshcore   https://github.com/meshcore-dev/meshcore 75b04ef
clone_pinned Meshtastic https://github.com/meshtastic/Meshtastic 8210e9d

# openhop's Python driver = byte-level ground truth for SX1262-over-CH341
# (MIT licensed; installed in a venv so system python stays clean).
VENV=$REF/ohvenv
if [ ! -x "$VENV/bin/python" ]; then
  echo "== openhop venv: creating"
  python3 -m venv "$VENV"
  "$VENV/bin/pip" install --quiet openhop-core==1.1.3 pyusb
else
  echo "== openhop venv: present"
fi

echo
echo "Reference material ready under $REF/ (plus docs/meshtoad/ in-tree)."
echo "Try: $VENV/bin/python tools/openhop-lab/oh_test2.py"
