//! The credential this listener accepts, and the one place a password is checked.
//!
//! There is **one** credential: the admin password, presented as HTTP Basic
//! (user `admin` or empty). `[web] admin_password_hash` holds the Argon2id PHC
//! string, `[web] admin_password_env` names an environment variable that provides
//! it, and `[web] admin_password` is the plaintext escape hatch; the hash wins over
//! the variable, which wins over the literal, in
//! [`crate::config::Web::resolve_admin_secret`]. The plaintext is never stored
//! either way — `rustrepeater passwd` prints a hash for the file, and
//! `POST /api/config/password` writes one into it.
//!
//! The bearer token (`[web] token` / `token_env`) is **gone**, not deprecated: a
//! second door onto the same authority, compared byte-for-byte, with no login screen
//! and no way to change it from the dashboard. Everything it was offered for —
//! `curl -u admin:…`, a websocket handshake with `?auth=` — the password does as
//! well, and one credential is one thing an operator can remember, rotate, and
//! revoke from the page that shows it.
//!
//! It is still not *required*: a listener with no password configured answers every
//! request and ignores any credential offered to it, because refusing one there
//! would claim an authentication the daemon never performed. [`crate::web`] says so
//! out loud at startup, and `[web] key_edits` still decides whether a network peer
//! may write a channel key.
//!
//! The one thing this module exists to get right is the cost of `Basic`: a browser
//! sends it on **every** request, and a dashboard polls several endpoints, so
//! running Argon2 per request would burn a core on the SBC this project ships to
//! (see [`Verifier`]).

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::Result;
use argon2::password_hash::rand_core::OsRng;
use argon2::password_hash::{Encoding, PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::{Algorithm, Argon2, Params, Version};

/// Memory cost, 19 MiB — the argon2 crate's own default, and the low end of what
/// RFC 9106 recommends. This is a password that guards a radio and a config file,
/// on a host that also has to run a scan loop.
const M_KIB: u32 = 19456;
/// Passes over the memory block.
const T_COST: u32 = 2;
/// Parallelism: one, because a verification must not steal every core from the
/// radio loop that shares this process.
const P_COST: u32 = 1;
/// Length of the derived tag, in bytes.
const TAG_LEN: usize = 32;

/// How long a password this module has already verified is believed without
/// running the KDF again.
///
/// HTTP Basic is not a login: the browser replays the credential on every
/// request, and this dashboard polls `/api/status`, `/api/config` and
/// `/api/config/effective` on timers. Argon2 at [`M_KIB`] is tens of milliseconds
/// on x86 and several hundred on the ARM board this project targets, so
/// verifying per request would turn a page refresh into a denial of service
/// against ourselves. The cache is only ever written on a **successful**
/// verification, so a wrong password pays the full cost every attempt, which is
/// the answer a brute-force attempt needs.
const VERIFIED_TTL: Duration = Duration::from_secs(900);

/// Cap on remembered credentials: this is a single-operator daemon, and an
/// unbounded map keyed by attacker-chosen strings is not worth its simplicity.
const VERIFIED_CAP: usize = 16;

/// The admin credential, in whichever form the file carried it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdminSecret {
    /// An Argon2id PHC string: `$argon2id$v=19$m=…,t=…,p=…$salt$tag`.
    Argon2(String),
    /// A plaintext password read straight from the config file. Accepted so that
    /// an operator can get to a working dashboard in one edit, warned about at
    /// startup, and the file's mode is tightened to `0600` when it is read.
    Plain(String),
}

