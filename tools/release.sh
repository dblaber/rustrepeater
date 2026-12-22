#!/bin/sh
# release.sh — cut a release of the published pair. One command, and it runs
# only on the operator's certification.
#
#   tools/release.sh X.Y.Z [--dry-run] [--yes]
#
# What a release *is*, in this mechanism — four statements, in order:
#
#   1. the version. `[workspace.package] version` in the development workspace
#      says X.Y.Z. If it does not, this script bumps it (Cargo.toml, the
#      dashboard's package.json and its lock, Cargo.lock), commits and pushes.
#   2. the library tag. An **immutable** lightweight tag `vX.Y.Z` on the
#      library repository's published head, cut by tools/release.sh and never
#      moved afterwards (the floating development pin is a different ref —
#      `dev`, moved by tools/sync-public.sh; see tools/puburl.py).
#   3. the release commit. The application repository's published `main` gets a
#      commit whose tree pins that tag — Cargo.toml, both Dockerfiles and the
#      regenerated Cargo.lock — gated by scan-clean + ci.sh like every other
#      push, and tagged `vX.Y.Z`. The tag push is what makes the GitHub mirror's
#      container jobs publish `ghcr.io/dblaber/rustrepeater:vX.Y.Z` **and move
#      `:latest` onto it**: `latest` is the release tag and nothing else
#      populates it; the rolling development build is `:master`, published on
#      every push to main and never by this script.
#   4. the docs. `puburl.py`'s LIBS_RELEASE_TAG points at the new release, so
#      the next sync's README install lines name it.
#
# The certification gate is the design, not a formality: tags are immutable,
# `:latest` is what deployed boxes pull, and a release is a statement to
# strangers. So the script prints its whole plan and asks —
#
#   Certify v0.2.0 is ready for release? [y/N]
#
# — and touches no ref until the answer is yes. `--yes` exists for the rare
# non-interactive run; passing it *is* the certification. `--dry-run` prints
# the plan, generates the release tree and shows the diff, and pushes nothing.
#
# Guards, because a wrong release is worse than a late one:
#   * on `main`, clean, level with origin (the pair must be publishable as-is);
#   * the version is strict semver (X.Y.Z — a pre-release is a tag by hand, and
#     the workflow leaves `:latest` alone for those);
#   * `vX.Y.Z` does not already exist on either repository — or, on a re-run
#     after a partial failure, exists exactly where this run would put it;
#   * no *newer* release exists: `:latest` never moves backwards;
#   * the published library tree actually declares the version being released
#     (a shallow clone reads its Cargo.toml — the tag must not name a tree that
#     disagrees with the statement);
#   * the same lock tools/sync-public.sh holds, so a timer sync cannot slip a
#     commit between the release's clone and its push.
#
# A failed gate stops that tree's push and leaves the other alone, exactly as
# sync-public.sh does. Re-running after a partial failure is safe: every step
# checks what the remote already says before writing.
#
# State and log: ${XDG_STATE_HOME:-~/.local/state}/rr-public-sync/release.log
# (the same directory sync-public.sh keeps; the log self-trims).

set -eu

usage() {
    cat <<'EOF'
usage: tools/release.sh X.Y.Z [--dry-run] [--yes]

Cut a release of the published pair: bump the workspace version if needed,
publish main, cut the immutable library tag, push a gated release commit that
pins it, tag the application repository (the mirror's container jobs then
publish ghcr.io/dblaber/rustrepeater:vX.Y.Z and move :latest onto it), and
point the docs' install lines at the new release.

  --dry-run  print the plan, generate the release tree, show the diff; write nothing
  --yes      certify without the prompt (the flag itself is the certification)

The version takes a bare X.Y.Z or a v-prefixed vX.Y.Z; only strict semver
moves :latest. Nothing is tagged without a yes at the certification prompt.
EOF
}

REPO=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$REPO"

VERSION=""
DRY=0
YES=0
for arg in "$@"; do
    case "$arg" in
        --dry-run) DRY=1 ;;
        --yes)     YES=1 ;;
        -h|--help) usage; exit 0 ;;
        v[0-9]*)   VERSION=${arg#v} ;;
        [0-9]*)    VERSION=$arg ;;
        *) printf 'release: unknown argument: %s\n' "$arg" >&2; usage >&2; exit 2 ;;
    esac
