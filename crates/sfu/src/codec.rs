//! Codec identification and keyframe detection on RTP payloads.

/// Codecs the SFU distinguishes. Parsing is by MIME type, case-insensitive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Codec {
    Opus,
    Red,
    Pcmu,
    Pcma,
    G722,
    Vp8,
    Vp9,
    H264,
    H265,
    Av1,
    Rtx,
    Other,
}

impl Codec {
    pub fn from_mime(mime: &str) -> Self {
        let sub = mime.rsplit('/').next().unwrap_or(mime);
        match sub.to_ascii_lowercase().as_str() {
            "opus" => Self::Opus,
            "red" => Self::Red,
            "pcmu" => Self::Pcmu,
            "pcma" => Self::Pcma,
            "g722" => Self::G722,
            "vp8" => Self::Vp8,
            "vp9" => Self::Vp9,
            "h264" => Self::H264,
            "h265" | "hevc" => Self::H265,
            "av1" => Self::Av1,
            "rtx" => Self::Rtx,
            _ => Self::Other,
        }
    }

    pub fn is_video(self) -> bool {
        matches!(self, Self::Vp8 | Self::Vp9 | Self::H264 | Self::H265 | Self::Av1)
    }

    /// Scalable codecs carry all layers in one stream (one SSRC).
    pub fn is_svc(self) -> bool {
        matches!(self, Self::Vp9 | Self::Av1)
    }

    pub fn clock_rate(self) -> u32 {
        match self {
            Self::Opus | Self::Red => 48_000,
            Self::Pcmu | Self::Pcma | Self::G722 => 8_000,
            _ => 90_000,
        }
    }

    /// Whether `payload` starts a decodable keyframe.
    pub fn is_keyframe(self, payload: &[u8]) -> bool {
        match self {
            Self::Vp8 => vp8_is_keyframe(payload),
            Self::Vp9 => vp9_is_keyframe(payload),
            Self::H264 => h264_is_keyframe(payload),
            Self::H265 => h265_is_keyframe(payload),
            Self::Av1 => av1_is_keyframe(payload),
            _ => false,
        }
    }
}

/// VP8 payload descriptor length and whether this packet begins partition 0.
fn vp8_descriptor(p: &[u8]) -> Option<(usize, bool)> {
    let b0 = *p.first()?;
    let start = b0 & 0x10 != 0 && b0 & 0x07 == 0;
    let mut i = 1;
    if b0 & 0x80 != 0 {
        let x = *p.get(i)?;
        i += 1;
        if x & 0x80 != 0 {
            // picture id, M bit => 15 bits
            let pid = *p.get(i)?;
            i += if pid & 0x80 != 0 { 2 } else { 1 };
        }
        if x & 0x40 != 0 {
            i += 1; // TL0PICIDX
        }
        if x & 0x30 != 0 {
            i += 1; // TID/Y/KEYIDX
        }
    }
    (i <= p.len()).then_some((i, start))
}

fn vp8_is_keyframe(p: &[u8]) -> bool {
    match vp8_descriptor(p) {
        // VP8 payload header: P bit (bit 0) is 0 for keyframes
        Some((hdr, true)) => p.get(hdr).is_some_and(|b| b & 0x01 == 0),
        _ => false,
    }
}

fn vp9_is_keyframe(p: &[u8]) -> bool {
    // I|P|L|F|B|E|V|Z
    let Some(&b0) = p.first() else { return false };
    let inter_picture = b0 & 0x40 != 0;
    let begin = b0 & 0x08 != 0;
    if inter_picture || !begin {
        return false;
    }
    // with layer indices present, only the base spatial layer starts a keyframe
    if b0 & 0x20 != 0 {
        let mut i = 1;
        if b0 & 0x80 != 0 {
            let Some(&pid) = p.get(i) else { return false };
            i += if pid & 0x80 != 0 { 2 } else { 1 };
        }
        let Some(&l) = p.get(i) else { return false };
        let sid = (l >> 1) & 0x07;
        return sid == 0;
    }
    true
}

fn h264_is_keyframe(p: &[u8]) -> bool {
    const IDR: u8 = 5;
    const SPS: u8 = 7;
    let Some(&b0) = p.first() else { return false };
    match b0 & 0x1F {
        IDR | SPS => true,
        // STAP-A: [hdr][size16][nalu]...
        24 => {
            let mut i = 1;
            while i + 2 < p.len() {
                let size = u16::from_be_bytes([p[i], p[i + 1]]) as usize;
                let t = p[i + 2] & 0x1F;
                if t == IDR || t == SPS {
                    return true;
                }
                i += 2 + size;
            }
            false
        }
        // FU-A: start bit + original type
        28 => p.get(1).is_some_and(|fu| fu & 0x80 != 0 && matches!(fu & 0x1F, IDR | SPS)),
        _ => false,
    }
}

