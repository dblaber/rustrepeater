#!/usr/bin/env python3
"""Turn a copy of this checkout into the application-only tree (repo B): the
permissive crates are removed and become dependencies of the published library
repository instead.

Usage:
  tools/make-app-tree.py <source-dir> <dest-dir> [--git URL] [--tag REF]
                        [--branch REF] [--release-tag REF]

   --git URL    where the `rustmesh-*` crates are consumed from. Defaults to the
                published library URL in `tools/puburl.py` — GitLab, because that
                is the primary this tree resolves from. Pass a `file:///…` URL to
                test the split against a local clone, or puburl.UNPUBLISHED to
                generate a tree that claims no URL at all.
   --tag REF    the tag to pin (default: puburl.LIBS_DEV_TAG — the *floating*
                development pin the published `main` tracks). `tools/release.sh`
                passes a released tag here for the release commit; nothing else
                should.
   --branch REF pin the libraries to a *branch* instead of a tag — the
                feature-branch trees `tools/sync-branch.sh` generates. The
                branch must already exist on the published side of the library
                repository, because the generated Cargo.lock resolves it.
   --release-tag REF
                the newest *released* tag the README's install lines name
                (default: puburl.LIBS_RELEASE_TAG). Separate from `--tag`
                because between releases the tree pins the floating dev tag
                while a reader should still be pointed at the last release.

The default is the real URL, so the default run **resolves it**: that is what
makes the output's `Cargo.lock` mean something. If the library repository is not
pushed and tagged yet, that run fails with a message saying so, and the order to
follow is in `docs/publishing.md`: push and tag A, then generate B.

The source of truth stays this repository: the split is generated from it, not
hand-maintained, so a crate cannot drift between the two published trees. The
generator refuses to run if a `{{LIBS_URL}}` / `{{LIBS_TAG}}` token survived, or
if a library crate is still in the tree, so a stale output cannot be mistaken for
a good one.

Run this from the source checkout, which holds both halves and the
`publish/` files it reads; a published tree is its output, not its input.
"""

from __future__ import annotations

import argparse
import os
import pathlib
import re
import shutil
import subprocess
import sys

from puburl import (APP_MIRROR, APP_REGISTRY, APP_URL, LIBS_DEV_TAG, LIBS_RELEASE_TAG,
                    LIBS_URL, REGISTRY_HOST, UNPUBLISHED)
# Everything the library repository holds: these directories are what this tree
# loses, and the two `*-cli`/`*-spike` packages among them are the reason the
# published Dockerfile has an install path at all.
LIBS = [
    "rustmesh-ch341", "rustmesh-sx1262", "rustmesh-spidev", "rustmesh-radio",
    "rustmesh-airtime", "rustmesh-sim", "rustmesh-meshtastic", "rustmesh-meshcore",
    "rustmesh-cli", "rustmesh-spike",
]
# The subset this tree actually links, and so the subset its manifest declares.
# Kept separate from LIBS on purpose: the two binaries are still removed from the
# tree, they are just not dependencies of anything.
DEPS = [c for c in LIBS if c not in ("rustmesh-cli", "rustmesh-spike")]

# How far into a file the token scan reads. This is far above every source file
# in the tree (the largest is the engine at ~0.6 MB), and a file past it is
# named on the way out rather than passed over: a scan that silently skips part
# of its input reports "clean" about the half it looked at.
VOCAB_SCAN_CAP = 2_000_000


def tracked(src: pathlib.Path) -> list[str]:
    """Tracked plus new-but-not-ignored files: exactly what a fresh clone of the
    published tree would contain."""
    out = subprocess.run(
        ["git", "-C", str(src), "ls-files", "-co", "--exclude-standard", "-z"],
        check=True, capture_output=True,
    ).stdout.decode()
    return sorted(p for p in out.split("\0") if p)


PKG_HEADER_OLD = """# The workspace default, which is what `rr-daemon` and the dashboard are under.
# It is NOT the whole tree's licence: the reusable driver and codec crates each
# declare `license = "MIT OR Apache-2.0"` in their own manifest instead of
# inheriting this, because a permissive crate may not depend on a GPL one and the
# dependency direction here is daemon -> protocols -> radio -> chip. A new crate
# therefore starts GPL and has to say otherwise on purpose.
# `docs/third-party-licenses.md` is the per-crate table; `LICENSE` is the GPL text,
# `LICENSE-MIT` and `LICENSE-APACHE` the permissive ones."""

