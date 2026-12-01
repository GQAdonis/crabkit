//! STUN message codec (RFC 8489) with the TURN attributes (RFC 8656).
//!
//! Parsing borrows from the datagram; writing appends into a caller buffer.
//! Long-term-credential integrity is HMAC-SHA1 keyed with
//! `MD5(username ":" realm ":" password)`.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use aws_lc_rs::hmac;

pub const MAGIC: u32 = 0x2112_A442;
pub const HEADER_LEN: usize = 20;

// methods
pub const BINDING: u16 = 0x001;
pub const ALLOCATE: u16 = 0x003;
pub const REFRESH: u16 = 0x004;
pub const SEND: u16 = 0x006;
pub const DATA: u16 = 0x007;
pub const CREATE_PERMISSION: u16 = 0x008;
pub const CHANNEL_BIND: u16 = 0x009;

// attributes
pub const ATTR_MAPPED_ADDRESS: u16 = 0x0001;
pub const ATTR_USERNAME: u16 = 0x0006;
pub const ATTR_MESSAGE_INTEGRITY: u16 = 0x0008;
pub const ATTR_ERROR_CODE: u16 = 0x0009;
pub const ATTR_UNKNOWN_ATTRIBUTES: u16 = 0x000A;
pub const ATTR_CHANNEL_NUMBER: u16 = 0x000C;
pub const ATTR_LIFETIME: u16 = 0x000D;
pub const ATTR_XOR_PEER_ADDRESS: u16 = 0x0012;
pub const ATTR_DATA: u16 = 0x0013;
pub const ATTR_REALM: u16 = 0x0014;
pub const ATTR_NONCE: u16 = 0x0015;
pub const ATTR_XOR_RELAYED_ADDRESS: u16 = 0x0016;
pub const ATTR_REQUESTED_ADDRESS_FAMILY: u16 = 0x0017;
pub const ATTR_EVEN_PORT: u16 = 0x0018;
pub const ATTR_REQUESTED_TRANSPORT: u16 = 0x0019;
pub const ATTR_DONT_FRAGMENT: u16 = 0x001A;
pub const ATTR_MESSAGE_INTEGRITY_SHA256: u16 = 0x001C;
pub const ATTR_XOR_MAPPED_ADDRESS: u16 = 0x0020;
pub const ATTR_RESERVATION_TOKEN: u16 = 0x0022;
pub const ATTR_SOFTWARE: u16 = 0x8022;
pub const ATTR_FINGERPRINT: u16 = 0x8028;

const FINGERPRINT_XOR: u32 = 0x5354_554e;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    Request,
    Indication,
    Success,
    Error,
}

/// `(method, class)` → message type field.
pub fn message_type(method: u16, class: Class) -> u16 {
    let c = match class {
        Class::Request => 0b00,
        Class::Indication => 0b01,
        Class::Success => 0b10,
        Class::Error => 0b11,
    };
    (method & 0x000F) | ((method & 0x0070) << 1) | ((method & 0x0F80) << 2) | ((c & 1) << 4) | ((c & 2) << 7)
}

fn split_type(t: u16) -> (u16, Class) {
    let method = (t & 0x000F) | ((t >> 1) & 0x0070) | ((t >> 2) & 0x0F80);
    let class = match ((t >> 4) & 1) | ((t >> 7) & 2) {
        0 => Class::Request,
        1 => Class::Indication,
        2 => Class::Success,
        _ => Class::Error,
    };
    (method, class)
}

/// Whether `buf` starts with something shaped like a STUN message.
pub fn is_stun(buf: &[u8]) -> bool {
    buf.len() >= HEADER_LEN && buf[0] & 0xC0 == 0 && buf[4..8] == MAGIC.to_be_bytes()
}

