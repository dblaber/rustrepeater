#!/usr/bin/env python3
"""The published URLs, in the one place they are written down.

Both generators import this, because the same URL appears in a generated
`Cargo.toml`, in a README's install lines, in the application's
`[workspace.dependencies]`, in the Dockerfile's build args, and — in the
application workflow — in the image reference — and four-plus places that must
agree are four-plus places that drift.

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

#: Where the application image is published: GitHub Container Registry, under
#: the mirror's own namespace. The one image either tree builds — the library
#: tree ships no application binary, so it has no image job and no registry.
#: GitHub, not GitLab: the container job only runs on the mirror (the GitLab
#: primary has no Docker executor), so pushing to a registry it cannot reach
#: would be a step that never runs. The registry's *host* is written beside this
#: so the workflow's login step takes one source of truth for it, not two
#: spellings that can drift.
REGISTRY_HOST = "ghcr.io"
APP_REGISTRY = f"{REGISTRY_HOST}/{GITHUB_USER}/rustrepeater"

#: What `--git`/`--repository` hold when no publication URL has been decided.
#: Nothing resolves it, so a generator run that still holds it cannot produce a
#: lock or claim a `repository` field — which is the point.
UNPUBLISHED = "https://gitlab.com/OWNER/rustmesh"


def ssh_for(url: str) -> str:
    """The same repository as an SSH remote, for pushing.

    A published tree always names its repository in **HTTPS**, because that is the
    link a reader clicks and the URL `cargo` fetches with no credential. A push is
    a different act, by a person who has a key, and SSH says who they are without
    a token in a process's arguments or a URL. So this is not a choice between two
    equivalent spellings: the trees keep HTTPS and only the pusher uses this.

    Returns the input unchanged when it is not an `http(s)` URL, so a harness
    pointing at a local `file://` or an odd host cannot be silently rewritten.
    """
    scheme, sep, rest = url.partition("://")
    if not sep or scheme not in ("http", "https"):
        return url
    host, slash, path = rest.partition("/")
    if not slash or not path:
        return url
    return f"git@{host}:{path}"


#: Where the pusher sends each tree. Same repositories as above, by a protocol
#: that authenticates the person rather than carrying a secret in argv.
LIBS_PUSH = ssh_for(LIBS_URL) + ".git"
APP_PUSH = ssh_for(APP_URL) + ".git"
