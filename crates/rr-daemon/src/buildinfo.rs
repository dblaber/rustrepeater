//! Which binary this is — the facts a page, the CLI and a support conversation
//! all ask with different words: "what version are you running?"
//!
//! - [`VERSION`] is the package version every `Cargo.toml` declares.
//! - [`commit()`] is the short hash of the commit this tree was at when
//!   `build.rs` ran; [`commit_full()`] is the full recorded hash when the build
//!   knew one. Each is `None` when the build recorded none — a container build
//!   whose context has no `.git` and was given no commit args, or an export
//!   that is not a repository. `None` is **unknown, never "none"**: it says the
//!   binary cannot answer, not that there is no commit.
//! - [`tag()`] is the release tag, and only when the built commit is *tagged*
//!   (`git describe --tags --exact-match`): a build of an untagged commit
//!   answers `None` here whatever [`VERSION`] says, because a package version
//!   is a declaration and a tag is a release someone cut.
//! - [`built_epoch()`] is the Unix time `build.rs` ran, the build's own clock.
//! - [`libs()`] is the *library* stamp: the rustmesh family's version, source,
//!   tag and commit. A published tree reads it from the `Cargo.lock`'s git
//!   source line; a dev workspace names its path dependencies and the daemon's
//!   own commit, because those crates are members of this repository.
//!
//! The precedence (env, then git, then unknown) lives in `build.rs`; this
//! module is only where the baked values are read, and the one place every
//! surface that answers a version reads from — `/api/status` (and with it
//! `rmesh ctl status` and the HTTP endpoint), the `GET /` index, and the two
//! websocket `hello` frames.

/// The package version, as declared in `Cargo.toml`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// `option_env!` reads the *compiler's* environment, and a container build
/// that passed an empty `RR_BUILD_TAG` build arg leaves an empty string
/// there that `build.rs`'s own filtering — which decides the git fallback —
/// never sees. Empty is therefore filtered here, once, for every reader, so
/// the wire answer is a string or `null` and never `""`.
fn stamped(v: Option<&'static str>) -> Option<&'static str> {
    v.map(str::trim).filter(|s| !s.is_empty())
}

/// Short hash of the commit this binary was built from; `None` when the build
/// recorded none. Serialises to `null`, which readers must call unknown.
pub fn commit() -> Option<&'static str> {
    stamped(option_env!("RR_BUILD_COMMIT"))
}

/// The full recorded commit hash, for the About dialog's technical details.
/// `None` when the build recorded only a short stamp or no commit at all.
pub fn commit_full() -> Option<&'static str> {
    stamped(option_env!("RR_BUILD_COMMIT_FULL"))
}

/// The release tag, present only when the built commit is tagged.
pub fn tag() -> Option<&'static str> {
    stamped(option_env!("RR_BUILD_TAG"))
}

/// The Unix time this binary's build script ran. `None` is unknown, never a
/// substitute for the browser's clock.
pub fn built_epoch() -> Option<u64> {
    stamped(option_env!("RR_BUILD_EPOCH"))
        .and_then(|v| v.parse().ok())
        .filter(|v| *v > 0)
}

/// Which rustmesh tree this binary links: the family's version and source, and
/// for a published git dependency its tag and commit. A dev workspace names
/// this repository as the source and carries the daemon's commit, because its
/// path dependencies are members of the same tree. `None` only when the build
/// recorded no rustmesh package at all.
pub fn libs() -> Option<Libs> {
    let version = stamped(option_env!("RR_LIBS_VERSION"));
    let source = stamped(option_env!("RR_LIBS_SOURCE"));
    let tag = stamped(option_env!("RR_LIBS_TAG"));
    let commit = stamped(option_env!("RR_LIBS_COMMIT"));
    let commit_full = stamped(option_env!("RR_LIBS_COMMIT_FULL"));
    (version.is_some() || source.is_some() || tag.is_some() || commit.is_some()).then_some(Libs {
        version,
        source,
        tag,
        commit,
        commit_full,
    })
}

/// The library stamp's shape, as every surface serves it.
pub struct Libs {
    /// The resolved rustmesh package version, e.g. `0.1.0`.
    pub version: Option<&'static str>,
    /// `git` for the published dependency, `workspace` for this repository's
    /// path dependencies, `registry` for a crates.io row.
    pub source: Option<&'static str>,
    /// The dependency's tag, e.g. `v0.1.0`; `None` when the lock pinned a
    /// branch, a bare commit or a workspace path dependency.
    pub tag: Option<&'static str>,
    /// The pinned commit, 7 characters like the daemon's own stamp.
    pub commit: Option<&'static str>,
    /// The full pinned commit, when the build recorded one.
    pub commit_full: Option<&'static str>,
}

/// The `libs` value every build-fact surface serves: an object naming the
/// rustmesh family and its stamp, or `null` when this binary records no rustmesh
/// package at all. Same contract as `commit`/`tag` above — `null` is unknown,
/// never "no library".
pub fn libs_view() -> serde_json::Value {
    match libs() {
        Some(l) => serde_json::json!({
            "name": "rustmesh",
            "version": l.version,
            "source": l.source,
            "tag": l.tag,
            "commit": l.commit,
            "commit_full": l.commit_full,
        }),
        None => serde_json::Value::Null,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The package version is never empty — every surface prints it, and an
    /// empty one would render as a leading separator.
    #[test]
    fn the_package_version_is_never_empty() {
        assert!(!VERSION.is_empty());
    }

    /// Whatever the build recorded, the string facts serialise the way the
    /// pages read them: a string, or JSON `null` — never an empty string, which
    /// a page could not tell from "no answer". `build.rs` filters empties
    /// before baking and `stamped` filters them again at the read (the
    /// compiler's environment can carry an empty one the build script never
    /// saw); this pins the read side of that contract.
    #[test]
    fn the_build_facts_are_a_string_or_null_and_never_empty() {
        let mut facts: Vec<Option<&str>> = vec![commit(), commit_full(), tag()];
        if let Some(l) = libs() {
            facts.push(l.version);
            facts.push(l.source);
            facts.push(l.tag);
            facts.push(l.commit);
            facts.push(l.commit_full);
        }
        for v in facts {
            assert!(v.is_none_or(|s| !s.trim().is_empty()), "{v:?}");
        }
    }

    /// The build clock is either absent or a plausible Unix second. A zero or
    /// tiny value would render as 1970 and read as a fact about the binary.
    #[test]
    fn the_build_epoch_is_absent_or_plausible() {
        assert!(built_epoch().is_none_or(|v| v > 1_600_000_000));
    }

    /// The filter itself: blank is unknown, a stamp is a stamp.
    #[test]
    fn blank_stamps_are_unknown_not_empty_strings() {
        assert_eq!(stamped(Some("")), None);
        assert_eq!(stamped(Some("  \t")), None);
        assert_eq!(stamped(Some("v0.1.0")), Some("v0.1.0"));
        assert_eq!(stamped(None), None);
    }
}
