//! Which binary this is — the three facts a page, the CLI and a support
//! conversation all ask with different words: "what version are you running?"
//!
//! - [`VERSION`] is the package version every `Cargo.toml` declares.
//! - [`commit()`] is the short hash of the commit this tree was at when
//!   `build.rs` ran. It is `None` when the build recorded none — a container
//!   build whose context has no `.git` and was given no `RR_BUILD_COMMIT`, or
//!   an export that is not a repository. `None` is **unknown, never "none"**:
//!   it says the binary cannot answer, not that there is no commit.
//! - [`tag()`] is the release tag, and only when the built commit is *tagged*
//!   (`git describe --tags --exact-match`): a build of an untagged commit
//!   answers `None` here whatever [`VERSION`] says, because a package version
//!   is a declaration and a tag is a release someone cut.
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

/// The release tag, present only when the built commit is tagged.
pub fn tag() -> Option<&'static str> {
    stamped(option_env!("RR_BUILD_TAG"))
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

    /// Whatever the build recorded, the two facts serialise the way the pages
    /// read them: a string, or JSON `null` — never an empty string, which a
    /// page could not tell from "no answer". `build.rs` filters empties
    /// before baking and `stamped` filters them again at the read (the
    /// compiler's environment can carry an empty one the build script never
    /// saw); this pins the read side of that contract.
    #[test]
    fn the_build_facts_are_a_string_or_null_and_never_empty() {
        for v in [commit(), tag()] {
            assert!(v.is_none_or(|s| !s.trim().is_empty()), "{v:?}");
        }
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
