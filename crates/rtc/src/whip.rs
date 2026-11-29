//! WHIP (RFC 9725) participants: one-shot signalling over HTTP, as
//! livekit-server's `/whip/v1` endpoint. The offer's audio/video m-lines
//! become track publications (LiveKit `synthesizeAddTrackRequests`); there is
//! no signalling channel afterwards, so the participant ends with its
//! transport.

use std::time::Instant;

use crabkit_proto as pb;
use pb::signal_response::Message as Resp;

use crate::engine::Engine;
use crate::session::{JoinError, JoinParams};

/// A created WHIP session.
#[derive(Debug, Clone)]
pub struct WhipCreated {
    pub participant_sid: String,
    pub answer: String,
    /// the server's ICE ufrag (`ETag`)
    pub ice_session_id: String,
    pub ice_servers: Vec<pb::IceServer>,
}

/// What a WHIP participant publishes (for `WHIPRTCConnectionNotify`).
#[derive(Debug, Clone, Default)]
pub struct WhipMedia {
    pub video: Option<pb::InputVideoState>,
    pub audio: Option<pb::InputAudioState>,
}

/// Errors with livekit-server's messages; [`WhipError::http_status`] is the
/// status its WHIP endpoint answers with.
#[derive(Debug, thiserror::Error)]
pub enum WhipError {
    #[error("{0}")]
    Join(#[from] JoinError),
    #[error("{0}")]
    BadOffer(String),
    #[error("requested room does not exist")]
    RoomNotFound,
    #[error("participant does not exist")]
    NotFound,
    /// no WHIP session of this identity in the room: livekit-server serves
    /// its WHIP participant topic only while one exists, so nobody answers
    #[error("no response from servers")]
    NoServer,
    #[error("ice session mismatch, expected: {expected}, got: {got}")]
    SessionMismatch { expected: String, got: String },
    #[error("ice credential mismatch")]
    IceMismatch,
    #[error("invalid sdp fragment")]
    BadFragment,
    #[error("media mid does not match bundle mid")]
    MidMismatch,
    #[error("could not get bundle mid")]
    NoBundleMid,
    #[error("{0}")]
    Restart(String),
}

impl WhipError {
    pub fn http_status(&self) -> u16 {
        match self {
            WhipError::Join(e) => e.http_status(),
            WhipError::BadOffer(_) | WhipError::IceMismatch | WhipError::BadFragment | WhipError::MidMismatch => 400,
            WhipError::RoomNotFound | WhipError::NotFound => 404,
            WhipError::SessionMismatch { .. } | WhipError::NoBundleMid | WhipError::Restart(_) | WhipError::NoServer => 500,
        }
    }
}

/// An SDP fragment (RFC 8840) as livekit's `SDPFragment`: session-level ICE
/// attributes and at most one media section.
#[derive(Debug, Default)]
pub struct Fragment {
    pub group: String,
    pub ufrag: String,
    pub pwd: String,
    pub lite: bool,
    pub options: String,
    pub media: Option<FragmentMedia>,
}

#[derive(Debug, Default)]
pub struct FragmentMedia {
    pub info: String,
    pub mid: String,
    pub ufrag: String,
    pub pwd: String,
    pub lite: bool,
    pub options: String,
    pub candidates: Vec<String>,
    pub end_of_candidates: bool,
}

impl Fragment {
    pub fn parse(frag: &str) -> Result<Self, WhipError> {
        let mut f = Fragment::default();
        for line in frag.split('\n').map(|l| l.trim_end_matches([' ', '\r'])) {
            if line.is_empty() {
                continue;
            }
            if let Some(info) = line.strip_prefix("m=") {
                if f.media.is_some() {
                    return Err(WhipError::BadFragment);
                }
                f.media = Some(FragmentMedia { info: info.to_owned(), ..Default::default() });
                continue;
            }
            let Some(attr) = line.strip_prefix("a=") else {
                if line.starts_with('a') {
                    return Err(WhipError::BadFragment);
                }
                continue;
            };
            let (key, value) = attr.split_once(':').unwrap_or((attr, ""));
            match (&mut f.media, key) {
                (_, "group") => f.group = value.to_owned(),
                (None, "ice-ufrag") => f.ufrag = value.to_owned(),
                (None, "ice-pwd") => f.pwd = value.to_owned(),
                (None, "ice-lite") => f.lite = true,
                (None, "ice-options") => f.options = value.to_owned(),
                (Some(m), "mid") => m.mid = value.to_owned(),
                (Some(m), "ice-ufrag") => m.ufrag = value.to_owned(),
                (Some(m), "ice-pwd") => m.pwd = value.to_owned(),
                (Some(m), "ice-lite") => m.lite = true,
                (Some(m), "ice-options") => m.options = value.to_owned(),
                (Some(m), "candidate") => m.candidates.push(value.to_owned()),
                (Some(m), "end-of-candidates") => m.end_of_candidates = true,
                _ => {}
            }
        }
        Ok(f)
    }

