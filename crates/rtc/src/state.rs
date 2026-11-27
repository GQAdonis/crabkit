//! Plain data owned by the shard engine.

use std::time::Instant;

use crabkit_auth::ClaimGrants;
use crabkit_proto as pb;
use crabkit_sfu::audio_level::AudioLevel;
use crabkit_sfu::Codec;
use rustc_hash::FxHashMap;
use str0m::media::{MediaKind, Mid, Rid};
use str0m::rtp::Ssrc;

use crate::pc::PcId;
use crate::queue::LocalQueue;

/// Shard-local participant handle (never reused within a shard's lifetime).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Pid(pub u64);

/// Shard-local published-track handle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TrackKey(pub u64);

/// Messages for a participant's signaling connection.
pub type SignalQueue = LocalQueue<pb::SignalResponse>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ParticipantState {
    Joining = 0,
    Joined = 1,
    Active = 2,
    Disconnected = 3,
}

pub struct Participant {
    pub pid: Pid,
    pub room: String,
    pub sid: String,
    pub identity: String,
    pub name: String,
    pub metadata: String,
    pub attributes: std::collections::HashMap<String, String>,
    pub grants: ClaimGrants,
    pub permission: pb::ParticipantPermission,
    pub kind: i32,
    pub kind_details: Vec<i32>,
    pub client: pb::ClientInfo,
    pub state: ParticipantState,
    pub joined_at_ms: i64,
    pub version: u32,
    pub info_dirty: bool,
    pub is_publisher: bool,
    pub disconnect_reason: i32,

    pub auto_subscribe: bool,
    pub adaptive_stream: bool,
    pub subscriber_primary: bool,

    pub signal: SignalQueue,
    pub publisher: PcId,
    /// shard hosting this participant's subscriber session
    pub sub_host: Option<u16>,
    pub sub_connected: bool,
    pub sub_ever_connected: bool,

    /// AddTrackRequests awaiting their media (by client cid)
    pub pending_tracks: Vec<PendingTrack>,
    /// publisher m-lines not yet bound to an AddTrackRequest
    pub unbound: Vec<(Mid, MediaKind)>,
    /// single peer connection mode (one PC carries both directions)
    pub single_pc: bool,
    /// backup-codec publications awaiting their m-line: (cid, track)
    pub pending_backups: Vec<(String, TrackKey)>,
    /// tracks this participant publishes
    pub published: Vec<TrackKey>,
    /// tracks this participant receives (downtracks live in its SubSession)
    pub subscribed: Vec<TrackKey>,
    /// subscriptions requested before the track existed / was published
    pub wanted: Vec<String>,

    /// last reliable data sequence received from this participant
    pub last_reliable_seq: u32,
    pub last_signal: Instant,
    pub created: Instant,
    pub closed: bool,
    pub hidden: bool,
    pub dependent: bool,
    /// egress participant or `recorder` grant (room `active_recording`)
    pub recorder: bool,
    /// one-shot signalling (WHIP): no signal connection to time out
    pub one_shot: bool,
    /// WHIP: the client's offer (patched by ICE restarts)
    pub whip_offer: Option<String>,

    /// network stats feeding connection quality
    pub net: crate::features::NetStats,
    pub quality: i32,
    pub quality_score: f64,
    pub quality_sent: bool,
    /// publisher-set subscription permissions (None = everyone may subscribe)
    pub sub_perm: Option<pb::SubscriptionPermission>,
    /// subscriptions refused by a publisher's permissions (granted later if allowed)
    pub denied: Vec<TrackKey>,
    /// published data tracks: (publisher handle, track sid)
    pub data_tracks: Vec<(u16, String)>,
    /// data track subscriptions (requested and active)
    pub data_subs: Vec<crate::datatrack::DataSub>,
    pub next_data_handle: u16,
    pub auto_subscribe_data_track: bool,
    /// data blobs stored by this participant
    pub blobs: Vec<pb::DataBlob>,
    /// ICE servers handed to this participant (empty = node defaults)
    pub ice_servers: Vec<pb::IceServer>,
    /// a forwarded participant (ForwardParticipant): the source's mirror
    pub forward: Option<Box<crate::forward::Shadow>>,
    /// subscriptions to forwarded tracks homed on another shard
    pub remote_subs: Vec<crate::fanout::TrackRef>,
}

