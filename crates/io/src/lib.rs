//! LiveKit's IOInfo service and the state it owns.
//!
//! Egress, ingress and SIP workers report to the server over psrpc
//! (`rpc.IOInfo`); the server keeps their state in Redis under the exact keys
//! livekit-server uses, so workers, `lk` and mixed clusters agree:
//!
//! | key | type | contents |
//! |---|---|---|
//! | `egress` | hash | egress id → `EgressInfo` |
//! | `ended_egress` | hash | egress id → `room|endedAt` (swept after 24 h) |
//! | `egress:room:<room>` | set | egress ids of a room |
//! | `ingress` | hash | ingress id → `IngressInfo` (without state) |
//! | `{ingress}_stream_key` | hash | stream key → ingress id |
//! | `{ingress}_state:<id>` | string | `IngressState` |
//! | `room_{ingress}:<room>` | set | ingress ids of a room |
//! | `sip_trunk`, `sip_inbound_trunk`, `sip_outbound_trunk`, `sip_dispatch_rule` | hash | id → info |
//!
//! Webhooks (`egress_*`, `ingress_*`) are emitted from the state reports.

pub mod egress;
pub mod ingress;
pub mod server;
pub mod sip;

use std::rc::Rc;

use crabkit_proto as pb;
use crabkit_psrpc::{Code, Error};

/// What the IOInfo handlers need (shard-local).
pub struct Io {
    pub redis: crabkit_redis::Client,
    pub webhooks: crabkit_webhook::Notifier,
    /// api key → secret, for per-egress webhook signing
    pub secrets: std::collections::HashMap<String, String>,
    /// `webhook.api_key` and its secret (signs extra webhooks without a key)
    pub webhook_key: Option<(String, String)>,
}

pub type IoRef = Rc<Io>;

pub fn not_connected(what: &str) -> Error {
    Error::new(Code::Internal, format!("{what} not connected (redis required)"))
}

pub(crate) fn redis_err(e: crabkit_redis::Error) -> Error {
    Error::new(Code::Internal, e.to_string())
}

pub(crate) fn decode_err(e: impl std::fmt::Display) -> Error {
    Error::new(Code::Internal, e.to_string())
}

const ALPHABET: &[u8; 57] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";

/// LiveKit `guid.New`: `prefix` + 12 base57 characters.
pub fn guid(prefix: &str) -> String {
    let mut s = String::with_capacity(prefix.len() + 12);
    s.push_str(prefix);
    for _ in 0..12 {
        s.push(ALPHABET[fastrand::usize(..ALPHABET.len())] as char);
    }
    s
}

pub(crate) fn unix_nanos() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as i64)
}

pub(crate) fn unix_secs() -> i64 {
    unix_nanos() / 1_000_000_000
}

impl Io {
    /// Queue a webhook (`toMinimalRoomProto`: room carries only sid and name).
    pub fn webhook(&self, event: &str, room_sid: &str, room_name: &str, f: impl FnOnce(&mut pb::WebhookEvent)) {
        let mut ev = pb::WebhookEvent {
            event: event.to_owned(),
            id: guid("EV_"),
            created_at: unix_secs(),
            ..Default::default()
        };
        ev.room = Some(pb::Room { sid: room_sid.to_owned(), name: room_name.to_owned(), ..Default::default() });
        f(&mut ev);
        self.webhooks.notify(ev);
    }

    /// Resolve request-level webhooks (`WebhookConfig.signing_key` names an
    /// API key of this server).
    pub fn extra_webhooks(&self, whs: &[pb::WebhookConfig]) -> Vec<crabkit_webhook::ExtraWebhook> {
        whs.iter()
            .filter_map(|w| {
                let (key, secret) = if w.signing_key.is_empty() {
                    self.webhook_key.clone()?
                } else {
                    (w.signing_key.clone(), self.secrets.get(&w.signing_key)?.clone())
                };
                Some(crabkit_webhook::ExtraWebhook { url: w.url.clone(), api_key: key, api_secret: secret })
            })
            .collect()
    }
}