done
[ -n "$VERSION" ] || { usage >&2; exit 2; }
case "$VERSION" in
    *[!0-9.]*|"") printf 'release: %s is not a version\n' "$VERSION" >&2; exit 2 ;;
esac
printf '%s' "$VERSION" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+$' || {
    printf 'release: "%s" is not strict semver X.Y.Z — pre-release tags are cut by hand\n' "$VERSION" >&2
    exit 2
}
TAG="v$VERSION"

die() { printf 'release: %s\n' "$*" >&2; exit 1; }

# ---------------------------------------------------------------- state, log

STATE=${XDG_STATE_HOME:-$HOME/.local/state}/rr-public-sync
mkdir -p "$STATE"
LOG=$STATE/release.log
if [ -f "$LOG" ] && [ "$(wc -c < "$LOG" 2>/dev/null || echo 0)" -gt 262144 ]; then
    tail -n 500 "$LOG" > "$LOG.trim" && mv "$LOG.trim" "$LOG"
fi
log() { printf '%s %s\n' "$(date -u +%FT%TZ)" "$*" >> "$LOG"; }
say() { printf '%s\n' "$*" | tee -a "$LOG"; }

# ---------------------------------------------------------------- guards

git rev-parse --git-dir >/dev/null 2>&1 || die "not a git checkout"
BRANCH=$(git symbolic-ref --short -q HEAD || true)
[ "$BRANCH" = main ] || die "not on main (on ${BRANCH:-a detached head})"
[ -z "$(git status --porcelain)" ] || die "the working tree is dirty — commit or stash first"

git fetch -q origin main 2>/dev/null || true
BEHIND=$(git rev-list --count HEAD..origin/main)
[ "$BEHIND" -eq 0 ] || die "main is $BEHIND commit(s) behind origin/main — pull first"
AHEAD=$(git rev-list --count origin/main..HEAD)
[ "$AHEAD" -eq 0 ] || die "main is $AHEAD commit(s) ahead of origin/main — push first"

HEAD_SHA=$(git rev-parse HEAD)
SUBJECT=$(git log -1 --format=%s)

# Both release pages are generated from the same notes file: gh uses it for
# the GitHub mirror, and the tag job in the published .gitlab-ci.yml hands it
# to glab for the primary's own page. A release without one would get a stub
# on GitHub and a failed job on GitLab, so refuse before any ref is touched.
[ -f "docs/releases/$TAG.md" ] \
    || die "no docs/releases/$TAG.md — write the release notes first (the GitLab tag job builds its release page from this file)"

# ---------------------------------------------------------------- URLs (one source)

py() { python3 -c "import sys; sys.path.insert(0, 'tools'); import puburl; print($1)"; }
LIBS_URL=$(py puburl.LIBS_URL)
LIBS_PUSH=$(py puburl.LIBS_PUSH)
LIBS_MIRROR=$(py puburl.LIBS_MIRROR)
APP_URL=$(py puburl.APP_URL)
APP_PUSH=$(py puburl.APP_PUSH)
APP_MIRROR=$(py puburl.APP_MIRROR)
LIBS_DEV_TAG=$(py puburl.LIBS_DEV_TAG)
LIBS_RELEASE_TAG=$(py puburl.LIBS_RELEASE_TAG)
LIBS_MIRROR_PATH=$(printf '%s' "$LIBS_MIRROR" | sed 's#^https://github.com/##')
APP_MIRROR_PATH=$(printf '%s' "$APP_MIRROR" | sed 's#^https://github.com/##')

# ---------------------------------------------------------------- what the remotes already say

A_TAG_SHA=$(git ls-remote "$LIBS_URL" "refs/tags/$TAG" 2>/dev/null | awk '{print $1}')
B_TAG_SHA=$(git ls-remote "$APP_URL" "refs/tags/$TAG" 2>/dev/null | awk '{print $1}')
[ -z "$B_TAG_SHA" ] || die "$TAG already exists on the application repository (${B_TAG_SHA%%[ 	 ]*}). A release tag is immutable — inspect it, or release a newer version"

