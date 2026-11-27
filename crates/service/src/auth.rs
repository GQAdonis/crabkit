//! Request authentication (LiveKit `APIKeyAuthMiddleware` semantics).

use crabkit_auth::{AuthError, Verified, verify_token};
use crabkit_http::{Request, Response};

use crate::ctx::ServiceConfig;

/// `Ok(None)` = no token presented (handlers decide what that means).
/// `Err(resp)` = plain-text 401 like LiveKit's middleware.
pub fn authenticate(svc: &ServiceConfig, req: &Request) -> Result<Option<Verified>, Response> {
    let token = match req.header("authorization") {
        Some(h) => match h.strip_prefix("Bearer ").or_else(|| h.strip_prefix("bearer ")) {
            Some(t) => t.trim().to_owned(),
            None => {
                return Err(Response::text(401, "invalid authorization header. Must start with Bearer "));
            }
        },
        None => match req.query_param("access_token") {
            Some(t) => t.into_owned(),
            None => return Ok(None),
        },
    };
    match verify_token(&token, &svc.keys) {
        Ok(v) => Ok(Some(v)),
        Err(AuthError::UnknownKey) => Err(Response::text(401, "invalid API key")),
        Err(AuthError::Malformed) => Err(Response::text(401, "invalid authorization token")),
        Err(e) => Err(Response::text(401, format!("invalid authorization token: {e}"))),
    }
}
