# Publishing

GitLab is the golden source. Both repositories are real working checkouts,
edited and pushed directly — there is no generator, no dev workspace above
them, and no script that rewrites one tree from another.

| Repo | Holds | Checkout |
|---|---|---|
| `gitlab.com/corruptedstack/rustmesh` | The ten permissive crates (`rustmesh-*`, MIT OR Apache-2.0) | `~/Projects/rustmesh` |
| `gitlab.com/corruptedstack/rustrepeater` | The daemon, dashboard, docs and container files (GPL-3.0-or-later) | `~/Projects/rustrepeater-gitlab` |

GitHub (`github.com/dblaber/rustmesh`, `github.com/dblaber/rustrepeater`) is a
read-only push mirror of GitLab. Never push to GitHub directly; the mirror
carries branches and tags on its own schedule. The GitHub Actions workflows
run from the mirrored trees.

## Day-to-day work

Work on a branch of the repo that owns the change — library crates in
`rustmesh`, daemon/dashboard in `rustrepeater` — and open a merge request on
gitlab.com. CI grades every branch push with `sh tools/ci.sh` (dashboard,
`fmt --check`, clippy `--all-targets -D warnings`, `test --workspace`, `doc`
with and without default features). A library change lands in `rustmesh`
first; the daemon's `Cargo.toml` pins `branch = "main"` between releases, so
a merged library change is picked up by the daemon's next build without any
re-pin.

Never force-push `main` (protected on gitlab.com), never `--mirror` or
`--all` to any remote.

## Releasing

A release is cut by hand on GitLab, under the operator's certification.
Version bumps are minor for a feature, patch for a fix; `release.sh` no
longer exists.

1. **Library first.** In `~/Projects/rustmesh`: bump `[workspace.package]
   version` in the root `Cargo.toml` (every crate inherits it), regenerate
   the lock, commit, push `main`, tag the commit `vX.Y.Z` (lightweight —
   annotated tag objects never match across mirrors), push the tag.
2. **Then the daemon.** In `~/Projects/rustrepeater-gitlab`: bump
   `[workspace.package] version` and `ui/package.json` (+ `ui/package-lock.json`),
   re-pin the eight `rustmesh-*` dependencies from `branch = "main"` to
   `tag = "vX.Y.Z"` in `Cargo.toml` and both Dockerfiles
   (`ARG LIBS_TAG=vX.Y.Z`, `ARG LIBS_BRANCH=`), regenerate `Cargo.lock`,
   write `docs/releases/vX.Y.Z.md`, commit, push `main`, tag `vX.Y.Z`,
   push the tag. The README deliberately does not duplicate the library tag; it
   points to `Cargo.toml` and the versioned release notes instead.
3. **Release pages.** The GitLab tag pipeline creates the GitLab release
   page from `docs/releases/$CI_COMMIT_TAG.md` (`gitlab-release` job; strict
   `^v[0-9]+\.[0-9]+\.[0-9]+$` rule, so only release tags make one). Once the
   GitHub mirror carries the tag, create the GitHub page from the same file:

   ```sh
   gh api repos/dblaber/rustrepeater/releases --method POST \
     -f tag_name=vX.Y.Z -f name="vX.Y.Z — …" -f body="$(cat docs/releases/vX.Y.Z.md)"
   ```

4. **Images.** CI publishes `ghcr.io/dblaber/rustrepeater`: `main` →
   `:master`, a strict-semver tag → `:vX.Y.Z` and `:latest`. `:latest` is a
   release tag and nothing else populates it.

The `dev` floating tag is retired with the generators; `main` is the pin
between releases. A tag is immutable once pushed — a mistake is a new patch
release, never a moved tag.