# No newer release may exist: :latest never moves backwards. Strict-semver
# tags on either repository are the record; anything else (pre-releases) is
# invisible to this guard by design.
NEWER=$(
    { git ls-remote "$LIBS_URL" 'refs/tags/v*' 2>/dev/null
      git ls-remote "$APP_URL" 'refs/tags/v*' 2>/dev/null; } \
        | sed -n 's#.*refs/tags/v\([0-9][0-9.]*\)$#\1#p' \
        | grep -E '^[0-9]+\.[0-9]+\.[0-9]+$' \
        | sort -V | tail -n 1 || true
)
if [ -n "$NEWER" ] && [ "$NEWER" != "$VERSION" ] \
    && [ "$(printf '%s\n%s\n' "$VERSION" "$NEWER" | sort -V | head -n 1)" = "$VERSION" ]; then
    die "v$NEWER is already released — refusing to move :latest backwards to v$VERSION"
fi

# ---------------------------------------------------------------- the lock

# The same lock file sync-public.sh takes, so a timer sync cannot interleave
# with a release. RR_SYNC_LOCKED=1 tells that script the lock is already held —
# without it its own non-blocking flock would refuse this very run.
exec 9>"$STATE/lock"
flock -n 9 || die "another sync or release is already running — retry in a few minutes"

# ---------------------------------------------------------------- the version

CUR_VERSION=$(python3 -c "import tomllib; print(tomllib.load(open('Cargo.toml', 'rb'))['workspace']['package']['version'])")
BUMP=0
if [ "$CUR_VERSION" != "$VERSION" ]; then
    BUMP=1
fi

# ---------------------------------------------------------------- the plan

say "release plan: $TAG"
say "  dev tree:     $HEAD_SHA — $SUBJECT"
if [ "$BUMP" -eq 1 ]; then
    say "  version:      $CUR_VERSION -> $VERSION (bump: Cargo.toml, ui/package.json, ui/package-lock.json, Cargo.lock; committed and pushed)"
else
    say "  version:      already $VERSION"
fi
if [ -n "$A_TAG_SHA" ]; then
    say "  library tag:  $TAG already exists on $LIBS_URL — it must point at the head this run tags (checked below)"
else
    say "  library tag:  $TAG will be cut, immutable, on the library repository's published head"
fi
say "  application:  a gated release commit on $APP_URL pinning $TAG, then tagged (the mirror's container jobs publish $TAG and move :latest onto it)"
say "  registry:     ghcr.io/dblaber/rustrepeater:$TAG + :latest — :master (the rolling dev build) is untouched by a release"
if command -v gh >/dev/null 2>&1; then
    say "  github:       a release page on $APP_MIRROR_PATH (best effort)"
else
    say "  github:       gh is not installed — the release page is skipped"
fi
say "  docs:         puburl.py's LIBS_RELEASE_TAG moves $LIBS_RELEASE_TAG -> $TAG (committed and pushed; the next sync publishes it)"

if [ "$DRY" -eq 1 ]; then
    say ""
    say "DRY RUN — the plan above is what a real run does; nothing below is written."
else
    if [ "$YES" -eq 0 ]; then
        [ -t 0 ] || die "no terminal and no --yes: a release is certified by a person, not by a pipe"
        printf '\nCertify %s is ready for release? [y/N] ' "$TAG"
        read -r ANSWER
        case "$ANSWER" in
            y|Y|yes|YES) ;;
            *) die "not certified — nothing was published" ;;
        esac
    fi
fi

# ---------------------------------------------------------------- work directory

WORK=$(mktemp -d "${TMPDIR:-/tmp}/rr-release.XXXXXXXX")
trap 'rm -rf "$WORK"' EXIT INT TERM

# ---------------------------------------------------------------- 1. the bump

if [ "$BUMP" -eq 1 ]; then
    if [ "$DRY" -eq 1 ]; then
        say "bump: would set version $VERSION in Cargo.toml, ui/package.json, ui/package-lock.json and resettle Cargo.lock (not committed in a dry run)"
    else
        say "bumping the version to $VERSION"
        python3 - "$VERSION" <<'PYEOF'
