//! Channel names (psrpc's `Legacy` form, the one its Redis bus routes on).

/// Escape everything but `[0-9A-Za-z_]` as `u+XXXX` / `U+XXXXXXXX`, like
/// psrpc's `appendSanitizedChannelPart`.
pub fn sanitize(out: &mut String, s: &str) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for c in s.chars() {
        if c.is_ascii_alphanumeric() || c == '_' {
            out.push(c);
        } else {
            let r = c as u32;
            if r < 0x10000 {
                out.push_str("u+");
                for shift in [12, 8, 4, 0] {
                    out.push(HEX[((r >> shift) & 0xf) as usize] as char);
                }
            } else {
                out.push_str("U+");
                for shift in [28, 24, 20, 16, 12, 8, 4, 0] {
                    out.push(HEX[((r >> shift) & 0xf) as usize] as char);
                }
            }
        }
    }
}

/// Join non-empty sanitized parts with `|` (empty parts leave no delimiter).
pub fn format_channel(parts: &[&str]) -> String {
    let mut out = String::with_capacity(64);
    for p in parts {
        if p.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push('|');
        }
        sanitize(&mut out, p);
    }
    out
}

pub(crate) fn rpc(service: &str, method: &str, topic: &[&str], suffix: &str) -> String {
    let mut parts: Vec<&str> = Vec::with_capacity(3 + topic.len());
    parts.push(service);
    parts.push(method);
    parts.extend_from_slice(topic);
    parts.push(suffix);
    format_channel(&parts)
}

pub(crate) fn client(service: &str, client_id: &str, suffix: &str) -> String {
    format_channel(&[service, client_id, suffix])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_match_psrpc() {
        assert_eq!(rpc("IOInfo", "CreateEgress", &[], "REQ"), "IOInfo|CreateEgress|REQ");
        assert_eq!(rpc("EgressInternal", "StartEgress", &[""], "REQ"), "EgressInternal|StartEgress|REQ");
        assert_eq!(rpc("EgressHandler", "StopEgress", &["EG_abc"], "RCLAIM"), "EgressHandler|StopEgress|EG_abc|RCLAIM");
        assert_eq!(client("IOInfo", "CLI_x", "CLAIM"), "IOInfo|CLI_x|CLAIM");
        // psrpc channels_test.go
        let mut s = String::new();
        sanitize(&mut s, "room-name.with spaces😀");
        assert_eq!(s, "roomu+002dnameu+002ewithu+0020spacesU+0001f600");
    }
}
