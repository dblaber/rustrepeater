#!/bin/sh
# Scan a tree for the things that identify a machine rather than the program, and
# fail on a hit. `docs/publishing.md` documents these patterns; this runs them.
#
# Why a script at all: that page is copied into the published application tree, so
# every pattern written there is also a pattern present in the tree it tells a
# reader to scan. It happened exactly once — the sentence explaining the home-path
# scan contained a literal home path, and the end-to-end grade refused the generated
# tree on that one line — and the next such line would not be caught by a grade. It
# would be caught by nobody, because the answer to a scan that reports its own
# documentation is "that one is expected", and then the scan is dropped.
#
# So the page brackets each pattern's first character, which matches the string
# without containing it, and `--self-test` proves the page keeps that property.
#
# Three checks, all cheap and text-only:
#
#   1. the shape of a secret, or an absolute home path;
#   2. a rendered local path in the build inputs — a `file://` URL substituted into
#      a manifest, a Dockerfile or a lock file means the tree was generated against
#      the local clone used to grade it, which resolves on one machine only;
#   3. a private-range address — a fixture uses RFC 5737 documentation space,
#      because a `10.`-address is indistinguishable from a real deployment LAN.
#
# WHY THIS IS NOT A CI STEP, and `--self-test` is.
#
# A tree generated against a local bare repository carries that path in four places
# — `Cargo.toml`, the `Dockerfile` build args, the README and `Cargo.lock` — because
# that is how it is made to resolve before the library tag exists. So it fails
# checks 1 and 2 *by construction*, and it has to: the alternative is a tree whose
# dependency cannot be fetched at all. `tools/ci.sh` runs in that tree, on purpose,
# to prove the tree builds. A step added there would refuse the only tree that can
# be graded before publication, which is the road to deleting the check.
#
# So the scans run where a tree is *published*: the gate that pushes them runs both
# scans on both generated trees, after the real URL has been substituted and before
# anything leaves the machine. CI gets `--self-test`, which depends on no tree content
# and so belongs in all three trees: it is the half that keeps the scan honest, and it
# is the half that would rot silently, because a scan whose file list comes out empty
# prints `ok:` forever. That is not a hypothesis but history — see the redirection
# note below.
#
# What is scanned is what would be published: `git ls-files` when the tree is a
# repository. A development checkout holds a live config, a state file and a peer
# capture that are ignored on purpose, and reporting those as leaks would train the
# operator to ignore this script, which is worse than not having it. A tree that is
# not a repository yet (a freshly generated one) is walked from disk with the build
# artefacts excluded — the same set the generated `.gitignore` matches.
#
# What it cannot check is what only a person or a host's own notes know: bare
# hostnames, account names, a broker address. `docs/publishing.md` says so rather
# than implying this script is the whole audit.
#
# Usage: sh tools/scan-clean.sh [tree]        default: the current directory
#        sh tools/scan-clean.sh --self-test   prove the scans can fail
set -eu

SELF_TEST=0
if [ "${1:-}" = "--self-test" ]; then
    SELF_TEST=1
    shift
fi

here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
repo=$(CDPATH= cd -- "$here/.." && pwd)

# A home directory for a fictional account, assembled rather than written: this file
# ships inside the tree it scans, and `[/]home/` is one of its patterns, so a literal
# here would be reported by the very scan this script runs. The same reason the
# patterns below are bracketed, applied to the fixtures.
FAKE_HOME=$(printf '/%s/%s' home op)
# `\072` and `\056` are `:` and `.`. printf reads the escape, the source does not
# contain the string, and the file it writes does.
URL_BASE=$(printf 'file\072//%s/pub/rustmesh.git' "$FAKE_HOME")
# The key block in two pieces, on separate lines: the pattern is `BEGIN .*PRIVATE
# KEY`, which is a *line* pattern, so no single line here contains it.
KEY_HEAD=$(printf -- '-----BEGIN RSA ')
KEY_TAIL='PRIVATE KEY-----'

# ---- the file list ----------------------------------------------------------
# NUL-separated, then handed to `xargs -0` so a path containing a space is one file
# and not two. Decided inside the function, on the *current* $tree, because the
# self-test scans several trees in one process.
listed_by_git=0
files() {
    if git -C "$tree" rev-parse --git-dir >/dev/null 2>&1; then
        listed_by_git=1
        (cd "$tree" && git ls-files -z)
    else
        listed_by_git=0
        find "$tree" -name target -prune -o -name .git -prune -o \
            -name node_modules -prune -o -name dist -prune -o \
            -name references -prune -o -type f -print0 2>/dev/null
    fi
}

# -nH so a batch that happens to hold one file still prints its name: xargs splits a
# large tree into several greps, and output whose shape depends on how many files a
# batch happened to hold is output nobody can grep back.
#
# The redirection belongs on the *group*, not on `xargs`. With `xargs … </dev/null`
# the redirection overrides the pipe, xargs is handed an empty list, and every scan
# reports clean: three `ok:` lines over a check that could not fail. That is what
# this script did for its first ten minutes, and only the planted-violation test
# below found it.
EXC="--exclude-dir=target --exclude-dir=.git --exclude-dir=node_modules --exclude-dir=dist --exclude-dir=references"
scan() { { files | xargs -0 -n 64 grep -nH -I $EXC "$@"; } </dev/null || true; }