impl AdminSecret {
    /// A stored hash, checked at load so a truncated paste is a startup error
    /// rather than a dashboard nobody can log into.
    pub fn from_hash(hash: &str) -> Result<Self> {
        // The value is not quoted into the message: a hash is not the password,
        // but it is the thing an attacker needs, and it has no business in a log.
        let parsed = PasswordHash::parse(hash, Encoding::B64).map_err(|e| {
            anyhow::anyhow!(
                "[web] admin_password_hash is not a valid argon2id PHC string (it looks like \
                 `$argon2id$v=19$m=…,t=…,p=…$salt$tag`): run `rustrepeater passwd` and paste \
                 what it prints ({e})"
            )
        })?;
        anyhow::ensure!(
            parsed.algorithm.as_ref() == "argon2id",
            "[web] admin_password_hash is a {kind} hash, not argon2id: run `rustrepeater passwd` \
             and paste what it prints",
            kind = parsed.algorithm.as_ref()
        );
        anyhow::ensure!(
            parsed.salt.is_some(),
            "[web] admin_password_hash carries no salt, so it is not output of `rustrepeater \
             passwd`: every hash must have its own random salt"
        );
        // A PHC string ends `$salt$tag`; the parser accepts one without the tag,
        // and such a value verifies nothing forever — the dashboard would simply
        // never accept a password.
        anyhow::ensure!(
            parsed.hash.is_some(),
            "[web] admin_password_hash is a truncated argon2id PHC string: it carries no \
             password hash (the form is `$argon2id$v=19$m=…,t=…,p=…$salt$tag`)"
        );
        Ok(Self::Argon2(hash.to_string()))
    }

    /// The file's own `password`, used as-is.
    pub fn plaintext(password: &str) -> Self {
        Self::Plain(password.to_string())
    }

    /// Whether this is the plaintext form, which is what the startup warning and
    /// the file-mode tightening key off.
    pub fn is_plaintext(&self) -> bool {
        matches!(self, Self::Plain(_))
    }

    /// What the file has to say about it, for the startup notice and the API's
    /// own copy: never the value, only its kind and length.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Argon2(_) => "argon2id",
            Self::Plain(_) => "plaintext",
        }
    }

    /// One verification, with no memory of it. Prefer [`Verifier::verify`].
    pub(crate) fn check(&self, presented: &str) -> bool {
        match self {
            Self::Plain(want) => ct_eq(presented.as_bytes(), want.as_bytes()),
            Self::Argon2(hash) => {
                // The hash parsed at load, so a parse failure here means the
                // string changed under us: treat it as "no", not as a panic.
                let Ok(parsed) = PasswordHash::parse(hash, Encoding::B64) else {
                    return false;
                };
                // `Argon2::default()` is a *verifier* here: `verify_password`
                // takes its parameters from the parsed hash, so a hash written
                // with other costs still verifies.
                Argon2::default()
                    .verify_password(presented.as_bytes(), &parsed)
                    .is_ok()
            }
        }
    }
}

/// Hash an admin password into the string `[web] admin_password_hash` wants.
///
/// Fresh random salt every call, so the same password twice gives two different
/// hashes and neither one proves what the other contains.
pub fn hash_password(password: &str) -> Result<String> {
    anyhow::ensure!(
        !password.is_empty(),
        "an empty admin password would authenticate nothing"
    );
    let params = Params::new(M_KIB, T_COST, P_COST, Some(TAG_LEN))
        .map_err(|e| anyhow::anyhow!("argon2 parameters were refused ({e})"))?;
    let kdf = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let salt = SaltString::generate(&mut OsRng);
    let hash = kdf
        .hash_password(password.as_bytes(), &salt)
        .map_err(|e| anyhow::anyhow!("hashing the admin password: {e}"))?;
    Ok(hash.to_string())
}

/// Constant-time compare: both sides are secrets, and `==` on bytes leaks how
/// many leading bytes were right.
pub(crate) fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    diff == 0
}

/// What the listener knows about credentials, and the memory of what it has
/// already verified. Cheap to clone-share behind an `Arc`; one per listener.
#[derive(Debug)]
pub struct Verifier {
    secret: Option<AdminSecret>,
    /// Verified passwords and when each was verified. See [`VERIFIED_TTL`].
    seen: Mutex<BTreeMap<String, Instant>>,
}

impl Verifier {
    /// `None` means this listener asks for no password, which is a supported
    /// configuration, not a misconfiguration.
    pub fn new(secret: Option<AdminSecret>) -> Self {
        Self {
            secret,
            seen: Mutex::new(BTreeMap::new()),
        }
    }

