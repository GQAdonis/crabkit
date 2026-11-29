//! Minimal, allocation-light JWT implementation for LiveKit access tokens.
//!
//! Supports exactly what LiveKit accepts: `HS256` (v1 API keys) and `EdDSA`
//! (v2 keys, `typ = livekit-v2+jwt`, `kid == iss`). Crypto is aws-lc-rs.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use aws_lc_rs::{hmac, signature};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use serde::{Deserialize, Serialize};

use crate::grants::ClaimGrants;

/// Clock-skew leeway applied to `exp`/`nbf`, same as LiveKit.
pub const LEEWAY: Duration = Duration::from_secs(60);
pub const TOKEN_TYPE_V2: &str = "livekit-v2+jwt";
const DEFAULT_TTL: Duration = Duration::from_secs(6 * 3600);

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum AuthError {
    #[error("malformed token")]
    Malformed,
    #[error("unsupported signing algorithm")]
    UnsupportedAlg,
    #[error("api key not found")]
    UnknownKey,
    #[error("invalid signature")]
    BadSignature,
    #[error("token is expired")]
    Expired,
    #[error("token is not valid yet")]
    NotYetValid,
    #[error("token has no expiration")]
    MissingExpiry,
    #[error("key id mismatch")]
    KeyIdMismatch,
    #[error("token type mismatch")]
    TokenTypeMismatch,
}

/// Secret material for one API key.
#[allow(clippy::large_enum_variant)] // built once per key / event; boxing buys nothing
#[derive(Clone)]
pub enum VerificationKey {
    /// v1: shared HMAC secret.
    Secret(hmac::Key),
    /// v2: Ed25519 public key.
    Ed25519(Box<[u8]>),
}

impl VerificationKey {
    pub fn secret(secret: &str) -> Self {
        Self::Secret(hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes()))
    }
}

impl std::fmt::Debug for VerificationKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Secret(_) => "Secret(..)",
            Self::Ed25519(_) => "Ed25519(..)",
        })
    }
}

/// Looks up verification material by API key.
pub trait KeyProvider {
    fn key(&self, api_key: &str) -> Option<&VerificationKey>;
}

impl<S: std::hash::BuildHasher> KeyProvider for std::collections::HashMap<String, VerificationKey, S> {
    fn key(&self, api_key: &str) -> Option<&VerificationKey> {
        self.get(api_key)
    }
}

#[derive(Deserialize)]
struct Header<'a> {
    #[serde(borrow)]
    alg: &'a str,
    #[serde(default, borrow)]
    typ: Option<&'a str>,
    #[serde(default, borrow)]
    kid: Option<&'a str>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Registered {
    iss: String,
    sub: String,
    jti: String,
    exp: Option<i64>,
    nbf: Option<i64>,
    iat: Option<i64>,
}

/// Registered claims + LiveKit grants, flattened as in the Go `tokenClaims`.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(default)]
pub struct Claims {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub iss: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub sub: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub jti: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exp: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nbf: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub iat: Option<i64>,
    #[serde(flatten)]
    pub grants: ClaimGrants,
}

/// A verified token.
#[derive(Debug, Clone)]
pub struct Verified {
    pub api_key: String,
    pub grants: ClaimGrants,
    /// `exp` claim (unix seconds)
    pub expires_at: i64,
}

fn now_secs() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// Decoded parts of a JWT before signature verification. Exposed so callers can
/// read the API key (issuer) to pick a key provider.
pub struct UnverifiedToken<'a> {
    signing_input: &'a str,
    signature: Vec<u8>,
    alg: Alg,
    typ: Option<String>,
    kid: Option<String>,
    claims: Claims,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Alg {
    Hs256,
    EdDsa,
}

impl<'a> UnverifiedToken<'a> {
    pub fn parse(raw: &'a str) -> Result<Self, AuthError> {
        let raw = raw.trim();
        let (signing_input, sig_b64) = raw.rsplit_once('.').ok_or(AuthError::Malformed)?;
        let (header_b64, payload_b64) =
            signing_input.split_once('.').ok_or(AuthError::Malformed)?;

        let header_json = B64.decode(header_b64).map_err(|_| AuthError::Malformed)?;
        let header: Header<'_> =
            sonic_rs::from_slice(&header_json).map_err(|_| AuthError::Malformed)?;
        let alg = match header.alg {
            "HS256" => Alg::Hs256,
            "EdDSA" => Alg::EdDsa,
            _ => return Err(AuthError::UnsupportedAlg),
        };
        let typ = header.typ.map(str::to_owned);
        let kid = header.kid.map(str::to_owned);

        let payload = B64.decode(payload_b64).map_err(|_| AuthError::Malformed)?;
        // Two passes instead of `#[serde(flatten)]`: flatten buffers through serde's
        // `Content`, which can't carry sonic's lazy raw values (`roomConfig`).
        let reg: Registered = sonic_rs::from_slice(&payload).map_err(|_| AuthError::Malformed)?;
        let grants: ClaimGrants =
            sonic_rs::from_slice(&payload).map_err(|_| AuthError::Malformed)?;
        let mut claims = Claims {
            iss: reg.iss,
            sub: reg.sub,
            jti: reg.jti,
            exp: reg.exp,
            nbf: reg.nbf,
            iat: reg.iat,
            grants,
        };
        let signature = B64.decode(sig_b64).map_err(|_| AuthError::Malformed)?;

        // identity is `sub`, falling back to `jti` (older SDKs)
        claims.grants.identity = if claims.sub.is_empty() {
            claims.jti.clone()
        } else {
            claims.sub.clone()
        };
        Ok(Self { signing_input, signature, alg, typ, kid, claims })
    }