fail=0
report() {
    # $1 = label, $2 = the hits (empty means clean)
    if [ -n "$2" ]; then
        printf 'FAIL: %s\n%s\n' "$1" "$2" >&2
        fail=1
    else
        printf 'ok:   %s\n' "$1"
    fi
}

# The three labels, so the self-test can require each one to have fired rather than
# only requiring a nonzero exit. Three variables rather than one delimiter-joined
# string: a `for` over words splits a label at every space, and then the failure
# message reads "did not report the planted absolute".
SCAN_1="no private key and no absolute home path"
SCAN_2="no rendered local path in the build inputs"
SCAN_3="no private-range address"

do_scans() {
    # 1. Secrets and absolute home paths. Each pattern's first character is in
    #    brackets: `[B]EGIN` matches "BEGIN" while this file does not contain it.
    report "$SCAN_1" \
        "$(scan -e '[B]EGIN .*PRIVATE KEY' -e '[/]home/' -e '[/]Users/')"

    # 2. A rendered local path in the build inputs. These markers can only come from
    #    a substitution: cargo's own `git+` prefix on a `file://` source, a `file://`
    #    URL naming a bare repository, a `file://` URL under a home directory.
    #    Deliberately NOT a bare `file://` — both generators and `docs/publishing.md`
    #    name that scheme as the thing to look out for, and a check that fires on its
    #    own instructions is a check people switch off.
    report "$SCAN_2" \
        "$(scan -E -e '[g]it\+file://' -e '[f]ile://[^" '"'"' ]*\.git' \
            -e '[f]ile:///[h]ome/' -e '[f]ile:///[U]sers/')"

    # 3. Private-range addresses (RFC 1918). A test or example that needs a
    #    non-loopback address uses RFC 5737 documentation space instead, so a hit is
    #    either a fixture that should be documentation space or a deployment detail.
    report "$SCAN_3" \
        "$(scan -E -e '\b10\.[0-9]+\.[0-9]+\.[0-9]+\b' \
            -e '\b192\.168\.[0-9]+\.[0-9]+\b' \
            -e '\b172\.(1[6-9]|2[0-9]|3[01])\.[0-9]+\.[0-9]+\b')"
}

# A tree written out to hold one violation of each kind, in the files a real tree
# carries them in. Used by the self-test.
#
# Every string here is assembled by printf, with `\072` for a colon and `\056` for a
# dot. Not for the shell's benefit — for the scan's. This script ships inside the tree
# it scans, so a literal `file://` URL or a private address written here plainly would
# be reported by the tree's own gate, which is the trap the whole file is about. The
# escapes are read by printf, so the file that gets *written* still contains the string
# the scan looks for: get one wrong and the planted leak stops being detected, and the
# self-test fails rather than passing quietly.
plant_leaks() {
    printf '[state]\npath = "%s/.config/rr/state.json"\n' "$FAKE_HOME" >"$1/Cargo.toml"
    printf 'ARG LIBS_URL=%s\n' "$URL_BASE" >"$1/Dockerfile"
    printf 'source = "git+%s?tag=v0.1.0#abc"\n' "$URL_BASE" >"$1/Cargo.lock"
    printf 'listen = "10\0560\0560\0565\0728080"\n' >"$1/docker-compose.yml"
    printf '%s\nnot a key, a shape\n-----END RSA %s\n' \
        "${KEY_HEAD}PRIVATE KEY-----" 'PRIVATE KEY-----' >"$1/id_ed25519"
}

# ---- --self-test ------------------------------------------------------------

