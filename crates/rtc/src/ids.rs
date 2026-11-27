//! LiveKit-style identifiers: prefix + 12 chars of the shortuuid base57 alphabet.

const ALPHABET: &[u8; 57] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
const LEN: usize = 12;

pub const ROOM_PREFIX: &str = "RM_";
pub const PARTICIPANT_PREFIX: &str = "PA_";
pub const TRACK_PREFIX: &str = "TR_";
pub const EVENT_PREFIX: &str = "EV_";
pub const NODE_PREFIX: &str = "ND_";

/// `prefix` + 12 random base57 characters.
pub fn new_id(prefix: &str) -> String {
    let mut s = String::with_capacity(prefix.len() + LEN);
    s.push_str(prefix);
    for _ in 0..LEN {
        s.push(ALPHABET[fastrand::usize(..ALPHABET.len())] as char);
    }
    s
}

/// Track sid: `TR_` + type letter (`A`/`V`) + optional source letter + random.
pub fn new_track_id(kind: crabkit_proto::TrackType, source: crabkit_proto::TrackSource) -> String {
    use crabkit_proto::{TrackSource as S, TrackType as T};
    let mut prefix = String::from(TRACK_PREFIX);
    match kind {
        T::Audio => prefix.push('A'),
        T::Video => prefix.push('V'),
        T::Data => {}
    }
    match source {
        S::Camera => prefix.push('C'),
        S::Microphone => prefix.push('M'),
        S::ScreenShare => prefix.push('S'),
        S::ScreenShareAudio => prefix.push('s'),
        S::Unknown => {}
    }
    new_id(&prefix)
}

/// Random bytes for secrets that are not security-critical identifiers
/// (`turn_password`, SIF trailer).
pub fn random_bytes(n: usize) -> Vec<u8> {
    (0..n).map(|_| fastrand::u8(..)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shape() {
        let id = new_id(PARTICIPANT_PREFIX);
        assert_eq!(id.len(), 15);
        assert!(id.starts_with("PA_"));
        let t = new_track_id(crabkit_proto::TrackType::Video, crabkit_proto::TrackSource::Camera);
        assert!(t.starts_with("TR_VC") && t.len() == 17);
    }
}
