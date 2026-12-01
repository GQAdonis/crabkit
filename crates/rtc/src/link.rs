//! Forward links: `ForwardParticipant` into a room on another crabkit node.
//!
//! One link (a TCP connection the service sets up) carries one forwarded
//! participant from the core hosting it (the *source*) to the core hosting
//! the destination room (the *destination*). The design follows LiveKit
//! Cloud's relayed tracks:
//!
//! - the destination mirrors the participant with real local tracks
//!   ("proxy" tracks) whose packets arrive over the link, so subscribing,
//!   simulcast selection, dynacast, speakers and permissions work there as for
//!   any publisher;
//! - the source treats the link as one more subscriber of each forwarded
//!   track: it sends the track's packets while the destination has
//!   subscribers (`Sub`), takes keyframe requests and the layers the
//!   destination needs (`Wants`, which feed its own dynacast).

use std::sync::Arc;
use std::time::Instant;

use bytes::Bytes;
use crabkit_proto as pb;
use crabkit_sfu::Codec;
use crabkit_sfu::audio_level::AudioLevel;
use rustc_hash::FxHashMap;
use str0m::media::{MediaKind, Mid};
use str0m::rtp::{Ssrc, VideoOrientation};

use crate::ApiError;
use crate::engine::{Engine, ServiceEvent};
use crate::fanout::{Relay, RelayPacket};
use crate::pc::ChannelKind;
use crate::state::{Encoding, Pid, PublishedTrack, TrackKey};

/// A link, unique within the node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LinkId(pub u64);

/// Layers wanted per codec (LOW, MEDIUM, HIGH).
pub type Wanted = Vec<(Codec, [bool; 3])>;

/// Sends a frame on a link (set up by the service).
pub type LinkSender = Box<dyn Fn(LinkId, Frame)>;

/// One end of a link, as this engine knows it.
pub(crate) enum LinkEnd {
    /// forwarding `pid` to `room` on the other node
    Source { pid: Pid, room: String },
    /// mirroring a participant into `room`
    Dest { room: String, shadow: Option<Pid>, proxies: FxHashMap<u64, TrackKey> },
}

// ------------------------------------------------------------------ wire

#[derive(Clone, PartialEq, prost::Message)]
pub struct Frame {
    #[prost(oneof = "frame::Msg", tags = "1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11")]
    pub msg: Option<frame::Msg>,
}