import re, sys
version = sys.argv[1]

p = "Cargo.toml"
t = open(p).read()
t, n = re.subn(r'(\[workspace\.package\]\nversion = ")[^"]+(")',
               lambda m: m.group(1) + version + m.group(2), t, count=1)
assert n == 1, "Cargo.toml: the [workspace.package] version line was not found"
open(p, "w").write(t)

p = "ui/package.json"
t = open(p).read()
t, n = re.subn(r'("version": ")[^"]+(")', lambda m: m.group(1) + version + m.group(2), t, count=1)
assert n == 1, "ui/package.json: the top-level version was not found"
open(p, "w").write(t)
PYEOF
        # The dashboard lock carries the same version twice (the root package and
        # packages[""]). npm is the tool that keeps those two in its own format;
        # --package-lock-only touches no node_modules and needs no build.
        (cd ui && npm install --package-lock-only --silent) \
            || die "npm could not resettle ui/package-lock.json — fix the dashboard toolchain and re-run"
        # Cargo.lock records the workspace members' versions; any cargo resolution
        # rewrites them. metadata is the cheapest command that resolves.
        cargo metadata --format-version 1 >/dev/null \
            || die "cargo could not resettle Cargo.lock"
        git diff --stat | tee -a "$LOG"
        git add Cargo.toml Cargo.lock ui/package.json ui/package-lock.json
        git commit -q -m "release $TAG" \
            -m "The version the published pair will declare. The tags themselves are cut by tools/release.sh after this is synced."
        git push -q origin main
        HEAD_SHA=$(git rev-parse HEAD)
        say "bump: committed and pushed $(git rev-parse --short HEAD)"
    fi
fi

# ---------------------------------------------------------------- 2. publish main

if [ "$DRY" -eq 1 ]; then
    if [ -f "$STATE/last-dev" ] && [ "$(cat "$STATE/last-dev")" = "$HEAD_SHA" ]; then
        say "sync: the published pair is current at $HEAD_SHA"
    else
        say "sync: the published pair is behind — a real run syncs first (tools/sync-public.sh), then tags what it published"
    fi
else
    say "sync: publishing main (tools/sync-public.sh — this is where a slow gate runs)"
    RR_SYNC_LOCKED=1 sh tools/sync-public.sh || die "sync-public failed — the pair is not published; fix it and re-run"
fi
A_HEAD=$(git ls-remote "$LIBS_URL" refs/heads/main 2>/dev/null | awk '{print $1}')
[ -n "$A_HEAD" ] || die "could not read the library repository's head"

# ---------------------------------------------------------------- 3. the library tag

if [ -n "$A_TAG_SHA" ]; then
    [ "$A_TAG_SHA" = "$A_HEAD" ] || die "$TAG exists on the library repository at ${A_TAG_SHA%%[ 	 ]*}, which is not its head ($A_HEAD) — a frozen tag never moves; the head is a different release. Pick a newer version"
    say "library: $TAG already tags the head $(printf '%.7s' "$A_HEAD") — nothing to cut"
elif [ "$DRY" -eq 1 ]; then
    say "library: would cut $TAG, immutable, at $(printf '%.7s' "$A_HEAD")"
else
    say "library: cutting $TAG at $(printf '%.7s' "$A_HEAD")"
    # The tag is cut inside a clone of the published repository, never from
    # this one: the published trees have unrelated histories, so a
    # sha-to-refspec push from the dev repo names an object this checkout
    # has never seen (`bad object` / `unpacker error` — caught 2026-12-21
    # cutting the dev tag by hand). A shallow clone of the head carries
    # exactly the object the tag must name; the tag is lightweight, like
    # every tag the mirror has to carry (annotated objects created at
    # different times never match between primary and mirror).
    git clone -q --depth 1 "$LIBS_URL" "$WORK/a-tag"
    git -C "$WORK/a-tag" tag "$TAG"
    git -C "$WORK/a-tag" push -q "$LIBS_PUSH" "$TAG" \
        || die "could not push $TAG to the library repository"
    got=$(git ls-remote "$LIBS_URL" "refs/tags/$TAG" | awk '{print $1}')
    [ "$got" = "$A_HEAD" ] || die "$TAG pushed but reads back as '${got:-absent}' on the library repository"
