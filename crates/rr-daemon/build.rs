//! Three jobs, all about what the binary *is*:
//!
//! 1. Copy the built dashboard (`ui/dist`) into `OUT_DIR/dist` so the binary can
//!    embed it. A build with no `ui/dist` — a fresh clone, or a CI job set up for
//!    the Rust tests only — writes a placeholder instead, so the daemon always
//!    builds and `GET /` still answers (with instructions to build the UI).
//! 2. Stamp the build identity (`src/buildinfo.rs`): the short and full commit
//!    this tree was at, the release tag when that commit is tagged, and the
//!    build's Unix time. Precedence is **env, then git, then unknown** — a
//!    container build has no `.git` in its context (`.dockerignore` keeps the
//!    repository's history out), so the Dockerfile passes the commit args; a
//!    dev-host build reads them from the checkout itself. Unknown is a `null`
//!    on the wire and a `cargo:warning` in the build log — never a guess.
//! 3. Stamp the library identity the same way: the rustmesh family's version,
//!    source, tag and commit. A published tree reads them from the workspace
//!    `Cargo.lock`'s git source line; a dev workspace has path dependencies and
//!    names this repository as their source (see `stamp_lib_identity`).

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn main() {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR is set by cargo"));
    let dest = out_dir.join("dist");
    let src = manifest.join("..").join("..").join("ui").join("dist");

    remove_dir_all(&dest);
    fs::create_dir_all(&dest).expect("creating the embedded dist dir");

    if src.join("index.html").exists() {
        copy_recursive(&src, &dest).expect("copying ui/dist");
    } else {
        fs::write(dest.join("index.html"), PLACEHOLDER).expect("writing the placeholder");
    }

    // The UI source tree is not tracked at the daemon's manifest path, so the
    // default heuristic (which would point at this file) would never fire.
    println!(
        "cargo:rerun-if-changed={}",
        src.join("index.html").to_string_lossy()
    );

    let daemon = stamp_build_identity(&manifest);
    stamp_lib_identity(&manifest, &daemon);
}

/// Bake the commit, release tag and build time into the binary. The env vars
/// win so a container or CI build can stamp the tree it checked out even though
/// the docker context carries no `.git`; git fills in for a build from a
/// checkout; silence is recorded as silence (`buildinfo` answers `None`, the
/// pages drop the clause) and the build log says so while there is still someone
/// reading it. Returns the full recorded commit, which the library stamp reuses
/// for a workspace source.
fn stamp_build_identity(manifest: &Path) -> Option<String> {
    let commit_env = env_stamp("RR_BUILD_COMMIT");
    let full = env_stamp("RR_BUILD_COMMIT_FULL").or_else(|| git(manifest, &["rev-parse", "HEAD"]));
    let short = commit_env
        .clone()
        .or_else(|| full.as_ref().map(|h| h.chars().take(7).collect()));
    // `--exact-match` is the whole release rule: the tag only answers when the
    // built commit *is* the tag. A package version is a declaration; a tag is
    // a release someone cut, and only that earns the word.
    let tag = env_stamp("RR_BUILD_TAG")
        .or_else(|| git(manifest, &["describe", "--tags", "--exact-match", "HEAD"]));

    match &short {
        Some(c) => println!("cargo:rustc-env=RR_BUILD_COMMIT={c}"),
        None => println!(
            "cargo:warning=rustrepeater: this build recorded no commit — /api/status answers \
             `commit: null` and the dashboard shows the version alone. Container/CI builds: pass \
             --build-arg RR_BUILD_COMMIT=$(git rev-parse --short=7 HEAD) and \
             --build-arg RR_BUILD_COMMIT_FULL=$(git rev-parse HEAD). Dev builds: build from a git \
             checkout."
        ),
    }
    if let Some(c) = &full {
        println!("cargo:rustc-env=RR_BUILD_COMMIT_FULL={c}");
    }
    if let Some(t) = &tag {
        println!("cargo:rustc-env=RR_BUILD_TAG={t}");
    }

    // The build time is the moment this script ran, which is the build's own
    // clock — not a value the browser's clock can invent. `RR_BUILD_EPOCH` is
    // the reproducibility escape hatch: a build system that pins time can pass
    // the same Unix seconds every time.
    let built_epoch = env_stamp("RR_BUILD_EPOCH")
        .and_then(|v| v.parse::<u64>().ok())
        .or_else(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .ok()
                .map(|d| d.as_secs())
        })
        .filter(|v| *v > 0);
    if let Some(epoch) = built_epoch {
        println!("cargo:rustc-env=RR_BUILD_EPOCH={epoch}");
    }

    // The env stamps are inputs like any watched file: without this, cargo
    // keeps the previous run's baked values when the var moves and the script
    // is not otherwise re-run — a container rebuild over the same target dir
    // would carry the last build's commit.
    println!("cargo:rerun-if-env-changed=RR_BUILD_COMMIT");
    println!("cargo:rerun-if-env-changed=RR_BUILD_COMMIT_FULL");
    println!("cargo:rerun-if-env-changed=RR_BUILD_TAG");
    println!("cargo:rerun-if-env-changed=RR_BUILD_EPOCH");

    // The reflog is the one file every move of HEAD touches — checkout, commit,
    // reset, merge — and nothing else does (`git status` leaves it alone), so
    // this is the watch that keeps a cached stamp honest without rebuilding on
    // every command. A tree with no `.git` (a container context, an export) has
    // no such file; cargo then re-runs this script every build, which is the
    // safe direction: the stamp is never stale, only re-derived.
    println!("cargo:rerun-if-changed=../../.git/logs/HEAD");

    full
}

