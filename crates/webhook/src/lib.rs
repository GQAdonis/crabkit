//! Webhook delivery, wire-compatible with livekit-server:
//! `POST <url>` with protojson (camelCase, defaults omitted) body,
//! `Content-Type: application/webhook+json`, and a bare-JWT `Authorization`
//! header whose `sha256` claim is the base64 SHA-256 of the body.

use std::time::Duration;

use base64::Engine;
use crabkit_auth::{AccessToken, ClaimGrants};
use crabkit_proto::WebhookEvent;
use crossfire::mpsc::List;
use crossfire::{AsyncRx, MTx};

const CONTENT_TYPE: &str = "application/webhook+json";
const TOKEN_TTL: Duration = Duration::from_secs(5 * 60);
const ATTEMPTS: u32 = 3;

#[derive(Clone)]
pub struct WebhookConfig {
    pub urls: Vec<String>,
    pub api_key: String,
    pub api_secret: String,
}

/// A per-event destination besides the configured URLs (LiveKit
/// `WithExtraWebhooks`, e.g. an egress request's `webhooks`).
#[derive(Clone, Debug)]
pub struct ExtraWebhook {
    pub url: String,
    pub api_key: String,
    pub api_secret: String,
}

struct Queued {
    ev: WebhookEvent,
    extra: Vec<ExtraWebhook>,
}

/// Cloneable, `Send` handle used by every shard to queue events.
#[derive(Clone)]
pub struct Notifier {
    tx: MTx<List<Queued>>,
}

impl Notifier {
    pub fn notify(&self, ev: WebhookEvent) {
        let _ = self.tx.send(Queued { ev, extra: Vec::new() });
    }

    /// Also deliver to `extra` (each signed with its own key).
    pub fn notify_with(&self, ev: WebhookEvent, extra: Vec<ExtraWebhook>) {
        let _ = self.tx.send(Queued { ev, extra });
    }
}

/// Receiving end of the notifier queue; hand it to [`run_worker`].
pub struct Queue(AsyncRx<List<Queued>>);

/// Create the notifier handle and its queue.
pub fn channel() -> (Notifier, Queue) {
    let (tx, rx) = crossfire::mpsc::unbounded_async::<Queued>();
    (Notifier { tx }, Queue(rx))
}

/// Deliver queued events in order. Run on a compio runtime.
pub async fn run_worker(cfg: WebhookConfig, queue: Queue) {
    worker(cfg, queue.0).await
}

/// Body + Authorization header value for one event.
pub fn sign(cfg: &WebhookConfig, ev: &WebhookEvent) -> Option<(Vec<u8>, String)> {
    let body = crabkit_protojson::to_vec(ev, crabkit_protojson::Style::Compact).ok()?;
    let digest = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, &body);
    let sha = base64::engine::general_purpose::STANDARD.encode(digest.as_ref());
    let token = AccessToken::new(&cfg.api_key, &cfg.api_secret)
        .ttl(TOKEN_TTL)
        .grants(ClaimGrants { sha256: sha, ..Default::default() })
        .to_jwt();
    Some((body, token))
}

/// rustls needs a process-wide crypto provider; use aws-lc-rs (already used
/// for DTLS and JWTs). Idempotent.
pub fn install_crypto_provider() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
}

async fn worker(cfg: WebhookConfig, rx: AsyncRx<List<Queued>>) {
    install_crypto_provider();
    let mut client: Option<cyper::Client> = None;
    while let Ok(Queued { ev, extra }) = rx.recv().await {
        if cfg.urls.is_empty() && extra.is_empty() {
            continue;
        }
        if client.is_none() {
            match cyper::Client::builder().build() {
                Ok(c) => client = Some(c),
                Err(e) => {
                    tracing::error!("webhook client: {e}");
                    continue;
                }
            }
        }
        let client = client.as_ref().expect("built above");
        if !cfg.urls.is_empty() {
            if let Some((body, token)) = sign(&cfg, &ev) {
                for url in &cfg.urls {
                    deliver(client, url, &body, &token, &ev.event).await;
                }
            }
        }
        for x in &extra {
            let c = WebhookConfig { urls: Vec::new(), api_key: x.api_key.clone(), api_secret: x.api_secret.clone() };
            if let Some((body, token)) = sign(&c, &ev) {
                deliver(client, &x.url, &body, &token, &ev.event).await;
            }
        }
    }
}

async fn deliver(client: &cyper::Client, url: &str, body: &[u8], token: &str, event: &str) {
    for attempt in 0..ATTEMPTS {
        match post(client, url, body, token).await {
            Ok(()) => return,
            Err(e) => {
                tracing::warn!(url, event, attempt, "webhook failed: {e}");
                compio::time::sleep(Duration::from_millis(250 << attempt)).await;
            }
        }
    }
}

async fn post(client: &cyper::Client, url: &str, body: &[u8], token: &str) -> Result<(), String> {
    let resp = client
        .request(http::Method::POST, url)
        .map_err(|e| e.to_string())?
        .header("content-type", CONTENT_TYPE)
        .map_err(|e| e.to_string())?
        .header("authorization", token)
        .map_err(|e| e.to_string())?
        .header("user-agent", "LiveKit")
        .map_err(|e| e.to_string())?
        .body(body.to_vec())
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = resp.status();
    if status.is_success() { Ok(()) } else { Err(format!("status {status}")) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signature_matches_body() {
        let cfg = WebhookConfig { urls: vec![], api_key: "k".into(), api_secret: "s".into() };
        let ev = WebhookEvent { event: "room_started".into(), ..Default::default() };
        let (body, token) = sign(&cfg, &ev).unwrap();
        let keys = std::collections::HashMap::from([("k".to_owned(), crabkit_auth::VerificationKey::secret("s"))]);
        let v = crabkit_auth::verify_token(&token, &keys).unwrap();
        let digest = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, &body);
        assert_eq!(v.grants.sha256, base64::engine::general_purpose::STANDARD.encode(digest.as_ref()));
        assert!(String::from_utf8(body).unwrap().contains("\"event\":\"room_started\""));
    }
}