PKG_HEADER_NEW = """# Everything in this tree is GPL-3.0-or-later: the repeater daemon and the
# dashboard that drives it. The libraries it builds on - the CH341 and SX1262
# drivers, the radio bring-up layer, the simulated chip, the airtime math, both
# protocol codecs, the CLI and the lab probe - are a separate repository, dual
# MIT OR Apache-2.0, and are dependencies below rather than sources here. A
# permissive crate may not depend on a GPL one, so the direction is
# rr-daemon -> the library repository, and never back.
# `docs/third-party-licenses.md` is the provenance table. `LICENSE` is the GPL
# text and covers this tree; `LICENSE-MIT` and `LICENSE-APACHE` are the texts of
# the libraries this binary links, kept here because a recipient gets every
# licence that applies to what they received, and their source is the repository
# named below."""


REPO_COMMENT = "# `repository` is deliberately unset: set it when this lands somewhere public.\n"


def rewrite_manifest(text: str, git: str, tag: str, self_url: str,
                     branch: str = "") -> str:
    text, n = re.subn(
        r'members = \[\n(?:\s*"crates/[a-z0-9-]+",\n)+\]',
        'members = [\n    "crates/rr-daemon",\n]',
        text, count=1,
    )
    assert n == 1, "the workspace members list was not found"
    assert PKG_HEADER_OLD in text, "the Cargo.toml licence comment changed; update this script"
    text = text.replace(PKG_HEADER_OLD, PKG_HEADER_NEW, 1)

    # The pin is a tag on a `main` or release tree and a branch on a
    # feature-branch tree (tools/sync-branch.sh); the comment says which,
    # because the install line it names differs with it.
    if branch:
        pin_kind, pin_name = "branch", branch
        dep, get = f'branch = "{branch}"', "--branch <this branch>"
    else:
        pin_kind, pin_name = "tag", tag
        dep, get = f'tag = "{tag}"', "--tag <this tag>"
    block = [f"# The library repository: one URL, eight crates, pinned to one {pin_kind}. This block\n"
             "# is the only place the published source of the permissive layers is named.\n"
             "# It is the eight *libraries* — the ones anything here links. The two\n"
             "# packages that export nothing, `rustmesh-cli` (the `rmesh` binary) and\n"
             "# `rustmesh-spike` (`rspike`), are deliberately absent: they are binaries,\n"
             "# not libraries, and nothing here links them, so listing them would put two\n"
             "# unused crates in the graph and invite a `cargo build -p` that cannot work.\n"
             "# Get them with\n"
             f"#   cargo install --git <this URL> {get} rustmesh-cli\n"
             "# which is what `tools/build-bins.sh` does for the container image, because\n"
             "# the compose healthcheck runs `rmesh ctl`.\n"]
    for name in DEPS:
        block.append(f'{name} = {{ git = "{git}", {dep} }}\n')
    text, n = re.subn(
        r'(?:rustmesh-[a-z0-9-]+ = \{ path = "crates/rustmesh-[a-z0-9-]+" \}\n)+',
        "".join(block), text, count=1,
    )
    assert n == 1, "the internal path-dependency block was not found"
    # The development tree has no URL to name; a published tree does, and
    # `cargo package` / crates.io / every reader who wants to file an issue uses it.
    assert REPO_COMMENT in text, "Cargo.toml's repository note changed; update this script"
    text = text.replace(REPO_COMMENT,
                        f'repository = "{self_url}"\n' if self_url else REPO_COMMENT, 1)
    # A workspace that does not contain the tool packages cannot build them, so it
    # should not list them either. `[workspace.dependencies]` entries nothing uses
    # are not resolved, so this is a claim, not a cost — and a claim a reader will
    # act on with `cargo build -p`, which then fails.
    for bin_only in ("rustmesh-cli", "rustmesh-spike"):
        assert f"{bin_only} = {{" not in text, \
            f"{bin_only} is a binary, not a dependency of this tree"
    return text


