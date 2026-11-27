//! RFC 6455 WebSocket (server side).
//!
//! The HTTP head is parsed by [`crate::Conn`]; framing is delegated to
//! sockudo-ws (SIMD masking/UTF-8, native compio split halves), which
//! benchmarked fastest here: ~2-3x tungstenite (compio-ws) on 64 B-32 KiB frames.

use aws_lc_rs::digest;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use compio::io::util::Splittable;
use compio::net::TcpStream;

use crate::request::Request;

const GUID: &[u8] = b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

/// `Sec-WebSocket-Accept` for a client key.
pub fn accept_key(key: &str) -> String {
    let mut ctx = digest::Context::new(&digest::SHA1_FOR_LEGACY_USE_ONLY);
    ctx.update(key.trim().as_bytes());
    ctx.update(GUID);
    B64.encode(ctx.finish())
}

/// Build the `101 Switching Protocols` response for an upgrade request, or
/// `None` if the request is not a valid WebSocket upgrade.
pub fn handshake_response(req: &Request) -> Option<Vec<u8>> {
    if !req.is_websocket_upgrade() || req.header("sec-websocket-version") != Some("13") {
        return None;
    }
    let key = req.header("sec-websocket-key")?;
    let mut out = Vec::with_capacity(160);
    out.extend_from_slice(
        b"HTTP/1.1 101 Switching Protocols\r\nupgrade: websocket\r\nconnection: Upgrade\r\nsec-websocket-accept: ",
    );
    out.extend_from_slice(accept_key(key).as_bytes());
    out.extend_from_slice(b"\r\n\r\n");
    Some(out)
}

/// Upgrade an accepted request's socket into a split sockudo-ws stream.
///
/// `leftover` are bytes read past the HTTP head (a client may pipeline its first
/// frame). The writer half is driven by a background compio task, so reads and
/// writes proceed concurrently.
pub fn into_split(
    stream: TcpStream,
    leftover: Vec<u8>,
    max_message: usize,
) -> (WsReader, WsWriter) {
    let config = sockudo_ws::Config::builder()
        .max_message_size(max_message)
        .max_frame_size(max_message)
        .build();
    let leftover = (!leftover.is_empty()).then(|| bytes::Bytes::from(leftover));
    sockudo_ws::CompioWebSocketStream::server_with_leftover(stream, config, leftover).split()
}

pub type WsReader = sockudo_ws::CompioSplitReader<<TcpStream as Splittable>::ReadHalf>;
pub type WsWriter = sockudo_ws::CompioSplitWriter<<TcpStream as Splittable>::WriteHalf>;
pub use sockudo_ws::Message;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc_accept_key() {
        assert_eq!(accept_key("dGhlIHNhbXBsZSBub25jZQ=="), "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
    }
}