fn h265_is_keyframe(p: &[u8]) -> bool {
    fn irap_or_ps(t: u8) -> bool {
        (16..=21).contains(&t) || t == 32 || t == 33
    }
    if p.len() < 3 {
        return false;
    }
    let t = (p[0] >> 1) & 0x3F;
    match t {
        // aggregation packet: [hdr2][size16][nalu]...
        48 => {
            let mut i = 2;
            while i + 2 < p.len() {
                let size = u16::from_be_bytes([p[i], p[i + 1]]) as usize;
                if irap_or_ps((p[i + 2] >> 1) & 0x3F) {
                    return true;
                }
                i += 2 + size;
            }
            false
        }
        // fragmentation unit: FU header after the 2-byte payload header
        49 => p[2] & 0x80 != 0 && irap_or_ps(p[2] & 0x3F),
        t => irap_or_ps(t),
    }
}

fn av1_is_keyframe(p: &[u8]) -> bool {
    // aggregation header Z|Y|W W|N|-|-|- ; N = first packet of a coded video sequence
    p.first().is_some_and(|b| b & 0x08 != 0)
}

/// VP8 temporal layer id of a packet, if signalled.
pub fn vp8_temporal_layer(p: &[u8]) -> Option<u8> {
    let b0 = *p.first()?;
    if b0 & 0x80 == 0 {
        return None;
    }
    let x = *p.get(1)?;
    if x & 0x20 == 0 {
        return None;
    }
    let mut i = 2;
    if x & 0x80 != 0 {
        i += if p.get(i)? & 0x80 != 0 { 2 } else { 1 };
    }
    if x & 0x40 != 0 {
        i += 1;
    }
    Some(p.get(i)? >> 6)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mime() {
        assert_eq!(Codec::from_mime("video/VP8"), Codec::Vp8);
        assert_eq!(Codec::from_mime("audio/opus"), Codec::Opus);
        assert!(Codec::from_mime("video/AV1").is_svc());
    }

    #[test]
    fn vp8() {
        // X=1,S=1,PID=0 ; I=1 ; 15-bit picture id ; payload header P=0 (key)
        let key = [0x90, 0x80, 0x81, 0x23, 0x10, 0, 0];
        assert!(Codec::Vp8.is_keyframe(&key));
        let delta = [0x90, 0x80, 0x81, 0x23, 0x11, 0, 0];
        assert!(!Codec::Vp8.is_keyframe(&delta));
        let not_start = [0x80, 0x80, 0x81, 0x23, 0x10];
        assert!(!Codec::Vp8.is_keyframe(&not_start));
        // minimal descriptor
        assert!(Codec::Vp8.is_keyframe(&[0x10, 0x00]));
        // temporal layer: X, T set, TID=2
        assert_eq!(vp8_temporal_layer(&[0x90, 0x20, 0x80, 0x00]), Some(2));
    }

    #[test]
    fn h264() {
        assert!(Codec::H264.is_keyframe(&[0x65, 0x88])); // IDR
        assert!(!Codec::H264.is_keyframe(&[0x41, 0x9a])); // non-IDR slice
        assert!(Codec::H264.is_keyframe(&[0x18, 0x00, 0x02, 0x67, 0x42, 0x00, 0x02, 0x68, 0xce])); // STAP-A with SPS
        assert!(Codec::H264.is_keyframe(&[0x7c, 0x85, 0x00])); // FU-A start IDR
        assert!(!Codec::H264.is_keyframe(&[0x7c, 0x05, 0x00])); // FU-A middle
    }

    #[test]
    fn h265_vp9_av1() {
        assert!(Codec::H265.is_keyframe(&[19 << 1, 1, 0])); // IDR_W_RADL
        assert!(!Codec::H265.is_keyframe(&[1 << 1, 1, 0]));
        assert!(Codec::Vp9.is_keyframe(&[0x08])); // B, not P
        assert!(!Codec::Vp9.is_keyframe(&[0x48]));
        assert!(Codec::Av1.is_keyframe(&[0x08]));
    }
}