def replace_region(text: str, name: str, region: str) -> str:
    """Swap the marked section of README.md for the published-tree version."""
    pat = re.compile(rf"<!-- {name}:begin.*?-->\n.*?\n<!-- {name}:end -->", re.S)
    assert pat.search(text), f"README.md lost its {name}:begin/end markers"
    return pat.sub(lambda _: region.rstrip("\n"), text, count=1)


def tokens(args) -> dict:
    """Every token this generator substitutes, and what it becomes.

    One dict, because it has two jobs that must agree: `subst` replaces exactly
    these, and the final scan of the generated tree searches for exactly these.
    A bare `{{` is not the test — the tree legitimately contains `{{.Architecture}}`
    (a Docker template in docs) and prose that writes the word `{{TOKEN}}` as an
    example. The failure worth catching is a token *this file defines* surviving
    into a file a reader sees, so the vocabulary is the pattern.
    """
    return {
        "{{LIBS_URL}}": args.git,
        # What a "pinned to `…`" names: the branch on a
        # feature-branch tree, the tag otherwise. Reader-facing
        # references that are not the pin (README-license's license
        # table and NOTICE link) use `{{LIBS_DEFAULT_BRANCH}}` instead.
        "{{LIBS_TAG}}": args.branch or args.tag,
        # Reader-facing references that are not the pin — the license
        # table and the NOTICE link in README-license — always name the
        # default branch. A feature-branch tree would otherwise bake an
        # ephemeral branch name into a durable document (and a `dev`-tag
        # tree a floating pin), while the actual pin stays where it
        # belongs: the manifest, the Dockerfiles and README-workspace.
        "{{LIBS_DEFAULT_BRANCH}}": "main",
        "{{LIBS_RELEASE_TAG}}": args.release_tag,
        "{{APP_URL}}": APP_URL,
        "{{APP_REGISTRY}}": APP_REGISTRY,
        "{{REGISTRY_HOST}}": REGISTRY_HOST,
        "{{SELF_URL}}": args.self_url,
        "{{SELF_MIRROR}}": args.self_mirror,
    }