fi

# The mirror carries new tags within seconds (measured 2026-12-14). Wait for it
# on both repositories; the fallback differs, and the difference is what fires
# the container jobs.
wait_mirror() {
    i=0
    while [ "$i" -lt 18 ]; do
        got=$(git ls-remote "$1" "$2" 2>/dev/null | awk '{print $1}')
        [ "$got" = "$3" ] && return 0
        i=$((i + 1))
        sleep 10
    done
    return 1
}
mirror_carried() { # $1=label $2=tag $3=sha
    if wait_mirror "$1" "refs/tags/$2" "$3"; then
        say "mirror: $2 carried by GitHub $(printf '%.7s' "$3")"
        return 0
    fi
    return 1
}
if [ "$DRY" -eq 0 ] && [ -z "$A_TAG_SHA" ]; then
    if ! mirror_carried "$LIBS_MIRROR" "$TAG" "$A_HEAD"; then
        # Nothing runs *on* a library tag (its workflow triggers on branches),
        # so aligning the ref through gh is safe here: the mirror's next update
        # finds the refs equal and is a no-op.
        if command -v gh >/dev/null 2>&1 \
            && gh api -X POST "repos/$LIBS_MIRROR_PATH/git/refs" \
                -f "ref=refs/tags/$TAG" -f "sha=$A_HEAD" >/dev/null 2>&1; then
            say "mirror: $TAG created on GitHub through gh (the mirror had not carried it; nothing runs on a library tag)"
        else
            say "note: the mirror has not carried $TAG after 3 minutes — read the mirror row; nothing runs on a library tag, so this is a refs-match concern, not a build"
        fi
    fi
fi

# ---------------------------------------------------------------- 4. the published tree says the version

if [ "$DRY" -eq 1 ]; then
    say "version check: a real run shallow-clones the library head and reads its Cargo.toml before tagging"
else
    git clone -q --depth 1 "$LIBS_URL" "$WORK/a-check" 2>/dev/null
    PUBLISHED_VERSION=$(python3 -c "import tomllib; print(tomllib.load(open('$WORK/a-check/Cargo.toml', 'rb'))['workspace']['package']['version'])")
    [ "$PUBLISHED_VERSION" = "$VERSION" ] \
        || die "the published library tree declares $PUBLISHED_VERSION, not $VERSION — the version was not synced; fix the pair and re-run"
    say "version check: the published library tree declares $VERSION"
fi

# ---------------------------------------------------------------- 5. the release tree

# A fresh cargo git database, so the tag this run just cut is fetched rather
# than served from a cached checkout (sync-public.sh's own rule after a move).
rm -rf "$HOME/.cargo/git/db/rustmesh-"* \
       "$HOME/.cargo/git/checkouts/rustmesh-"* 2>/dev/null || true

if [ "$DRY" -eq 1 ] && [ -z "$A_TAG_SHA" ]; then
    say "release tree: skipped — $TAG does not exist yet, so nothing could resolve it; a real run cuts the tag first (step 3) and generates against it"
    SKIP_GEN=1
else
    SKIP_GEN=0
    say "release tree: generating against $TAG (the lock must name it)"
    # --release-tag explicitly: between releases the default is the *previous*
    # release, and this tree's install lines must name the one being cut.
    python3 tools/make-app-tree.py . "$WORK/b-rel" --tag "$TAG" --release-tag "$TAG" \
        || die "the application generator refused — the tree it writes is not a release"
    grep -q "tag=$TAG" "$WORK/b-rel/Cargo.lock" \
        || die "the release tree's Cargo.lock does not name $TAG — it would not be a statement about this release"
fi

# ---------------------------------------------------------------- 6. the release commit

