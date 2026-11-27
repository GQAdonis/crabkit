//! LiveKit psrpc over Redis pub/sub, wire-compatible with
//! [github.com/livekit/psrpc](https://github.com/livekit/psrpc) (v0.8.x).
//!
//! psrpc is how livekit-server talks to its egress, ingress and SIP services
//! (and how nodes talk to each other). Over Redis every message is an
//! `internal.Msg` envelope published on a `|`-delimited channel:
//!
//! - requests on `Service|Method|topic|REQ`, answered on the caller's
//!   `Service|clientID|RES`;
//! - for claimed RPCs, each server bids on `Service|clientID|CLAIM` and the
//!   caller grants one server on `Service|Method|topic|RCLAIM` (highest
//!   affinity wins);
//! - queue RPCs (one server of many) are deduplicated across processes with a
//!   `SET sha256(payload) NX PX 5000` lock, exactly like psrpc's redis bus.
//!
//! The [`Bus`] is shard-local (one per process here: crabkit runs it on core
//! 0 and other cores post to it).

mod bus;
mod channel;
mod error;
mod stream;
mod wire;

pub mod internal {
    #![allow(clippy::all, clippy::pedantic, missing_docs)]
    include!("gen/internal.rs");
}

pub use bus::{
    Affinity, Bus, DEFAULT_AFFINITY_TIMEOUT, DEFAULT_SHORT_CIRCUIT, DEFAULT_TIMEOUT, Handler, HandlerFuture, Incoming, Method,
    RequestOpts, Selection,
};
pub use stream::{Stream, StreamFuture, StreamHandler, StreamInfo};
pub use wire::Compress;
pub use channel::{format_channel, sanitize};
pub use error::{Code, Error};

const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";

/// psrpc-style random id: `prefix` + 12 alphanumerics.
pub fn new_id(prefix: &str) -> String {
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