pub mod frame {
    #[derive(Clone, PartialEq, prost::Oneof)]
    pub enum Msg {
        // source → destination
        #[prost(message, tag = "1")]
        Info(Box<super::Info>),
        #[prost(message, tag = "2")]
        Gone(super::Empty),
        #[prost(message, tag = "3")]
        Data(super::Data),
        #[prost(message, tag = "4")]
        Packet(super::Packet),
        #[prost(message, tag = "5")]
        Layer(super::Layer),
        #[prost(message, tag = "6")]
        Codecs(super::Codecs),
        // destination → source
        #[prost(message, tag = "7")]
        Stop(super::Empty),
        #[prost(message, tag = "8")]
        Sub(super::Sub),
        #[prost(message, tag = "9")]
        Keyframe(super::Keyframe),
        #[prost(message, tag = "10")]
        Wants(super::Wants),
        /// data a destination participant addressed to the mirror
        #[prost(message, tag = "11")]
        DataBack(super::Data),
    }
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct Empty {}

/// The source participant and its tracks.
#[derive(Clone, PartialEq, prost::Message)]
pub struct Info {
    #[prost(message, optional, tag = "1")]
    pub info: Option<pb::ParticipantInfo>,
    #[prost(message, repeated, tag = "2")]
    pub tracks: Vec<LinkTrack>,
    #[prost(message, optional, tag = "3")]
    pub sub_perm: Option<pb::SubscriptionPermission>,
    /// the room the source is in
    #[prost(string, tag = "4")]
    pub src_room: String,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct LinkTrack {
    #[prost(uint64, tag = "1")]
    pub key: u64,
    #[prost(message, optional, tag = "2")]
    pub info: Option<pb::TrackInfo>,
    /// declared codecs, primary first
    #[prost(uint32, repeated, tag = "3")]
    pub codecs: Vec<u32>,
    /// (codec, layer) encodings flowing
    #[prost(uint32, repeated, tag = "4")]
    pub available: Vec<u32>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct Data {
    #[prost(string, repeated, tag = "1")]
    pub dest: Vec<String>,
    #[prost(bool, tag = "2")]
    pub lossy: bool,
    #[prost(bytes = "bytes", tag = "3")]
    pub payload: Bytes,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct Packet {
    #[prost(uint64, tag = "1")]
    pub key: u64,
    #[prost(uint64, tag = "2")]
    pub seq: u64,
    #[prost(uint32, tag = "3")]
    pub ts: u32,
    #[prost(bool, tag = "4")]
    pub marker: bool,
    #[prost(uint32, tag = "5")]
    pub layer: u32,
    #[prost(uint32, tag = "6")]
    pub codec: u32,
    #[prost(bool, tag = "7")]
    pub keyframe: bool,
    #[prost(bytes = "bytes", tag = "8")]
    pub payload: Bytes,
    #[prost(sint32, optional, tag = "9")]
    pub audio_level: Option<i32>,
    #[prost(bool, optional, tag = "10")]
    pub voice_activity: Option<bool>,
    #[prost(uint32, optional, tag = "11")]
    pub video_orientation: Option<u32>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct Layer {
    #[prost(uint64, tag = "1")]
    pub key: u64,
    #[prost(uint32, tag = "2")]
    pub codec: u32,
    #[prost(uint32, tag = "3")]
    pub layer: u32,
    #[prost(bool, tag = "4")]
    pub available: bool,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct Codecs {
    #[prost(uint64, tag = "1")]
    pub key: u64,
    #[prost(uint32, repeated, tag = "2")]
    pub codecs: Vec<u32>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct Sub {
    #[prost(uint64, tag = "1")]
    pub key: u64,
    #[prost(bool, tag = "2")]
    pub subscribe: bool,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct Keyframe {
    #[prost(uint64, tag = "1")]
    pub key: u64,
    #[prost(uint32, tag = "2")]
    pub layer: u32,
    #[prost(uint32, optional, tag = "3")]
    pub codec: Option<u32>,
}

/// Layers the destination's subscribers need, per codec (bit 0..2 = L/M/H).
#[derive(Clone, PartialEq, prost::Message)]
pub struct Wants {
    #[prost(uint64, tag = "1")]
    pub key: u64,
    #[prost(uint32, repeated, tag = "2")]
    pub codecs: Vec<u32>,
    #[prost(uint32, repeated, tag = "3")]
    pub layers: Vec<u32>,
}

const CODECS: [Codec; 12] = [
    Codec::Opus,
    Codec::Red,
    Codec::Pcmu,
    Codec::Pcma,
    Codec::G722,
    Codec::Vp8,
    Codec::Vp9,
    Codec::H264,
    Codec::H265,
    Codec::Av1,
    Codec::Rtx,
    Codec::Other,
];

fn codec_code(c: Codec) -> u32 {
    CODECS.iter().position(|x| *x == c).unwrap_or(CODECS.len() - 1) as u32
}

fn codec_of(n: u32) -> Codec {
    CODECS.get(n as usize).copied().unwrap_or(Codec::Other)
}

fn orientation_code(o: VideoOrientation) -> u32 {
    match o {
        VideoOrientation::Deg0 => 0,
        VideoOrientation::Deg270 => 1,
        VideoOrientation::Deg180 => 2,
        VideoOrientation::Deg90 => 3,
    }
}

fn orientation_of(n: u32) -> VideoOrientation {
    match n {
        1 => VideoOrientation::Deg270,
        2 => VideoOrientation::Deg180,
        3 => VideoOrientation::Deg90,
        _ => VideoOrientation::Deg0,
    }
}

fn msg(m: frame::Msg) -> Frame {
    Frame { msg: Some(m) }
}

impl Engine {
    pub fn set_link_sender(&mut self, tx: LinkSender) {
        self.link_tx = Some(tx);
    }

    /// A fresh link id (unique within the node: ids are per shard + shard).
    pub fn new_link_id(&mut self) -> LinkId {
        LinkId((self.next_id() << 8) | u64::from(self.shard & 0xff))
    }

    fn link_send(&self, link: LinkId, m: frame::Msg) {
        if let Some(tx) = &self.link_tx {
            tx(link, msg(m));
        }
    }

    fn close_link(&mut self, link: LinkId) {
        if self.links.remove(&link).is_some() {
            self.events.push(ServiceEvent::LinkClose(link));
        }
    }

    // ============================================================ source side

    /// Start forwarding `identity` of `room` over `link` (to `dest`).
    pub fn forward_participant_link(&mut self, room: &str, identity: &str, dest: &str, link: LinkId, now: Instant) -> Result<(), ApiError> {
        let pid = self.participant_by_identity(room, identity).ok_or(ApiError::NotFound("participant not found"))?;
        let p = &self.parts[&pid];
        if p.closed {
            return Err(ApiError::NotFound("participant not found"));
        }
        if p.forward.is_some() {
            return Err(ApiError::InvalidArgument("cannot move or forward a forwarded participant".into()));
        }
        self.links.insert(link, LinkEnd::Source { pid, room: dest.to_owned() });
        self.link_forwards.entry(pid).or_default().push(link);
        self.send_link_info(pid, link);
        self.process(now);
        Ok(())
    }

    /// The link already forwarding `pid` to `dest`, if any.
    pub fn forward_link_of(&self, room: &str, identity: &str, dest: &str) -> Option<LinkId> {
        let pid = self.participant_by_identity(room, identity)?;
        self.link_forwards.get(&pid)?.iter().copied().find(|l| {
            matches!(self.links.get(l), Some(LinkEnd::Source { room: r, .. }) if r == dest)
        })
    }

    fn send_link_info(&self, pid: Pid, link: LinkId) {
        let Some(p) = self.parts.get(&pid) else { return };
        let tracks = p
            .published
            .iter()
            .filter_map(|k| self.tracks.get(k))
            .map(|t| LinkTrack {
                key: t.key.0,
                info: Some({
                    let mut i = t.info.clone();
                    i.muted = t.muted;
                    i
                }),
                codecs: t.codecs.iter().map(|c| codec_code(*c)).collect(),
                available: t.encodings.iter().map(|e| (codec_code(e.codec) << 8) | u32::from(e.layer)).collect(),
            })
            .collect();
        let info = Info { info: Some(self.participant_info(pid)), tracks, sub_perm: p.sub_perm.clone(), src_room: p.room.clone() };
        self.link_send(link, frame::Msg::Info(Box::new(info)));
    }

    /// The source's info changed: update its link mirrors.
    pub(crate) fn link_forward_changed(&self, pid: Pid) {
        if let Some(links) = self.link_forwards.get(&pid) {
            for l in links {
                self.send_link_info(pid, *l);
            }
        }
    }

    /// Data a destination participant addressed to a link mirror.
    pub(crate) fn link_data_back(&self, link: LinkId, kind: ChannelKind, payload: &Bytes) {
        let d = Data { dest: Vec::new(), lossy: kind == ChannelKind::Lossy, payload: payload.clone() };
        self.link_send(link, frame::Msg::DataBack(d));
    }

    pub(crate) fn link_forward_data(&self, pid: Pid, dest: &[String], kind: ChannelKind, payload: &Bytes) {
        if let Some(links) = self.link_forwards.get(&pid) {
            for l in links {
                let d = Data { dest: dest.to_vec(), lossy: kind == ChannelKind::Lossy, payload: payload.clone() };
                self.link_send(*l, frame::Msg::Data(d));
            }
        }
    }

    /// The source left: its mirrors leave and the links close.
    pub(crate) fn link_forward_closed(&mut self, pid: Pid) {
        let Some(links) = self.link_forwards.remove(&pid) else { return };
        for l in links {
            self.link_send(l, frame::Msg::Gone(Empty {}));
            self.close_link(l);
        }
    }

    /// A packet of `key` for the links subscribed to it.
    pub(crate) fn link_packet(&self, t: &PublishedTrack, pkt: &RelayPacket) {
        for (l, _) in &t.link_subs {
            let p = Packet {
                key: t.key.0,
                seq: pkt.seq,
                ts: pkt.ts,
                marker: pkt.marker,
                layer: u32::from(pkt.layer),
                codec: codec_code(pkt.codec),
                keyframe: pkt.keyframe,
                payload: Bytes::copy_from_slice(&pkt.payload),
                audio_level: pkt.audio_level.map(i32::from),
                voice_activity: pkt.voice_activity,
                video_orientation: pkt.video_orientation.map(orientation_code),
            };
            self.link_send(*l, frame::Msg::Packet(p));
        }
    }

    pub(crate) fn link_layer(&self, key: TrackKey, codec: Codec, layer: u8, available: bool) {
        let Some(t) = self.tracks.get(&key) else { return };
        for (l, _) in &t.link_subs {
            let m = Layer { key: key.0, codec: codec_code(codec), layer: u32::from(layer), available };
            self.link_send(*l, frame::Msg::Layer(m));
        }
    }

    pub(crate) fn link_codecs(&self, key: TrackKey) {
        let Some(t) = self.tracks.get(&key) else { return };
        for (l, _) in &t.link_subs {
            let m = Codecs { key: key.0, codecs: t.codecs.iter().map(|c| codec_code(*c)).collect() };
            self.link_send(*l, frame::Msg::Codecs(m));
        }
    }

    /// Layers forward links need, merged into the track's dynacast.
    pub(crate) fn link_wants(&self, key: TrackKey, out: &mut [(Codec, [bool; 3])]) {
        let Some(t) = self.tracks.get(&key) else { return };
        for (_, wants) in &t.link_subs {
            for (c, layers) in wants {
                if let Some((_, o)) = out.iter_mut().find(|(oc, _)| oc == c) {
                    for i in 0..3 {
                        o[i] |= layers[i];
                    }
                }
            }
        }
    }

    fn source_track(&self, link: LinkId, key: u64) -> Option<TrackKey> {
        let Some(LinkEnd::Source { pid, .. }) = self.links.get(&link) else { return None };
        let key = TrackKey(key);
        self.tracks.get(&key).filter(|t| t.publisher == *pid).map(|_| key)
    }

    // ============================================================ destination side

    /// A link from another node mirroring a participant into `room`.
    pub fn link_dest_open(&mut self, link: LinkId, room: &str) {
        self.links.insert(link, LinkEnd::Dest { room: room.to_owned(), shadow: None, proxies: Default::default() });
    }

    /// A frame from the other end of `link`.
    pub fn on_link_frame(&mut self, link: LinkId, frame: Frame, now: Instant) {
        self.apply_link_frame(link, frame, now);
        // drain fan-out and flush the cross-shard outbox for this frame
        self.process(now);
    }

    fn apply_link_frame(&mut self, link: LinkId, frame: Frame, now: Instant) {
        let Some(m) = frame.msg else { return };
        match m {
            frame::Msg::Info(i) => self.on_link_info(link, *i, now),
            frame::Msg::Gone(_) => {
                self.drop_link_shadow(link, false, now);
                self.close_link(link);
            }
            frame::Msg::Data(d) => {
                if let Some(LinkEnd::Dest { room, shadow: Some(pid), .. }) = self.links.get(&link) {
                    let (room, pid) = (room.clone(), *pid);
                    let kind = if d.lossy { ChannelKind::Lossy } else { ChannelKind::Reliable };
                    self.route_data(&room, Some(pid), &d.dest, kind, d.payload);
                }
            }
            frame::Msg::Packet(p) => self.on_link_packet(link, p, now),
            frame::Msg::Layer(l) => {
                let Some(key) = self.proxy_key(link, l.key) else { return };
                let (codec, layer) = (codec_of(l.codec), l.layer.min(2) as u8);
                if let Some(t) = self.tracks.get_mut(&key) {
                    let has = t.encodings.iter().any(|e| e.codec == codec && e.layer == layer);
                    if l.available && !has {
                        t.encodings.push(Encoding { ssrc: Ssrc::from(0), layer, codec, last_keyframe_request: None });
                    }
                }
                self.broadcast_layer(key, codec, layer, l.available, now);
            }
            frame::Msg::Codecs(c) => {
                let Some(key) = self.proxy_key(link, c.key) else { return };
                let codecs: Vec<Codec> = c.codecs.iter().map(|n| codec_of(*n)).collect();
                if let Some(t) = self.tracks.get_mut(&key) {
                    if let Some(first) = codecs.first() {
                        t.codec = *first;
                    }
                    t.codecs = codecs.clone();
                    let shards: Vec<u16> = t.fan_shards.iter().map(|(s, _)| *s).collect();
                    let track = self.track_ref(key);
                    for s in shards {
                        self.relay(s, Relay::TrackCodecs { track, codecs: codecs.clone() }, now);
                    }
                }
            }
            frame::Msg::DataBack(d) => {
                if let Some(LinkEnd::Source { pid, .. }) = self.links.get(&link) {
                    let kind = if d.lossy { ChannelKind::Lossy } else { ChannelKind::Reliable };
                    self.deliver_to_source(*pid, kind, d.payload);
                }
            }
            frame::Msg::Stop(_) => {
                self.drop_link_source(link, now);
                self.close_link(link);
            }
            frame::Msg::Sub(s) => {
                let Some(key) = self.source_track(link, s.key) else { return };
                let t = self.tracks.get_mut(&key).expect("checked");
                let present = t.link_subs.iter().any(|(l, _)| *l == link);
                if s.subscribe && !present {
                    // everything of the primary codec until the destination says otherwise
                    t.link_subs.push((link, vec![(t.codec, [true; 3])]));
                    let first = !t.first_subscriber_notified;
                    t.first_subscriber_notified = true;
                    let (publisher, sid) = (t.publisher, t.info.sid.clone());
                    if first && let Some(pp) = self.parts.get(&publisher) {
                        pp.send(pb::signal_response::Message::TrackSubscribed(pb::TrackSubscribed { track_sid: sid }));
                    }
                    // a decodable start for the new receiver
                    for layer in 0..3 {
                        self.request_codec_keyframe(key, layer, None, now);
                    }
                } else if !s.subscribe {
                    t.link_subs.retain(|(l, _)| *l != link);
                }
                self.update_dynacast(key, now);
            }
            frame::Msg::Keyframe(k) => {
                if let Some(key) = self.source_track(link, k.key) {
                    self.request_codec_keyframe(key, k.layer.min(2) as u8, k.codec.map(codec_of), now);
                }
            }
            frame::Msg::Wants(w) => {
                let Some(key) = self.source_track(link, w.key) else { return };
                let wants: Vec<(Codec, [bool; 3])> = w
                    .codecs
                    .iter()
                    .zip(w.layers.iter())
                    .map(|(c, l)| (codec_of(*c), [l & 1 != 0, l & 2 != 0, l & 4 != 0]))
                    .collect();
                if let Some(t) = self.tracks.get_mut(&key)
                    && let Some((_, v)) = t.link_subs.iter_mut().find(|(l, _)| *l == link)
                {
                    tracing::debug!(track = %t.info.sid, ?link, ?wants, "forward link layers wanted");
                    *v = wants;
                }
                self.update_dynacast(key, now);
            }
        }
        self.process(now);
    }

    /// The link's connection ended.
    pub fn on_link_closed(&mut self, link: LinkId, now: Instant) {
        match self.links.get(&link) {
            Some(LinkEnd::Source { .. }) => self.drop_link_source(link, now),
            Some(LinkEnd::Dest { .. }) => self.drop_link_shadow(link, false, now),
            None => return,
        }
        self.links.remove(&link);
        self.process(now);
    }

    fn drop_link_source(&mut self, link: LinkId, now: Instant) {
        let Some(LinkEnd::Source { pid, .. }) = self.links.get(&link) else { return };
        let pid = *pid;
        if let Some(list) = self.link_forwards.get_mut(&pid) {
            list.retain(|l| *l != link);
            if list.is_empty() {
                self.link_forwards.remove(&pid);
            }
        }
        let keys: Vec<TrackKey> = self.parts.get(&pid).map(|p| p.published.clone()).unwrap_or_default();
        for k in keys {
            if let Some(t) = self.tracks.get_mut(&k) {
                t.link_subs.retain(|(l, _)| *l != link);
            }
            self.update_dynacast(k, now);
        }
    }

    fn proxy_key(&self, link: LinkId, remote: u64) -> Option<TrackKey> {
        match self.links.get(&link) {
            Some(LinkEnd::Dest { proxies, .. }) => proxies.get(&remote).copied(),
            _ => None,
        }
    }

    fn on_link_info(&mut self, link: LinkId, i: Info, now: Instant) {
        let Some(LinkEnd::Dest { room, shadow, .. }) = self.links.get(&link) else { return };
        let (room, shadow) = (room.clone(), *shadow);
        let Some(info) = i.info else { return };
        if self.get_or_create_room(&pb::CreateRoomRequest { name: room.clone(), ..Default::default() }, now).closed {
            self.link_send(link, frame::Msg::Stop(Empty {}));
            self.close_link(link);
            return;
        }
        let pid = match shadow.filter(|p| self.parts.contains_key(p)) {
            Some(pid) => pid,
            None => {
                if let Some(old) = self.participant_by_identity(&room, &info.identity) {
                    self.close_participant(old, pb::DisconnectReason::DuplicateIdentity, true);
                }
                let pid = self.create_shadow(&room, u16::MAX, Pid(0), &info, Some(link), now);
                if let Some(LinkEnd::Dest { shadow, .. }) = self.links.get_mut(&link) {
                    *shadow = Some(pid);
                }
                pid
            }
        };
        let p = self.parts.get_mut(&pid).expect("shadow");
        p.name = info.name.clone();
        p.metadata = info.metadata.clone();
        p.attributes = info.attributes.clone();
        p.is_publisher = info.is_publisher;
        p.set_sub_perm(i.sub_perm);
        if let Some(perm) = &info.permission {
            p.permission = perm.clone();
        }
        if let Some(f) = p.forward.as_mut() {
            f.info = info;
            f.src_room = i.src_room;
        }
        // proxy tracks: add, update, drop
        let mut proxies = match self.links.get_mut(&link) {
            Some(LinkEnd::Dest { proxies, .. }) => std::mem::take(proxies),
            _ => return,
        };
        let gone: Vec<u64> = proxies.keys().copied().filter(|k| !i.tracks.iter().any(|t| t.key == *k)).collect();
        for k in gone {
            if let Some(local) = proxies.remove(&k) {
                self.unpublish_track(local, false);
            }
        }
        let mut added = Vec::new();
        for lt in i.tracks {
            let Some(tinfo) = lt.info else { continue };
            let codecs: Vec<Codec> = lt.codecs.iter().map(|c| codec_of(*c)).collect();
            if let Some(local) = proxies.get(&lt.key).copied() {
                if let Some(t) = self.tracks.get_mut(&local) {
                    t.muted = tinfo.muted;
                    t.info = tinfo;
                }
                continue;
            }
            let key = TrackKey(self.next_id());
            let kind = if tinfo.r#type == pb::TrackType::Video as i32 { MediaKind::Video } else { MediaKind::Audio };
            let primary = codecs.first().copied().unwrap_or(Codec::Other);
            let encodings = lt
                .available
                .iter()
                .map(|a| Encoding { ssrc: Ssrc::from(0), layer: (a & 0xff).min(2) as u8, codec: codec_of(a >> 8), last_keyframe_request: None })
                .collect();
            let mid = Mid::from("0");
            let track = PublishedTrack {
                key,
                publisher: pid,
                room: room.clone(),
                muted: tinfo.muted,
                info: tinfo,
                mid,
                mids: vec![(mid, primary)],
                codecs: codecs.clone(),
                kind,
                codec: primary,
                pt_codecs: Vec::new(),
                encodings,
                subscribers: Default::default(),
                fan_shards: Vec::new(),
                sub_states: Default::default(),
                layer_counts: Vec::new(),
                ssrc_keys: Vec::new(),
                remote_subs: Vec::new(),
                link_subs: Vec::new(),
                proxy: Some((link, lt.key)),
                audio_level: (kind == MediaKind::Audio).then(|| AudioLevel::new(self.cfg.audio, 48_000)),
                first_subscriber_notified: false,
                dynacast_sent: Vec::new(),
                dynacast_downgrade_at: None,
            };
            self.insert_track(track);
            proxies.insert(lt.key, key);
            if let Some(p) = self.parts.get_mut(&pid) {
                p.published.push(key);
            }
            added.push(key);
        }
        if let Some(LinkEnd::Dest { proxies: slot, .. }) = self.links.get_mut(&link) {
            *slot = proxies;
        }
        self.touch_info(pid);
        self.refresh_room_counts(&room);
        // announce the mirror before anything refers to it
        self.broadcast_info_changes();
        let members: Vec<Pid> = self.rooms.get(&room).map(|r| r.participants.clone()).unwrap_or_default();
        for key in added {
            let sid = self.tracks[&key].info.sid.clone();
            for m in &members {
                let Some(mp) = self.parts.get(m) else { continue };
                let wants = mp.wanted.contains(&sid);
                if *m != pid && mp.forward.is_none() && ((mp.auto_subscribe && mp.ready()) || wants) {
                    self.subscribe(*m, key);
                }
            }
        }
    }

    fn on_link_packet(&mut self, link: LinkId, p: Packet, now: Instant) {
        let Some(key) = self.proxy_key(link, p.key) else { return };
        let relay = Arc::new(RelayPacket {
            seq: p.seq,
            ts: p.ts,
            marker: p.marker,
            layer: p.layer.min(2) as u8,
            codec: codec_of(p.codec),
            keyframe: p.keyframe,
            payload: Arc::from(p.payload.as_ref()),
            audio_level: p.audio_level.map(|l| l.clamp(-127, 0) as i8),
            voice_activity: p.voice_activity,
            video_orientation: p.video_orientation.map(orientation_of),
        });
        self.fan_relay_packet(key, relay, now);
    }

    /// Remove the mirror of `link` (`stop`: also tell the source).
    pub(crate) fn drop_link_shadow(&mut self, link: LinkId, stop: bool, now: Instant) {
        let Some(LinkEnd::Dest { shadow, .. }) = self.links.get(&link) else { return };
        if let Some(pid) = *shadow
            && self.parts.contains_key(&pid)
        {
            self.remove_shadow(pid, pb::DisconnectReason::ClientInitiated, false, now);
        }
        if stop {
            self.link_send(link, frame::Msg::Stop(Empty {}));
        }
    }

    /// A mirror fed by a link was removed here (RemoveParticipant, room
    /// closed): tear down its proxy tracks, tell the source, close the link.
    pub(crate) fn link_shadow_removed(&mut self, link: LinkId, pid: Pid) {
        let proxies = match self.links.get_mut(&link) {
            Some(LinkEnd::Dest { proxies, shadow, .. }) => {
                *shadow = None;
                std::mem::take(proxies)
            }
            _ => return,
        };
        for (_, local) in proxies {
            self.unpublish_track(local, false);
        }
        let _ = pid;
        self.link_send(link, frame::Msg::Stop(Empty {}));
        self.close_link(link);
    }

    /// Unpublish a link mirror's proxy tracks (the link is going away).
    pub(crate) fn unpublish_link_proxies(&mut self, link: LinkId) {
        let proxies = match self.links.get_mut(&link) {
            Some(LinkEnd::Dest { proxies, shadow, .. }) => {
                *shadow = None;
                std::mem::take(proxies)
            }
            _ => return,
        };
        for (_, local) in proxies {
            self.unpublish_track(local, false);
        }
    }

    /// A proxy track's subscriber count changed: (un)subscribe at the source.
    pub(crate) fn proxy_subscribers_changed(&self, key: TrackKey) {
        let Some(t) = self.tracks.get(&key) else { return };
        let Some((link, remote)) = t.proxy else { return };
        let n = t.subscribers.len() + t.remote_subs.len();
        tracing::debug!(track = %t.info.sid, ?link, n, "proxy track subscribers");
        if n <= 1 {
            self.link_send(link, frame::Msg::Sub(Sub { key: remote, subscribe: n == 1 }));
        }
    }

    /// Keyframe request for a proxy track (false: not one).
    pub(crate) fn proxy_keyframe(&mut self, key: TrackKey, layer: u8, codec: Option<Codec>, now: Instant) -> bool {
        let Some(t) = self.tracks.get_mut(&key) else { return false };
        let Some((link, remote)) = t.proxy else { return false };
        if let Some(enc) = t.encodings.iter_mut().find(|e| e.layer == layer && codec.is_none_or(|c| c == e.codec)) {
            if enc.last_keyframe_request.is_some_and(|at| now.duration_since(at) < crate::media::KEYFRAME_THROTTLE) {
                return true;
            }
            enc.last_keyframe_request = Some(now);
        }
        self.link_send(link, frame::Msg::Keyframe(Keyframe { key: remote, layer: u32::from(layer), codec: codec.map(codec_code) }));
        true
    }

    /// Dynacast for a proxy track: tell the source what is needed here.
    pub(crate) fn proxy_wants(&self, key: TrackKey, needed: &[(Codec, [bool; 3])]) -> bool {
        let Some(t) = self.tracks.get(&key) else { return false };
        let Some((link, remote)) = t.proxy else { return false };
        tracing::debug!(track = %t.info.sid, ?link, ?needed, "proxy track layers needed");
        let w = Wants {
            key: remote,
            codecs: needed.iter().map(|(c, _)| codec_code(*c)).collect(),
            layers: needed.iter().map(|(_, l)| u32::from(l[0]) | (u32::from(l[1]) << 1) | (u32::from(l[2]) << 2)).collect(),
        };
        self.link_send(link, frame::Msg::Wants(w));
        true
    }
}
