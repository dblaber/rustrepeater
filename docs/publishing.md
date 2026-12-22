# Publishing these two repositories

This codebase is developed as one workspace and published as two repositories.
That split exists for one reason: the reusable crates are **MIT OR Apache-2.0**
and the repeater that uses them is **GPL-3.0-or-later**, and a permissive crate
may not depend on a GPL one. A single repository with both would have a default
licence that is wrong for half its crates and a dependency graph that cannot be
described honestly. So:

| | What it holds | Licence |
|---|---|---|
| **`rustmesh`** — the library workspace | the eight `rustmesh-*` libraries, plus the `rustmesh-cli` (`rmesh`) and `rustmesh-spike` (`rspike`) packages, `LICENSE-MIT`, `LICENSE-APACHE`, `NOTICE.md` | MIT OR Apache-2.0 |
| **`rustrepeater`** — this repository | `crates/rr-daemon` (the `rustrepeater` binary), `ui/` (the dashboard), the docs, examples, container files and tools, `LICENSE` (GPL) and the two permissive texts | GPL-3.0-or-later |

This repository consumes the other as a **git dependency pinned to one tag**. It
does not vendor it, and it does not build it from a sibling checkout: the tag is
the whole interface, which is what makes `Cargo.lock` a statement about the
source of a published binary.

## The URLs, and which one is authoritative

`tools/puburl.py` holds them; nothing else defines a URL by hand.

* `https://gitlab.com/dblaber/rustmesh` — primary
* `https://github.com/dblaber/rustmesh` — read-only mirror
* `https://gitlab.com/dblaber/rustrepeater` — primary
* `https://github.com/dblaber/rustrepeater` — read-only mirror

