//! Which binary this is — the three facts a page, the CLI and a support
//! conversation all ask with different words: "what version are you running?"
//!
//! - [`VERSION`] is the package version every `Cargo.toml` declares.
//! - [`COMMIT`] is the short hash of the commit this tree was at when
//!   `build.rs` ran. It is `None` when the build recorded none — a container
//!   build whose context has no `.git` and was given no `RR_BUILD_COMMIT`, or
//!   an export that is not a repository. `None` is **unknown, never "none"**:
//!   it says the binary cannot answer, not that there is no commit.
//! - [`TAG`] is the release tag, and only when the built commit is *tagged*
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

/// Short hash of the commit this binary was built from; `None` when the build
/// recorded none. Serialises to `null`, which readers must call unknown.
pub const COMMIT: Option<&str> = option_env!("RR_BUILD_COMMIT");

/// The release tag, present only when the built commit is tagged.
pub const TAG: Option<&str> = option_env!("RR_BUILD_TAG");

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
    /// page could not tell from "no answer". (`build.rs` filters empties
    /// before baking; this pins the read side of that contract.)
    #[test]
    fn the_build_facts_are_a_string_or_null_and_never_empty() {
        for v in [COMMIT, TAG] {
            assert!(v.is_none_or(|s| !s.trim().is_empty()), "{v:?}");
        }
    }
}
