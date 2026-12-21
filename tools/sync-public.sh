#!/bin/sh
# sync-public.sh — publish the development `main` to the public pair on gitlab.com.
#
# The public repositories are **generated trees**, not remotes of this checkout:
# rustmesh (the libraries) and rustrepeater (this application) are produced from
# this workspace by tools/make-libs-tree.py and tools/make-app-tree.py, and
# updated by the correction recipe in docs/publishing.md — clone the published
# branch, replace its content with a freshly generated tree, gate it, commit on
# top of the published history, push over SSH. This script is that recipe in one
# invocation, and it is idempotent:
#
#   * a tree whose generated content already matches what is published is
#     skipped, and its tag is not moved;
#   * a library tree that moved takes the floating **dev** tag with it (never a
#     released `v*` tag — those are immutable, cut by tools/release.sh), and
#     the application tree is regenerated afterwards, because the app's
#     Cargo.lock pins the tag's commit — the order in docs/publishing.md, not
#     a preference. The tag is **lightweight**, so primary and mirror can hold
#     the exact same ref, and after a move the GitHub mirror's tag ref is
#     aligned through `gh` — the mirror cannot force-update an existing tag
#     while "keep divergent refs" is on, and a moved tag it has never seen is
#     rejected there;
#   * both trees run tools/scan-clean.sh and tools/ci.sh in their clone before
#     anything is pushed; a failed gate stops that tree's push and leaves the
#     other alone;
#   * nothing is ever pushed with --mirror or --all, and `main` is never
#     force-pushed: a published commit is always a fast-forward on top of the
#     published history.
#
# Usage:
#   tools/sync-public.sh            sync the current main (or say "nothing to do")
#   tools/sync-public.sh --dry-run  generate and show the diffs, push nothing
#   tools/sync-public.sh --force    sync even when main has not moved since the
#                                   last successful sync
#
# State lives in ${XDG_STATE_HOME:-~/.local/state}/rr-public-sync/ — a
# machine-local directory, never in the tree: `last-dev` holds the development
# commit the last successful sync published, `log` is a self-trimming run log,
# `lock` serialises concurrent runs.
#
# A systemd user timer (rr-public-sync.timer, every 30 minutes) runs this with
# RR_SYNC_TIMER=1, in which case a dirty tree, a non-main branch or another
# running sync is a quiet success rather than a failure: work in progress is
# not an error. The URLs are read from tools/puburl.py, the one place they are
# written down.

set -eu

usage() {
    cat <<'EOF'
usage: tools/sync-public.sh [--dry-run] [--force]

Publishes the current development `main` to the public pair on gitlab.com by
regenerating both trees, gating each clone (scan-clean + ci.sh) and pushing it
as a fast-forward commit on top of the published history.

  --dry-run  generate and show what would be published; push nothing
  --force    sync even when main has not moved since the last successful sync
EOF
}

REPO=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$REPO"

DRY=0
FORCE=0
for arg in "$@"; do
    case "$arg" in
        --dry-run) DRY=1 ;;
        --force)   FORCE=1 ;;
        -h|--help) usage; exit 0 ;;
        *) printf 'sync-public: unknown argument: %s\n' "$arg" >&2; usage >&2; exit 2 ;;
    esac
done

# ---------------------------------------------------------------- state, log, lock

STATE=${XDG_STATE_HOME:-$HOME/.local/state}/rr-public-sync
mkdir -p "$STATE"
LOG=$STATE/log

# Trim the run log instead of letting a 30-minute timer grow it forever.
if [ -f "$LOG" ] && [ "$(wc -c < "$LOG" 2>/dev/null || echo 0)" -gt 262144 ]; then
    tail -n 500 "$LOG" > "$LOG.trim" && mv "$LOG.trim" "$LOG"
fi

log() { printf '%s %s\n' "$(date -u +%FT%TZ)" "$*" >> "$LOG"; }
say() { printf '%s\n' "$*" | tee -a "$LOG"; }

# A failure the timer must not turn into a red unit: work in progress is not
# an error, so under RR_SYNC_TIMER=1 a skip is a success.
skip_quiet() {
    if [ "${RR_SYNC_TIMER:-0}" = "1" ]; then
        log "skipped: $1"
        exit 0
    fi
    printf 'sync-public: %s\n' "$1" >&2
    exit 1
}