GitLab is the primary because that is where the pipeline that gates a change
runs and where issues are answered. The GitHub copies are to receive pushes from
the primary's mirror job and are not a place to commit; nothing resolves a
dependency from them, because a mirror's freshness is a property of a job, not of
a person's intent. **As of 2026-12-14 both mirrors are configured and green**:
`main` is on GitHub in both repositories, `rustmesh`'s `v0.1.0` came with it, and
`.github/workflows/ci.yml` has run on that push in both and passed. That is still
not a reason to resolve a dependency from the mirror — a green check there is a
recent *job's* answer, and the job is the mirror's, not the primary's pipeline.
The credential is GitLab's own generated SSH key, held by GitHub as a write deploy
key, and what it took to get from a red row to a green one is in
[Mirroring GitLab → GitHub](#mirroring-gitlab--github).

## Generating a tree

Neither published tree is maintained by hand. Each is produced from a development
checkout of this code — the one tree that holds both halves — by a generator, so
a crate cannot drift between them:

```sh
python3 tools/make-libs-tree.py . /path/to/rustmesh         [--repository URL] [--tag TAG]
python3 tools/make-app-tree.py   . /path/to/rustrepeater    [--git URL] [--tag TAG]
```

Both default to the URLs in `tools/puburl.py`. Each refuses to write an output
that still contains one of the tokens it substitutes — `LIBS_URL`, `LIBS_TAG`,
`SELF_URL`, `SELF_MIRROR` and `APP_URL`, plus `APP_REGISTRY` and `REGISTRY_HOST`
in the application tree, each written in a source file inside a pair of braces —
which is the generator's own vocabulary, not any doubled brace: the
trees ship Rust and TSX where doubled braces are ordinary characters. The
application generator also refuses to leave a library crate in its tree.

Say plainly why this page does not spell those tokens out: most of a published
tree is copied **verbatim** rather than substituted, so a file that named a token
would be published holding the placeholder, and the scan that refuses that tree is
the reason a document about the scan names them indirectly. The application generator also **resolves** the
dependency it just declared: it deletes the development `Cargo.lock` (which pins
the libraries by path and has no git source at all) and runs cargo far enough to
write a lock against the URL in its own manifest, then asserts that lock names
that source. A tree generated against a URL that does not exist yet cannot
produce that lock, which is the first of several reasons the order below is not
optional.

## The order, and why it is forced

```text
1. development workspace: sh tools/ci.sh          green
2. make-libs-tree.py → commit → tag v0.1.0
3. push the tag to the primary; the mirror job picks it up
4. make-app-tree.py against that tag → Cargo.lock → commit → push
```

Step 4 cannot precede step 3: a `Cargo.lock` that names `file:///tmp/…` is a
broken repository, and a lock written by hand is not a lock. Step 2 cannot precede
step 1 because the same four checks are what CI runs.

Tag from a clean tree, and only move forwards: `rustrepeater`'s lock names one
tag, and a tag that changes under a release makes that statement false. That rule
was broken once, deliberately, in the first week of these repositories being
public — the moved section below is what it cost and what it taught, including the
step that a moved tag makes mandatory rather than optional.

## The first commit, and the history that does not go out

Both published trees start from a **single initial commit**. The development
history does not: it predates the licence split and contains hostnames, private
addresses and node identifiers from the bench this project was developed on. It
lives on the private origin, tagged `legacy-history-2026-12-14`, and it is not
pushed anywhere public.

That means the public remotes of these repositories must receive **exactly the
branches and tags that were built from the generated trees**:

```sh
git push origin main --tags          # never --mirror, never --all
```

A `--mirror` or `--all` push from a development checkout would publish every
ref it holds, including the legacy history, and `--mirror` on the public remote
would also delete anything that should exist there. The discipline is: generate →
`git init` (or a fresh clone) → one commit → push that.

The initial commit is built as an orphan, with `git commit-tree`:

```sh
git commit-tree "$(git rev-parse 'public-libs^{tree}')" -F initial-commit.txt
git branch -f main <that commit>
```

Do **not** build it by checking a tree out and amending: a checkout cannot
un-delete a file that the branch removed, so the amended commit silently carries
the library crates into the application repository. That happened once.

### When the first commit turns out to be wrong

The first published pair was wrong in three ways that only a real CI runner
finds — a job-level `name:` outside a `parallel:matrix`, `rustfmt` and `clippy`
absent from the `rust` image, and a library that panics where there is no USB
access — and `main` on gitlab.com is protected against force-pushing, which a
maintainer cannot lift for its own branch over SSH. So the corrections landed as
a **second commit** on `main` rather than a rewritten initial commit.

Two things follow from that choice, and both are worth knowing before you repeat
it:

- **A tag is not a branch.** `v0.1.0` moved to the corrected tree because tags
  are unprotected, so the release is the green tree while `main` carries the
  history of how it got there. The application repository pins the tag, so what
  it builds is the corrected tree either way — but a lock file pins the tag's
  *commit*, so moving a tag means **regenerating** the application tree against
  the moved tag before publishing it.
- **If a single-commit history is the requirement, say so before the first
  push.** The alternatives after the fact are Settings → Repository → Branch
  protection → *Allowed to force push*, or delete the project and recreate it
  empty. Both need the web UI; neither is available to a push.

### The recipe for a correction after the first push

A generated tree is a fresh `git init`, so it is never a descendant of what is
already published — pushing it to a branch that exists is a non-fast-forward, and
that is the refusal above. Build the correction on top of the published branch
instead:

```sh
git clone "$LIBS_URL" work && cd work       # the published history is the base
rsync -a --delete --exclude .git --exclude target/ \
     "$generated"/ .                        # replace content, keep history
git add -A
git diff --cached --stat | tail -1          # read this: it is the correction's size
git commit && git push "$LIBS_SSH_URL" main # a fast-forward: no force, no admin
```

**Push by an explicit SSH URL.** An anonymous read of a public repository is over
HTTPS, so a clone made that way has an HTTPS `origin`, and pushing to it asks for
a username this host does not have: `could not read Username for
'https://gitlab.com': No such device or address`. SSH authenticates without any
stored credential, and it is the same identity the initial push used.

Then, if the library half moved, move its tag and **regenerate** the application
tree before publishing that one, because its lock names the tag's commit:

```sh
git tag -f v0.1.0 && git push -f origin v0.1.0       # tags are not protected
python3 tools/make-app-tree.py . "$generated_app"    # lock now pins the moved tag
```

`git diff --cached --stat` before the commit is the check that makes this safe: it is
the whole difference between two generated trees, so it should read like the change
that was made and nothing else — a file that moved for no reason means the
generators were run with different arguments (the URL they were given is baked
into `Cargo.toml`, `Cargo.lock`, **both** Dockerfiles and the README). Run
`tools/scan-clean.sh` after it, as always.

**Expect `Cargo.lock` to move, and read it when it does.** The application
generator deletes the workspace lock and runs `cargo generate-lockfile`, because a
lock carried over from the development tree would pin the library crates by path.
A fresh resolve therefore also re-resolves crates.io, so a regenerated tree can
arrive with a normal dependency bump beside the intended change — one round moved
`tracing` from 0.1.44 to 0.1.45 with no source change at all. That is not a defect
and not a reason to hand-edit the lock back: `--locked` in the container build means
*this lock*, whatever it says, and a version nobody read is worse than a version
nobody bumped.

Before any push, scan the tree for everything that identifies **a machine rather
than the program**: a private key, an absolute home path, a hostname or a LAN
address this project is deployed at, a broker URL, a credential in
`NAME=value` form, a username that is a person's.

```sh
git grep -nI -e '[B]EGIN .*PRIVATE KEY' -e '[/]home/' -- .
```

Expect no hits at all from that one. Each pattern's first character is in
brackets, which makes the pattern match the string while this page does not
contain it, so a scan of a published tree needs no exception list for its own
documentation — and no literal copy of either pattern survives here either, so the
plainer spelling comes back clean too. Anything the scan does report is a machine
leaking into the program.

Those are the **classes**, and they are worth shipping: `tools/scan-clean.sh`
collects them (a key block or home path; a rendered local dependency URL; a
private-range address) into three checks that print one line each and exit nonzero
on a hit, so whatever publishes a tree runs them as one step rather than three.
What it does *not* contain is any specific host, because a committed list of one
person's hostnames announces exactly what should not be in the tree. Two things
about how it runs:

* It is a gate on **publication**, not a CI step. A tree generated for grading
  carries a local `file://` dependency URL in its manifest, `Dockerfile`, README
  and lock file, so it fails the second check by construction — and `tools/ci.sh`
  has to pass in exactly that tree to prove it builds. A check that is red on every
  tree the generator produces is a check that gets commented out.
* What CI does run is `tools/scan-clean.sh --self-test`, which needs no tree
  content: it plants each leak on its own and requires the matching check to be the
  only one that fires, then requires the two shipped files that *describe* these
  patterns (this page and the script's own fixtures) to pass them. That is the half
  that has actually broken, and the half that rots silently otherwise: a scan whose
  file list comes out empty prints `ok:` forever.

Credential-shaped lines are the exception, because they are also *documentation*:

```sh
git grep -nI -e '[p]assword *= *"' -e '[t]oken *= *"' -- .
```

Read those rather than counting them. `password = "…"` in an example is a key the
daemon redacts, and `admin_password = "fixture-password"` is a test that proves the
redaction; a committed Argon2 hash or a real broker password is not. This is the
one scan where "is this a secret?" needs a person, which is why the seeds in
`container/` — the ones `COPY`'d into the image, where a secret would ship to every
reader — are refused by `every_example_config_loads` rather than by eye.

Then grep for each of your own hostnames and addresses by name, because the class
patterns above will not catch a bare hostname. `meshdev` and `large4cats` are
expected hits and not secrets: firmware ships them as its default MQTT username
and password, so they are in the tree deliberately, like `DEFAULTPSK`.

A test or example that needs an address which is not loopback uses **RFC 5737
documentation space** (`192.0.2.0/24`, `198.51.100.0/24`, `203.0.113.0/24`). A
private-range literal is ambiguous: a `10.`-address may well be the range this
bench is deployed on, and a reader cannot tell a made-up fixture from a deployment
detail — a judgement no scan should ask for. Three peer-gate and bus-writer tests
carried such addresses until 2026-12-14, which is why the rule is written down
rather than left to taste.

### The same recipe, automated: `tools/sync-public.sh`

`tools/sync-public.sh` is the recipe above as one idempotent call, and it is how
the published pair is kept current with development `main`: generate each tree,
clone the published branch over it, `git add -A`, run `tools/scan-clean.sh` and
`tools/ci.sh` in the clone, commit, and push `main` over the SSH URL
`tools/puburl.py` spells. A tree whose generated content already matches what is
published is skipped, and a library tree that moved takes `v0.1.0` with it and
regenerates the application tree afterwards — the forced order above is the
script's order, not a preference. Nothing is pushed with `--mirror` or `--all`,
and `main` is never force-pushed.

A systemd user timer on the development host runs it every 30 minutes. The
script is a no-op when `main` has not moved since the last successful sync,
skips a dirty tree or a non-`main` branch rather than failing, refuses a `main`
behind `origin/main`, and keeps its run log and its lock in
`${XDG_STATE_HOME:-~/.local/state}/rr-public-sync/` — machine-local, never in
the tree. `--dry-run` shows what would be published without pushing; `--force`
re-syncs a `main` the last run already published. A version *bump* remains a
separate, deliberate act (see *Releasing*): the timer moves `v0.1.0` only to
follow the library tree, it never picks a new number.

**A moved tag is the one ref the GitHub mirror cannot carry on its own**, and
2026-12-19 is the email that proved it: the mirror is a push mirror with
*keep divergent refs* on (by design — it must never answer a non-fast-forward
with a force-push), so once `v0.1.0` existed on GitHub at an older commit, the
mirror's push of the moved tag was rejected there on every update, while the
branch itself mirrored fine. Two things keep this from recurring. The script
moves the tag **lightweight**, so primary and mirror can hold the exact same
ref — annotated tag objects created at different times never match, because
each carries its own timestamp. And after a move the script aligns the mirror's
tag ref through the GitHub API (`gh api -X PATCH …/git/refs/tags/<tag>`, after
waiting for the mirror to carry `main`, which takes seconds): best effort, so a
failed alignment is a loud note rather than a failed sync. The structural
alternative is one checkbox — the mirror row's *keep divergent refs*, off —
which lets the mirror force-update the tag itself; with it on, the API
alignment above is what stands in for it.

## Checking a generated tree before you push it

The generators substitute URLs into prose, and prose is where a wrong URL survives
a compile. Three commands, then three things to look at — the third of which is
the second check of `tools/scan-clean.sh`, spelled out here because reading its
output is a human act even though running it is not:

```sh
grep -rn "cargo install --git" README.md docs/            # both trees
grep -rn "raw/\|/blob/" README.md docs/                   # both trees
grep -rnE -e "[g]it\+file://" -e "[f]ile://$HOME" -e "[f]ile:///[h]ome/" \
        -e "[f]ile://[^\" ']*\.git" . \
     --exclude-dir=target --exclude-dir=.git              # the application tree
```

* every `cargo install --git …` line names a **package** (`rustmesh-cli`), not only
  `--bin rmesh`: the repository holds two packages with binaries and cargo refuses
  to guess.
* every link into the other repository uses GitLab's form — `/-/raw/<tag>/<path>`,
  `/-/blob/<tag>/<path>`. `/raw/…` and `/blob/…` are GitHub's, and on GitLab they
  are a 404.
* **no rendered local path anywhere** — the four patterns above are cargo's own
  `git+` prefix on a `file://` source, a `file://` URL under your home directory
  (`$HOME`, plus the same range with its first character bracketed, so a check run
  by another account still sees it), and a `file://` URL naming a bare repository.
  One of those means the tree was generated with the local path used to grade it,
  which resolves on one machine and on nobody else's, and it reaches
  `Cargo.toml`, **both** Dockerfiles' build args, the README's install lines *and*
  `Cargo.lock`. This is deliberately not `grep -rn "file://"`: the scheme alone
  also matches this page and `tools/make-app-tree.py`, which name it as the thing
  to look out for, and `file:///tmp/…` appears here as the example of what to look
  for. A check that reports its own documentation as a defect gets switched off.
  Hence the bracketed first character, which matches the string without containing
  it. The markers above can only come from a substitution.

## CI

Both hosts run one script: `tools/ci.sh` (`cargo fmt --check` · the leak scan's
`--self-test` · `clippy -D warnings` · `test --workspace` · `doc` with
`RUSTDOCFLAGS=-D warnings`, and the dashboard first when `ui/` is present, because
`build.rs` embeds `ui/dist` and the bundle tests skip when it is absent).
`.gitlab-ci.yml` runs it on the primary; `.github/workflows/ci.yml` runs the same
script on the mirror, plus the container build, which is graded there because that
is where a Docker runner exists. **Both have now run**: the first push the mirror
made triggered the workflow on each repository and both passed — `fmt · clippy ·
test · doc` in both, and in this repository the `container build` job as well, on a
clone of the published tree with no local checkout of anything. Keeping the list in
one file is the point: two pipelines written out twice drift, and a step that
passes on one host while it has been deleted on the other is a claim about a check
nobody runs.

`tools/ci.sh` is what the development workspace runs too, so CI is not a third
definition of "green".

**The mirror's container job also publishes the image — on a push, and only a push.**
It builds the image and smoke-checks it (`rustrepeater --help` and `rmesh --help`)
on every run, and then — only on a push to `main`, to a synced feature branch,
or to a `v*` tag — pushes that image to GitHub Container Registry,
`ghcr.io/dblaber/rustrepeater`. The container
work is now **three architectures and a manifest**, in four jobs: a `plan` job, an
`image` matrix, and an `image-manifest` job.

The `plan` job decides **once** what the ref publishes, and that decision is the
single source of truth the other jobs read — a rule cannot be true in one job and
stale in another. The tag table is the release contract:

| pushed ref | image tag(s) | what it means |
| --- | --- | --- |
| `main` | `master` | the rolling development build — moves with every push, never a release |
| a synced feature branch | `dev-<branch>` | a tree `tools/sync-branch.sh` made public — see *Feature branches in public* |
| strict-semver `vX.Y.Z` | `vX.Y.Z` **and `latest`** | the release: the immutable tag, and `latest` — the tag deployed boxes pull — moves onto it |
| pre-release `vX.Y.Z-rc1` | `vX.Y.Z-rc1` only | publishes its own tag; `latest` stays where the last release put it |
| a pull request / a dispatch run | nothing | a build never ships a tag nobody pushed |

`latest` is populated by **released versions only** — that split is the point: a
box that pulls `latest` gets a release, a box that pulls `master` gets whatever
`main` built last. The empty output is what gates every push step and the whole
manifest job.

The `image` matrix builds each architecture on its own runner and pushes a
per-architecture tag (`<tag>-amd64`, `<tag>-arm64`, `<tag>-riscv64`) when the plan
publishes: amd64 natively on `ubuntu-latest`, arm64 natively on `ubuntu-24.04-arm`
(a free arm64 runner for public repos — no emulation, the runner *is* arm64), and
riscv64 cross-compiled on `ubuntu-latest` through `Dockerfile.riscv64`, whose builder
stages run natively and whose runtime stage is COPY-only, so the *build* needs no
emulation either — qemu is registered only for the riscv64 smoke run, which actually
executes a riscv64 binary. Building each architecture natively or cross and merging
afterwards is what keeps this fast and emulation-free; a single `buildx --platform`
build would run every `RUN` step under qemu, minutes slower, and would need qemu for
amd64 and arm64 as well. The `image-manifest` job then runs
`docker buildx imagetools create` to merge the three per-arch tags into the single
`<tag>` a reader pulls, and reads the manifest back, failing if any of
`linux/amd64`, `linux/arm64`, `linux/riscv64` is missing — which catches a per-arch
push that never landed. `imagetools create` is a registry metadata operation, so it
runs no image and needs no qemu. The image is the only artifact either tree
publishes — the library repository ships no application binary and has no job that
builds or pushes one. The publish is scoped to the jobs that push: the workflow holds
a read-only default (`permissions: contents: read`), and only the `image` and
`image-manifest` jobs carry `packages: write`, with the built-in `GITHUB_TOKEN` — no
stored credential is needed for it, and no secret that does not exist is named. The
registry path is written once, in `tools/puburl.py`, and the workflow takes it from
there; a hand-written image name in the YAML would be a second spelling of the same
value.

The publish has now **run once** (2026-12-18), and its one failure is instructive:
all three `image` jobs built and pushed, the `GITHUB_TOKEN` authenticated, and the
manifest merge ran — but the merged `latest` held two `linux/amd64` entries and no
`linux/riscv64`, so the job's own verify step failed. The cause was the docker
driver's attestation index attributing the cross-built riscv64 image to the build
host's platform; the fix is `--provenance=false` on the build step (see *Multi-arch
container image* in `docs/TODO.md` and *CI: three builds, one manifest* in
`docs/containerization.md`). What that run proved: the arm64 and riscv64 jobs build
and push on the mirror, and the registry accepts the package. What the next run must
prove: the merged manifest lists all three platforms, and `docker pull` resolves per
architecture from outside the repository. A green job says the push was attempted, not
that the image is there — the verify step is the check that it is.

**The toolchain is pinned, and the components are installed by the job.** Both
definitions name one patch release (currently 1.99.1 — the version the checkout
is graded with) rather than "latest stable", because `cargo fmt --all --check`
and clippy with `-D warnings` grade the tree with whatever rustfmt and clippy
happen to be present: an unpinned tag can redden a tree that has not changed, on
the day upstream ships. And the official `rust` image did **not** carry them —
the first push failed with `'rustfmt' is not installed for the toolchain
'1.100.1'`, at 1.99.1 too — so `rustup component add clippy rustfmt` is part of
the library job, and the daemon job's `rustup-init` line passes
`--default-toolchain` (`--toolchain` is `rustup toolchain install`'s flag, and
rustup-init answers "unexpected argument"). `tools/ci.sh` prints rustc, cargo,
rustfmt and clippy as its first step for the same reason: a failure that is not
about this tree reads exactly like one that is.

**Reading a failed run without a token.** The API's `/jobs/:id/trace` answers 401
anonymously, but on a public project the artifact does not:

```sh
curl -sL "https://gitlab.com/<owner>/<repo>/-/jobs/<id>/artifacts/download?file_type=trace"
```

Job and pipeline *metadata* is public too (`/api/v4/projects/:id/pipelines/:iid/jobs`,
which also carries `failure_reason`). Artifact downloads are rate-limited per IP,
so ask once and cache the file: a second request within a minute or two answers
404 or `Rate limit exceeded`, which reads like the artifact having disappeared.

**A failed pipeline with no jobs is a refused configuration, not a test failure.**
The first published run was red with nothing to read, and the reason was a
job-level `name:` key outside a `parallel:matrix`, which GitLab refuses outright.
Check the job count before reading the log; if it is zero, the problem is the YAML
itself (`CI LINT` on the primary shows the parsed pipeline, and `gitlab-runner
exec` reproduces a job locally).

**A runner has no radio, and that is a supported answer, not a skipped check.**
Four tests touch USB — two enumerate adapters and one opens what it found in
`rustmesh-ch341`, one drives `rustmesh-radio`'s `discover()` — and a shared runner
has none, so they must say so out loud rather than fail or vanish. They also must
not *crash*: `rusb::devices()` panics when libusb cannot initialise its global
context, and libusb caches that failure in a `Once`, so one panic makes
every later enumeration in the process a poisoned-lock panic too. The library now
answers `Error::Unavailable` with the remedy in its message where it used to
panic, and all four skip on that variant alone — in `rustmesh-radio` by matching
the typed cause that `discover()` attaches, not a string. Matching on anything
broader ("the host is a container") would let a real USB bug hide as a skip;
matching on a printed line would let it hide as a passing test that ran nothing.
The rule is that a check which cannot run here prints *why* it did not run.

## Creating the two target repositories

Both projects have to be **empty**. Not "empty apart from a README": these trees
ship exactly one commit and no merge, so any existing commit on the default branch
makes the push a non-fast-forward, and the default branch protection refuses the
force-push that would answer it. (A project may of course gain commits later — see
*When the first commit turns out to be wrong*. The point here is narrower: a target
created *with* an initializer commit cannot be replaced by the generated tree at
all without lifting that protection.)

That is easy to trip over because a hosting provider will create the commit for
you. GitLab does it twice over: ticking *Initialize repository with a README*
creates one, and accepting the *Set up CI/CD* or Secure suggestions afterwards
adds another one or two on top. Create the project with nothing ticked and decline
the post-creation suggestions. Both trees already ship their own CI — a
`.gitlab-ci.yml` for the primary and `.github/workflows/ci.yml` for the mirror,
each a thin caller of `tools/ci.sh` — so a template's version would be a second,
different definition of green in a tree whose contents are meant to be exactly
what its generator wrote.

If a project already has commits, delete it and create it again. Deleting the
branch is not available while it is the default branch, and rebasing a one-commit
tree onto somebody's initializer commit would publish a history that is not the
one described here.

The deletion is two clicks, and one click is not enough: **Actions → Delete** puts
the project in a *pending deletion* state (30 days on the public host) and a
pending project still holds its path, so the name cannot be reused yet.
**Actions → Delete permanently** finishes it, and then the name is free. If that
second action is not offered, rename the repository instead — Settings → General →
Advanced → **Change path** — which releases the path immediately and leaves the
unwanted project under a name you can delete later.

Push over whichever protocol the host has a credential for. The tree's own content
always says **HTTPS** — that is the URL a reader clones and the one `cargo` fetches
the dependency with, without a credential — while the push can go over SSH, which
authenticates the person instead of putting a token in a URL or a process's
arguments. The two are not interchangeable and are not meant to be: only the push
changes.

## The two credentials, because they are not the same one

Pushing to the primary and mirroring out of it are two authorizations, and
confusing them produces either a `403` on the push or a mirror whose only symptom
is a red row with nothing to read:

| What it authorizes | Where it is used | Form |
|---|---|---|
| `git push` of these two repositories | GitLab, over SSH or HTTPS | an SSH key, or a project or personal access token with `write_repository` |
| GitLab's mirror push | GitHub, as the mirror's stored credential | GitLab's own **SSH public key** for the mirror, added to GitHub as a deploy key with write access — or a classic PAT with `repo` **and** `workflow` |

The mirror's two forms are not equal. The SSH key is generated by GitLab, is
scoped to one repository, and puts no secret of yours in GitLab's settings; a PAT
is a credential you created, it expires, and the mirror stops quietly when it
does. The PAT's `workflow` scope is the one people get wrong, because GitHub
refuses a push that touches `.github/workflows/` without it and the only visible
symptom is GitLab's error row — which is the subject of the next section.

## Mirroring GitLab → GitHub

GitLab does this natively, and a **push** mirror is available on the free tier
(it is *pull* mirroring that needs a paid plan). One mirror per repository:

1. **Settings → Repository → Mirroring repositories → Add new.**
2. **Git repository URL** — for SSH it must be `ssh://git@github.com/<user>/<repo>.git`.
   The SCP-style `git@github.com:<user>/<repo>.git` that every other Git tool
   accepts is **not** a supported form here.
3. **Mirror direction** → push.
4. **Authentication method** → **SSH public key**, username `git`. GitLab
   generates a keypair for the mirror and shows its public key; add that key to
   the GitHub repository under **Settings → Deploy keys → Add deploy key**, with
   *Allow write access* ticked. This is the route that keeps a secret out of
   GitLab entirely: the key is a write credential for one repository, and the
   private half never leaves GitLab.
   A **password or token over HTTPS** also works, and then the scope question
   comes back: a classic token needs `repo` **and** `workflow`, because these
   trees ship `.github/workflows/ci.yml` deliberately, and GitHub rejects a push
   that touches a workflow file without that scope. The rejection is GitHub's; the
   mirror's only symptom is the error row GitLab shows. A token also expires,
   and the mirror stops quietly when it does.
5. **Keep divergent refs** on. A mirror must not be able to answer a
   non-fast-forward with a force-push.
6. **Mirror only protected branches**. Naming branches by regular expression
   (**Mirror specific branches**) is a paid feature; on the free tier the
   protected-branch checkbox is the filter, and `main` is protected by default.
7. **Host keys** — press **Detect host keys** and keep all three. Over SSH, `ssh`
   refuses a host it has no key for, whatever the deploy key says, and the field is
   on the create form only: skipping it means deleting the row and starting again.
8. **Mirror repository**, then read the row's **Copy SSH public key** and register
   *that* key on GitHub — it is the row's own key, not one an earlier row showed.
   Then **Update now** to test it; GitLab.com will not honour another manual update
   for five minutes, so if the first one is red, read the row before trying again.

The mirror row under the same settings page carries the last update's status and
error. That row, not the GitHub repository, is where a stale mirror is explained.

There is no free way to script any of this: GitLab's mirroring endpoints are a
paid-tier API, so on the free tier the settings page is the only way in, and the
values above are worth writing down for exactly that reason.

Mirroring is one-directional. A pull request opened on the GitHub mirror is a
conversation in a place that will be overwritten: close it and ask for a merge
request on the primary.

### What configuring the mirror measured (2026-12-14)

Both repositories are mirrored now, with the form values above: URL
`ssh://git@github.com/<owner>/<repo>.git`, direction push, authentication method
`ssh_public_key`, username `git`, *keep divergent refs* and *mirror only protected
branches* on, and the three `github.com` host keys from **Detect host keys**.
Getting there cost two failures that were not the deploy key's fault, and both are
worth knowing before the first red row.

**1. Host keys are a creation-time input.** The first `rustmesh` row was created
without them, and **Update now** answered, on hover over the row's badge:

```text
13:get remote references: create git ls-remote: exit status 128, stderr:
"Host key verification failed.
fatal: Could not read from remote repository.
```

Re-submitting the same form *with* the detected host keys did not clear it: the
update path does not re-read that field, because it only exists on the create form.
GitLab's own troubleshooting page for this error says the same — delete the mirror
and create it again. That is the fix, and the field is not optional hardening: over
SSH, `ssh` refuses a host it has no key for no matter what the deploy key says.

**2. The SSH public key belongs to the mirror row, not the project.** Re-creating
the row produced a **different** public key from the one the first row had shown
and that had already been added to GitHub as a deploy key — confirmed by comparing
`gh api repos/<owner>/<repo>/keys` against the row's *Copy SSH public key* button.
And this failure does not announce itself: the row sat on a spinning **Updating**
for over an hour, with *Last update attempt* set and *Last successful update* still
**Never**, refusing another update the whole time. A stale deploy key here looks
like a hung job, not like an authentication refusal, so read the key off the row
rather than reusing one registered for an earlier row.

**3. In the right order it takes seconds.** Create the row with the host keys, read
its key from the row, register that key on GitHub (`gh api
repos/<owner>/<repo>/keys -X POST -f title=gitlab-push-mirror -F read_only=false
-f key="…"`, which answers `"read_only": false, "enabled": true`), delete the stale
key — a repository carrying a key nobody uses is a diagnostic trap — then press
**Update now**. The successful update finished in under a minute and filled in both
*Last update attempt* and *Last successful update*.

Two details about what arrives:

* **Tags come over**, even with *mirror only protected branches* ticked: that
  option filters branches, not tags. `rustmesh`'s `v0.1.0` is on the mirror, and
  every release tag `tools/release.sh` cuts arrives the same way — the mirrored
  tag push is what fires the container jobs.
* **GitHub's workflow fires on the mirrored push.** Both repositories ran `ci` on
  the commit the mirror delivered and both passed. That is the point of shipping the
  file, and it is a reason to keep the two pipelines one script: a failure now
  appears on a host where nobody is watching the run.

## Releasing

A release is one command, run by the operator, from a synced `main`:

```sh
tools/sync-public.sh     # keep the pair current (the 30-minute timer usually has)
tools/release.sh 0.2.0   # prints its plan, then asks for certification
```

`tools/release.sh X.Y.Z` is the whole mechanism, and the certification prompt is
the gate: **nothing is tagged until a person says yes**, because tags are
immutable, `latest` is what deployed boxes pull, and a release is a statement to
strangers. `--dry-run` prints the plan and the diff a release commit would carry
and writes nothing; `--yes` certifies without the prompt — passing it *is* the
certification. One run does, in order:

1. **the version** — `[workspace.package] version` must say `X.Y.Z`; if it does
   not, the script bumps `Cargo.toml`, `ui/package.json`, its lockfile and
   `Cargo.lock`, then commits and pushes;
2. **publishes `main`** through `tools/sync-public.sh` — the same gates, the
   same generated trees, under the same lock, so a timer sync cannot slip a
   commit between this script's clone and its push;
3. **cuts the library tag** — an *immutable* lightweight `vX.Y.Z` on the library
   repository's published head, after a shallow clone proves that head's tree
   declares the version. A tag that already exists must already point at that
   head (the re-run case); one that points anywhere else is a refusal, because a
   frozen tag never moves;
4. **pushes a gated release commit** on the application repository — the tree
   regenerated with `--tag vX.Y.Z`, so `Cargo.toml`, both Dockerfiles'
   `ARG LIBS_TAG` and the regenerated `Cargo.lock` all name the tag — through
   `scan-clean` + `ci.sh`, then **tags it**. That tag push is what makes the
   mirror's container jobs publish `ghcr.io/dblaber/rustrepeater:vX.Y.Z` *and
   move `latest` onto it*;
5. **creates the GitHub release page** on the mirror (best effort — a failure
   is a loud note, not a failed release). The page's text is the committed
   `docs/releases/vX.Y.Z.md` — the release's own notes, written for a reader
   (what it is, what changed, how to install it), not for the mechanism. The
   **primary's own page** is created separately, by the tag job in the
   published `.gitlab-ci.yml` (`glab`, authenticated with `CI_JOB_TOKEN`,
   `description:` read from that same notes file), which is why `release.sh`
   now **refuses** a version with no `docs/releases/vX.Y.Z.md`. Between them,
   a certified tag fills both hosts, and the page names the library tag the
   source of the image: GPL-3.0's §6 means a distributed container image
   carries the obligation to keep its source reachable and named;
6. **points the docs at it** — `puburl.py`'s `LIBS_RELEASE_TAG` moves, so the
   next sync's README install lines name the new release.

A failed gate stops that tree's push and leaves the other alone. Every step
reads what the remote already says before writing, so a re-run after a partial
failure resumes where it stopped instead of duplicating — and the script refuses
outright when a *newer* release exists, because `latest` never moves backwards.
Verify the result from the registry rather than the workflow run: a green job
says the push was attempted, not that the image is there.

### The tag vocabulary

Three kinds of ref, and the difference is the design:

| ref | kind | moved by |
| --- | --- | --- |
| `dev` (library repository) | floating | `tools/sync-public.sh`, on every library-tree change — the pin the application `main` tracks |
| `vX.Y.Z` (both repositories) | immutable | `tools/release.sh`, once, on certification — never again |
| `latest` (registry) | moves with releases | the mirror's container jobs, on a strict-semver tag push |

`v0.1.0` was the floating pin before the release mechanism existed; it was
frozen where it stood so the name could mean a release, and the floating role
moved to `dev`. A pre-release tag (`v1.2.3-rc1`) is cut by hand and publishes
its own registry tag without moving `latest` — the workflow's semver check is
what decides that, not this script.

Crates.io is a separate decision from a git tag: nothing here is published there
yet, and the `rustmesh-*` names are reserved for that case. `Cargo.lock` is
committed in both trees because both ship binaries.

**The proof a release exists is the command a stranger runs**, not the tag page.
Both halves have to resolve with no credential at all:

```sh
cargo install --git https://gitlab.com/<owner>/rustmesh --tag v<version> \
  --bin rmesh rustmesh-cli     # exactly what the Dockerfile does
cargo build --locked           # in this tree: resolves the eight libraries
```

`rustmesh` is a dependency of the daemon over HTTPS, so the project's visibility
is part of the release: a tag readable only by its owner is a broken release that
still shows a green pipeline, because the pipeline runs with the owner's token.
`--locked` is what makes the second command grade the commit the lock names rather
than whatever the tag points at today — which is also what makes the release
page's source statement checkable.

## Feature branches in public

A feature branch can be published on purpose, so CI builds it and an image
lands on a `dev-<branch>` tag — one command, and it publishes a *generated*
tree like everything else:

```sh
tools/sync-branch.sh gap-retry          # publish the branch
tools/sync-branch.sh --prune gap-retry  # delete it again when the merge is done
```

The published repositories never hold raw development branches — that
discipline is why the generators exist — so `tools/sync-branch.sh BRANCH`
generates both trees from `origin/BRANCH` (a git worktree of it: the working
tree never changes branches), gates each clone exactly as `sync-public.sh`
gates main, and pushes them as branches of the same name. The library side
goes first, because the application tree pins the library **branch**:
`make-app-tree.py --branch BRANCH` writes `branch = "…"` into
`[workspace.dependencies]`, both Dockerfiles' `ARG LIBS_BRANCH` (which
`tools/build-bins.sh` turns into `cargo install --git … --branch …` for
`rmesh`), and a `Cargo.lock` that resolves the branch — so a branch that
changes library code builds against *its own* library state, not against the
floating `dev` pin.