/// A parsed STUN message borrowing its datagram.
#[derive(Debug)]
pub struct Message<'a> {
    pub method: u16,
    pub class: Class,
    pub txid: [u8; 12],
    raw: &'a [u8],
    /// (type, value, offset of the attribute header)
    attrs: smallvec::SmallVec<[(u16, &'a [u8], usize); 12]>,
}

impl<'a> Message<'a> {
    /// Parse one complete message (`buf` may carry trailing bytes, e.g. TCP).
    pub fn parse(buf: &'a [u8]) -> Option<(Self, usize)> {
        if !is_stun(buf) {
            return None;
        }
        let len = u16::from_be_bytes([buf[2], buf[3]]) as usize;
        if !len.is_multiple_of(4) || buf.len() < HEADER_LEN + len {
            return None;
        }
        let (method, class) = split_type(u16::from_be_bytes([buf[0], buf[1]]));
        let mut txid = [0; 12];
        txid.copy_from_slice(&buf[8..20]);
        let raw = &buf[..HEADER_LEN + len];
        let mut attrs = smallvec::SmallVec::new();
        let mut i = HEADER_LEN;
        while i + 4 <= raw.len() {
            let t = u16::from_be_bytes([raw[i], raw[i + 1]]);
            let l = u16::from_be_bytes([raw[i + 2], raw[i + 3]]) as usize;
            let v = raw.get(i + 4..i + 4 + l)?;
            attrs.push((t, v, i));
            i += 4 + l.div_ceil(4) * 4;
        }
        (i == raw.len()).then_some((Self { method, class, txid, raw, attrs }, raw.len()))
    }

    pub fn get(&self, t: u16) -> Option<&'a [u8]> {
        self.attrs.iter().find(|(a, _, _)| *a == t).map(|(_, v, _)| *v)
    }

    pub fn get_all(&self, t: u16) -> impl Iterator<Item = &'a [u8]> + '_ {
        self.attrs.iter().filter(move |(a, _, _)| *a == t).map(|(_, v, _)| *v)
    }

    pub fn has(&self, t: u16) -> bool {
        self.attrs.iter().any(|(a, _, _)| *a == t)
    }

    pub fn string(&self, t: u16) -> Option<&'a str> {
        std::str::from_utf8(self.get(t)?).ok()
    }

    pub fn u32(&self, t: u16) -> Option<u32> {
        let v = self.get(t)?;
        Some(u32::from_be_bytes(v.get(..4)?.try_into().ok()?))
    }

    pub fn xor_address(&self, t: u16) -> Option<SocketAddr> {
        decode_xor_address(self.get(t)?, &self.txid)
    }

    pub fn xor_addresses(&self, t: u16) -> impl Iterator<Item = Option<SocketAddr>> + '_ {
        self.get_all(t).map(|v| decode_xor_address(v, &self.txid))
    }

    /// Comprehension-required attributes this codec does not know.
    pub fn unknown_required(&self) -> Vec<u16> {
        const KNOWN: &[u16] = &[
            ATTR_MAPPED_ADDRESS,
            ATTR_USERNAME,
            ATTR_MESSAGE_INTEGRITY,
            ATTR_ERROR_CODE,
            ATTR_UNKNOWN_ATTRIBUTES,
            ATTR_CHANNEL_NUMBER,
            ATTR_LIFETIME,
            ATTR_XOR_PEER_ADDRESS,
            ATTR_DATA,
            ATTR_REALM,
            ATTR_NONCE,
            ATTR_XOR_RELAYED_ADDRESS,
            ATTR_REQUESTED_ADDRESS_FAMILY,
            ATTR_EVEN_PORT,
            ATTR_REQUESTED_TRANSPORT,
            ATTR_DONT_FRAGMENT,
            ATTR_MESSAGE_INTEGRITY_SHA256,
            ATTR_XOR_MAPPED_ADDRESS,
            ATTR_RESERVATION_TOKEN,
        ];
        self.attrs.iter().map(|(t, _, _)| *t).filter(|t| *t < 0x8000 && !KNOWN.contains(t)).collect()
    }

    /// Check MESSAGE-INTEGRITY (HMAC-SHA1) with `key`.
    pub fn check_integrity(&self, key: &[u8]) -> bool {
        let Some(&(_, mac, off)) = self.attrs.iter().find(|(t, _, _)| *t == ATTR_MESSAGE_INTEGRITY) else {
            return false;
        };
        if mac.len() != 20 {
            return false;
        }
        let mut hdr = [0u8; HEADER_LEN];
        hdr.copy_from_slice(&self.raw[..HEADER_LEN]);
        let len = (off + 24 - HEADER_LEN) as u16;
        hdr[2..4].copy_from_slice(&len.to_be_bytes());
        let k = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, key);
        let mut ctx = hmac::Context::with_key(&k);
        ctx.update(&hdr);
        ctx.update(&self.raw[HEADER_LEN..off]);
        let tag = ctx.sign();
        // constant-time comparison
        aws_lc_rs::constant_time::verify_slices_are_equal(tag.as_ref(), mac).is_ok()
    }
}