/// An env stamp, trimmed; empty is not a stamp.
fn env_stamp(key: &str) -> Option<String> {
    env::var(key)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// One rustmesh package's stamp in a `Cargo.lock`. All library entries share
/// one source, so the first is the family's.
struct LockStamp {
    version: Option<String>,
    tag: Option<String>,
    sha: Option<String>,
    /// `git` for the published tree, `workspace` for this repository's path
    /// dependencies, `registry` for a crates.io row (never this family today).
    source: Option<String>,
}

/// Stamp the *library* identity (operator ask, 2026-12-20: "the version/hash
/// of the rustmesh crate next to the rustrepeater version/hash"; the follow-up
/// asked for the version to stay visible and the full hash to live in an About
/// dialog). The published app tree consumes the rustmesh family as one git
/// dependency of one tag, and the workspace `Cargo.lock`'s
/// `source = "git+<url>?tag=<tag>#<sha>"` line pins it. A dev workspace uses
/// path dependencies: those crates are members of this repository, so the stamp
/// names that source and the daemon's own commit — the same tree, not an
/// invented published hash.
fn stamp_lib_identity(manifest: &Path, daemon_full: &Option<String>) {
    let lock = manifest.join("..").join("..").join("Cargo.lock");
    let stamp = match fs::read_to_string(&lock) {
        Ok(text) => parse_lock_stamp(&text),
        Err(_) => LockStamp {
            version: None,
            tag: None,
            sha: None,
            source: None,
        },
    };

    let commit_full = match stamp.source.as_deref() {
        Some("git") => stamp.sha.clone(),
        Some("workspace") => daemon_full.clone(),
        _ => None,
    };
    let commit = commit_full
        .as_ref()
        .map(|h| h.chars().take(7).collect::<String>());

    if let Some(v) = stamp.version {
        println!("cargo:rustc-env=RR_LIBS_VERSION={v}");
    }
    if let Some(s) = stamp.source {
        println!("cargo:rustc-env=RR_LIBS_SOURCE={s}");
    }
    if let Some(t) = stamp.tag {
        println!("cargo:rustc-env=RR_LIBS_TAG={t}");
    }
    if let Some(s) = commit {
        println!("cargo:rustc-env=RR_LIBS_COMMIT={s}");
    }
    if let Some(s) = commit_full {
        println!("cargo:rustc-env=RR_LIBS_COMMIT_FULL={s}");
    }
    // The lock moves when the pinned library tag moves — the exact event this
    // stamp exists to record — so it is a watched input.
    println!("cargo:rerun-if-changed=../../Cargo.lock");
}

/// The first `rustmesh-*` package's stamp in a `Cargo.lock`. A package with a
/// git source is the published family; one without is a workspace path
/// dependency and still carries the version the lock resolved.
fn parse_lock_stamp(text: &str) -> LockStamp {
    for block in text.split("\n[[package]]") {
        let name = block
            .lines()
            .find(|l| l.starts_with("name = "))
            .and_then(|l| l.split('"').nth(1).map(str::to_string));
        let rustmesh = name
            .as_deref()
            .is_some_and(|n| n == "rustmesh" || n.starts_with("rustmesh-"));
        if !rustmesh {
            continue;
        }
        let version = block
            .lines()
            .find(|l| l.starts_with("version = "))
            .and_then(|l| l.split('"').nth(1).map(str::to_string));
        let source = block
            .lines()
            .find(|l| l.starts_with("source = "))
            .and_then(|l| l.split('"').nth(1).map(str::to_string));
        if let Some(src) = source {
            // `git+<url>?tag=<tag>#<sha>` — both halves optional in principle,
            // both present for the dependency this project publishes.
            let sha = src.rsplit_once('#').map(|(_, s)| s.to_string());
            let tag = src
                .split_once("tag=")
                .and_then(|(_, rest)| rest.split(['#', '&', '/']).next())
                .map(str::to_string);
            let source = if src.starts_with("git+") {
                "git"
            } else if src.starts_with("registry+") {
                "registry"
            } else {
                "other"
            };
            return LockStamp {
                version,
                tag,
                sha,
                source: Some(source.to_string()),
            };
        }
        if version.is_some() {
            return LockStamp {
                version,
                tag: None,
                sha: None,
                source: Some("workspace".to_string()),
            };
        }
    }
    LockStamp {
        version: None,
        tag: None,
        sha: None,
        source: None,
    }
}

/// One `git` query against `dir`, or nothing: a missing git, a missing repo and
/// a failing query are all the same answer here — the build cannot know.
fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8(out.stdout).ok()?.trim().to_string();
    (!s.is_empty()).then_some(s)
}