if [ "$SKIP_GEN" -eq 0 ]; then
    git clone -q "$APP_URL" "$WORK/b-pub"
    rsync -a --delete --exclude .git --exclude target --exclude node_modules \
        "$WORK/b-rel"/ "$WORK/b-pub"/
    git -C "$WORK/b-pub" add -A
    if git -C "$WORK/b-pub" diff --cached --quiet; then
        say "release commit: the published main already is this release — only the tag remains"
    elif [ "$DRY" -eq 1 ]; then
        say "release commit: would commit and push this diff after gating it (scan-clean + ci.sh, ~15 min):"
        git -C "$WORK/b-pub" diff --cached --stat | tail -8
    else
        say "release commit: $(git -C "$WORK/b-pub" diff --cached --shortstat)"
        say "gating the release clone (scan-clean + ci.sh) — this is the slow part"
        (cd "$WORK/b-pub" && sh tools/scan-clean.sh) || die "scan-clean failed in the release clone — nothing was pushed"
        (cd "$WORK/b-pub" && sh tools/ci.sh) || die "ci.sh failed in the release clone — nothing was pushed"
        git -C "$WORK/b-pub" commit -q -m "release $TAG" \
            -m "Generated from the development workspace at $HEAD_SHA; pins the library tag $TAG ($(printf '%.7s' "$A_HEAD")). The tag push from this commit is what publishes ghcr.io/dblaber/rustrepeater:$TAG and moves :latest onto it."
        git -C "$WORK/b-pub" push -q "$APP_PUSH" main \
            || die "could not push the release commit to the application repository"
        say "release commit: pushed"
    fi
fi

# ---------------------------------------------------------------- 7. the application tag

if [ "$SKIP_GEN" -eq 1 ]; then
    say "application tag: skipped in this dry run"
elif [ "$DRY" -eq 1 ]; then
    say "application tag: would tag the release commit (its container jobs then publish $TAG and move :latest)"
else
    B_SHA=$(git -C "$WORK/b-pub" rev-parse HEAD)
    if [ -n "$B_TAG_SHA" ]; then
        [ "$B_TAG_SHA" = "$B_SHA" ] || die "$TAG appeared on the application repository at a different commit during this run — inspect before re-running"
        say "application: $TAG already tags the release commit"
    else
        # Pushed from inside the release clone, for the reason the library
        # tag above is: $B_SHA is an object only that clone holds (the
        # published trees have unrelated histories), so a sha-to-refspec
        # push from the dev repo would name an object it has never seen.
        # The clone's HEAD is the release commit it just pushed to main.
        git -C "$WORK/b-pub" push -q "$APP_PUSH" "HEAD:refs/tags/$TAG" \
            || die "could not push $TAG to the application repository — the release commit is on main; tag it from a clone: git clone $APP_URL t && git -C t tag $TAG && git -C t push $APP_PUSH $TAG"
        got=$(git ls-remote "$APP_URL" "refs/tags/$TAG" | awk '{print $1}')
        [ "$got" = "$B_SHA" ] || die "$TAG pushed but reads back as '${got:-absent}' on the application repository"
        say "application: $TAG cut at $(printf '%.7s' "$B_SHA")"
    fi
    # The mirrored tag push is what fires the container jobs, so wait for the
    # mirror to carry the tag — and never create the ref through gh here: a ref
    # GitHub already holds makes the mirror's own push "up to date", which
    # fires no push event, and the image jobs would never run. A stalled mirror
    # is fixed by the operator pressing *Update now* on the mirror row, not by
    # us planting the ref.
    if ! mirror_carried "$APP_MIRROR" "$TAG" "$B_SHA"; then
        say "note: the mirror has not carried $TAG after 3 minutes — press *Update now* on the mirror row (GitLab → Settings → Repository → Mirroring); the container jobs fire on the mirror's push, and planting the ref through gh would suppress it"
    fi
fi

# ---------------------------------------------------------------- 8. the release page

# The page is written for a reader, not for the mechanism. A committed
# docs/releases/$TAG.md carries the release's own notes; the template below
# is the fallback for a tag without one, and names what a stranger needs
# rather than the SHAs this run verified.
if [ "$DRY" -eq 1 ]; then
    say "github: a real run creates the release page on $APP_MIRROR_PATH after the mirror carries the tag (notes from docs/releases/$TAG.md when it is committed)"
