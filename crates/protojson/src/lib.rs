//! protojson for LiveKit messages.
//!
//! LiveKit uses two JSON dialects of the same messages:
//! - [`Style::Twirp`]: proto field names, defaults emitted (Twirp server defaults).
//! - [`Style::Compact`]: lowerCamelCase, defaults omitted (webhooks, signal JSON mode).
//!
//! Both are produced from the binary encoding through `prost-reflect` with the
//! embedded descriptor set; serialization/parsing runs on sonic-rs.

use std::sync::OnceLock;

use prost_reflect::{DescriptorPool, DeserializeOptions, DynamicMessage, MessageDescriptor, SerializeOptions};
use crabkit_proto::prost::{Message, Name};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("unknown message type {0}")]
    UnknownType(String),
    #[error("json: {0}")]
    Json(#[from] sonic_rs::Error),
    #[error("protobuf: {0}")]
    Decode(#[from] crabkit_proto::prost::DecodeError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Style {
    /// snake_case names, unpopulated fields emitted.
    Twirp,
    /// lowerCamelCase names, unpopulated fields omitted.
    Compact,
}

fn pool() -> &'static DescriptorPool {
    static POOL: OnceLock<DescriptorPool> = OnceLock::new();
    POOL.get_or_init(|| {
        DescriptorPool::decode(crabkit_proto::DESCRIPTOR_SET).expect("embedded descriptor set is valid")
    })
}

fn descriptor<M: Name>() -> Result<MessageDescriptor, Error> {
    let name = M::full_name();
    pool().get_message_by_name(&name).ok_or(Error::UnknownType(name))
}

/// Serialize `msg` as protojson.
pub fn to_vec<M: Message + Name>(msg: &M, style: Style) -> Result<Vec<u8>, Error> {
    let desc = descriptor::<M>()?;
    let dynamic = DynamicMessage::decode(desc, msg.encode_to_vec().as_slice())?;
    let opts = match style {
        Style::Twirp => SerializeOptions::new().use_proto_field_name(true).skip_default_fields(false),
        Style::Compact => SerializeOptions::new(),
    };
    let mut out = Vec::with_capacity(256);
    let mut ser = sonic_rs::Serializer::new(&mut out);
    dynamic.serialize_with_options(&mut ser, &opts)?;
    Ok(out)
}

/// Parse protojson (either naming style; unknown fields ignored).
pub fn from_slice<M: Message + Name + Default>(json: &[u8]) -> Result<M, Error> {
    let desc = descriptor::<M>()?;
    let mut de = sonic_rs::Deserializer::from_slice(json);
    let opts = DeserializeOptions::new().deny_unknown_fields(false);
    let dynamic = DynamicMessage::deserialize_with_options(desc, &mut de, &opts)?;
    Ok(M::decode(dynamic.encode_to_vec().as_slice())?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crabkit_proto::{ListRoomsResponse, Room, WebhookEvent};

    #[test]
    fn twirp_vs_compact() {
        let room = Room { sid: "RM_x".into(), name: "r".into(), num_participants: 0, creation_time: 5, ..Default::default() };
        let tw = String::from_utf8(to_vec(&ListRoomsResponse { rooms: vec![room.clone()] }, Style::Twirp).unwrap()).unwrap();
        assert!(tw.contains("\"num_participants\":0"), "{tw}");
        assert!(tw.contains("\"creation_time\":\"5\""), "int64 as string: {tw}");
        let ev = WebhookEvent { event: "room_started".into(), room: Some(room), ..Default::default() };
        let c = String::from_utf8(to_vec(&ev, Style::Compact).unwrap()).unwrap();
        assert!(c.contains("\"creationTime\":\"5\"") && !c.contains("numParticipants"), "{c}");
        let back: WebhookEvent = from_slice(c.as_bytes()).unwrap();
        assert_eq!(back, ev);
        let snake: Room = from_slice(br#"{"name":"a","empty_timeout":10,"unknown":1}"#).unwrap();
        assert_eq!(snake.empty_timeout, 10);
    }
}

#[cfg(test)]
mod fuzz {
    /// Mutated and random JSON into the signal request decoder (JSON-mode
    /// WebSocket clients send exactly this).
    #[test]
    fn fuzz_signal_json() {
        let iters = std::env::var("FUZZ_ITERS").ok().and_then(|v| v.parse().ok()).unwrap_or(20_000usize);
        let mut rng = fastrand::Rng::new();
        let seeds: [&[u8]; 4] = [
            br#"{"offer":{"type":"offer","sdp":"v=0"}}"#,
            br#"{"subscription":{"trackSids":["TR_a","TR_b"],"subscribe":true}}"#,
            br#"{"trackSetting":{"trackSids":["TR_a"],"quality":"HIGH","width":640}}"#,
            br#"{"updateMetadata":{"metadata":"m","attributes":{"a":"b"}},"ping":"123"}"#,
        ];
        let alphabet = b"{}[]\":,0123456789.-+eEtrufalsn \\u\"abc";
        for _ in 0..iters {
            let mut b = seeds[rng.usize(..seeds.len())].to_vec();
            for _ in 0..rng.usize(1..8) {
                match rng.u8(..3) {
                    0 if !b.is_empty() => {
                        let i = rng.usize(..b.len());
                        b[i] = alphabet[rng.usize(..alphabet.len())];
                    }
                    1 => {
                        let i = rng.usize(..=b.len());
                        b.insert(i, alphabet[rng.usize(..alphabet.len())]);
                    }
                    _ => b.truncate(rng.usize(..=b.len())),
                }
            }
            let _ = super::from_slice::<crabkit_proto::SignalRequest>(&b);
        }
    }
}
