//! Stateless TURN credentials derived from the API secret (LiveKit's scheme,
//! with URL-safe base64 instead of base62):
//!
//! - username = b64(`<api key>|<identity>|<expiry unix s>`)
//! - password = b64(SHA-256(`<secret>|<identity>|<expiry>`))
//!
//! The expiry only gates new allocations; requests on an existing allocation
//! keep working so long sessions can refresh past it.

use std::collections::HashMap;
use std::sync::Arc;

use aws_lc_rs::digest;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;

#[derive(Debug, Clone)]
pub struct Credentials {
    secrets: Arc<HashMap<String, String>>,
    ttl_s: u64,
}

impl Credentials {
    pub fn new(secrets: HashMap<String, String>, ttl_s: u64) -> Self {
        Self { secrets: Arc::new(secrets), ttl_s: if ttl_s == 0 { 300 } else { ttl_s } }
    }

    fn password(secret: &str, identity: &str, expiry: u64) -> String {
        let d = digest::digest(&digest::SHA256, format!("{secret}|{identity}|{expiry}").as_bytes());
        B64.encode(d.as_ref())
    }

    /// Credentials for `identity` authenticated with `api_key`.
    pub fn issue(&self, api_key: &str, identity: &str, now_s: u64) -> Option<(String, String)> {
        let secret = self.secrets.get(api_key)?;
        let expiry = now_s + self.ttl_s;
        let username = B64.encode(format!("{api_key}|{identity}|{expiry}"));
        Some((username, Self::password(secret, identity, expiry)))
    }

    /// The password `username` must prove, and the per-user quota key.
    pub fn password_for(&self, username: &str, allocating: bool, now_s: u64) -> Option<(String, String)> {
        let raw = String::from_utf8(B64.decode(username).ok()?).ok()?;
        let (api_key, rest) = raw.split_once('|')?;
        let (identity, expiry) = rest.rsplit_once('|')?;
        let expiry: u64 = expiry.parse().ok()?;
        if allocating && now_s > expiry {
            return None;
        }
        let secret = self.secrets.get(api_key)?;
        Some((format!("{api_key}|{identity}"), Self::password(secret, identity, expiry)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issue_and_verify() {
        let c = Credentials::new(HashMap::from([("key".into(), "secret".into())]), 300);
        let (u, p) = c.issue("key", "alice|with|pipes", 1_000).unwrap();
        assert_eq!(c.password_for(&u, true, 1_200), Some(("key|alice|with|pipes".into(), p.clone())));
        // expired: no new allocation, existing ones keep refreshing
        assert_eq!(c.password_for(&u, true, 1_301), None);
        assert_eq!(c.password_for(&u, false, 9_999).map(|x| x.1), Some(p));
        assert!(c.issue("nope", "a", 0).is_none());
        assert!(c.password_for("!!", false, 0).is_none());
    }
}