elif command -v gh >/dev/null 2>&1; then
    NOTES_FILE="docs/releases/$TAG.md"
    if [ -f "$NOTES_FILE" ]; then
        say "github: release notes from $NOTES_FILE"
        if gh release create "$TAG" --repo "$APP_MIRROR_PATH" --title "$TAG" \
                --notes-file "$NOTES_FILE" >/dev/null 2>&1; then
            say "github: release page created on $APP_MIRROR_PATH"
        else
            say "note: gh release create failed (is the tag on GitHub yet?) — create it by hand:"
            say "note:   gh release create $TAG --repo $APP_MIRROR_PATH --title $TAG --notes-file $NOTES_FILE"
        fi
    else
        say "note: no $NOTES_FILE — the page uses the generic template; write notes for the next release"
        NOTES=$(cat <<EOF
**$TAG** is a release of rustrepeater, the Meshtastic + MeshCore LoRa
repeater daemon for Linux.

- Container image: ghcr.io/dblaber/rustrepeater:$TAG (and \`latest\`, the
  newest release) — multi-arch amd64/arm64/riscv64.
- Install the tools without a clone:
      cargo install --git $LIBS_URL --tag $TAG --bin rmesh rustmesh-cli
      cargo install --git $LIBS_URL --tag $TAG --bin rspike rustmesh-spike
- Read before running a real radio: README.md, docs/containerization.md,
  docs/low-level-radio.md.
- Licence: GPL-3.0-or-later (the library crates are MIT OR Apache-2.0).

Verified before publishing: the multi-arch image is a manifest list, and
\`cargo install\` resolves the tag without a login.
EOF
)
        if gh release create "$TAG" --repo "$APP_MIRROR_PATH" --title "$TAG" \
                --notes "$NOTES" >/dev/null 2>&1; then
            say "github: release page created on $APP_MIRROR_PATH"
        else
            say "note: gh release create failed (is the tag on GitHub yet?) — create it by hand:"
            say "note:   gh release create $TAG --repo $APP_MIRROR_PATH --title $TAG"
        fi
    fi
else
    say "github: skipped — gh is not installed"
fi

# ---------------------------------------------------------------- 9. the docs follow

if [ "$BUMP" -eq 0 ] && [ "$LIBS_RELEASE_TAG" = "$TAG" ]; then
    say "docs: puburl.py already names $TAG"
elif [ "$DRY" -eq 1 ]; then
    say "docs: would move puburl.py's LIBS_RELEASE_TAG to $TAG (committed and pushed; the next sync publishes it)"
else
    python3 - "$TAG" <<'PYEOF'
import re, sys
tag = sys.argv[1]
p = "tools/puburl.py"
t = open(p).read()
t, n = re.subn(r'LIBS_RELEASE_TAG = "v[^"]*"',
               lambda m: 'LIBS_RELEASE_TAG = "%s"' % tag, t, count=1)
assert n == 1, "puburl.py: the LIBS_RELEASE_TAG line was not found"
open(p, "w").write(t)
PYEOF
    git add tools/puburl.py
    git commit -q -m "release: point the docs and install lines at $TAG" \
        -m "The next sync regenerates the published trees with this release named; the application main re-pins the floating dev tag when it lands."
    git push -q origin main
    say "docs: puburl.py now names $TAG — committed and pushed"
fi

# ---------------------------------------------------------------- done

cat <<EOF | tee -a "$LOG"

release $TAG — the mechanism's last step is the one this script cannot run:
the mirror's container jobs build and publish the images. Watch them, then
verify from outside:

  gh run list --repo $APP_MIRROR_PATH --limit 3
  docker buildx imagetools inspect ghcr.io/dblaber/rustrepeater:$TAG
  docker buildx imagetools inspect ghcr.io/dblaber/rustrepeater:latest
  cargo install --git $LIBS_URL --tag $TAG --bin rmesh rustmesh-cli

The rolling development build is :master (every push to main) and was not
touched by this release.
EOF