    pub fn api_key(&self) -> &str {
        &self.claims.iss
    }

    pub fn identity(&self) -> &str {
        &self.claims.grants.identity
    }

    /// Verify signature and time validity, consuming the token.
    pub fn verify(self, key: &VerificationKey) -> Result<Verified, AuthError> {
        self.verify_at(key, now_secs())
    }

    pub fn verify_at(self, key: &VerificationKey, now: i64) -> Result<Verified, AuthError> {
        match (self.alg, key) {
            (Alg::Hs256, VerificationKey::Secret(k)) => {
                hmac::verify(k, self.signing_input.as_bytes(), &self.signature)
                    .map_err(|_| AuthError::BadSignature)?;
            }
            (Alg::EdDsa, VerificationKey::Ed25519(pk)) => {
                signature::UnparsedPublicKey::new(&signature::ED25519, pk)
                    .verify(self.signing_input.as_bytes(), &self.signature)
                    .map_err(|_| AuthError::BadSignature)?;
                if self.kid.as_deref() != Some(self.claims.iss.as_str()) {
                    return Err(AuthError::KeyIdMismatch);
                }
                if self.typ.as_deref() != Some(TOKEN_TYPE_V2) {
                    return Err(AuthError::TokenTypeMismatch);
                }
            }
            _ => return Err(AuthError::UnsupportedAlg),
        }
        let leeway = LEEWAY.as_secs() as i64;
        let exp = self.claims.exp.ok_or(AuthError::MissingExpiry)?;
        if now - leeway >= exp {
            return Err(AuthError::Expired);
        }
        if let Some(nbf) = self.claims.nbf
            && now + leeway < nbf
        {
            return Err(AuthError::NotYetValid);
        }
        Ok(Verified { api_key: self.claims.iss, grants: self.claims.grants, expires_at: exp })
    }
}

/// Parse and verify in one step, looking the key up by issuer.
pub fn verify_token(raw: &str, keys: &impl KeyProvider) -> Result<Verified, AuthError> {
    let token = UnverifiedToken::parse(raw)?;
    let key = keys.key(token.api_key()).ok_or(AuthError::UnknownKey)?;
    token.verify(key)
}

/// Builder for HS256 access tokens (used for webhooks, tests and tooling).
#[derive(Debug, Clone)]
pub struct AccessToken {
    api_key: String,
    secret: String,
    grants: ClaimGrants,
    ttl: Duration,
}

impl AccessToken {
    pub fn new(api_key: impl Into<String>, secret: impl Into<String>) -> Self {
        Self {
            api_key: api_key.into(),
            secret: secret.into(),
            grants: ClaimGrants::default(),
            ttl: DEFAULT_TTL,
        }
    }

    pub fn identity(mut self, identity: impl Into<String>) -> Self {
        self.grants.identity = identity.into();
        self
    }

    pub fn ttl(mut self, ttl: Duration) -> Self {
        self.ttl = ttl;
        self
    }

    pub fn grants(mut self, grants: ClaimGrants) -> Self {
        self.grants = grants;
        self
    }

    pub fn grants_mut(&mut self) -> &mut ClaimGrants {
        &mut self.grants
    }

    pub fn to_jwt(&self) -> String {
        let now = now_secs();
        let claims = Claims {
            iss: self.api_key.clone(),
            sub: self.grants.identity.clone(),
            jti: String::new(),
            exp: Some(now + self.ttl.as_secs() as i64),
            nbf: Some(now),
            iat: Some(now),
            grants: ClaimGrants { identity: String::new(), ..self.grants.clone() },
        };
        let payload = sonic_rs::to_vec(&claims).expect("claims serialize");
        let mut out = String::with_capacity(64 + payload.len() * 4 / 3 + 48);
        B64.encode_string(br#"{"alg":"HS256","typ":"JWT"}"#, &mut out);
        out.push('.');
        B64.encode_string(&payload, &mut out);
        let key = hmac::Key::new(hmac::HMAC_SHA256, self.secret.as_bytes());
        let tag = hmac::sign(&key, out.as_bytes());
        out.push('.');
        B64.encode_string(tag.as_ref(), &mut out);
        out
    }
}

#[cfg(test)]
mod fuzz {
    use super::*;

    /// Random and mutated tokens: parse and verify must fail cleanly.
    #[test]
    fn fuzz_tokens() {
        let iters = std::env::var("FUZZ_ITERS").ok().and_then(|v| v.parse().ok()).unwrap_or(20_000usize);
        let mut rng = fastrand::Rng::new();
        let key = VerificationKey::secret("secret");
        let good = AccessToken::new("key", "secret").identity("alice").to_jwt();
        let alphabet = b"ABCDEFabcdef0123456789-_.=+/{}\":,eyJ";
        for _ in 0..iters {
            let mut t = good.clone().into_bytes();
            match rng.u8(..3) {
                0 => {
                    for _ in 0..rng.usize(1..6) {
                        let i = rng.usize(..t.len());
                        t[i] = alphabet[rng.usize(..alphabet.len())];
                    }
                }
                1 => t.truncate(rng.usize(..=t.len())),
                _ => t = (0..rng.usize(..400)).map(|_| alphabet[rng.usize(..alphabet.len())]).collect(),
            }
            let s = String::from_utf8_lossy(&t);
            if let Ok(u) = UnverifiedToken::parse(&s) {
                let _ = u.verify(&key);
            }
        }
    }
}
