#!/bin/sh
# sync-branch.sh — publish a feature branch to the public pair, so CI builds it
# and the image lands on a `dev-<branch>` tag.
#
#   tools/sync-branch.sh BRANCH [--dry-run]
#   tools/sync-branch.sh --prune BRANCH
#
# What this does, and why it looks like sync-public.sh:
#
# The published repositories hold **generated trees**, never raw development
# branches — a branch pushed here would carry this checkout's own history, and
# the discipline that only generated, scanned trees go public is the whole
# point of the generators. So a feature branch becomes public the same way
# main does: `tools/sync-branch.sh BRANCH` generates both trees from
# `origin/BRANCH` (a git worktree of it, so the working tree is never touched),
# gates each clone (scan-clean + ci.sh), and pushes it as a branch of the same
# name on top of the published history — a new branch hangs off main's first
# sync, later ones are fast-forward commits on the branch's own history.
#
# The application tree pins the library **branch**, not the floating `dev`
# tag: `make-app-tree.py --branch BRANCH` writes `branch = "…"` into
# `[workspace.dependencies]`, both Dockerfiles' `ARG LIBS_BRANCH`, and a
# Cargo.lock that resolves the branch — which is why the library side is
# pushed *first*, and why a branch that changes library code can build at all.
#
# On the mirror side, the workflows take it from there: a push of a non-main
# branch publishes `dev-<branch>` (the name lowercased, characters an image
# tag disallows folded to '-'), and `latest` is never touched — a branch
# build is not a release. The library repository's GitHub workflow stays
# main-only on purpose: anything that changes *its* tree moves the library
# head, and a frozen release tag must keep pointing at the head it names.
# The GitLab pipeline still grades a branch tree there — its rules catch any
# branch. **The mirror rows must be mirroring branches for the GitHub side
# to happen**: with *only mirror protected branches* ticked (the shipped
# setting), branch pushes stop at gitlab.com and the GitLab pipeline is the
# only runner. Turning that off is a web-UI click on both mirror rows; see
# docs/publishing.md.
#
# `--prune BRANCH` deletes the public branches again (the merge is done, the
# branch is stale): the deletion is pushed to both primaries and best-effort
# repeated on GitHub through `gh` — a push mirror does not reliably carry
# branch deletions, and a stale `dev-<branch>` image tag is left in the
# registry for the packages page to prune.
#
# Guards: the branch must exist on origin (this publishes what the remote says,
# never a local guess); `main` is refused (that is sync-public.sh's job); the
# same lock sync-public.sh and release.sh hold, so a timer sync cannot slip a
# commit between a clone and its push; every step reads the remote before
# writing, so a re-run after a partial failure resumes instead of duplicating.
#
# A failed gate stops that tree's push and leaves the other alone.

set -eu

usage() {
    cat <<'EOF'
usage: tools/sync-branch.sh BRANCH [--dry-run]
       tools/sync-branch.sh --prune BRANCH

Publish a feature branch to the public pair as generated trees: the library
repository gets the branch's library state, the application repository a tree
pinning it, both gated (scan-clean + ci.sh) and pushed as branches of the same
name. The mirror's workflows then publish the image as
ghcr.io/dblaber/rustrepeater:dev-<branch> — `latest` is never touched.

  --dry-run  generate and show the diffs; push nothing
  --prune    delete the public branches again (after the merge is done)

The branch must exist on origin; `main` is sync-public.sh's job, not this one's.
EOF
}

REPO=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$REPO"

BRANCH=""
DRY=0
PRUNE=0
for arg in "$@"; do
    case "$arg" in
        --dry-run) DRY=1 ;;
        --prune)   PRUNE=1 ;;
        -h|--help) usage; exit 0 ;;
        -*)        printf 'sync-branch: unknown argument: %s\n' "$arg" >&2; usage >&2; exit 2 ;;
        *)
            [ -z "$BRANCH" ] || { printf 'sync-branch: more than one branch: %s %s\n' "$BRANCH" "$arg" >&2; exit 2; }
            BRANCH=$arg ;;
    esac
done
[ -n "$BRANCH" ] || { usage >&2; exit 2; }
git check-ref-format "refs/heads/$BRANCH" 2>/dev/null \
    || { printf 'sync-branch: "%s" is not a valid branch name\n' "$BRANCH" >&2; exit 2; }
[ "$BRANCH" != main ] || {
    printf 'sync-branch: main is tools/sync-public.sh'"'"'s job — it publishes the generated pair with its own gates and tag rules\n' >&2
    exit 2
}

die() { printf 'sync-branch: %s\n' "$*" >&2; exit 1; }
say() { printf '%s\n' "$*"; }