# ---------------------------------------------------------------- guards

git rev-parse --git-dir >/dev/null 2>&1 || skip_quiet "not a git checkout"

BRANCH=$(git symbolic-ref --short -q HEAD || true)
[ "$BRANCH" = main ] || skip_quiet "not on main (on ${BRANCH:-a detached head})"

[ -z "$(git status --porcelain)" ] || skip_quiet "the working tree is dirty — commit or stash first"

# Publish what origin has, not what a stale local main holds: a tree generated
# from an older commit would replace the published content with older content.
if git fetch -q origin main 2>/dev/null; then
    BEHIND=$(git rev-list --count HEAD..origin/main)
    [ "$BEHIND" -eq 0 ] || skip_quiet "main is $BEHIND commit(s) behind origin/main — pull first"
fi

HEAD_SHA=$(git rev-parse HEAD)
SUBJECT=$(git log -1 --format=%s)

if [ "$FORCE" -eq 0 ] && [ -f "$STATE/last-dev" ] \
    && [ "$(cat "$STATE/last-dev")" = "$HEAD_SHA" ]; then
    say "nothing to do: main is at $(git rev-parse --short HEAD), which the last sync published"
    exit 0
fi

# One sync at a time: a run's ci.sh takes a quarter of an hour, and a timer
# firing into it must not start a second. RR_SYNC_LOCKED=1 says the caller
# already holds this lock — tools/release.sh takes it and calls this script as
# one step of a release, where a second flock on the same file would refuse the
# run that is meant to be serialised with it.
if [ "${RR_SYNC_LOCKED:-0}" != "1" ]; then
    exec 9>"$STATE/lock"
    if ! flock -n 9; then
        skip_quiet "another sync is already running"
    fi
fi

# ---------------------------------------------------------------- URLs (one source)

py() { python3 -c "import sys; sys.path.insert(0, 'tools'); import puburl; print($1)"; }
LIBS_URL=$(py puburl.LIBS_URL)
LIBS_PUSH=$(py puburl.LIBS_PUSH)
APP_URL=$(py puburl.APP_URL)
APP_PUSH=$(py puburl.APP_PUSH)
LIBS_DEV_TAG=$(py puburl.LIBS_DEV_TAG)

# ---------------------------------------------------------------- work directory

WORK=$(mktemp -d "${TMPDIR:-/tmp}/rr-sync.XXXXXXXX")
trap 'rm -rf "$WORK"' EXIT INT TERM

# Clone the published branch (an anonymous read over HTTPS), replace its
# content with the generated tree, and stage the replacement so the gates and
# the diff read the tree that would be committed.
refresh_clone() {
    git clone -q "$3" "$2"
    rsync -a --delete --exclude .git --exclude target --exclude node_modules \
        "$1"/ "$2"/
    git -C "$2" add -A
}

# The gates and the push, in the order docs/publishing.md names them.
gate_and_push() {
    (cd "$1" && sh tools/scan-clean.sh)
    (cd "$1" && sh tools/ci.sh)
    git -C "$1" commit -q -m "sync: $3" -m "$4"
    git -C "$1" push -q "$2" main
}

# Align the GitHub mirror's tag after moving it on the primary. The mirror is a
# push mirror with "keep divergent refs" on — by design, it must never answer a
# non-fast-forward with a force-push — so it **cannot move an existing tag**: a
# tag moved on gitlab.com is rejected on GitHub, on every update, until the ref
# is set by hand. That rejection is what emailed the operator on 2026-12-19.
# The mirror carries `main` within seconds of the push, so wait for the new
# commit to land there, then point the tag ref at it; with lightweight tags on
# both sides the refs then match exactly and every later mirror update is a
# no-op. Best effort by design: the primary is already correct at this point,
# so a failed alignment is a loud note, not a failed sync.
align_mirror_tag() {
    command -v gh >/dev/null 2>&1 || {
        say "note: gh is not installed — cannot align the mirror's $LIBS_DEV_TAG; its push will keep being rejected until the tag is aligned by hand"
        return 0
    }
    mirror_path=$(python3 -c "import sys; sys.path.insert(0, 'tools'); import puburl; print(puburl.LIBS_MIRROR.replace('https://github.com/', ''))")
    mirror_url=$(py puburl.LIBS_MIRROR)
    remote_main=""
    i=0
    while [ "$i" -lt 18 ]; do
        remote_main=$(git ls-remote "$mirror_url" refs/heads/main 2>/dev/null | awk '{print $1}')
        [ "$remote_main" = "$1" ] && break
        i=$((i + 1))
        sleep 10
    done
    if [ "$remote_main" != "$1" ]; then
        say "note: the mirror has not carried main after 3 minutes — aligning $LIBS_DEV_TAG anyway; read the mirror row if GitHub still refuses it"
    fi
    if gh api -X PATCH "repos/$mirror_path/git/refs/tags/$LIBS_DEV_TAG" \
            -f sha="$1" -F force=true >/dev/null 2>&1; then
        say "mirror: $LIBS_DEV_TAG aligned on GitHub to $(printf '%.7s' "$1")"
    else
        say "note: could not align $LIBS_DEV_TAG on GitHub via gh — the mirror will keep rejecting the moved tag until it is; the structural fix is the mirror row's keep-divergent-refs, off"
    fi
}

