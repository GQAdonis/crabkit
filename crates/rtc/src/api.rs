//! RoomService operations executed on the room's shard.

use std::time::Instant;

use bytes::Bytes;
use crabkit_proto as pb;
use crabkit_proto::Message;
use pb::signal_response::Message as Resp;

use crate::engine::{Engine, ServiceEvent};
use crate::pc::ChannelKind;

/// API failure, mapped to Twirp codes by the service layer.
#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    #[error("{0}")]
    NotFound(&'static str),
    #[error("{0}")]
    InvalidArgument(String),
    #[error("{0}")]
    FailedPrecondition(&'static str),
}

impl Engine {
    pub fn list_rooms(&self, names: &[String]) -> Vec<pb::Room> {
        self.rooms
            .values()
            .filter(|r| names.is_empty() || names.iter().any(|n| n == r.name()))
            .map(|r| r.info.clone())
            .collect()
    }

    pub fn create_room(&mut self, req: &pb::CreateRoomRequest, now: Instant) -> pb::Room {
        self.create_room_ext(req, now).0
    }

    /// Create (or update) a room; `true` if this call created it.
    pub fn create_room_ext(&mut self, req: &pb::CreateRoomRequest, now: Instant) -> (pb::Room, bool) {
        let created = !self.rooms.contains_key(&req.name);
        let info = self.get_or_create_room(req, now).info.clone();
        self.process(now);
        (info, created)
    }

    /// Close every room (server shutdown). Returns how many were open.
    pub fn close_all(&mut self, reason: pb::DisconnectReason, now: Instant) -> usize {
        let names: Vec<String> = self.rooms.keys().cloned().collect();
        for name in &names {
            self.close_room(name, reason);
        }
        self.process(now);
        names.len()
    }

    /// Names of the rooms on this engine.
    pub fn room_names(&self) -> Vec<String> {
        self.rooms.keys().cloned().collect()
    }

    /// Give up a room another node owns now (this node was cut off from
    /// the cluster and the room was reassigned). Participants are told to
    /// reconnect (`STATE_MISMATCH` + `RECONNECT`, as livekit-server does for
    /// a session it no longer has), which brings them to the owner. No
    /// `room_finished`: the room lives on, elsewhere.
    pub fn evict_room(&mut self, name: &str, now: Instant) -> bool {
        let found = self.evict_room_inner(name);
        self.process(now);
        found
    }

    pub fn delete_room(&mut self, name: &str, now: Instant) -> Result<(), ApiError> {
        if !self.close_room(name, pb::DisconnectReason::RoomDeleted) {
            return Err(ApiError::NotFound("room not found"));
        }
        self.process(now);
        Ok(())
    }

    pub fn list_participants(&self, room: &str) -> Result<Vec<pb::ParticipantInfo>, ApiError> {
        let r = self.rooms.get(room).ok_or(ApiError::NotFound("room not found"))?;
        Ok(r.participants.iter().filter(|p| self.parts.contains_key(p)).map(|p| self.participant_info(*p)).collect())
    }

    pub fn get_participant(&self, room: &str, identity: &str) -> Result<pb::ParticipantInfo, ApiError> {
        let pid = self.participant_by_identity(room, identity).ok_or(ApiError::NotFound("participant not found"))?;
        Ok(self.participant_info(pid))
    }

    pub fn remove_participant(&mut self, room: &str, identity: &str, now: Instant) -> Result<(), ApiError> {
        let pid = self.participant_by_identity(room, identity).ok_or(ApiError::NotFound("participant not found"))?;
        self.close_participant(pid, pb::DisconnectReason::ParticipantRemoved, true);
        self.process(now);
        Ok(())
    }

    pub fn mute_published_track(
        &mut self,
        room: &str,
        identity: &str,
        track_sid: &str,
        muted: bool,
        now: Instant,
    ) -> Result<pb::TrackInfo, ApiError> {
        let pid = self.participant_by_identity(room, identity).ok_or(ApiError::NotFound("participant not found"))?;
        if !muted && !self.rooms.get(room).is_some_and(|r| r.enable_remote_unmute) {
            return Err(ApiError::FailedPrecondition("remote unmute not enabled"));
        }
        let key = self
            .track_by_sid(room, track_sid)
            .filter(|k| self.tracks[k].publisher == pid)
            .ok_or(ApiError::NotFound("track not found"))?;
        self.set_track_muted(key, muted);
        self.parts[&pid].send(Resp::Mute(pb::MuteTrackRequest { sid: track_sid.to_owned(), muted }));
        let info = self.tracks[&key].info.clone();
        self.process(now);
        Ok(info)
    }

    pub fn update_participant(&mut self, req: &pb::UpdateParticipantRequest, now: Instant) -> Result<pb::ParticipantInfo, ApiError> {
        let pid = self
            .participant_by_identity(&req.room, &req.identity)
            .ok_or(ApiError::NotFound("participant not found"))?;
        let lim = &self.cfg.limit;
        if lim.max_metadata_size > 0 && req.metadata.len() > lim.max_metadata_size as usize {
            return Err(ApiError::InvalidArgument("metadata exceeds limits".into()));
        }
        if lim.max_participant_name_length > 0 && req.name.len() > lim.max_participant_name_length {
            return Err(ApiError::InvalidArgument("name exceeds limits".into()));
        }
        let p = self.parts.get_mut(&pid).unwrap();
        if !req.metadata.is_empty() {
            p.metadata = req.metadata.clone();
        }
        if !req.name.is_empty() {
            p.name = req.name.clone();
        }
        for (k, v) in &req.attributes {
            if v.is_empty() {
                p.attributes.remove(k);
            } else {
                p.attributes.insert(k.clone(), v.clone());
            }
        }
        let mut revoke_publish = false;
        let mut revoke_subscribe = false;
        if let Some(perm) = &req.permission {
            revoke_publish = p.permission.can_publish && !perm.can_publish;
            revoke_subscribe = p.permission.can_subscribe && !perm.can_subscribe;
            let agent = p.permission.agent_flag();
            p.permission = perm.clone();
            p.permission.set_agent_flag(agent);
            if let Some(v) = p.grants.video.as_mut() {
                v.update_from_permission(perm);
            }
            p.hidden = perm.hidden;
        }
        let (room, identity) = (p.room.clone(), p.identity.clone());
        if revoke_publish {
            for k in self.parts[&pid].published.clone() {
                self.unpublish_track(k, true);
            }
        }
        if revoke_subscribe {
            for k in self.parts[&pid].subscribed.clone() {
                self.unsubscribe(pid, k);
            }
        }
        self.touch_info_now(pid);
        self.events.push(ServiceEvent::ClaimsChanged { room, identity });
        self.process(now);
        Ok(self.participant_info(pid))
    }

    pub fn update_subscriptions(&mut self, req: &pb::UpdateSubscriptionsRequest, now: Instant) -> Result<(), ApiError> {
        let pid = self
            .participant_by_identity(&req.room, &req.identity)
            .ok_or(ApiError::NotFound("participant not found"))?;
        self.on_subscription(
            pid,
            pb::UpdateSubscription {
                track_sids: req.track_sids.clone(),
                subscribe: req.subscribe,
                participant_tracks: req.participant_tracks.clone(),
            },
        );
        self.process(now);
        Ok(())
    }

    pub fn send_data(&mut self, req: &pb::SendDataRequest, now: Instant) -> Result<(), ApiError> {
        if !self.rooms.contains_key(&req.room) {
            return Err(ApiError::NotFound("room not found"));
        }
        if !req.nonce.is_empty() && req.nonce.len() != 16 {
            return Err(ApiError::InvalidArgument("nonce should be 16-bytes or not present".into()));
        }
        #[allow(deprecated)]
        let mut dest = req.destination_identities.clone();
        #[allow(deprecated)]
        for sid in &req.destination_sids {
            if let Some(r) = self.rooms.get(&req.room) {
                for p in &r.participants {
                    if let Some(pp) = self.parts.get(p)
                        && pp.sid == *sid && !dest.contains(&pp.identity) {
                            dest.push(pp.identity.clone());
                        }
                }
            }
        }
        #[allow(deprecated)]
        let dp = pb::DataPacket {
            kind: req.kind,
            destination_identities: dest.clone(),
            value: Some(pb::data_packet::Value::User(pb::UserPacket {
                payload: req.data.clone(),
                destination_sids: req.destination_sids.clone(),
                destination_identities: dest.clone(),
                topic: req.topic.clone(),
                nonce: req.nonce.clone(),
                ..Default::default()
            })),
            ..Default::default()
        };
        let kind = if req.kind == pb::data_packet::Kind::Lossy as i32 { ChannelKind::Lossy } else { ChannelKind::Reliable };
        self.route_data(&req.room, None, &dest, kind, Bytes::from(dp.encode_to_vec()));
        self.process(now);
        Ok(())
    }

    pub fn update_room_metadata(&mut self, room: &str, metadata: &str, now: Instant) -> Result<pb::Room, ApiError> {
        let r = self.rooms.get_mut(room).ok_or(ApiError::NotFound("room not found"))?;
        r.info.metadata = metadata.to_owned();
        let info = r.info.clone();
        self.send_room_update(room);
        self.process(now);
        Ok(info)
    }

    /// Room snapshot for webhooks/listing.
    pub fn room_info(&self, room: &str) -> Option<pb::Room> {
        self.rooms.get(room).map(|r| r.info.clone())
    }

    /// The room a participant is in now (it may have been moved).
    pub fn participant_room(&self, pid: crate::state::Pid) -> Option<String> {
        self.parts.get(&pid).filter(|p| !p.closed).map(|p| p.room.clone())
    }

    /// Re-issue claims for a participant (token refresh).
    pub fn participant_claims(&self, room: &str, identity: &str) -> Option<crabkit_auth::ClaimGrants> {
        let pid = self.participant_by_identity(room, identity)?;
        let p = &self.parts[&pid];
        let mut g = p.grants.clone();
        g.name = p.name.clone();
        g.metadata = p.metadata.clone();
        g.attributes = Some(p.attributes.clone());
        Some(g)
    }

    pub fn send_refresh_token(&self, room: &str, identity: &str, token: String) {
        if let Some(pid) = self.participant_by_identity(room, identity) {
            self.parts[&pid].send(Resp::RefreshToken(token));
        }
    }
}

/// `agent` survives permission updates (LiveKit `UpdateFromPermission`).
trait AgentFlag {
    fn agent_flag(&self) -> bool;
    fn set_agent_flag(&mut self, v: bool);
}

#[allow(deprecated)]
impl AgentFlag for pb::ParticipantPermission {
    fn agent_flag(&self) -> bool {
        self.agent
    }
    fn set_agent_flag(&mut self, v: bool) {
        self.agent = v;
    }
}
