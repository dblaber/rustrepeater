//! `rustrepeater passwd` — turn an admin password into the line `[web]
//! admin_password_hash` wants, and optionally write it into a config file.
//!
//! The reason this command exists and not just "paste a hash you generated
//! somewhere": the file must hold the **hash**, and the one thing an operator will
//! do without it is put the cleartext in the file and leave it there. So this reads
//! the password with the echo off, hashes it with Argon2id, and writes the result
//! through the API's own single write path — the `.bak`, the tightened mode, one
//! rename — while removing the cleartext key it replaces.
//!
//! The password is never printed and never written. `--password` exists for scripts
//! and for the case where this command is the first thing run against a fresh
//! config; a command-line argument is shell history and `ps` output, so the
//! interactive path is the one to prefer.

use std::io::{BufRead as _, IsTerminal as _, Read as _, Write as _};
use std::os::fd::{AsFd as _, AsRawFd as _};
use std::path::Path;

use anyhow::Result;

use crate::auth;
use crate::config::Config;
use crate::web::config_api;

/// What one invocation produced, so `main` prints it and tests can grade it
/// without a terminal.
#[derive(Debug)]
pub struct Report {
    /// The PHC string. Safe to print: a salted Argon2id hash is the thing the
    /// config file is meant to hold.
    pub hash: String,
    /// Where it went, when a write happened.
    pub written: Option<String>,
    pub backup: Option<String>,
    /// The file moved at all. A file that already holds this exact hash is a
    /// no-op, and saying so beats rewriting it. The CLI prints it, because "did
    /// anything change?" is the question a run of this command is asking.
    pub changed: bool,
    /// Unified diff against the file's own text, empty when nothing moved.
    pub diff: String,
    /// The file mode after the write, when a write happened.
    pub mode: Option<String>,
    /// Everything else the operator should read: the missing `[web] listen` note,
    /// the removed-cleartext note, the mode warning.
    pub notes: Vec<String>,
}

/// Hash `password` and store it in `path`'s `[web] admin_password_hash`.
///
/// The file's text is both the base for the rewrite and the base for the diff —
/// the same rule the HTTP writers follow: **the file on disk is the base**, not what
/// some running process believes.
pub fn write_to(path: &Path, password: &str) -> Result<Report> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| anyhow::anyhow!("reading {}: {e}", path.display()))?;
    // Understand the file before touching it: `validate` is what refuses a config
    // whose slots cannot work, and the same `validate` refuses an
    // `admin_password_hash` that is not a hash — so it grades the result too.
    let cfg: Config = toml::from_str(&text)
        .map_err(|e| anyhow::anyhow!("{} does not parse: {e}", path.display()))?;
    cfg.validate()
        .map_err(|e| anyhow::anyhow!("{} does not validate: {e:#}", path.display()))?;

    let hash = auth::hash_password(password)?;
    let mut notes = Vec::new();
    if cfg.web.listen.is_none() {
        notes.push(format!(
            "{} has no [web] listen, so nothing asks for this password yet: add \
             `listen = \"127.0.0.1:8090\"` to serve the dashboard.",
            path.display()
        ));
    }
    if cfg.web.admin_password.is_some() {
        notes.push(
            "removed [web] admin_password from the file: the hash replaces the cleartext, and a \
             file that states both is refused."
                .to_string(),
        );
    }

    let new_text = set_admin_hash(&text, &hash)?;
    let (changed, diff) = crate::web::slots_api::unified_diff(&text, &new_text);
    if !changed {
        return Ok(Report {
            hash,
            written: None,
            backup: None,
            changed: false,
            diff: String::new(),
            mode: None,
            notes: vec![format!(
                "{} already holds this hash: nothing written.",
                path.display()
            )],
        });
    }

    let report = config_api::write_toml(path, &new_text, Some(&text))
        .map_err(|e| anyhow::anyhow!("writing {}: {e}", path.display()))?;
    if let Some(w) = report.warning {
        notes.push(w);
    }
    // Grade what was actually written, not what was asked for.
    let written = std::fs::read_to_string(&report.written)
        .map_err(|e| anyhow::anyhow!("re-reading {}: {e}", report.written))?;
    let back: Config = toml::from_str(&written)
        .map_err(|e| anyhow::anyhow!("the rewritten file does not parse: {e}"))?;
    back.validate()
        .map_err(|e| anyhow::anyhow!("the rewritten file does not validate: {e:#}"))?;
    anyhow::ensure!(
        back.web.admin_password_hash.as_deref() == Some(hash.as_str()),
        "the rewritten file does not carry the hash it was given"
    );
    anyhow::ensure!(
        back.web.admin_password.is_none(),
        "the rewritten file still holds a cleartext [web] admin_password"
    );
    let mode = file_mode(&report.written);
    Ok(Report {
        hash,
        mode,
        written: Some(report.written),
        backup: Some(report.backup),
        changed: true,
        diff,
        notes,
    })
}

