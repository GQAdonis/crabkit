//! `internal.Msg` envelopes: type URL, value (optionally gzip'd), local channel.

use std::io::{Read, Write};

use bytes::Bytes;
use prost::{Message, Name};

use crate::internal::{Compression, Content, Msg};

const TYPE_PREFIX: &str = "type.googleapis.com/";

/// Compression settings (psrpc `CompressionOpts`; quality 0 = never compress).
#[derive(Debug, Clone, Copy)]
pub struct Compress {
    pub quality: u32,
    pub threshold: usize,
    /// cap on a decompressed payload (0 = unlimited)
    pub max_size: usize,
}

impl Default for Compress {
    fn default() -> Self {
        Self { quality: 0, threshold: 1024, max_size: 0 }
    }
}

pub fn encode<M: Message + Name>(msg: &M, local: &str, c: &Compress) -> Vec<u8> {
    let raw = msg.encode_to_vec();
    let mut env = Msg {
        type_url: format!("{TYPE_PREFIX}{}", M::full_name()),
        value: Bytes::new(),
        channel: local.to_owned(),
        compression: Compression::None as i32,
    };
    if c.quality > 0 && raw.len() >= c.threshold {
        let mut gz = flate2::write::GzEncoder::new(Vec::with_capacity(raw.len() / 2), flate2::Compression::new(c.quality.min(9)));
        if gz.write_all(&raw).is_ok()
            && let Ok(z) = gz.finish()
                && z.len() < raw.len() {
                    env.value = z.into();
                    env.compression = Compression::Gzip as i32;
                }
    }
    if env.value.is_empty() {
        env.value = raw.into();
    }
    env.encode_to_vec()
}

/// An envelope around an already encoded message of type `type_name`.
pub fn encode_raw(type_name: &str, value: &[u8], local: &str, _c: &Compress) -> Vec<u8> {
    Msg {
        type_url: format!("{TYPE_PREFIX}{type_name}"),
        value: Bytes::copy_from_slice(value),
        channel: local.to_owned(),
        compression: Compression::None as i32,
    }
    .encode_to_vec()
}

/// (type name, decompressed value) of any envelope.
pub fn decode_raw(payload: &[u8], c: &Compress) -> Option<(String, Vec<u8>)> {
    let env = Content::decode(payload).ok()?;
    let name = env.type_url.rsplit('/').next()?.to_owned();
    let value = if env.compression == Compression::Gzip as i32 {
        let mut out = Vec::new();
        let r = flate2::read::GzDecoder::new(env.value.as_ref());
        let limit = if c.max_size > 0 { c.max_size as u64 + 1 } else { u64::MAX };
        r.take(limit).read_to_end(&mut out).ok()?;
        if c.max_size > 0 && out.len() > c.max_size {
            return None;
        }
        out
    } else {
        env.value.to_vec()
    };
    Some((name, value))
}

/// Decode an envelope; `None` unless it carries an `M`.
pub fn decode<M: Message + Name + Default>(payload: &[u8], c: &Compress) -> Option<M> {
    let env = Content::decode(payload).ok()?;
    let name = env.type_url.rsplit('/').next()?;
    if name != M::full_name() {
        return None;
    }
    if env.compression == Compression::Gzip as i32 {
        let mut out = Vec::new();
        let r = flate2::read::GzDecoder::new(env.value.as_ref());
        if c.max_size > 0 {
            r.take(c.max_size as u64 + 1).read_to_end(&mut out).ok()?;
            if out.len() > c.max_size {
                return None;
            }
        } else {
            let mut r = r;
            r.read_to_end(&mut out).ok()?;
        }
        M::decode(out.as_slice()).ok()
    } else if env.compression == Compression::None as i32 {
        M::decode(env.value).ok()
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::internal::Request;

    #[test]
    fn roundtrip_plain_and_gzip() {
        let req = Request { request_id: "REQ_x".into(), raw_request: vec![7u8; 4096].into(), ..Default::default() };
        for c in [Compress::default(), Compress { quality: 6, threshold: 16, max_size: 0 }] {
            let b = encode(&req, "M.REQ", &c);
            let env = Msg::decode(b.as_slice()).unwrap();
            assert_eq!(env.type_url, "type.googleapis.com/internal.Request");
            assert_eq!(env.channel, "M.REQ");
            assert_eq!(env.compression != 0, c.quality > 0);
            assert_eq!(decode::<Request>(&b, &Compress::default()).unwrap(), req);
            assert!(decode::<crate::internal::Response>(&b, &Compress::default()).is_none());
        }
    }
}

#[cfg(test)]
mod fuzz {
    use super::*;

    /// Random and mutated envelopes, including gzip ones and a gzip bomb
    /// against the size cap.
    #[test]
    fn fuzz_envelopes() {
        let iters = std::env::var("FUZZ_ITERS").ok().and_then(|v| v.parse().ok()).unwrap_or(20_000usize);
        let mut rng = fastrand::Rng::new();
        let capped = Compress { quality: 0, threshold: 0, max_size: 1 << 16 };
        let good = encode_raw("livekit.Room", b"hello", "local", &capped);
        for _ in 0..iters {
            let mut b = good.clone();
            for _ in 0..rng.usize(1..6) {
                if !b.is_empty() {
                    let i = rng.usize(..b.len());
                    b[i] = rng.u8(..);
                }
            }
            if rng.bool() {
                b = (0..rng.usize(..200)).map(|_| rng.u8(..)).collect();
            }
            let _ = decode_raw(&b, &capped);
        }
        // 64 MiB of zeros gzipped: rejected by the cap, not inflated
        let mut z = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
        std::io::Write::write_all(&mut z, &vec![0u8; 64 << 20]).unwrap();
        let bomb = Content {
            type_url: "type.googleapis.com/livekit.Room".into(),
            value: z.finish().unwrap().into(),
            compression: Compression::Gzip as i32,
        }
        .encode_to_vec();
        assert!(decode_raw(&bomb, &capped).is_none());
    }
}