    /// The (single) ICE credentials of the fragment.
    pub fn credentials(&self) -> Option<(String, String)> {
        let mut ufrags: Vec<&str> = Vec::new();
        let mut pwds: Vec<&str> = Vec::new();
        for (u, p) in std::iter::once((&self.ufrag, &self.pwd)).chain(self.media.as_ref().map(|m| (&m.ufrag, &m.pwd))) {
            if !u.is_empty() {
                ufrags.push(u);
            }
            if !p.is_empty() {
                pwds.push(p);
            }
        }
        if ufrags.is_empty() || pwds.is_empty() || ufrags.iter().any(|u| *u != ufrags[0]) || pwds.iter().any(|p| *p != pwds[0]) {
            return None;
        }
        Some((ufrags[0].to_owned(), pwds[0].to_owned()))
    }

    pub fn candidates(&self) -> &[String] {
        self.media.as_ref().map_or(&[], |m| m.candidates.as_slice())
    }

    pub fn marshal(&self) -> String {
        let mut out = String::new();
        let mut kv = |k: &str, v: &str| {
            out.push_str(k);
            out.push_str(v);
            out.push_str("\r\n");
        };
        if !self.group.is_empty() {
            kv("a=group:", &self.group);
        }
        let ice = |kv: &mut dyn FnMut(&str, &str), u: &str, p: &str, lite: bool, opts: &str| {
            if !u.is_empty() {
                kv("a=ice-ufrag:", u);
            }
            if !p.is_empty() {
                kv("a=ice-pwd:", p);
            }
            if lite {
                kv("a=ice-lite", "");
            }
            if !opts.is_empty() {
                kv("a=ice-options:", opts);
            }
        };
        ice(&mut kv, &self.ufrag, &self.pwd, self.lite, &self.options);
        if let Some(m) = &self.media {
            if !m.info.is_empty() {
                kv("m=", &m.info);
            }
            if !m.mid.is_empty() {
                kv("a=mid:", &m.mid);
            }
            ice(&mut kv, &m.ufrag, &m.pwd, m.lite, &m.options);
            for c in &m.candidates {
                kv("a=candidate:", c);
            }
            if m.end_of_candidates {
                kv("a=end-of-candidates", "");
            }
        }
        out
    }
}

/// First mid of the `a=group:BUNDLE` line.
fn bundle_mid(sdp: &str) -> Option<String> {
    sdp.lines()
        .find_map(|l| l.trim_end_matches('\r').strip_prefix("a=group:BUNDLE "))
        .and_then(|g| g.split_whitespace().next())
        .map(str::to_owned)
}

/// Session-level ICE credentials of an SDP (or of its first media section).
fn sdp_credentials(sdp: &str) -> Option<(String, String)> {
    let get = |k: &str| sdp.lines().find_map(|l| l.trim_end_matches('\r').strip_prefix(k).map(str::to_owned));
    Some((get("a=ice-ufrag:")?, get("a=ice-pwd:")?))
}

/// livekit `ExtractSDPFragment`: group, session ICE and the bundle media section.
fn extract_fragment(sdp: &str) -> Result<Fragment, WhipError> {
    let mid = bundle_mid(sdp).ok_or(WhipError::NoBundleMid)?;
    let mut f = Fragment::default();
    let mut sections = sdp.split("\nm=");
    let session = sections.next().unwrap_or_default();
    let line_val = |block: &str, k: &str| block.lines().find_map(|l| l.trim_end_matches('\r').strip_prefix(k).map(str::to_owned));
    f.group = line_val(session, "a=group:").unwrap_or_default();
    f.ufrag = line_val(session, "a=ice-ufrag:").unwrap_or_default();
    f.pwd = line_val(session, "a=ice-pwd:").unwrap_or_default();
    f.lite = session.lines().any(|l| l.trim_end() == "a=ice-lite");
    f.options = line_val(session, "a=ice-options:").unwrap_or_default();
    for sec in sections {
        let info = sec.lines().next().unwrap_or_default().trim_end_matches('\r').to_owned();
        if line_val(sec, "a=mid:").as_deref() != Some(mid.as_str()) {
            continue;
        }
        f.media = Some(FragmentMedia {
            info,
            mid: mid.clone(),
            ufrag: line_val(sec, "a=ice-ufrag:").unwrap_or_default(),
            pwd: line_val(sec, "a=ice-pwd:").unwrap_or_default(),
            lite: sec.lines().any(|l| l.trim_end() == "a=ice-lite"),
            options: line_val(sec, "a=ice-options:").unwrap_or_default(),
            candidates: sec
                .lines()
                .filter_map(|l| l.trim_end_matches('\r').strip_prefix("a=candidate:").map(str::to_owned))
                .collect(),
            end_of_candidates: sec.lines().any(|l| l.trim_end() == "a=end-of-candidates"),
        });
        return Ok(f);
    }
    Err(WhipError::Restart(format!("could not find bundle media: {mid}")))
}

/// livekit `PatchICECredentialAndCandidatesIntoSDP` for our stored offer:
/// new ICE credentials everywhere, the fragment's candidates on its media.
fn patch_offer(offer: &str, f: &Fragment) -> Result<String, String> {
    let mid = f.media.as_ref().map(|m| m.mid.as_str()).unwrap_or_default();
    if mid.is_empty() || !offer.lines().any(|l| l.trim_end_matches('\r') == format!("a=mid:{mid}")) {
        return Err("could not find media mid".into());
    }
    let (ufrag, pwd) = f.credentials().ok_or_else(|| "could not find ice credentials".to_owned())?;
    let mut out = String::with_capacity(offer.len());
    for line in offer.split_inclusive('\n') {
        let bare = line.trim_end_matches(['\r', '\n']);
        if bare.starts_with("a=ice-ufrag:") {
            out.push_str(&format!("a=ice-ufrag:{ufrag}\r\n"));
        } else if bare.starts_with("a=ice-pwd:") {
            out.push_str(&format!("a=ice-pwd:{pwd}\r\n"));
        } else if bare.starts_with("a=candidate:") || bare == "a=end-of-candidates" {
            // the old candidates belong to the old ICE session
        } else {
            out.push_str(line);
        }
    }
    Ok(out)
}

/// `AddTrackRequest`s for the offer's audio/video m-lines.
pub fn synthesize_tracks(sdp: &str) -> Vec<pb::AddTrackRequest> {
    let mut out = Vec::new();
    for section in sdp.split("\nm=").skip(1) {
        let kind = section.split_whitespace().next().unwrap_or("");
        let video = kind.eq_ignore_ascii_case("video");
        if !video && !kind.eq_ignore_ascii_case("audio") {
            continue;
        }
        fn attr<'a>(section: &'a str, name: &'a str) -> impl Iterator<Item = &'a str> {
            section.lines().filter_map(move |l| l.trim_end_matches('\r').strip_prefix(name)).map(str::trim)
        }
        let cid = attr(section, "a=msid:")
            .next()
            .and_then(|v| v.split_whitespace().nth(1))
            .filter(|t| !t.is_empty() && *t != "-")
            .map(str::to_owned)
            .unwrap_or_else(|| crate::ids::new_id(crate::ids::TRACK_PREFIX));
        let rids = attr(section, "a=rid:").filter(|v| v.split_whitespace().nth(1) == Some("send")).count();
        let mut req = pb::AddTrackRequest {
            cid,
            disable_dtx: true,
            stream: "camera".into(),
            ..Default::default()
        };
        if video {
            req.name = "synthesized-camera".into();
            req.source = pb::TrackSource::Camera as i32;
            req.r#type = pb::TrackType::Video as i32;
            req.layers = if rids > 0 {
                (0..rids.min(3)).map(|i| pb::VideoLayer { quality: i as i32, ..Default::default() }).collect()
            } else {
                vec![pb::VideoLayer::default()]
            };
        } else {
            req.name = "synthesized-microphone".into();
            req.source = pb::TrackSource::Microphone as i32;
            req.r#type = pb::TrackType::Audio as i32;
        }
        out.push(req);
    }
    out
}

fn ufrag_of(sdp: &str) -> String {
    sdp.lines().find_map(|l| l.trim_end_matches('\r').strip_prefix("a=ice-ufrag:")).unwrap_or_default().to_owned()
}

impl Engine {
    /// Join a WHIP participant with its offer and return the answer.
    pub fn whip_create(&mut self, mut params: JoinParams, offer: String, now: Instant) -> Result<WhipCreated, WhipError> {
        if !offer.trim_start().starts_with("v=") {
            return Err(WhipError::BadOffer("malformed SDP offer".into()));
        }
        params.single_pc = true;
        // as livekit-server: subscriptions bind to the offer's recv-only
        // transceivers (one-shot signalling cannot add more)
        params.auto_subscribe = true;
        params.disable_ice_lite = true;
        params.add_track_requests = synthesize_tracks(&offer);
        let params_offer = Some(offer.clone());
        params.publisher_offer = Some(pb::SessionDescription { r#type: "offer".into(), sdp: offer, ..Default::default() });
        let joined = self.join(params, now)?;
        let mut answer = None;
        let mut ice_servers = Vec::new();
        for msg in joined.signal.take_all() {
            match msg.into_message().message {
                Some(Resp::Answer(a)) => answer = Some(a.sdp),
                Some(Resp::Join(j)) => ice_servers = j.ice_servers,
                _ => {}
            }
        }
        // nobody reads this participant's signalling from now on
        joined.signal.close();
        let offer_sdp = self
            .parts
            .get(&joined.pid)
            .and_then(|_| params_offer.clone());
        if let Some(p) = self.parts.get_mut(&joined.pid) {
            p.one_shot = true;
            p.whip_offer = offer_sdp;
        }
        let Some(answer) = answer else {
            self.close_participant(joined.pid, pb::DisconnectReason::JoinFailure, false);
            self.process(now);
            return Err(WhipError::BadOffer("offer could not be answered".into()));
        };
        Ok(WhipCreated { participant_sid: joined.sid, ice_session_id: ufrag_of(&answer), answer, ice_servers })
    }

    /// The WHIP participant `identity` with session `sid` (livekit
    /// `getWHIPParticipant` behind the participant's WHIP topic).
    fn whip_participant(&self, room: &str, identity: &str, sid: &str) -> Result<crate::state::Pid, WhipError> {
        let pid = self
            .rooms
            .contains_key(room)
            .then(|| self.participant_by_identity(room, identity))
            .flatten()
            .filter(|pid| self.parts.get(pid).is_some_and(|p| p.one_shot && p.forward.is_none() && !p.closed))
            .ok_or(WhipError::NoServer)?;
        if self.parts[&pid].sid != sid {
            return Err(WhipError::NotFound);
        }
        Ok(pid)
    }

    /// `DELETE`: leave (another session of the identity is left alone; the
    /// ingress service is not told about a session its own request ended).
    pub fn whip_delete(&mut self, room: &str, identity: &str, sid: &str, now: Instant) -> Result<(), WhipError> {
        match self.whip_participant(room, identity, sid) {
            Ok(pid) => {
                self.whip_deleted.insert(sid.to_owned());
                self.close_participant(pid, pb::DisconnectReason::ClientInitiated, false);
                self.process(now);
                Ok(())
            }
            Err(WhipError::NotFound) => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Whether an ended session was ended by `DELETE` (forgets it).
    pub fn whip_take_deleted(&mut self, sid: &str) -> bool {
        self.whip_deleted.remove(sid)
    }

    /// `PATCH` with `If-Match: <ice session>`: trickled candidates.
    pub fn whip_trickle(
        &mut self,
        room: &str,
        identity: &str,
        sid: &str,
        ice_session_id: &str,
        frag: &str,
        now: Instant,
    ) -> Result<(), WhipError> {
        let pid = self.whip_participant(room, identity, sid)?;
        let pc_id = self.parts[&pid].publisher;
        let offer = self.parts[&pid].whip_offer.clone().unwrap_or_default();
        let Some(pc) = self.pcs.get_mut(&pc_id) else { return Err(WhipError::NotFound) };
        if pc.ufrag != ice_session_id {
            return Err(WhipError::SessionMismatch { expected: pc.ufrag.clone(), got: ice_session_id.to_owned() });
        }
        let f = Fragment::parse(frag)?;
        let bundle = bundle_mid(&offer).ok_or(WhipError::NoBundleMid)?;
        if f.media.as_ref().map(|m| m.mid.as_str()).unwrap_or_default() != bundle {
            return Err(WhipError::MidMismatch);
        }
        let (fu, fp) = f.credentials().ok_or(WhipError::BadFragment)?;
        let (ru, rp) = sdp_credentials(&offer).ok_or(WhipError::BadFragment)?;
        if fu != ru || fp != rp {
            return Err(WhipError::IceMismatch);
        }
        for c in f.candidates() {
            if let Ok(c) = str0m::Candidate::from_sdp_string(&format!("candidate:{c}")) {
                pc.rtc.add_remote_candidate(c);
            }
        }
        self.mark_dirty(pc_id);
        self.process(now);
        Ok(())
    }

    /// `PATCH` with `If-Match: *`: ICE restart with the client's new
    /// credentials. Returns the answer fragment and the new ICE session id.
    pub fn whip_ice_restart(
        &mut self,
        room: &str,
        identity: &str,
        sid: &str,
        frag: &str,
        now: Instant,
    ) -> Result<(String, String), WhipError> {
        let pid = self.whip_participant(room, identity, sid)?;
        let pc_id = self.parts[&pid].publisher;
        let offer = self.parts[&pid].whip_offer.clone().ok_or_else(|| WhipError::Restart("no remote description".into()))?;
        let f = Fragment::parse(frag)?;
        let patched = patch_offer(&offer, &f).map_err(WhipError::Restart)?;
        let Some(pc) = self.pcs.get_mut(&pc_id) else { return Err(WhipError::NotFound) };
        // like livekit-server (pion), the server keeps its ICE credentials when
        // the client restarts ICE: the session id stays the same
        let local = pc.rtc.direct_api().local_ice_credentials();
        let answer = pc.accept_offer(&patched).map_err(WhipError::Restart)?;
        let fresh = pc.rtc.direct_api().local_ice_credentials();
        pc.rtc.direct_api().set_local_ice_credentials(local.clone());
        for c in f.candidates() {
            if let Ok(c) = str0m::Candidate::from_sdp_string(&format!("candidate:{c}")) {
                pc.rtc.add_remote_candidate(c);
            }
        }
        let answer = answer
            .to_sdp_string()
            .replace(&format!("a=ice-ufrag:{}", fresh.ufrag), &format!("a=ice-ufrag:{}", local.ufrag))
            .replace(&format!("a=ice-pwd:{}", fresh.pass), &format!("a=ice-pwd:{}", local.pass));
        if let Some(p) = self.parts.get_mut(&pid) {
            p.whip_offer = Some(patched);
        }
        self.sync_ufrag(pc_id);
        self.mark_dirty(pc_id);
        self.process(now);
        let fragment = extract_fragment(&answer)?.marshal();
        let session = self.pcs.get(&pc_id).map(|pc| pc.ufrag.clone()).unwrap_or_default();
        Ok((fragment, session))
    }

    /// Whether every named track of `wanted` (identity → track names) is
    /// published in `room`.
    pub fn tracks_published(&self, room: &str, wanted: &std::collections::HashMap<String, Vec<String>>) -> bool {
        wanted.iter().all(|(identity, names)| {
            let Some(pid) = self.participant_by_identity(room, identity) else { return false };
            let published = &self.parts[&pid].published;
            names.iter().all(|n| published.iter().any(|k| self.tracks.get(k).is_some_and(|t| &t.info.name == n)))
        })
    }

    /// What the participant publishes; `None` once it is gone.
    pub fn whip_media(&self, room: &str, identity: &str, sid: &str) -> Option<WhipMedia> {
        let pid = self.whip_participant(room, identity, sid).ok()?;
        let mut m = WhipMedia::default();
        for key in &self.parts[&pid].published {
            let Some(t) = self.tracks.get(key) else { continue };
            let info = &t.info;
            if info.r#type == pb::TrackType::Video as i32 && m.video.is_none() {
                m.video = Some(pb::InputVideoState {
                    mime_type: info.mime_type.clone(),
                    width: info.width,
                    height: info.height,
                    ..Default::default()
                });
            } else if info.r#type == pb::TrackType::Audio as i32 && m.audio.is_none() {
                m.audio = Some(pb::InputAudioState {
                    mime_type: info.mime_type.clone(),
                    channels: if info.stereo { 2 } else { 1 },
                    ..Default::default()
                });
            }
        }
        Some(m)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthesizes_tracks_from_offer() {
        let sdp = "v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\n\
m=video 9 UDP/TLS/RTP/SAVPF 96\r\na=mid:0\r\na=msid:s1 vid1\r\na=sendonly\r\n\
m=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=mid:1\r\na=sendonly\r\n\
m=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\na=mid:2\r\n";
        let t = synthesize_tracks(sdp);
        assert_eq!(t.len(), 2);
        assert_eq!(t[0].cid, "vid1");
        assert_eq!(t[0].r#type, pb::TrackType::Video as i32);
        assert_eq!(t[0].layers.len(), 1);
        assert_eq!(t[1].name, "synthesized-microphone");
        assert!(t[1].cid.starts_with("TR_"));
    }

    #[test]
    fn fragments() {
        let frag = "a=ice-ufrag:U2\r\na=ice-pwd:P2\r\nm=audio 9 UDP/TLS/RTP/SAVPF 0\r\na=mid:0\r\na=candidate:1 1 udp 2130706431 10.0.0.1 5000 typ host\r\na=end-of-candidates\r\n";
        let f = Fragment::parse(frag).unwrap();
        assert_eq!(f.credentials(), Some(("U2".into(), "P2".into())));
        assert_eq!(f.candidates().len(), 1);
        assert_eq!(f.marshal(), frag);
        let offer = "v=0\r\na=group:BUNDLE 0 1\r\nm=audio 9 X 0\r\na=mid:0\r\na=ice-ufrag:U1\r\na=ice-pwd:P1\r\na=candidate:old\r\nm=video 9 X 96\r\na=mid:1\r\na=ice-ufrag:U1\r\na=ice-pwd:P1\r\n";
        assert_eq!(bundle_mid(offer).as_deref(), Some("0"));
        let p = patch_offer(offer, &f).unwrap();
        assert!(!p.contains("U1") && !p.contains("candidate:old") && p.matches("a=ice-ufrag:U2").count() == 2);
        let x = extract_fragment(offer).unwrap();
        assert_eq!(x.media.as_ref().unwrap().mid, "0");
        assert!(x.marshal().starts_with("a=group:BUNDLE 0 1\r\nm=audio 9 X 0\r\na=mid:0\r\na=ice-ufrag:U1"));
    }
}