impl Participant {
    pub fn protocol(&self) -> i32 {
        self.client.protocol
    }

    pub fn send(&self, msg: pb::signal_response::Message) {
        self.signal.push(pb::SignalResponse { message: Some(msg) });
    }

    pub fn unbound_mids(&self) -> Vec<Mid> {
        self.unbound.iter().map(|(m, _)| *m).collect()
    }

    pub fn ready(&self) -> bool {
        matches!(self.state, ParticipantState::Joined | ParticipantState::Active)
    }
}

pub struct PendingTrack {
    pub cid: String,
    pub info: pb::TrackInfo,
}

/// One simulcast layer / encoding of a published track.
#[derive(Debug, Clone, Copy)]
pub struct Encoding {
    pub ssrc: Ssrc,
    pub layer: u8,
    pub codec: Codec,
    pub last_keyframe_request: Option<Instant>,
}

pub struct PublishedTrack {
    pub key: TrackKey,
    pub publisher: Pid,
    pub room: String,
    pub info: pb::TrackInfo,
    /// primary codec's m-line
    pub mid: Mid,
    /// every m-line carrying this track: one per codec (primary + backups)
    pub mids: Vec<(Mid, Codec)>,
    /// declared codecs, primary first
    pub codecs: Vec<Codec>,
    pub kind: MediaKind,
    pub codec: Codec,
    /// publisher payload type → codec
    pub pt_codecs: Vec<(u8, Codec)>,
    pub encodings: Vec<Encoding>,
    pub subscribers: Vec<Pid>,
    /// shards hosting subscribers of this track, with subscriber counts
    pub fan_shards: Vec<(u16, u32)>,
    /// per-subscriber downtrack state mirrored from the hosts (dynacast)
    pub sub_states: FxHashMap<crate::fanout::SubId, crate::fanout::DownState>,
    /// subscribers in rooms this track is forwarded to: (session, host)
    pub remote_subs: Vec<(crate::fanout::SubId, u16)>,
    /// forward links to other nodes receiving this track, with the layers
    /// each needs
    pub link_subs: Vec<(crate::link::LinkId, crate::link::Wanted)>,
    /// a mirror's track fed by a link: (link, the track's key at the source)
    pub proxy: Option<(crate::link::LinkId, u64)>,
    pub audio_level: Option<AudioLevel>,
    pub muted: bool,
    pub first_subscriber_notified: bool,
    /// dynacast: last per-codec layer enablement sent to the publisher
    pub dynacast_sent: Vec<(Codec, [bool; 3])>,
    /// a pending downgrade becomes effective at this time
    pub dynacast_downgrade_at: Option<Instant>,
}

impl PublishedTrack {
    pub fn add_fan_shard(&mut self, shard: u16) {
        match self.fan_shards.iter_mut().find(|(s, _)| *s == shard) {
            Some((_, n)) => *n += 1,
            None => self.fan_shards.push((shard, 1)),
        }
    }

    pub fn remove_fan_shard(&mut self, shard: u16) {
        if let Some(i) = self.fan_shards.iter().position(|(s, _)| *s == shard) {
            self.fan_shards[i].1 -= 1;
            if self.fan_shards[i].1 == 0 {
                self.fan_shards.swap_remove(i);
            }
        }
    }
}

/// Map a simulcast rid to LiveKit's spatial layer (q/h/f, also numeric rids).
pub fn layer_for_rid(rid: Option<Rid>, layers: &[pb::VideoLayer]) -> u8 {
    let Some(rid) = rid else { return 0 };
    let r: &str = &rid;
    // explicit mapping from AddTrackRequest layers if the client sent rids
    if let Some(l) = layers.iter().find(|l| l.rid == r) {
        return l.quality.clamp(0, 2) as u8;
    }
    match r {
        "q" | "0" => 0,
        "h" | "1" => 1,
        "f" | "2" => 2,
        _ => 0,
    }
}