if [ "$SELF_TEST" = 1 ]; then
    bad=$(mktemp -d)
    docdir=$(mktemp -d)
    tmp1=$(mktemp -d)
    trap 'rm -rf "$bad" "$docdir" "$tmp1"' EXIT INT TERM

    # 1. A tree with every kind of leak must be refused, and each of the three scans
    #    must be the one that says so. Without this, a scan that finds nothing at all
    #    — an empty file list, a mistyped pattern, a broken pipe — looks identical to
    #    a clean tree, forever.
    #
    # `do_scans` reports and sets a flag; it does not exit, and the flag cannot
    # survive the command substitution that captures its output. So the verdict here
    # is read out of the output itself — which is also what a person does with it.
    plant_leaks "$bad"
    tree=$bad
    out=$( { do_scans; } 2>&1 ) || true
    if ! printf '%s\n' "$out" | grep -qF 'FAIL:'; then
        echo "SELF-TEST FAIL: a tree holding a home path, a rendered file:// URL, a" >&2
        echo "                private-range address and a key block PASSED. The scan" >&2
        echo "                cannot fail, so it is not checking anything." >&2
        printf '%s\n' "$out" >&2
        exit 1
    fi
    n=0
    for want in "$SCAN_1" "$SCAN_2" "$SCAN_3"; do
        if printf '%s\n' "$out" | grep -qF "FAIL: $want"; then
            n=$((n + 1))
        else
            printf 'SELF-TEST FAIL: the scan did not report the planted "%s"\n' "$want" >&2
        fi
    done
    [ "$n" = 3 ] || { printf '%s\n' "$out" >&2; exit 1; }
    printf 'ok:   self-test — a tree with all three kinds of leak was refused\n'

    # 2. Each leak on its own. A single planted leak in a tree that is otherwise clean
    #    proves the other two scans do not merely happen to be red, and that each
    #    *pattern within* a scan fires for the shape it exists for. That second half is
    #    the point of five cases rather than three: scan 3 covers three private ranges
    #    and scan 1 two home roots, and an early version of this test planted one of
    #    each, so deleting any other pattern would have gone unnoticed.
    n=0
    for which in home macos url addr10 addr192 addr172; do
        one=$(mktemp -d)
        case $which in
            home)   printf 'path = "%s/x.json"\n' "$FAKE_HOME" >"$one/config.toml" ;;
            macos)  printf 'path = "%s/x.json"\n' "$(printf '/%s/%s' Users op)" \
                        >"$one/config.toml" ;;
            url)    printf 'ARG LIBS_URL=file\072///tmp/grade/rustmesh.git\n' >"$one/Dockerfile" ;;
            addr10) printf 'listen = "10\0561\0562\0563\0564\0728080"\n' >"$one/compose.yml" ;;
            addr192) printf 'listen = "192\056168\0564\0561\0728080"\n' >"$one/compose.yml" ;;
            addr172) printf 'listen = "172\05620\0563\0564\0728080"\n' >"$one/compose.yml" ;;
        esac
        tree=$one
        out=$( { do_scans; } 2>&1 ) || true
        case $which in
            home|macos) want=$SCAN_1 ;;
            url)        want=$SCAN_2 ;;
            *)          want=$SCAN_3 ;;
        esac
        # Exactly one FAIL, and it is the one this leak belongs to. Requiring the
        # count, not just the label, is what makes this a test of three separate
        # checks rather than of one check that fires on everything.
        nfail=$(printf '%s\n' "$out" | grep -c '^FAIL: ' || true)
        if [ "$nfail" = 1 ] && printf '%s\n' "$out" | grep -qF "FAIL: $want"; then
            n=$((n + 1))
        else
            printf 'SELF-TEST FAIL: a lone %s leak did not report exactly one' "$which" >&2
            printf ' failure, "%s":\n' "$want" >&2
            printf '%s\n' "$out" >&2
        fi
        rm -rf "$one"
    done
    [ "$n" = 6 ] || exit 1
    printf 'ok:   self-test — each scan fires on its own leak and not on the others\n'

    # 3. The reverse direction, and the one that actually broke in practice: shipped
    #    text that *documents* these patterns, or assembles them as fixtures, must pass
    #    them — because both files ship inside the tree they tell a reader to scan.
    #    `docs/publishing.md` is the case that broke (a literal home path in the
    #    sentence explaining the home-path scan, which the end-to-end grade refused the
    #    generated tree for); `tools/scan-clean.sh` is the same trap one level up, since
    #    a self-test has to write a leak somewhere.
    shipped=""
    for f in docs/publishing.md tools/scan-clean.sh; do
        [ -f "$repo/$f" ] || continue
        mkdir -p "$docdir/$(dirname -- "$f")"
        cp "$repo/$f" "$docdir/$f"
        shipped="$shipped $f"
    done
    if [ -n "$shipped" ]; then
        tree=$docdir
        out=$( { do_scans; } 2>&1 ) || true
        if printf '%s\n' "$out" | grep -qF 'FAIL:'; then
            echo "SELF-TEST FAIL: this tree's own documentation of the scan does not pass" >&2
            echo "                the scan:" >&2
            printf '%s\n' "$out" | head -8 >&2
            exit 1
        fi
        # Phrased so it reads the same in a tree that ships both files and in one
        # that ships only this script: the library tree has no publishing.md.
        printf 'ok:   self-test — the shipped files that document the scan pass it:%s\n' \
            "$shipped"
    else
        printf 'note: no publishing.md or scan-clean.sh in %s, so that half was not graded\n' "$repo"
    fi
    exit 0
fi

# ---- normal run -------------------------------------------------------------

tree=${1:-.}
[ -d "$tree" ] || { echo "no such tree: $tree" >&2; exit 2; }
do_scans

if [ "$fail" = 0 ]; then
    printf '\nok:   %s has no machine-specific path, rendered local URL or private address' "$tree"
    files >/dev/null 2>&1 || true
    [ "$listed_by_git" = 1 ] && printf ' (tracked files only)'
    printf '\n        hostnames and account names are still a person'"'"'s scan: see docs/publishing.md\n'
fi
exit "$fail"