    /// Whether a password is configured at all — which is the difference between
    /// "ask the operator" and "let anyone in", and the only question a client can
    /// ask before it has credentials.
    pub fn password_configured(&self) -> bool {
        self.secret.is_some()
    }

    /// Check a presented password, believing a previous success for a while.
    pub fn verify(&self, presented: &str) -> bool {
        let Some(secret) = &self.secret else {
            return false;
        };
        let now = Instant::now();
        if self.cached(presented, now) {
            return true;
        }
        if !secret.check(presented) {
            return false;
        }
        let mut seen = self.seen.lock().unwrap_or_else(|p| p.into_inner());
        // Insert first, then trim: with a cap of one, "insert then trim" still
        // leaves the credential that just verified.
        seen.insert(presented.to_string(), now);
        while seen.len() > VERIFIED_CAP {
            let oldest = seen
                .iter()
                .min_by_key(|(_, when)| *when)
                .map(|(pw, _)| pw.clone());
            match oldest {
                Some(pw) => {
                    seen.remove(&pw);
                }
                None => break,
            }
        }
        true
    }

    fn cached(&self, presented: &str, now: Instant) -> bool {
        let mut seen = self.seen.lock().unwrap_or_else(|p| p.into_inner());
        match seen.get(presented) {
            Some(when) if now.duration_since(*when) < VERIFIED_TTL => true,
            Some(_) => {
                seen.remove(presented);
                false
            }
            None => false,
        }
    }
}

