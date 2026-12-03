//! Operator dashboard password (M-13): argon2id hashing, the signed login
//! cookie, and a failed-attempt throttle.
//!
//! ## Hashes
//!
//! New hashes are argon2id PHC strings (`$argon2id$...`) with a random salt.
//! Older releases stored an unsalted SHA-256 hex digest. Such a hash is still
//! accepted (constant-time compare) and is replaced with an argon2id hash on
//! the first successful check — see [`verify_and_upgrade`].
//!
//! ## Login cookie
//!
//! `POST /api/auth/login` sets `xvn_dashboard_login`. Its value is
//! `<expiry>.<hmac>`: an HMAC-SHA256 over the stored hash and the expiry,
//! keyed with a random per-process key. The cookie never holds the password,
//! so checking it is cheap and it stops working when the password changes or
//! the process restarts.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use hmac::{Hmac, Mac};
use sha2::Sha256;
use sqlx::SqlitePool;

use super::session::{ct_eq, hash_token};

/// Cookie set by `POST /api/auth/login`.
pub const LOGIN_COOKIE_NAME: &str = "xvn_dashboard_login";
/// Cookie used by older releases. It held the plaintext password; login now
/// clears it.
pub const LEGACY_PASSWORD_COOKIE_NAME: &str = "xvn_dashboard_password";
/// Login cookie lifetime.
pub const LOGIN_TTL: Duration = Duration::from_secs(86_400);

/// Hash a password with argon2id and a random 16-byte salt.
pub fn hash_password(plaintext: &str) -> anyhow::Result<String> {
    let mut salt = [0u8; 16];
    getrandom::getrandom(&mut salt)?;
    let salt = SaltString::encode_b64(&salt).map_err(|e| anyhow::anyhow!("encode salt: {e}"))?;
    let hash = Argon2::default()
        .hash_password(plaintext.as_bytes(), &salt)
        .map_err(|e| anyhow::anyhow!("argon2 hash: {e}"))?;
    Ok(hash.to_string())
}

#[derive(Debug, PartialEq, Eq)]
pub enum PasswordMatch {
    No,
    Yes,
    /// Correct, but the stored hash is the old unsalted SHA-256 format.
    YesLegacy,
}

/// Check a candidate against a stored hash (argon2id or legacy SHA-256).
/// CPU-heavy by design: call it through [`verify_blocking`] from async code.
pub fn verify_password(plaintext: &str, stored: &str) -> PasswordMatch {
    if stored.starts_with("$argon2") {
        let ok = PasswordHash::new(stored).is_ok_and(|parsed| {
            Argon2::default()
                .verify_password(plaintext.as_bytes(), &parsed)
                .is_ok()
        });
        return if ok { PasswordMatch::Yes } else { PasswordMatch::No };
    }
    if stored.len() == 64 && ct_eq(&hash_token(plaintext), stored) {
        return PasswordMatch::YesLegacy;
    }
    PasswordMatch::No
}

/// [`verify_password`] on the blocking thread pool.
pub async fn verify_blocking(plaintext: &str, stored: &str) -> PasswordMatch {
    let (plaintext, stored) = (plaintext.to_owned(), stored.to_owned());
    tokio::task::spawn_blocking(move || verify_password(&plaintext, &stored))
        .await
        .unwrap_or(PasswordMatch::No)
}

/// [`hash_password`] on the blocking thread pool.
pub async fn hash_blocking(plaintext: &str) -> anyhow::Result<String> {
    let plaintext = plaintext.to_owned();
    tokio::task::spawn_blocking(move || hash_password(&plaintext)).await?
}