What a branch build is **not**: `latest` and `master` are untouched by it, no
tag is created, and nothing about a release moves. The image tag is the branch
name lowercased with every character an image tag disallows folded to `-`
(`integration/reliability` → `dev-integration-reliability`), chosen by the
workflow's `plan` job — the one place that decides what a ref publishes.

**The mirror rows must mirror branches for the GitHub side to run.** The
shipped setting is *only mirror protected branches*, which filters branches:
a branch push then stops at gitlab.com, its GitLab pipeline runs, and no image
exists — that is a setting, not a failure, and `sync-branch.sh` says so at the
end of every run. To turn the image side on: on **both** mirror rows
(Settings → Repository → *Mirroring repositories*), untick *only mirror
protected branches* and save. Web UI only — the mirrors API is Premium — and
the change applies to the row, not to any one branch.

**Cleanup is real work, not a footnote.** `--prune BRANCH` deletes the public
branches from both primaries and best-effort repeats the deletion on GitHub
through `gh` (a push mirror does not reliably carry branch deletions), but an
already-published `dev-<branch>` image tag stays in the registry until it is
pruned from the ghcr packages page. A stale branch is a stale image tag plus a
public branch that answers to nothing; prune both when the merge lands.

**What is proven and what is not** (the honesty rule): the generator's branch
mode is exercised offline — a tree generated against a placeholder URL with
its manifest, both Dockerfiles and the install lines inspected, and the
workflow's `plan` job checked by hand against five ref shapes; and
`tools/sync-branch.sh` itself was rehearsed end to end in `--dry-run`
against a temporary branch — the worktree, the generation, the clone, the
diff it would push, and the library-side-first skip all behaved (2026-12-21).
What that rehearsal could not prove, because it pushes nothing: the real
pushes, and the application tree's `Cargo.lock` resolving the library
branch — which by construction needs the branch to exist on the published
side first. The first real branch push has not happened yet: the GitLab side
of it runs the same `tools/ci.sh` main does, but the GitHub side — the
mirrored branch, the `dev-<branch>` image — waits on the mirror-row click
above. Until a branch has been synced for real, no image claim for it is
made anywhere.