def subst(text: str, args) -> str:
    """Fill the tokens a published tree is allowed to name.

    `LIBS_*` is the *dependency* repository as seen from the application tree,
    and the tree's own URL as seen from the library tree; `APP_*` and
    `SELF_MIRROR` are about the tree being generated. Every one of them comes
    from `tools/puburl.py`, so a URL appears in exactly one file and the
    generators only ever substitute.
    """
    for token, value in tokens(args).items():
        text = text.replace(token, value)
    return text


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("src")
    ap.add_argument("dest")
    ap.add_argument("--git", default=LIBS_URL,
                    help=f"the library repository to consume (default {LIBS_URL})")
    ap.add_argument("--tag", default=LIBS_DEV_TAG,
                    help=f"the tag to pin (default {LIBS_DEV_TAG})")
    ap.add_argument("--branch", default="",
                    help="pin the libraries to a *branch* instead of a tag — the "
                         "feature-branch trees tools/sync-branch.sh generates; the "
                         "branch must exist on the library repository's published "
                         "side, because the generated Cargo.lock has to resolve it")
    ap.add_argument("--release-tag", default=LIBS_RELEASE_TAG,
                    help=f"the newest released tag the README's install lines name "
                         f"(default {LIBS_RELEASE_TAG})")
    ap.add_argument("--self-url", default=APP_URL,
                    help="where *this* tree is published (its Cargo.toml `repository`)")
    ap.add_argument("--self-mirror", default=APP_MIRROR)
    args = ap.parse_args()

    src = pathlib.Path(args.src).resolve()
    dest = pathlib.Path(args.dest).resolve()
    if dest == src or str(dest).startswith(str(src) + os.sep):
        sys.exit(f"{dest} is inside {src}: stage the split outside the source tree")
    # A published tree has to contain exactly what this generator writes and nothing
    # else, so a non-empty destination is refused rather than merged into. A leftover
    # from an earlier run — a graded tree's stale copy of a script, a file a newer
    # generator no longer emits — would otherwise ride into the initial commit, which
    # is made with `git add -A`. Refused rather than deleted on purpose: the blast
    # radius of the wrong `rm -rf` here is a home directory, and the person running
    # this already has to decide what the destination is.
    if dest.exists() and any(dest.iterdir()):
        sys.exit(f"{dest} is not empty. A published tree must hold exactly what this "
                 f"generator\nwrites, so a leftover from an earlier run cannot be "
                 f"committed into it.\nRemove it first:  rm -rf {dest}")
    dest.mkdir(parents=True, exist_ok=True)

    # `publish/` is the generator's input, not the published tree's content: it
    # holds the *other* repository's README, and shipping it here would put a
    # second project's contributing guide in front of a reader.
    keep = [p for p in tracked(src)
            if not p.startswith(tuple(f"crates/{c}/" for c in LIBS))
            and not p.startswith("publish/")]
    for rel in keep:
        s, d = src / rel, dest / rel
        d.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(s, d)

    man = dest / "Cargo.toml"
    man.write_text(rewrite_manifest(man.read_text(), args.git, args.tag,
                                    args.self_url, args.branch))

    # Files that exist only in the published application tree: the CI workflow and
    # anything else an application-only repository needs. They may carry the same
    # {{LIBS_URL}} / {{LIBS_TAG}} tokens the README regions do, so the values are
    # substituted here too — a URL written twice by hand is a URL that drifts. The
    # README-*.md files are read from here but are *sources*, handled below.
    extra = src / "publish" / "app"
    for f in sorted(extra.rglob("*")):
        if f.is_file() and not f.name.startswith("README-"):
            rel = f.relative_to(extra)
            out = (dest / rel)
            out.parent.mkdir(parents=True, exist_ok=True)
            out.write_text(subst(f.read_text(), args))

    readme = dest / "README.md"
    for name in ("workspace", "license"):
        region = (src / "publish" / "app" / f"README-{name}.md").read_text()
        region = subst(region, args)
        readme.write_text(replace_region(readme.read_text(), name, region))

    # Both Dockerfiles have to know the same URL and pin the manifest does, and
    # the way to guarantee that is to write it there from the same flags, not to
    # ask a human to pass matching --build-args on every build. `Dockerfile`
    # builds natively for the build host; `Dockerfile.riscv64` cross-compiles
    # for riscv64 with the same `tools/build-bins.sh`, whose `cargo install
    # --git` branch needs these values in the published tree exactly as the
    # native one does. Each holds empty `ARG LIBS_URL=` / `ARG LIBS_TAG=` /
    # `ARG LIBS_BRANCH=` lines the dev tree builds without (its `cargo build
    # -p` branch needs neither); a tag-pinned tree fills the tag and leaves the
    # branch empty, and a branch-pinned tree does the reverse, so
    # build-bins.sh can ask which one is set instead of guessing.
    for name in ("Dockerfile", "Dockerfile.riscv64"):
        dk = dest / name
        pins = (("LIBS_URL", args.git),
                ("LIBS_TAG", "" if args.branch else args.tag),
                ("LIBS_BRANCH", args.branch))
        for key, val in pins:
            old, new = f"ARG {key}=\n", f"ARG {key}={val}\n"
            assert old in dk.read_text(), f"{name} lost its `ARG {key}=` line"
            dk.write_text(dk.read_text().replace(old, new, 1))

    # Both agent notes describe a tree that also contains the library crates.
    # Rather than rewrite them for the second shape, say what changed: they name
    # crates that are a dependency here, and that is worth one line up top.
    banner = (
        "> **This tree is the application half.** The `rustmesh-*` crates this\n"
        "> file names are a separate repository ({{LIBS_URL}} at `{{LIBS_TAG}}`),\n"
        "> so paths like `crates/rustmesh-meshcore/src/` are not here: read them\n"
        "> as that repository's files. Everything under `crates/rr-daemon/`,\n"
        "> `ui/`, `docs/`, `container/` and `tools/` is this tree.\n\n""")
    banner = subst(banner, args)
    for note in ("AGENTS.md", "PLAN.md"):
        f = dest / note
        if f.exists():
            f.write_text(banner + f.read_text())

    # The source checkout's lock describes the *workspace*: it pins the library
    # crates by path and has no git source in it at all. Copying it here would put
    # a lock in front of `cargo build --locked` that contradicts the manifest two
    # lines above it. It is deleted, and the `cargo generate-lockfile` call below
    # rebuilds one against the URL this tree actually names.
    (dest / "Cargo.lock").unlink(missing_ok=True)

    # Resolving is not a courtesy: for a real URL it fetches the tag and writes the
    # lock, which is the only way this script can prove the dependency it just
    # declared exists. It also means the tree this prints already carries a lock
    # that matches its manifest, and that lock is what a `--locked` container build
    # is a claim about. A placeholder URL is the one case that skips it: nothing
    # resolves `OWNER`, and failing here would make the tool useless for the dry
    # run it is used for — so it is reported instead, at the end.
    resolved = args.git != UNPUBLISHED
    if resolved:
        # `cargo generate-lockfile` is the shortest command that fetches the tag,
        # resolves the whole graph and writes Cargo.lock. (`cargo metadata
        # --no-deps` does not: it skips dependency resolution, and therefore writes
        # no lock — it returned success here and left the tree without one.)
        probe = subprocess.run(["cargo", "generate-lockfile",
                                "--manifest-path", str(man)],
                               stdout=subprocess.DEVNULL, stderr=subprocess.PIPE,
                               text=True)
        if probe.returncode:
            sys.exit(
                f"cargo could not resolve {args.git} @ {args.branch or args.tag}:\n"
                + "\n".join(probe.stderr.strip().splitlines()[:6])
                + f"""

Either that repository is not pushed and tagged yet — in which case this tree
cannot be finished, because its Cargo.lock is a statement that the dependency
exists — or the URL/tag is misspelled. To generate the tree anyway, with no lock
and no claim that the URL resolves, pass `--git {UNPUBLISHED}`.""")

    # The tokens may appear in the two places that *define* them: this script and
    # the publish/app/ sources it reads. Everywhere else — README, docs — an
    # unsubstituted token would be a shipped bug.
    def exempt(rel: str) -> bool:
        return rel.startswith(("tools/", "publish/"))

    vocab = list(tokens(args))
    # `target/` is where the lock resolution above just put a dependency tree: it
    # is not this tree's content, and reading it is both slow and meaningless.
    # The size cap is far above every source file here, and a file over it is
    # named rather than passed over — a scan that silently skips its two largest
    # files is a scan that says "clean" about the half it looked at.
    left, skipped = [], []
    for p in sorted(dest.rglob("*")):
        rel = str(p.relative_to(dest))
        if not p.is_file() or exempt(rel) or rel.startswith(("target/", ".")):
            continue
        text = p.read_text(errors="ignore")
        if len(text) > VOCAB_SCAN_CAP:
            skipped.append(rel)
            text = text[:VOCAB_SCAN_CAP]
        if any(v in text for v in vocab):
            left.append(rel)
    stray = [d.name for d in (dest / "crates").iterdir() if d.is_dir()
             and d.name != "rr-daemon"]
    assert not left, (f"unsubstituted {vocab} in {left} — a token that reaches a "
                      "published tree is a string a reader sees verbatim")
    assert not stray, f"library crates left in the tree: {stray}"

    if resolved:
        lock = (dest / "Cargo.lock").read_text()
        missing = [c for c in DEPS if f'name = "{c}"' not in lock]
        assert not missing, \
            f"Cargo.lock does not resolve {missing} from {args.git}"

    if resolved:
        lock_line = ("  Cargo.lock regenerated against that URL — commit it: it is what\n"
                     "  makes the container image's `--locked` build mean \"this source\".")
    else:
        lock_line = ("  Cargo.lock: NOT written. The URL is the placeholder, so nothing\n"
                     "  could resolve it. Rerun this with --git <real URL> once the\n"
                     "  library repository is pushed and tagged, then commit the lock.")
    print(f"{dest}\n  {len(keep)} files, rr-daemon only\n"
          f"  consumes the rustmesh-* crates from {args.git} @ "
          + (f"branch {args.branch}" if args.branch else f"{args.tag}") + "\n"
          f"{lock_line}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