/// The cheapest Argon2id hash this crate will produce, for tests only.
///
/// `AdminSecret::check` reads its cost parameters from the parsed hash, so a hash
/// made here verifies through exactly the same code path as a real one — it is
/// just not worth 19 MiB and a second of CPU per test to find that out.
#[cfg(test)]
pub(crate) fn cheap_hash(password: &str) -> String {
    let params = Params::new(8, 1, 1, Some(16)).expect("test params");
    let kdf = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let salt = SaltString::generate(&mut OsRng);
    kdf.hash_password(password.as_bytes(), &salt)
        .expect("hash")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hashed_password_verifies_and_a_wrong_one_does_not() {
        let hash = hash_password("correct horse battery staple").unwrap();
        assert!(hash.starts_with("$argon2id$v=19$"), "{hash}");
        let secret = AdminSecret::from_hash(&hash).unwrap();
        assert_eq!(secret.kind(), "argon2id");
        assert!(!secret.is_plaintext());
        assert!(secret.check("correct horse battery staple"));
        assert!(!secret.check("Correct horse battery staple"));
        assert!(!secret.check(""));
        assert!(
            hash != hash_password("correct horse battery staple").unwrap(),
            "the salt is random, so the same password hashes differently every time"
        );
    }

    #[test]
    fn the_hash_records_its_own_cost_so_a_verifier_needs_no_shared_parameters() {
        let hash = hash_password("x").unwrap();
        let parsed = PasswordHash::parse(&hash, Encoding::B64).unwrap();
        assert_eq!(parsed.algorithm.as_ref(), "argon2id");
        let expected = format!("m={M_KIB},t={T_COST},p={P_COST}");
        assert_eq!(
            parsed.params.to_string(),
            expected,
            "the PHC string carries the cost, which is why `Argon2::default()` can verify it"
        );
    }

    #[test]
    fn a_stored_hash_is_checked_at_load_so_a_truncated_paste_is_a_startup_error() {
        for bad in [
            "",
            "hunter2",
            "$argon2id$v=19$m=19456,t=2,p=1$c2FsdA",
            "$argon2i$v=19$m=19456,t=2,p=1$c2FsdA$aW52YWxpZA",
            "$argon2id$v=19$m=19456,t=2,p=1$$aW52YWxpZA",
        ] {
            let err = AdminSecret::from_hash(bad).unwrap_err().to_string();
            assert!(
                err.contains("argon2") || err.contains("salt"),
                "{bad:?} → {err}"
            );
        }
        assert!(AdminSecret::from_hash(&hash_password("ok").unwrap()).is_ok());
    }

    #[test]
    fn a_plaintext_secret_compares_constant_time_and_says_what_it_is() {
        let secret = AdminSecret::plaintext("hunter2");
        assert!(secret.is_plaintext());
        assert_eq!(secret.kind(), "plaintext");
        assert!(secret.check("hunter2"));
        assert!(!secret.check("hunter3"));
        assert!(!secret.check("hunter2 "));
    }

    #[test]
    fn a_verified_password_is_believed_without_running_the_kdf_again() {
        // The KDF cost is what makes this necessary, so the test's secret is a
        // hash, not a plaintext: with a plaintext the cache would be untestable.
        let hash = hash_password("timing is the whole point").unwrap();
        let v = Verifier::new(Some(AdminSecret::from_hash(&hash).unwrap()));
        assert!(v.password_configured());
        assert!(v.verify("timing is the whole point"));
        // Cheap the second time: fast enough that the difference is measurable,
        // and correct either way.
        let start = Instant::now();
        for _ in 0..50 {
            assert!(v.verify("timing is the whole point"));
        }
        let cached = start.elapsed();
        let start = Instant::now();
        let _ = hash_password("timing is the whole point");
        let one_kdf = start.elapsed();
        assert!(
            cached < one_kdf,
            "50 cached verifications took {cached:?}, one hash took {one_kdf:?}"
        );
        // A password that was never verified is never believed.
        assert!(!v.verify("timing is the whole poin"));
        assert!(!v.verify(""));
    }

    #[test]
    fn a_failure_is_never_cached_and_a_run_with_no_password_verifies_nothing() {
        let v = Verifier::new(Some(AdminSecret::plaintext("s3cret")));
        assert!(!v.verify("nope"));
        assert!(!v.verify("nope"));
        assert!(v.verify("s3cret"));
        assert!(
            v.cached("s3cret", Instant::now()),
            "a success is what the cache holds — that is the poll-rate fix"
        );
        assert!(
            !v.cached("nope", Instant::now()),
            "a failure is never stored, so a wrong password pays the KDF every time \
             and never occupies a slot"
        );

        let open = Verifier::new(None);
        assert!(
            !open.verify(""),
            "no configured password means the listener does not ask, not that \
             an empty password is a pass"
        );
        assert!(!open.password_configured());
    }

    #[test]
    fn the_cache_stays_bounded_and_still_believes_what_it_just_verified() {
        // One secret means only one credential can ever verify, so the cap is
        // exercised by pre-filling the map the way a hundred successful logins
        // would have: the point is that inserting past `VERIFIED_CAP` cannot grow
        // the map without bound, and cannot evict the credential that just worked.
        let v = Verifier::new(Some(AdminSecret::plaintext("x")));
        {
            let mut seen = v.seen.lock().unwrap();
            for i in 0..(VERIFIED_CAP + 8) {
                seen.insert(format!("credential-{i}"), Instant::now());
            }
        }
        assert!(v.verify("x"));
        let seen = v.seen.lock().unwrap();
        assert!(seen.len() <= VERIFIED_CAP, "{} entries", seen.len());
        assert!(seen.contains_key("x"), "the one that just verified stays");
        drop(seen);
        assert!(v.cached("x", Instant::now()));
    }

    #[test]
    fn a_expired_entry_is_dropped_rather_than_believed() {
        let v = Verifier::new(Some(AdminSecret::plaintext("x")));
        assert!(v.verify("x"));
        assert!(
            !v.cached("x", Instant::now() + VERIFIED_TTL * 2),
            "a credential older than the TTL is verified again, not believed"
        );
    }

    #[test]
    fn a_constant_time_compare_needs_both_length_and_bytes_to_match() {
        assert!(ct_eq(b"token", b"token"));
        assert!(!ct_eq(b"token", b"tokenx"));
        assert!(!ct_eq(b"token", b"tok"));
        assert!(ct_eq(b"", b""));
    }
}