/// The mode of a file we just wrote, as the four digits an operator checks with
/// `ls -l`. `None` when the file cannot be stat'ed, which after a successful write
/// means something is wrong with the directory, not with the password.
fn file_mode(path: &str) -> Option<String> {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(path)
        .map(|m| format!("{:04o}", m.permissions().mode() & 0o777))
        .ok()
}

/// Move `[web] admin_password_hash` to `hash` and drop `[web] admin_password`,
/// keeping every other byte of the file.
///
/// A key that is already there is replaced **in place**, so an operator's own
/// ordering and comments survive; a file with no `[web]` gets one appended, which is
/// always valid TOML at the end of a document. A `[[web]]` array of tables is
/// refused rather than silently reinterpreted — writing `[web]` next to `[[web]]`
/// produces a file whose meaning depends on the parser.
pub fn set_admin_hash(text: &str, hash: &str) -> Result<String> {
    anyhow::ensure!(
        hash.starts_with("$argon2"),
        "internal: {hash:?} is not an argon2 PHC string"
    );
    let mut doc = text
        .parse::<toml_edit::DocumentMut>()
        .map_err(|e| anyhow::anyhow!("the config does not parse: {e}"))?;
    // The same shape `[mqtt]`'s writer uses: a table that is there is edited in
    // place, one that is missing is appended whole. `as_table_mut` is `None` for a
    // `[[web]]` array of tables and for an inline `web = { … }`, which is exactly
    // the "refuse rather than reinterpret" case: writing `[web]` next to `[[web]]`
    // produces a file whose meaning depends on the parser.
    if let Some(table) = doc["web"].as_table_mut() {
        table["admin_password_hash"] = toml_edit::value(hash);
        table.remove("admin_password");
    } else if doc.as_table().contains_key("web") {
        anyhow::bail!(
            "[web] is not a table in the config you passed (a `[[web]]` array of tables, \
             or an inline `web = {{ … }}`, is not one): put admin_password_hash in the \
             single [web] table by hand"
        );
    } else {
        let mut table = new_table();
        table["admin_password_hash"] = toml_edit::value(hash);
        doc["web"] = toml_edit::Item::Table(table);
    }
    Ok(doc.to_string())
}

/// A new table that starts on its own line, so an appended `[web]` does not glue
/// itself to the last line of the previous table.
fn new_table() -> toml_edit::Table {
    let mut t = toml_edit::Table::new();
    t.decor_mut().set_prefix("\n");
    t
}

/// The password: `--password`, or a pipe, or asked for with the echo off. Confirmed
/// twice when a human is typing it, because the whole point is that nobody can see
/// what was typed.
pub fn read_password(flag: Option<&str>) -> Result<String> {
    if let Some(p) = flag {
        anyhow::ensure!(
            !p.is_empty(),
            "--password was empty: a password that authenticates nobody"
        );
        return Ok(p.to_string());
    }
    if !std::io::stdin().is_terminal() {
        // Piped: `printf '%s' "$PW" | rustrepeater passwd cfg.toml`. One trailing newline is not part of the
        // password; any other whitespace is.
        let mut buf = String::new();
        std::io::stdin()
            .read_to_string(&mut buf)
            .map_err(|e| anyhow::anyhow!("reading the password from stdin: {e}"))?;
        let line = buf.strip_suffix('\n').unwrap_or(&buf).to_string();
        anyhow::ensure!(
            !line.is_empty(),
            "stdin was empty: type the password, pipe it, or pass --password"
        );
        return Ok(line);
    }
    let first = prompt_hidden("Admin password: ")?;
    let second = prompt_hidden("Again, to confirm: ")?;
    anyhow::ensure!(
        first == second,
        "the two entries did not match, so nothing was hashed"
    );
    Ok(first)
}

