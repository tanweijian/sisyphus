//! Process-local first-run credentials. Nothing here is persisted or logged.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};

use crate::auth::{generate_session_id, token_hash};
use crate::credentials::generate_setup_token;

/// Setup authorization cookie, scoped to the setup API only.
pub const COOKIE_NAME: &str = "sisyphus_setup";
/// Authorization lifetime in seconds.
pub const TTL_SECS: i64 = 10 * 60;
const FAILURE_LIMIT: u32 = 5;
const COOLDOWN_MS: i64 = 60_000;

#[derive(Default)]
struct Inner {
    startup_token: Option<String>,
    token_hash: Option<String>,
    grants: HashMap<String, i64>,
    failures: HashMap<IpAddr, (u32, i64)>,
}

/// Shared, process-local Setup authority. Debug deliberately redacts its secrets.
#[derive(Clone, Default)]
pub struct SetupAccess(Arc<Mutex<Inner>>);

impl std::fmt::Debug for SetupAccess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SetupAccess([redacted])")
    }
}

/// Result of a token verification attempt.
pub enum VerifyResult {
    /// A fresh, short-lived cookie value.
    Granted(String),
    /// Wrong token. No information about the expected token is returned.
    Invalid,
    /// Too many failures from this direct peer.
    Limited(i64),
}

impl SetupAccess {
    /// Generate a token with at least 256 bits of entropy for an uninitialized server run.
    pub fn new() -> Self {
        let token = generate_setup_token();
        Self(Arc::new(Mutex::new(Inner {
            token_hash: Some(token_hash(&token)),
            startup_token: Some(token),
            ..Inner::default()
        })))
    }

    /// Return the startup token once. Only the startup output should call this.
    pub fn take_startup_token(&self) -> Option<String> {
        self.0.lock().expect("setup lock").startup_token.take()
    }

    /// Exchange the deployment token for a browser-only Setup grant.
    pub fn verify(&self, candidate: &str, peer: IpAddr, now: i64) -> VerifyResult {
        let mut inner = self.0.lock().expect("setup lock");
        if let Some((_, until)) = inner.failures.get(&peer)
            && *until > now
        {
            return VerifyResult::Limited(*until - now);
        }
        let expected = inner.token_hash.as_deref().unwrap_or("");
        let actual = token_hash(candidate);
        let valid = expected.len() == actual.len()
            && expected
                .bytes()
                .zip(actual.bytes())
                .fold(0u8, |diff, (a, b)| diff | (a ^ b))
                == 0
            && inner.token_hash.is_some();
        if valid {
            inner.failures.remove(&peer);
            inner.grants.retain(|_, expiry| *expiry > now);
            let grant = generate_session_id();
            inner
                .grants
                .insert(token_hash(&grant), now + TTL_SECS * 1000);
            VerifyResult::Granted(grant)
        } else {
            if inner.failures.len() > 4096 {
                inner.failures.retain(|_, (_, until)| *until > now);
            }
            let failure = inner.failures.entry(peer).or_insert((0, 0));
            failure.0 = failure.0.saturating_add(1);
            if failure.0 >= FAILURE_LIMIT {
                failure.1 = now + COOLDOWN_MS;
                failure.0 = 0;
            }
            VerifyResult::Invalid
        }
    }

    /// Check a short-lived grant without extending its lifetime.
    pub fn authorized(&self, grant: &str, now: i64) -> bool {
        let inner = self.0.lock().expect("setup lock");
        inner.token_hash.is_some()
            && inner
                .grants
                .get(&token_hash(grant))
                .is_some_and(|expiry| *expiry > now)
    }

    /// Revoke every Setup credential after the database transaction commits.
    pub fn invalidate(&self) {
        let mut inner = self.0.lock().expect("setup lock");
        inner.startup_token = None;
        inner.token_hash = None;
        inner.grants.clear();
        inner.failures.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_grant_expires_and_completion_revokes_it() {
        let access = SetupAccess::new();
        let token = access.take_startup_token().unwrap();
        assert_eq!(token.len(), 43, "at least 256 random bits in base62");
        assert!(token.bytes().all(|byte| byte.is_ascii_alphanumeric()));
        let VerifyResult::Granted(grant) =
            access.verify(&token, IpAddr::from([127, 0, 0, 1]), 1_000)
        else {
            panic!("valid deployment token must grant Setup access");
        };
        assert!(access.authorized(&grant, 1_000 + TTL_SECS * 1000 - 1));
        assert!(!access.authorized(&grant, 1_000 + TTL_SECS * 1000));
        access.invalidate();
        assert!(!access.authorized(&grant, 1_000));
    }
}
