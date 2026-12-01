//! Room state.

use std::time::{Duration, Instant};

use crabkit_proto as pb;
use rustc_hash::FxHashMap;

use crate::state::Pid;

pub struct Room {
    pub info: pb::Room,
    /// participants in join order
    pub participants: Vec<Pid>,
    pub by_identity: FxHashMap<String, Pid>,
    pub created: Instant,
    pub last_left: Option<Instant>,
    pub ever_joined: bool,
    pub closed: bool,
    pub sif_trailer: Vec<u8>,
    /// last speaker levels sent (sid → quantized level)
    pub speakers: Vec<(String, f32)>,
    pub last_speaker_update: Instant,
    pub room_update_pending: bool,
    /// last RoomUpdate broadcast (count changes are sent at most every
    /// `ROOM_UPDATE_INTERVAL`)
    pub last_room_update: Option<Instant>,
    /// participant updates about subscriber-only participants waiting for
    /// the next batch, by identity (LiveKit `batchedUpdates`)
    pub batched_updates: FxHashMap<String, pb::ParticipantInfo>,
    pub last_batch_flush: Option<Instant>,
    /// participants whose subscriber session is hosted on this shard
    /// (`place_sub`)
    pub local_subs: usize,
    pub enable_remote_unmute: bool,
    pub sync_streams: bool,
    /// recently sent reliable data (seq-tagged) for late joiners — bounded
    pub data_cache: std::collections::VecDeque<(Instant, Pid, bytes::Bytes)>,
    pub user_nonces: std::collections::VecDeque<(Instant, bytes::Bytes)>,
    /// the nonces in `user_nonces`, for O(1) dedupe
    pub nonce_set: rustc_hash::FxHashSet<bytes::Bytes>,
    pub agent_dispatches: Vec<pb::AgentDispatch>,
    /// agent participant identity → job id
    pub agent_jobs: FxHashMap<String, String>,
    /// identities that have published (publisher agents launch once)
    pub has_published: rustc_hash::FxHashSet<String>,
    /// auto egress (room configuration)
    pub participant_egress: Option<pb::AutoParticipantEgress>,
    pub track_egress: Option<pb::AutoTrackEgress>,
    pub launched_participant_egress: rustc_hash::FxHashSet<String>,
    /// (identity, track sid)
    pub launched_track_egress: rustc_hash::FxHashSet<(String, String)>,
}

impl Room {
    pub fn new(info: pb::Room, now: Instant) -> Self {
        Self {
            info,
            participants: Vec::new(),
            by_identity: FxHashMap::default(),
            created: now,
            last_left: None,
            ever_joined: false,
            closed: false,
            sif_trailer: crate::ids::random_bytes(32),
            speakers: Vec::new(),
            last_speaker_update: now,
            room_update_pending: false,
            last_room_update: None,
            batched_updates: FxHashMap::default(),
            last_batch_flush: None,
            local_subs: 0,
            enable_remote_unmute: false,
            sync_streams: false,
            data_cache: Default::default(),
            user_nonces: Default::default(),
            nonce_set: Default::default(),
            agent_dispatches: Vec::new(),
            agent_jobs: FxHashMap::default(),
            has_published: Default::default(),
            participant_egress: None,
            track_egress: None,
            launched_participant_egress: Default::default(),
            launched_track_egress: Default::default(),
        }
    }

    pub fn name(&self) -> &str {
        &self.info.name
    }

    /// Whether the room should close now (LiveKit `CloseIfEmpty` rules).
    pub fn should_close(&self, now: Instant, non_dependent: usize) -> bool {
        if self.closed || non_dependent > 0 {
            return false;
        }
        if self.ever_joined
            && let Some(left) = self.last_left {
                return now.duration_since(left) >= Duration::from_secs(u64::from(self.info.departure_timeout));
            }
        let empty = Duration::from_secs(u64::from(self.info.empty_timeout));
        now.duration_since(self.created) >= empty
    }
}
