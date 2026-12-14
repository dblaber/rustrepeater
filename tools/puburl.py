#!/usr/bin/env python3
"""The published URLs, in the one place they are written down.

Both generators import this, because the same URL appears in a generated
`Cargo.toml`, in a README's install lines, in the application's
`[workspace.dependencies]`, and in the Dockerfile's build args — and four places
that must agree are four places that drift.

**GitLab is the primary.** It is what `Cargo.toml`'s `repository` names, what the
READMEs tell a reader to clone, and what the application tree resolves its
`rustmesh-*` git dependency from. GitHub is a read-only mirror, so it is never
named as a source a build resolves from: a build that happens to work from the
mirror is a build that silently depends on how recently something was pushed.

Mirroring is configured on GitLab (Settings → Repository → *Mirror a repository*),
pushing `main` and the tags to GitHub. It is never done from a development
checkout of this code: see `docs/publishing.md` in the application repository.
"""

GITLAB_GROUP = "dblaber"
GITHUB_USER = "dblaber"

#: The library workspace (repo A), and the tag the application pins it to.
LIBS_URL = f"https://gitlab.com/{GITLAB_GROUP}/rustmesh"
LIBS_MIRROR = f"https://github.com/{GITHUB_USER}/rustmesh"
LIBS_TAG = "v0.1.0"

#: The application tree (repo B).
APP_URL = f"https://gitlab.com/{GITLAB_GROUP}/rustrepeater"
APP_MIRROR = f"https://github.com/{GITHUB_USER}/rustrepeater"

#: What `--git`/`--repository` hold when no publication URL has been decided.
#: Nothing resolves it, so a generator run that still holds it cannot produce a
#: lock or claim a `repository` field — which is the point.
UNPUBLISHED = "https://gitlab.com/OWNER/rustmesh"
