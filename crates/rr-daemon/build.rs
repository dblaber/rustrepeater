//! Copy the built dashboard (`ui/dist`) into `OUT_DIR/dist` so the binary can
//! embed it. A build with no `ui/dist` — a fresh clone, or a CI job set up for
//! the Rust tests only — writes a placeholder instead, so the daemon always
//! builds and `GET /` still answers (with instructions to build the UI).

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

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
    <h1>rustrepeater <span class="dot">&middot;</span> UI not built</h1>
    <p>The dashboard is a React app under <code>ui/</code>.</p>
    <p class="hint">Build it with<br><code>cd ui &amp;&amp; npm ci &amp;&amp; npm run build</code><br>then restart the daemon &mdash; <code>GET /api/status</code> answers either way.</p>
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