fn decode_xor_address(v: &[u8], txid: &[u8; 12]) -> Option<SocketAddr> {
    if v.len() < 4 {
        return None;
    }
    let port = u16::from_be_bytes([v[2], v[3]]) ^ (MAGIC >> 16) as u16;
    match v[1] {
        0x01 if v.len() >= 8 => {
            let ip = u32::from_be_bytes([v[4], v[5], v[6], v[7]]) ^ MAGIC;
            Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::from(ip)), port))
        }
        0x02 if v.len() >= 20 => {
            let mut x = [0u8; 16];
            x[..4].copy_from_slice(&MAGIC.to_be_bytes());
            x[4..].copy_from_slice(txid);
            let mut ip = [0u8; 16];
            for i in 0..16 {
                ip[i] = v[4 + i] ^ x[i];
            }
            Some(SocketAddr::new(IpAddr::V6(Ipv6Addr::from(ip)), port))
        }
        _ => None,
    }
}

/// Builds a STUN message into a buffer.
pub struct Writer<'b> {
    buf: &'b mut Vec<u8>,
    start: usize,
    txid: [u8; 12],
}

impl<'b> Writer<'b> {
    pub fn new(buf: &'b mut Vec<u8>, method: u16, class: Class, txid: [u8; 12]) -> Self {
        let start = buf.len();
        buf.extend_from_slice(&message_type(method, class).to_be_bytes());
        buf.extend_from_slice(&[0, 0]);
        buf.extend_from_slice(&MAGIC.to_be_bytes());
        buf.extend_from_slice(&txid);
        Self { buf, start, txid }
    }

    fn set_len(&mut self) {
        let len = (self.buf.len() - self.start - HEADER_LEN) as u16;
        self.buf[self.start + 2..self.start + 4].copy_from_slice(&len.to_be_bytes());
    }

    pub fn attr(&mut self, t: u16, v: &[u8]) -> &mut Self {
        self.buf.extend_from_slice(&t.to_be_bytes());
        self.buf.extend_from_slice(&(v.len() as u16).to_be_bytes());
        self.buf.extend_from_slice(v);
        let pad = v.len().div_ceil(4) * 4 - v.len();
        self.buf.extend_from_slice(&[0, 0, 0][..pad]);
        self.set_len();
        self
    }

    pub fn u32(&mut self, t: u16, v: u32) -> &mut Self {
        self.attr(t, &v.to_be_bytes())
    }

    pub fn xor_address(&mut self, t: u16, a: SocketAddr) -> &mut Self {
        let port = a.port() ^ (MAGIC >> 16) as u16;
        match a.ip() {
            IpAddr::V4(ip) => {
                let x = u32::from(ip) ^ MAGIC;
                let mut v = [0u8; 8];
                v[1] = 0x01;
                v[2..4].copy_from_slice(&port.to_be_bytes());
                v[4..].copy_from_slice(&x.to_be_bytes());
                self.attr(t, &v)
            }
            IpAddr::V6(ip) => {
                let mut x = [0u8; 16];
                x[..4].copy_from_slice(&MAGIC.to_be_bytes());
                x[4..].copy_from_slice(&self.txid);
                let mut v = [0u8; 20];
                v[1] = 0x02;
                v[2..4].copy_from_slice(&port.to_be_bytes());
                for (i, b) in ip.octets().iter().enumerate() {
                    v[4 + i] = b ^ x[i];
                }
                self.attr(t, &v)
            }
        }
    }