/// Served when the SPA was never built. Kept in `OUT_DIR` so the binary still
/// compiles; it is not part of the contract.
const PLACEHOLDER: &str = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>rustrepeater</title>
<style>
  /* The placeholder follows the OS, not a stored preference: there is no bundle
     here to read one, and no operator to have chosen. The app's own two
     palettes, hand-copied — the page must render when the app that would have
     read the sheet is exactly what is missing. */
  :root { color-scheme: dark; --bg: #16110D; --card: #1E1712; --ink: #F2E9DF;
          --muted: #B6A795; --accent: #F08A52; --line: rgba(255,255,255,.09); }
  @media (prefers-color-scheme: light) {
    :root { color-scheme: light; --bg: #F5EFE6; --card: #FFFDF9; --ink: #241A12;
            --muted: #5C5142; --accent: #9C4221; --line: rgba(36,26,18,.12); }
  }
  body { margin: 0; min-height: 100vh; display: grid; place-items: center;
         background: var(--bg); color: var(--ink);
         font: 16px/1.6 -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif; }
  .card { max-width: 34rem; text-align: center; padding: 2rem 2.5rem;
          border: 1px solid var(--line); border-radius: 16px; background: var(--card); }
  h1 { font-size: 1.4rem; margin: 0 0 .6rem; letter-spacing: .02em; }
  h1 .dot { color: var(--accent); }
  code { font-family: ui-monospace, Menlo, Consolas, monospace; background: rgba(240,138,82,.14);
         color: var(--accent); padding: .1em .45em; border-radius: 5px; font-size: .92em; }
  p { color: var(--muted); margin: .4rem 0 1.4rem; }
  .hint { color: var(--ink); font-size: .9rem; }
</style>
</head>
<body>
  <div class="card">
    <h1>rustrepeater <span class="dot">&middot;</span> Dashboard not built</h1>
    <p>Build the dashboard with <code>cd ui &amp;&amp; npm ci &amp;&amp; npm run build</code>.</p>
    <p class="hint">Then restart rustrepeater &mdash; <code>GET /api/status</code> answers either way.</p>
  </div>
</body>
</html>
"#;

fn copy_recursive(src: &Path, dest: &Path) -> std::io::Result<()> {
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let from = entry.path();
        let to = dest.join(entry.file_name());
        if from.is_dir() {
            fs::create_dir_all(&to)?;
            copy_recursive(&from, &to)?;
        } else {
            fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

fn remove_dir_all(dir: &Path) {
    let _ = fs::remove_dir_all(dir);
}