## What the first publication measured (2026-12-14)

Both repositories exist, are public, and are green on `main`. The checks that
decided it, and what each one answered:

| Check | Answer |
| --- | --- |
| `cargo install --git …/rustmesh --tag v0.1.0 --bin rmesh rustmesh-cli` from a clean host | **exit 0, no credential.** The tag is anonymously readable, which is the only proof that the release exists for anyone else |
| `tools/ci.sh` in each published tree | green in both: the dashboard build, `fmt`, `clippy --all-targets -D warnings`, the workspace tests, `doc` twice |
| the first pipeline pair | **red**, and only a runner could say so — the dev tree's `tools/ci.sh` had been green throughout. Two CI-config defects and one `rusb` panic on a host with no USB; see *rusb enumeration* in `docs/containerization.md` and the CI section above |
| `docker build .` in a clone of the published application tree | completed, and the image's `/usr/local/bin` holds `rustrepeater` **and** `rmesh`. That is the `cargo install --git … --tag …` branch of `tools/build-bins.sh`, which a development workspace never takes |
| `tools/scan-clean.sh` in each published tree | clean, after its self-test had been verified to fail on planted leaks |

Three of the published files described a container's behaviour wrongly, and the
build above is what caught it: a `[web] admin_password_env` naming a variable that
is absent from the environment disables the **web listener**, it does not stop the
run, and the healthcheck cannot see the difference. `docs/containerization.md`
carries the measurement.

**What is still not proven by any of this**: the `arm64` and `riscv64` image builds
in CI (the workflow now configures all three architectures — amd64 natively, arm64
on a native arm64 runner, riscv64 cross-compiled — but the workflow has not been
re-pushed since it was restructured, so none of the three has run on the mirror yet;
only the amd64 build ran on the first mirrored push, and the riscv64 build was
verified on the dev host), `[mqtt]` publishing from a container, and — added in this
change — the image push itself: the registry half of the container job (login,
push, and the multi-arch manifest merge) has never run, and its first run is the
proof.