    pub fn error(&mut self, code: u16, reason: &str) -> &mut Self {
        let mut v = Vec::with_capacity(4 + reason.len());
        v.extend_from_slice(&[0, 0, (code / 100) as u8, (code % 100) as u8]);
        v.extend_from_slice(reason.as_bytes());
        self.attr(ATTR_ERROR_CODE, &v)
    }

    /// Append MESSAGE-INTEGRITY over everything written so far.
    pub fn integrity(&mut self, key: &[u8]) -> &mut Self {
        let len = (self.buf.len() - self.start - HEADER_LEN + 24) as u16;
        self.buf[self.start + 2..self.start + 4].copy_from_slice(&len.to_be_bytes());
        let k = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, key);
        let tag = hmac::sign(&k, &self.buf[self.start..]);
        self.attr(ATTR_MESSAGE_INTEGRITY, tag.as_ref())
    }

    /// Append FINGERPRINT (must be last).
    pub fn fingerprint(&mut self) -> &mut Self {
        let len = (self.buf.len() - self.start - HEADER_LEN + 8) as u16;
        self.buf[self.start + 2..self.start + 4].copy_from_slice(&len.to_be_bytes());
        let crc = crc32fast::hash(&self.buf[self.start..]) ^ FINGERPRINT_XOR;
        self.u32(ATTR_FINGERPRINT, crc)
    }
}

/// Long-term credential key: `MD5(username:realm:password)`.
pub fn long_term_key(username: &str, realm: &str, password: &str) -> [u8; 16] {
    use md5::Digest;
    let mut h = md5::Md5::new();
    h.update(username.as_bytes());
    h.update(b":");
    h.update(realm.as_bytes());
    h.update(b":");
    h.update(password.as_bytes());
    h.finalize().into()
}

/// ChannelData framing (RFC 8656 §12.4): `(channel, payload, frame length)`.
/// `stream` framing pads to 4 bytes.
pub fn parse_channel_data(buf: &[u8], stream: bool) -> Option<(u16, &[u8], usize)> {
    if buf.len() < 4 {
        return None;
    }
    let ch = u16::from_be_bytes([buf[0], buf[1]]);
    if !(0x4000..=0x7FFF).contains(&ch) {
        return None;
    }
    let len = u16::from_be_bytes([buf[2], buf[3]]) as usize;
    let data = buf.get(4..4 + len)?;
    let frame = if stream { (4 + len).div_ceil(4) * 4 } else { 4 + len };
    Some((ch, data, frame))
}