/// One line from the terminal with `ECHO` off, restored on every exit path. A
/// terminal that refuses `tcgetattr` gets a visible prompt and a note saying so:
/// a visible password is bad, a command that cannot run is worse to debug.
fn prompt_hidden(prompt: &str) -> Result<String> {
    let stdin = std::io::stdin();
    let fd = stdin.as_fd().as_raw_fd();
    let mut termios = std::mem::MaybeUninit::<libc::termios>::uninit();
    if unsafe { libc::tcgetattr(fd, termios.as_mut_ptr()) } != 0 {
        return visible_prompt(prompt);
    }
    // SAFETY: `tcgetattr` returned 0, so the struct is initialised.
    let original = unsafe { termios.assume_init() };
    let mut quiet = original;
    quiet.c_lflag &= !libc::ECHO;
    if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &quiet) } != 0 {
        return visible_prompt(prompt);
    }
    eprint!("{prompt}");
    std::io::stderr().flush().ok();
    let line = read_line();
    let _ = unsafe { libc::tcsetattr(fd, libc::TCSADRAIN, &original) };
    // The Enter that ended the line did not echo, so end the line ourselves.
    eprintln!();
    line
}

fn visible_prompt(prompt: &str) -> Result<String> {
    eprint!("{prompt} (input will be visible here) ");
    std::io::stderr().flush().ok();
    let line = read_line();
    eprintln!();
    line
}

fn read_line() -> Result<String> {
    let mut line = String::new();
    let n = std::io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|e| anyhow::anyhow!("reading the password: {e}"))?;
    anyhow::ensure!(n > 0, "no password was entered");
    let line = line.trim_end_matches(['\n', '\r']).to_string();
    anyhow::ensure!(
        !line.is_empty(),
        "an empty admin password would authenticate nobody"
    );
    Ok(line)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    const BASE: &str = "\
[radio]
backend = \"sim\"

[radio.sim]
medium = \"passwd-test\"