say "syncing main at $(git rev-parse --short HEAD) — $SUBJECT"

# ---------------------------------------------------------------- repo A: the libraries

say "A: generating the library tree"
python3 tools/make-libs-tree.py . "$WORK/a-gen"
refresh_clone "$WORK/a-gen" "$WORK/a-pub" "$LIBS_URL"

A_MOVED=0
if git -C "$WORK/a-pub" diff --cached --quiet; then
    say "A: the published tree already matches — not pushing, not moving $LIBS_DEV_TAG"
else
    say "A: $(git -C "$WORK/a-pub" diff --cached --shortstat)"
    if [ "$DRY" -eq 1 ]; then
        git -C "$WORK/a-pub" diff --cached --stat | tail -5
    else
        gate_and_push "$WORK/a-pub" "$LIBS_PUSH" "$SUBJECT" \
            "Regenerated from the development workspace at $HEAD_SHA."
        # The library half moved, so the *floating dev tag* moves with it —
        # lightweight, so the mirror can hold the exact same ref — and the
        # application tree below is then regenerated against the moved tag,
        # because its lock names the tag's commit. A released `v*` tag never
        # moves here: those are immutable and cut only by tools/release.sh,
        # on the operator's certification.
        A_HEAD=$(git -C "$WORK/a-pub" rev-parse HEAD)
        git -C "$WORK/a-pub" tag -f "$LIBS_DEV_TAG"
        git -C "$WORK/a-pub" push -q -f "$LIBS_PUSH" "$LIBS_DEV_TAG"
        A_MOVED=1
        say "A: pushed main and moved $LIBS_DEV_TAG to $(printf '%.7s' "$A_HEAD")"
        align_mirror_tag "$A_HEAD"
    fi
fi

# ---------------------------------------------------------------- repo B: the application

if [ "$A_MOVED" -eq 1 ]; then
    # Make sure cargo re-fetches the moved tag instead of serving a cached
    # checkout of the old one: the lock must name the commit the tag names now.
    rm -rf "$HOME/.cargo/git/db/rustmesh-"* \
           "$HOME/.cargo/git/checkouts/rustmesh-"* 2>/dev/null || true
fi

say "B: generating the application tree"
python3 tools/make-app-tree.py . "$WORK/b-gen"
refresh_clone "$WORK/b-gen" "$WORK/b-pub" "$APP_URL"

if git -C "$WORK/b-pub" diff --cached --quiet; then
    say "B: the published tree already matches — not pushing"
else
    say "B: $(git -C "$WORK/b-pub" diff --cached --shortstat)"
    if [ "$DRY" -eq 1 ]; then
        git -C "$WORK/b-pub" diff --cached --stat | tail -5
        [ "$A_MOVED" -eq 0 ] || say "note: dry run pushed nothing, so B's lock still resolves the old tag"
    else
        gate_and_push "$WORK/b-pub" "$APP_PUSH" "$SUBJECT" \
            "Regenerated from the development workspace at $HEAD_SHA."
        say "B: pushed main"
    fi
fi

# ---------------------------------------------------------------- done

if [ "$DRY" -eq 0 ]; then
    printf '%s\n' "$HEAD_SHA" > "$STATE/last-dev"
    say "sync complete: main at $(git rev-parse --short HEAD) is published"
fi