pub fn write_channel_data(out: &mut Vec<u8>, ch: u16, data: &[u8], stream: bool) {
    out.extend_from_slice(&ch.to_be_bytes());
    out.extend_from_slice(&(data.len() as u16).to_be_bytes());
    out.extend_from_slice(data);
    if stream {
        let pad = data.len().div_ceil(4) * 4 - data.len();
        out.extend_from_slice(&[0, 0, 0][..pad]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn type_roundtrip() {
        for m in [BINDING, ALLOCATE, REFRESH, SEND, DATA, CREATE_PERMISSION, CHANNEL_BIND] {
            for c in [Class::Request, Class::Indication, Class::Success, Class::Error] {
                assert_eq!(split_type(message_type(m, c)), (m, c));
            }
        }
        assert_eq!(message_type(BINDING, Class::Request), 0x0001);
        assert_eq!(message_type(BINDING, Class::Success), 0x0101);
        assert_eq!(message_type(ALLOCATE, Class::Error), 0x0113);
        assert_eq!(message_type(DATA, Class::Indication), 0x0017);
    }

    #[test]
    fn rfc5769_long_term_vector() {
        // RFC 5769 §2.4: request with long-term authentication
        let username = "\u{30DE}\u{30C8}\u{30EA}\u{30C3}\u{30AF}\u{30B9}";
        let password = "TheMatrIX"; // SASLprep'd "The<U+00AD>M<U+00AA>tr<U+2168>"
        let key = long_term_key(username, "example.org", password);
        let msg: [u8; 116] = [
            0x00, 0x01, 0x00, 0x60, 0x21, 0x12, 0xa4, 0x42, 0x78, 0xad, 0x34, 0x33, 0xc6, 0xad, 0x72, 0xc0, 0x29, 0xda,
            0x41, 0x2e, 0x00, 0x06, 0x00, 0x12, 0xe3, 0x83, 0x9e, 0xe3, 0x83, 0x88, 0xe3, 0x83, 0xaa, 0xe3, 0x83, 0x83,
            0xe3, 0x82, 0xaf, 0xe3, 0x82, 0xb9, 0x00, 0x00, 0x00, 0x15, 0x00, 0x1c, 0x66, 0x2f, 0x2f, 0x34, 0x39, 0x39,
            0x6b, 0x39, 0x35, 0x34, 0x64, 0x36, 0x4f, 0x4c, 0x33, 0x34, 0x6f, 0x4c, 0x39, 0x46, 0x53, 0x54, 0x76, 0x79,
            0x36, 0x34, 0x73, 0x41, 0x00, 0x14, 0x00, 0x0b, 0x65, 0x78, 0x61, 0x6d, 0x70, 0x6c, 0x65, 0x2e, 0x6f, 0x72,
            0x67, 0x00, 0x00, 0x08, 0x00, 0x14, 0xf6, 0x70, 0x24, 0x65, 0x6d, 0xd6, 0x4a, 0x3e, 0x02, 0xb8, 0xe0, 0x71,
            0x2e, 0x85, 0xc9, 0xa2, 0x8c, 0xa8, 0x96, 0x66,
        ];
        let (m, n) = Message::parse(&msg).unwrap();
        assert_eq!(n, msg.len());
        assert_eq!(m.string(ATTR_USERNAME), Some(username));
        assert_eq!(m.string(ATTR_REALM), Some("example.org"));
        assert!(m.check_integrity(&key));
        assert!(!m.check_integrity(&long_term_key(username, "example.org", "wrong")));
    }

    #[test]
    fn write_parse_roundtrip() {
        let txid = [7u8; 12];
        let key = long_term_key("u", "r", "p");
        let mut buf = Vec::new();
        let peer: SocketAddr = "192.0.2.1:32853".parse().unwrap();
        let peer6: SocketAddr = "[2001:db8::1]:40000".parse().unwrap();
        Writer::new(&mut buf, ALLOCATE, Class::Success, txid)
            .xor_address(ATTR_XOR_RELAYED_ADDRESS, peer)
            .xor_address(ATTR_XOR_PEER_ADDRESS, peer6)
            .u32(ATTR_LIFETIME, 600)
            .attr(ATTR_SOFTWARE, b"crabkit")
            .integrity(&key)
            .fingerprint();
        let (m, _) = Message::parse(&buf).unwrap();
        assert_eq!((m.method, m.class), (ALLOCATE, Class::Success));
        assert_eq!(m.xor_address(ATTR_XOR_RELAYED_ADDRESS), Some(peer));
        assert_eq!(m.xor_address(ATTR_XOR_PEER_ADDRESS), Some(peer6));
        assert_eq!(m.u32(ATTR_LIFETIME), Some(600));
        assert!(m.check_integrity(&key));
        // fingerprint covers everything before it
        let fp = m.u32(ATTR_FINGERPRINT).unwrap();
        let mut copy = buf[..buf.len() - 8].to_vec();
        let len = (copy.len() - HEADER_LEN + 8) as u16;
        copy[2..4].copy_from_slice(&len.to_be_bytes());
        assert_eq!(fp, crc32fast::hash(&copy) ^ FINGERPRINT_XOR);
    }

    #[test]
    fn channel_data() {
        let mut out = Vec::new();
        write_channel_data(&mut out, 0x4001, b"abcde", true);
        assert_eq!(out.len(), 12);
        let (ch, d, n) = parse_channel_data(&out, true).unwrap();
        assert_eq!((ch, d, n), (0x4001, &b"abcde"[..], 12));
        assert!(parse_channel_data(&[0x80, 0, 0, 0], false).is_none());
    }
}
