#!/usr/bin/env bash
# rustrepeater bootstrap — the one-liner.
#
#   curl -fsSL https://gitlab.com/corruptedstack/rustrepeater/-/raw/main/bootstrap.sh | bash
#
# This file is deliberately thin: it clones (or updates) the checkout and
# hands every argument to scripts/quickstart.sh, which does the real work.
# Keep it that way — anything setup-shaped belongs in quickstart.sh, where
# it can be tested from a checkout.
#
# Environment:
#   RR_INSTALL_DIR   where to put the checkout (default: ~/rustrepeater)
#   RR_BOOTSTRAP_REPO  clone URL override (default: the GitLab primary)
#
# When piped, bash reads this script from stdin, so the terminal is
# unreachable from a child process — quickstart.sh is started with stdin
# reopened from /dev/tty when one exists, which is what lets its TUI run
# after a `curl | bash`. Without a tty it runs non-interactively, on the
# detected defaults, exactly like `scripts/quickstart.sh` from a checkout.

set -euo pipefail

GITLAB_URL="https://gitlab.com/corruptedstack/rustrepeater.git"
GITHUB_URL="https://github.com/dblaber/rustrepeater.git" # read-only mirror, fallback only
INSTALL_DIR="${RR_INSTALL_DIR:-$HOME/rustrepeater}"

die() { printf 'bootstrap: %s\n' "$*" >&2; exit 1; }

[ "$(uname -s 2>/dev/null)" = "Linux" ] || die "rustrepeater targets Linux; this is $(uname -s 2>/dev/null || echo unknown)"
command -v git >/dev/null 2>&1 || die "git is not installed — install it, then re-run this one-liner"

is_checkout() { [ -f "$1/scripts/quickstart.sh" ] && [ -f "$1/docker-compose.yml" ]; }

if is_checkout "$INSTALL_DIR"; then
    # An existing checkout is used as-is. Pulling over a dirty tree would
    # throw the operator's edits away, so update only when clean.
    if git -C "$INSTALL_DIR" status --porcelain 2>/dev/null | grep -q .; then
        printf 'bootstrap: %s has uncommitted changes — using it as-is\n' "$INSTALL_DIR" >&2
    else
        git -C "$INSTALL_DIR" pull --ff-only --quiet 2>/dev/null &&
            printf 'bootstrap: updated %s\n' "$INSTALL_DIR" >&2 ||
            printf 'bootstrap: could not fast-forward %s — using it as-is\n' "$INSTALL_DIR" >&2
    fi
elif [ -e "$INSTALL_DIR" ]; then
    die "$INSTALL_DIR exists but is not a rustrepeater checkout — pick another RR_INSTALL_DIR"
else
    printf 'bootstrap: cloning rustrepeater into %s …\n' "$INSTALL_DIR" >&2
    git clone --depth 1 "${RR_BOOTSTRAP_REPO:-$GITLAB_URL}" "$INSTALL_DIR" 2>/dev/null ||
        git clone --depth 1 "$GITHUB_URL" "$INSTALL_DIR" ||
        die "clone failed from both $GITLAB_URL and $GITHUB_URL"
fi

printf 'bootstrap: starting scripts/quickstart.sh in %s\n' "$INSTALL_DIR" >&2
# /dev/tty exists on most systems but is only openable with a controlling
# terminal — test the open, not the file.
if (exec 3</dev/tty) 2>/dev/null; then
    exec "$INSTALL_DIR/scripts/quickstart.sh" "$@" < /dev/tty
fi
exec "$INSTALL_DIR/scripts/quickstart.sh" "$@"