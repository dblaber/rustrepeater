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
  :root { color-scheme: dark; }
  body { margin: 0; min-height: 100vh; display: grid; place-items: center;
         background: #0B0F16; color: #DCE3EE;
         font: 16px/1.6 -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif; }
  .card { max-width: 34rem; text-align: center; padding: 2rem 2.5rem;
          border: 1px solid rgba(255,255,255,.09); border-radius: 16px; background: #131A26; }
  h1 { font-size: 1.4rem; margin: 0 0 .6rem; letter-spacing: .02em; }
  h1 .dot { color: #46D6C0; }
  code { font-family: ui-monospace, Menlo, Consolas, monospace; background: rgba(70,214,192,.14);
         color: #46D6C0; padding: .1em .45em; border-radius: 5px; font-size: .92em; }
  p { color: #8A94A8; margin: .4rem 0 1.4rem; }
  .hint { color: #DCE3EE; font-size: .9rem; }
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