# ---------------------------------------------------------------- URLs (one source)

py() { python3 -c "import sys; sys.path.insert(0, 'tools'); import puburl; print($1)"; }
LIBS_URL=$(py puburl.LIBS_URL)
LIBS_PUSH=$(py puburl.LIBS_PUSH)
LIBS_MIRROR=$(py puburl.LIBS_MIRROR)
APP_URL=$(py puburl.APP_URL)
APP_PUSH=$(py puburl.APP_PUSH)
APP_MIRROR=$(py puburl.APP_MIRROR)
LIBS_MIRROR_PATH=$(printf '%s' "$LIBS_MIRROR" | sed 's#^https://github.com/##')
APP_MIRROR_PATH=$(printf '%s' "$APP_MIRROR" | sed 's#^https://github.com/##')

# ---------------------------------------------------------------- the lock

STATE=${XDG_STATE_HOME:-$HOME/.local/state}/rr-public-sync
mkdir -p "$STATE"
exec 9>"$STATE/lock"
flock -n 9 || die "another sync or release is already running — retry in a few minutes"

# ---------------------------------------------------------------- prune

if [ "$PRUNE" -eq 1 ]; then
    for pair in "$LIBS_URL|$LIBS_PUSH|$LIBS_MIRROR_PATH" "$APP_URL|$APP_PUSH|$APP_MIRROR_PATH"; do
        url=${pair%%|*}; rest=${pair#*|}; push_url=${rest%%|*}; mirror_path=${rest##*|}
        if git ls-remote "$url" "refs/heads/$BRANCH" 2>/dev/null | grep -q .; then
            if git push -q "$push_url" ":refs/heads/$BRANCH"; then
                say "pruned: $BRANCH deleted from $url"
            else
                say "note: could not delete $BRANCH from $url — delete it from the repository's web UI"
            fi
            # A push mirror does not reliably carry a branch deletion, and a
            # branch left on GitHub keeps its (stale) dev-<branch> image tag
            # discoverable. Best effort; the packages page prunes the image.
            if command -v gh >/dev/null 2>&1; then
                gh api -X DELETE "repos/$mirror_path/git/refs/heads/$BRANCH" >/dev/null 2>&1 \
                    && say "pruned: $BRANCH deleted from the GitHub mirror" \
                    || say "note: $BRANCH is still on $mirror_path — delete the branch (and its dev- image tag) from the packages page"
            fi
        else
            say "prune: $BRANCH was not on $url — nothing to delete"
        fi
    done
    say "note: a dev-<branch> image tag already in the registry is not deleted by this — prune it from the ghcr packages page"
    exit 0
fi

# ---------------------------------------------------------------- the branch

git fetch -q origin 2>/dev/null || true
git rev-parse -q --verify "refs/remotes/origin/$BRANCH" >/dev/null \
    || die "origin has no branch '$BRANCH' — push it first (tools/sync-branch.sh publishes what the remote says, never a local guess)"

WORK=$(mktemp -d "${TMPDIR:-/tmp}/rr-branch.XXXXXXXX")
cleanup() {
    git worktree remove --force "$WORK/src" >/dev/null 2>&1 || true
    rm -rf "$WORK"
}
trap cleanup EXIT INT TERM

# A worktree of origin/BRANCH: the generators read a branch without this
# checkout ever changing branches, and the tree is clean by construction.
git worktree add --detach -q "$WORK/src" "origin/$BRANCH" \
    || die "could not create a worktree of origin/$BRANCH"
DEV_SHA=$(git -C "$WORK/src" rev-parse HEAD)
say "syncing branch $BRANCH at $(printf '%.7s' "$DEV_SHA") — $(git -C "$WORK/src" log -1 --format=%s)"

# Clone-or-create a public branch: the first sync hangs the branch off main's
# history, later ones clone the branch itself and commit on top of it, so
# every push is a fast-forward and nothing is ever force-pushed.
clone_or_create_branch() { # $1=url $2=dest $3=branch
    if git ls-remote "$1" "refs/heads/$3" 2>/dev/null | grep -q .; then
        git clone -q -b "$3" "$1" "$2"
    else
        git clone -q "$1" "$2"
        git -C "$2" checkout -q -b "$3"
    fi
}

# ---------------------------------------------------------------- library side

say "A: generating the library tree from the branch (this runs cargo test in it)"
python3 tools/make-libs-tree.py "$WORK/src" "$WORK/a-gen" \
    || die "the library tree generator refused this branch — a failing test, or a tree shape the generators do not know (a branch cut from an old main); fix the branch, not the publisher"

clone_or_create_branch "$LIBS_URL" "$WORK/a-pub" "$BRANCH"
rsync -a --delete --exclude .git --exclude target --exclude node_modules \
    "$WORK/a-gen"/ "$WORK/a-pub"/
git -C "$WORK/a-pub" add -A

A_PUBLISH=1
if git -C "$WORK/a-pub" diff --cached --quiet; then
    A_PUBLISH=0
    say "A: the published branch already matches — not pushing"
elif [ "$DRY" -eq 1 ]; then
    say "A: would push this diff after gating it (scan-clean + ci.sh):"
    git -C "$WORK/a-pub" diff --cached --stat | tail -5
else
    say "A: $(git -C "$WORK/a-pub" diff --cached --shortstat)"
    (cd "$WORK/a-pub" && sh tools/scan-clean.sh) || die "scan-clean failed in the library clone — nothing was pushed"
    (cd "$WORK/a-pub" && sh tools/ci.sh) || die "ci.sh failed in the library clone — nothing was pushed"
    git -C "$WORK/a-pub" commit -q -m "sync: $BRANCH from $(printf '%.7s' "$DEV_SHA")" \
        -m "Generated from the development workspace's branch $BRANCH by tools/sync-branch.sh."
    git -C "$WORK/a-pub" push -q "$LIBS_PUSH" "$BRANCH" \
        || die "could not push $BRANCH to the library repository"
    say "A: pushed branch $BRANCH"
fi

# ---------------------------------------------------------------- application side

# A fresh cargo git database, so the branch this run just pushed is fetched
# rather than served from a cached checkout (sync-public.sh's own rule).
rm -rf "$HOME/.cargo/git/db/rustmesh-"* \
       "$HOME/.cargo/git/checkouts/rustmesh-"* 2>/dev/null || true

if [ "$DRY" -eq 1 ] \
    && ! git ls-remote "$LIBS_URL" "refs/heads/$BRANCH" 2>/dev/null | grep -q .; then
    say "B: skipped — the branch is not on the library repository yet, so nothing could resolve it; a real run pushes A first (step above)"
    exit 0
fi

say "B: generating the application tree pinned to branch $BRANCH"
python3 tools/make-app-tree.py "$WORK/src" "$WORK/b-gen" --branch "$BRANCH" \
    || die "the application generator refused — the tree it writes is not a branch build"
grep -q "branch=$BRANCH" "$WORK/b-gen/Cargo.lock" \
    || die "the branch tree's Cargo.lock does not resolve branch=$BRANCH"

clone_or_create_branch "$APP_URL" "$WORK/b-pub" "$BRANCH"
rsync -a --delete --exclude .git --exclude target --exclude node_modules \
    "$WORK/b-gen"/ "$WORK/b-pub"/
git -C "$WORK/b-pub" add -A

if git -C "$WORK/b-pub" diff --cached --quiet; then
    say "B: the published branch already matches — not pushing"
elif [ "$DRY" -eq 1 ]; then
    say "B: would push this diff after gating it (scan-clean + ci.sh):"
    git -C "$WORK/b-pub" diff --cached --stat | tail -5
else
    say "B: $(git -C "$WORK/b-pub" diff --cached --shortstat)"
    (cd "$WORK/b-pub" && sh tools/scan-clean.sh) || die "scan-clean failed in the application clone — nothing was pushed"
    (cd "$WORK/b-pub" && sh tools/ci.sh) || die "ci.sh failed in the application clone — nothing was pushed"
    git -C "$WORK/b-pub" commit -q -m "sync: $BRANCH from $(printf '%.7s' "$DEV_SHA")" \
        -m "Generated from the development workspace's branch $BRANCH by tools/sync-branch.sh; pins the library branch $BRANCH."
    git -C "$WORK/b-pub" push -q "$APP_PUSH" "$BRANCH" \
        || die "could not push $BRANCH to the application repository"
    say "B: pushed branch $BRANCH"
fi

# ---------------------------------------------------------------- done

SANITISED=$(printf '%s' "$BRANCH" | tr '[:upper:]' '[:lower:]' | sed 's#[^a-z0-9_.-]#-#g')
cat <<EOF

branch $BRANCH — what happens next depends on the mirror rows:
  * the GitLab pipelines run on the push (both repositories);
  * the GitHub workflows — and the dev-$SANITISED image — only run once the
    mirror rows mirror branches (Settings → Repository → Mirroring: untick
    *only mirror protected branches* on both rows; web-UI only). Until then
    the image tag does not exist, and that is a setting, not a failure;
  * :latest and :master are untouched by a branch build.
EOF