/// Check a candidate. On success return the hash that is now stored: a
/// legacy SHA-256 hash is replaced with an argon2id hash first (only if the
/// row still holds the hash we checked).
pub async fn verify_and_upgrade(pool: &SqlitePool, plaintext: &str, stored: &str) -> Option<String> {
    match verify_blocking(plaintext, stored).await {
        PasswordMatch::No => None,
        PasswordMatch::Yes => Some(stored.to_owned()),
        PasswordMatch::YesLegacy => {
            let upgraded = match hash_blocking(plaintext).await {
                Ok(h) => h,
                Err(e) => {
                    tracing::error!(error = %e, "failed to re-hash legacy dashboard password");
                    return Some(stored.to_owned());
                }
            };
            let result = sqlx::query(
                "UPDATE dashboard_auth SET password_hash = ?1 WHERE id = 1 AND password_hash = ?2",
            )
            .bind(&upgraded)
            .bind(stored)
            .execute(pool)
            .await;
            match result {
                Ok(r) if r.rows_affected() == 1 => {
                    tracing::info!("upgraded the dashboard password hash from SHA-256 to argon2id");
                    Some(upgraded)
                }
                Ok(_) => Some(stored.to_owned()),
                Err(e) => {
                    tracing::error!(error = %e, "failed to store upgraded dashboard password hash");
                    Some(stored.to_owned())
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Login cookie
// ---------------------------------------------------------------------------

static COOKIE_KEY: LazyLock<[u8; 32]> = LazyLock::new(|| {
    let mut key = [0u8; 32];
    getrandom::getrandom(&mut key).expect("getrandom must succeed on supported platforms");
    key
});

fn cookie_mac(stored_hash: &str, expires: u64) -> Hmac<Sha256> {
    let mut mac = Hmac::<Sha256>::new_from_slice(&*COOKIE_KEY).expect("HMAC accepts any key length");
    mac.update(stored_hash.as_bytes());
    mac.update(b"|");
    mac.update(expires.to_string().as_bytes());
    mac
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Cookie value for a login against `stored_hash`, valid for [`LOGIN_TTL`].
pub fn login_cookie_value(stored_hash: &str) -> String {
    login_cookie_value_until(stored_hash, unix_now() + LOGIN_TTL.as_secs())
}

fn login_cookie_value_until(stored_hash: &str, expires: u64) -> String {
    let tag = cookie_mac(stored_hash, expires).finalize().into_bytes();
    let hex: String = tag.iter().map(|b| format!("{b:02x}")).collect();
    format!("{expires}.{hex}")
}

/// True when `value` is an unexpired login cookie for `stored_hash`.
pub fn login_cookie_valid(value: &str, stored_hash: &str) -> bool {
    let Some((expires, hex)) = value.split_once('.') else {
        return false;
    };
    let Ok(expires) = expires.parse::<u64>() else {
        return false;
    };
    if expires <= unix_now() || hex.len() != 64 {
        return false;
    }
    let Some(tag) = (0..32)
        .map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok())
        .collect::<Option<Vec<u8>>>()
    else {
        return false;
    };
    cookie_mac(stored_hash, expires).verify_slice(&tag).is_ok()
}

/// `Set-Cookie` values for a successful login: the new cookie, and an
/// expired legacy cookie so browsers drop the old plaintext password.
pub fn login_set_cookies(stored_hash: &str) -> [String; 2] {
    [
        format!(
            "{LOGIN_COOKIE_NAME}={}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}",
            login_cookie_value(stored_hash),
            LOGIN_TTL.as_secs()
        ),
        format!("{LEGACY_PASSWORD_COOKIE_NAME}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0"),
    ]
}

// ---------------------------------------------------------------------------
// Failed-attempt throttle
// ---------------------------------------------------------------------------

/// Failed attempts allowed per client IP in one window.
const MAX_FAILURES: u32 = 5;
/// After `MAX_FAILURES`, the IP is refused until its window ends.
const FAILURE_WINDOW: Duration = Duration::from_secs(300);

/// Per-IP count of failed password checks. All password checks share
/// [`THROTTLE`]: login, password change, and header auth in `require_auth`.
pub struct Throttle {
    failures: Mutex<HashMap<Option<IpAddr>, (u32, Instant)>>,
}

pub static THROTTLE: LazyLock<Throttle> = LazyLock::new(Throttle::new);

impl Throttle {
    pub fn new() -> Self {
        Self {
            failures: Mutex::new(HashMap::new()),
        }
    }

    /// True when `ip` has used up its failed attempts for this window.
    pub fn blocked(&self, ip: Option<IpAddr>) -> bool {
        let mut map = self.failures.lock().unwrap_or_else(|e| e.into_inner());
        match map.get(&ip) {
            Some((_, since)) if since.elapsed() >= FAILURE_WINDOW => {
                map.remove(&ip);
                false
            }
            Some((count, _)) => *count >= MAX_FAILURES,
            None => false,
        }
    }

    pub fn record_failure(&self, ip: Option<IpAddr>) {
        let mut map = self.failures.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() > 4096 {
            map.retain(|_, (_, since)| since.elapsed() < FAILURE_WINDOW);
        }
        let entry = map.entry(ip).or_insert((0, Instant::now()));
        if entry.1.elapsed() >= FAILURE_WINDOW {
            *entry = (0, Instant::now());
        }
        entry.0 += 1;
    }

    pub fn record_success(&self, ip: Option<IpAddr>) {
        self.failures
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&ip);
    }
}

impl Default for Throttle {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argon2id_hashes_are_salted_and_verify() {
        let a = hash_password("correct horse").unwrap();
        let b = hash_password("correct horse").unwrap();
        assert!(a.starts_with("$argon2id$"), "{a}");
        assert_ne!(a, b, "each hash must use a fresh salt");
        assert_eq!(verify_password("correct horse", &a), PasswordMatch::Yes);
        assert_eq!(verify_password("wrong", &a), PasswordMatch::No);
    }

    #[test]
    fn legacy_sha256_hashes_still_verify_and_ask_for_upgrade() {
        let legacy = hash_token("old-password");
        assert_eq!(verify_password("old-password", &legacy), PasswordMatch::YesLegacy);
        assert_eq!(verify_password("other", &legacy), PasswordMatch::No);
        assert_eq!(verify_password("old-password", "not-a-hash"), PasswordMatch::No);
    }

    #[test]
    fn login_cookie_round_trips_and_rejects_tampering() {
        let hash = "$argon2id$v=19$m=19456,t=2,p=1$c2FsdA$aGFzaA";
        let value = login_cookie_value(hash);
        assert!(login_cookie_valid(&value, hash));
        assert!(
            !login_cookie_valid(&value, "$argon2id$other"),
            "password change must invalidate"
        );
        let (expires, tag) = value.split_once('.').unwrap();
        let later = format!("{}.{tag}", expires.parse::<u64>().unwrap() + 1);
        assert!(!login_cookie_valid(&later, hash), "expiry is signed");
        assert!(!login_cookie_valid("", hash));
        assert!(!login_cookie_valid("123.abc", hash));
        assert!(!login_cookie_valid("correct horse", hash));
    }

    #[test]
    fn expired_login_cookie_is_rejected() {
        let hash = "h";
        let value = login_cookie_value_until(hash, unix_now() - 1);
        assert!(!login_cookie_valid(&value, hash));
    }

    #[test]
    fn throttle_blocks_after_max_failures_per_ip() {
        let t = Throttle::new();
        let a: Option<IpAddr> = Some("203.0.113.5".parse().unwrap());
        let b: Option<IpAddr> = Some("203.0.113.6".parse().unwrap());
        for _ in 0..MAX_FAILURES {
            assert!(!t.blocked(a));
            t.record_failure(a);
        }
        assert!(t.blocked(a));
        assert!(!t.blocked(b), "other clients are not affected");
        t.record_success(a);
        assert!(!t.blocked(a));
    }
}