[slot]
name = \"longfast\"
protocol = \"meshtastic\"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5
";

    fn dir(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!(
            "rr-passwd-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    const H: &str = "$argon2id$v=19$m=1,t=1,p=1$c2FsdA$";

    #[test]
    fn a_file_with_no_web_table_gains_one_and_keeps_every_line_it_had() {
        let out = set_admin_hash(BASE, &format!("{H}0000")).unwrap();
        assert!(out.contains("[radio]\nbackend = \"sim\""), "{out}");
        assert!(out.contains("sf = 11\ncr = 5"), "{out}");
        assert!(out.contains("admin_password_hash = \"$argon2id$"), "{out}");
        let cfg: Config = toml::from_str(&out).unwrap();
        assert_eq!(
            cfg.web.admin_password_hash.as_deref(),
            Some(format!("{H}0000").as_str())
        );
    }

    #[test]
    fn an_existing_web_table_keeps_its_own_text_and_order() {
        let text = format!(
            "{BASE}\n# the listener\n[web]\nlisten = \"127.0.0.1:8090\"\n\
             key_edits = \"loopback\"\nlive_capacity = 64\n"
        );
        let out = set_admin_hash(&text, &format!("{H}0001")).unwrap();
        for kept in [
            "# the listener",
            "listen = \"127.0.0.1:8090\"",
            "key_edits = \"loopback\"",
            "live_capacity = 64",
        ] {
            assert!(out.contains(kept), "{kept:?} vanished:\n{out}");
        }
        let cfg: Config = toml::from_str(&out).unwrap();
        // `[web] token` is gone from the schema, so this fixture proves the
        // neighbouring-key rule with a key that still exists: the rewrite is
        // in-place, and everything the operator wrote beside it is untouched.
        assert_eq!(cfg.web.key_edits, "loopback");
        assert_eq!(cfg.web.listen.as_deref(), Some("127.0.0.1:8090"));
    }

    #[test]
    fn a_hash_already_there_is_replaced_in_place_and_the_cleartext_is_removed() {
        let text = format!(
            "{BASE}\n[web]\nlisten = \"127.0.0.1:8090\"\nadmin_password_hash = \"old\"\n\
             admin_password = \"hunter2\"\nlive_capacity = 64\n"
        );
        let out = set_admin_hash(&text, &format!("{H}0002")).unwrap();
        assert!(!out.contains("\"old\""), "the old hash survived:\n{out}");
        assert!(
            !out.contains("admin_password = "),
            "the cleartext survived:\n{out}"
        );
        assert!(
            out.find("admin_password_hash").unwrap() < out.find("live_capacity = ").unwrap(),
            "the replacement kept the old key's position:\n{out}"
        );
        let cfg: Config = toml::from_str(&out).unwrap();
        assert!(cfg.web.admin_password.is_none());
        assert_eq!(cfg.web.live_capacity, 64);
    }

    #[test]
    fn writing_the_same_hash_twice_is_byte_identical() {
        let text = format!("{BASE}\n[web]\nlisten = \"127.0.0.1:8090\"\n");
        let once = set_admin_hash(&text, &format!("{H}0003")).unwrap();
        let twice = set_admin_hash(&once, &format!("{H}0003")).unwrap();
        assert_eq!(once, twice);
    }

    #[test]
    fn a_web_array_of_tables_is_refused_rather_than_reinterpreted() {
        let text = format!("{BASE}\n[[web]]\nlisten = \"127.0.0.1:8090\"\n");
        let err = set_admin_hash(&text, &format!("{H}0004")).unwrap_err();
        assert!(err.to_string().contains("[[web]]"), "{err}");
    }

    #[test]
    fn a_hash_that_is_not_a_hash_is_refused_before_the_file_moves() {
        assert!(set_admin_hash(BASE, "hunter2").is_err());
    }

    #[test]
    fn writing_a_real_file_hashes_replaces_and_leaves_one_secret_shaped_file() {
        let d = dir("write");
        let path = d.join("cfg.toml");
        std::fs::write(
            &path,
            format!(
                "{BASE}\n[web]\nlisten = \"0.0.0.0:8090\"\nadmin_password = \"hunter2\"\n\
                 live_capacity = 64\n"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();

        let r = write_to(&path, "a password worth hashing").unwrap();
        assert!(r.changed);
        assert!(r.written.is_some() && r.backup.is_some());
        assert!(r.diff.contains("admin_password"), "{}", r.diff);
        assert!(
            r.notes.iter().any(|n| n.contains("cleartext")),
            "{:?}",
            r.notes
        );
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("hunter2"), "{text}");
        assert!(text.contains("[web]\nlisten = \"0.0.0.0:8090\""), "{text}");
        // A key the file already had is not this command's to remove.
        assert!(text.contains("live_capacity = 64"), "{text}");

        // The written file still loads, and its hash really opens the password.
        let cfg = crate::config::load(&path).unwrap();
        let secret = cfg.web.resolve_admin_secret().unwrap().unwrap();
        assert_eq!(secret.kind(), "argon2id");
        assert!(secret.check("a password worth hashing"));
        assert!(!secret.check("hunter2"));

        // The mode came down, because the document holds a credential, and so did
        // the backup's: it is a copy of the old secrets.
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode & 0o077, 0, "file mode became {mode:03o}");
        let bmode = std::fs::metadata(d.join("cfg.toml.bak"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(bmode & 0o077, 0, "backup mode became {bmode:03o}");
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn a_second_run_rewrites_because_the_salt_is_fresh() {
        let d = dir("twice");
        let path = d.join("cfg.toml");
        std::fs::write(
            &path,
            format!("{BASE}\n[web]\nlisten = \"127.0.0.1:8090\"\n"),
        )
        .unwrap();
        let first = write_to(&path, "same").unwrap();
        assert!(first.changed);
        // A fresh salt means the second hash differs, so the file moves again —
        // the honest answer, because the hash the file holds now is not the one
        // this run produced.
        let second = write_to(&path, "same").unwrap();
        assert!(second.changed);
        assert_ne!(first.hash, second.hash);
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn a_file_that_does_not_parse_is_not_touched() {
        let d = dir("badparse");
        let path = d.join("cfg.toml");
        std::fs::write(&path, "[web\nlisten = ???\n").unwrap();
        let before = std::fs::read_to_string(&path).unwrap();
        let err = write_to(&path, "x").unwrap_err().to_string();
        assert!(err.contains("does not parse"), "{err}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
        assert!(!d.join("cfg.toml.bak").exists(), "no backup, no write");
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn a_file_that_validates_badly_is_not_touched_either() {
        let d = dir("badvalid");
        let path = d.join("cfg.toml");
        // A MeshCore slot on Meshtastic's sync word: `validate` refuses it (fact
        // 30), so `passwd` must not rewrite the file. Built from `BASE` so the
        // refusal is about the sync word and not about a missing `[radio]`.
        let bad = BASE.replace(
            "protocol = \"meshtastic\"\nfreq_hz = 906875000\nbw_khz = 250",
            "protocol = \"meshcore\"\nfreq_hz = 910525000\nbw_khz = 62\nsync_word = 9396",
        );
        std::fs::write(&path, bad).unwrap();
        let before = std::fs::read_to_string(&path).unwrap();
        let err = write_to(&path, "x").unwrap_err().to_string();
        assert!(err.contains("does not validate"), "{err}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn an_empty_password_never_becomes_a_hash() {
        assert!(auth::hash_password("").is_err());
        assert!(read_password(Some("")).is_err());
    }

    #[test]
    fn a_password_from_the_flag_is_used_exactly_as_given() {
        assert_eq!(read_password(Some("p w  d ")).unwrap(), "p w  d ");
    }
}
