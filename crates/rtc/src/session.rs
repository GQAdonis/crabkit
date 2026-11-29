//! Participant lifecycle: join, resume, info broadcast, leave/close, room close.

use std::time::Instant;

use crabkit_auth::ClaimGrants;
use crabkit_proto as pb;
use pb::signal_response::Message as Resp;

use crate::engine::{Engine, ServiceEvent, unix_ms};
use crate::ids;
use crate::pc::{Pc, PcId, PcRole};
use crate::queue::LocalQueue;
use crate::room::Room;
use crate::state::{Participant, ParticipantState, Pid};

pub const PROTOCOL_VERSION: i32 = 16;
/// LiveKit `subscriberUpdateInterval`: updates about subscriber-only
/// participants are batched (per room, by identity) and sent at most this
/// often; publishers' and immediate (metadata/permission) updates go at once.
pub(crate) const SUBSCRIBER_UPDATE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(3);
/// LiveKit `roomUpdateInterval`: participant-count RoomUpdates are sent at
/// most this often.
pub(crate) const ROOM_UPDATE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);
/// LiveKit `room.update_batch_target_size`: ParticipantUpdate chunk size.
const UPDATE_BATCH_TARGET_SIZE: usize = 128 * 1024;
pub const PING_INTERVAL_S: i32 = 5;
pub const PING_TIMEOUT_S: i32 = 15;

/// Everything the service layer extracted from the `/rtc` request + token.
#[derive(Debug, Clone)]
pub struct JoinParams {
    pub room: String,
    pub grants: ClaimGrants,
    pub client: pb::ClientInfo,
    pub auto_subscribe: bool,
    /// subscribe to data tracks automatically (LiveKit default: off)
    pub auto_subscribe_data_track: bool,
    pub adaptive_stream: bool,
    pub reconnect: bool,
    pub reconnect_reason: i32,
    pub disable_ice_lite: bool,
    /// metadata / attribute overrides from the join request
    pub metadata: Option<String>,
    pub attributes: Option<std::collections::HashMap<String, String>>,
    /// room settings from the token's `roomConfig` (applied on create)
    pub room_config: Option<pb::RoomConfiguration>,
    /// single peer connection mode (`join_request` / `/rtc/v1`)
    pub single_pc: bool,
    /// tracks announced in the join request (single-PC fast publish)
    pub add_track_requests: Vec<pb::AddTrackRequest>,
    /// publisher offer carried in the join request
    pub publisher_offer: Option<pb::SessionDescription>,
    /// per-participant ICE servers (TURN credentials); empty = node defaults
    pub ice_servers: Vec<pb::IceServer>,
}

#[derive(Debug, thiserror::Error)]
pub enum JoinError {
    #[error("room has already closed")]
    RoomClosed,
    #[error("room has exceeded its max participants")]
    MaxParticipants,
    #[error("requested room does not exist")]
    RoomNotFound,
    #[error("could not resume participant: state mismatch")]
    StateMismatch(pb::LeaveRequest),
}

impl JoinError {
    pub fn http_status(&self) -> u16 {
        match self {
            Self::RoomNotFound => 404,
            Self::MaxParticipants => 503,
            Self::RoomClosed | Self::StateMismatch(_) => 500,
        }
    }
}

pub struct Joined {
    pub pid: Pid,
    pub sid: String,
    pub signal: crate::SignalQueue,
}

pub fn leave_request(protocol: i32, reason: pb::DisconnectReason, action: pb::leave_request::Action) -> pb::LeaveRequest {
    if protocol > 12 {
        pb::LeaveRequest {
            can_reconnect: action != pb::leave_request::Action::Disconnect,
            reason: reason as i32,
            action: action as i32,
            regions: None,
        }
    } else {
        pb::LeaveRequest {
            can_reconnect: action != pb::leave_request::Action::Disconnect,
            reason: reason as i32,
            ..Default::default()
        }
    }
}

impl Engine {
    pub fn server_info(&self) -> pb::ServerInfo {
        pb::ServerInfo {
            edition: pb::server_info::Edition::Standard as i32,
            version: self.cfg.server_version.clone(),
            protocol: PROTOCOL_VERSION,
            region: self.cfg.region.clone(),
            node_id: self.cfg.node_id.clone(),
            ..Default::default()
        }
    }

    pub fn room_exists(&self, name: &str) -> bool {
        self.rooms.contains_key(name)
    }

    /// Create the room if needed (fires `room_started`).
    pub fn get_or_create_room(&mut self, req: &pb::CreateRoomRequest, now: Instant) -> &mut Room {
        if !self.rooms.contains_key(&req.name) {
            let d = &self.cfg.room;
            let now_ms = unix_ms();
            let info = pb::Room {
                sid: ids::new_id(ids::ROOM_PREFIX),
                name: req.name.clone(),
                empty_timeout: if req.empty_timeout > 0 { req.empty_timeout } else { d.empty_timeout },
                departure_timeout: if req.departure_timeout > 0 {
                    req.departure_timeout
                } else {
                    d.departure_timeout
                },
                max_participants: if req.max_participants > 0 {
                    req.max_participants
                } else {
                    d.max_participants
                },
                creation_time: now_ms / 1000,
                creation_time_ms: now_ms,
                turn_password: ids::new_id(""),
                enabled_codecs: d
                    .enabled_codecs
                    .iter()
                    .map(|c| pb::Codec { mime: c.mime.clone(), fmtp_line: c.fmtp_line.clone() })
                    .collect(),
                metadata: req.metadata.clone(),
                ..Default::default()
            };
            let mut room = Room::new(info, now);
            room.enable_remote_unmute = d.enable_remote_unmute;
            room.sync_streams = req.sync_streams || d.sync_streams;
            let snapshot = room.info.clone();
            self.rooms.insert(req.name.clone(), room);
            self.events.push(ServiceEvent::RoomUpsert(snapshot.clone()));
            self.webhook("room_started", |e| e.room = Some(snapshot));
            self.init_room_dispatches(&req.name, &req.agents);
            self.egress_on_room_created(&req.name, req.egress.as_ref());
        } else if let Some(room) = self.rooms.get_mut(&req.name) {
            // CreateRoom on an existing room updates its settings
            if req.empty_timeout > 0 {
                room.info.empty_timeout = req.empty_timeout;
            }
            if req.departure_timeout > 0 {
                room.info.departure_timeout = req.departure_timeout;
            }
            if req.max_participants > 0 {
                room.info.max_participants = req.max_participants;
            }
            if !req.metadata.is_empty() {
                room.info.metadata = req.metadata.clone();
            }
        }
        self.rooms.get_mut(&req.name).expect("just inserted")
    }

    /// How long a learned TURN/TLS fallback applies to rejoins.
    const TLS_FALLBACK_TTL: std::time::Duration = std::time::Duration::from_secs(300);

    /// `SwitchCandidateProtocol`: with TLS, the participant's next join only
    /// gets TURN/TLS and `force_relay` (the client rejoins by itself). Like
    /// LiveKit, only applied when this node offers TURN/TLS.
    pub(crate) fn on_switch_candidate_protocol(&mut self, pid: Pid, proto: i32, now: Instant) {
        if proto != pb::CandidateProtocol::Tls as i32 {
            return;
        }
        let Some(p) = self.parts.get(&pid) else { return };
        if !p.ice_servers.iter().flat_map(|s| &s.urls).any(|u| u.starts_with("turns:")) {
            return;
        }
        self.tls_fallback.retain(|_, until| *until > now);
        self.tls_fallback.insert((p.room.clone(), p.identity.clone()), now + Self::TLS_FALLBACK_TTL);
    }

    fn tls_fallback_active(&self, room: &str, identity: &str, now: Instant) -> bool {
        self.tls_fallback.get(&(room.to_owned(), identity.to_owned())).is_some_and(|until| *until > now)
    }

    /// ICE servers for a joining participant: TURN/TLS only under a fallback.
    fn ice_servers_for_join(&self, params: &JoinParams, now: Instant) -> Vec<pb::IceServer> {
        if !self.tls_fallback_active(&params.room, &params.grants.identity, now) {
            return params.ice_servers.clone();
        }
        params
            .ice_servers
            .iter()
            .filter_map(|s| {
                let urls: Vec<String> = s.urls.iter().filter(|u| u.starts_with("turns:")).cloned().collect();
                (!urls.is_empty()).then(|| pb::IceServer { urls, ..s.clone() })
            })
            .collect()
    }

    fn client_configuration(&self, p: &crate::state::Participant, now: Instant) -> Option<pb::ClientConfiguration> {
        self.tls_fallback_active(&p.room, &p.identity, now).then(|| pb::ClientConfiguration {
            force_relay: pb::ClientConfigSetting::Enabled as i32,
            ..Default::default()
        })
    }

    /// Join (or resume) a participant. The returned queue carries every
    /// `SignalResponse` for the WebSocket, starting with the JoinResponse.
    pub fn join(&mut self, params: JoinParams, now: Instant) -> Result<Joined, JoinError> {
        let identity = params.grants.identity.clone();
        // existing session with this identity?
        let existing = self.rooms.get(&params.room).and_then(|r| r.by_identity.get(&identity).copied());
        if params.reconnect {
            match existing {
                Some(pid) if !self.parts[&pid].closed => return Ok(self.resume(pid, &params, now)),
                _ => {
                    let leave = leave_request(
                        params.client.protocol,
                        pb::DisconnectReason::StateMismatch,
                        pb::leave_request::Action::Reconnect,
                    );
                    return Err(JoinError::StateMismatch(leave));
                }
            }
        }
        if let Some(old) = existing {
            self.close_participant(old, pb::DisconnectReason::DuplicateIdentity, true);
        }

        let mut create = pb::CreateRoomRequest { name: params.room.clone(), ..Default::default() };
        if let Some(rc) = &params.room_config {
            create.empty_timeout = rc.empty_timeout;
            create.departure_timeout = rc.departure_timeout;
            create.max_participants = rc.max_participants;
            create.metadata = rc.metadata.clone();
            create.sync_streams = rc.sync_streams;
            create.agents = rc.agents.clone();
            create.egress = rc.egress.clone();
        }
        let join_ice = self.ice_servers_for_join(&params, now);
        let room = self.get_or_create_room(&create, now);
        if room.closed {
            return Err(JoinError::RoomClosed);
        }
        let dependent = is_dependent(&params.grants);
        let recorder = crate::egress::is_recorder(&params.grants);
        let max = room.info.max_participants;
        if max > 0 && !dependent {
            let count = room.participants.len() as u32;
            if count >= max {
                return Err(JoinError::MaxParticipants);
            }
        }

        let pid = Pid(self.next_id());
        let sid = ids::new_id(ids::PARTICIPANT_PREFIX);
        tracing::debug!(?pid, %sid, "join");
        let video = params.grants.video().clone();
        let protocol = params.client.protocol;
        let can_subscribe = video.can_subscribe();
        let single_pc = params.single_pc;
        let subscriber_primary = !single_pc && protocol > 2 && can_subscribe;

        let mut settings = self.cfg.rtc.clone();
        settings.ice_lite = settings.ice_lite && !params.disable_ice_lite && protocol > 5;
        let publisher = PcId::new(pid, PcRole::Publisher);
        let pub_pc = Pc::new(PcRole::Publisher, &settings, now);
        self.add_pc(publisher, pub_pc);
        let ice_lite = settings.ice_lite;
        // subscriber session: home shard for small rooms, spread when large
        let sub_host = if single_pc { self.shard } else { self.place_sub(&params.room) };

        let mut attributes = params.grants.attributes.clone().unwrap_or_default();
        if let Some(a) = &params.attributes {
            for (k, v) in a {
                if v.is_empty() {
                    attributes.remove(k);
                } else {
                    attributes.insert(k.clone(), v.clone());
                }
            }
        }
        let signal = LocalQueue::signal();
        let p = Participant {
            pid,
            room: params.room.clone(),
            sid: sid.clone(),
            identity: identity.clone(),
            name: params.grants.name.clone(),
            metadata: params.metadata.clone().unwrap_or_else(|| params.grants.metadata.clone()),
            attributes,
            permission: video.to_permission(),
            kind: params.grants.participant_kind() as i32,
            kind_details: params.grants.kind_details().into_iter().map(|k| k as i32).collect(),
            hidden: video.hidden,
            dependent,
            recorder,
            one_shot: false,
            whip_offer: None,

            grants: params.grants,
            client: params.client,
            state: ParticipantState::Joining,
            joined_at_ms: unix_ms(),
            version: 0,
            info_dirty: false,
            info_immediate: false,
            is_publisher: false,
            disconnect_reason: 0,
            auto_subscribe: params.auto_subscribe,
            adaptive_stream: params.adaptive_stream,
            subscriber_primary,
            signal: signal.clone(),
            publisher,
            sub_host: Some(sub_host),
            sub_connected: false,
            sub_ever_connected: false,
            pending_tracks: Vec::new(),
            unbound: Vec::new(),
            single_pc,
            pending_backups: Vec::new(),
            published: Vec::new(),
            subscribed: Vec::new(),
            wanted: Default::default(),
            sub_limited: Vec::new(),
            settings_pending: Default::default(),
            settings_applied: None,
            last_simulate: None,
            data_tokens: (crate::data::DATA_BURST_BYTES, now),
            last_reliable_seq: 0,
            last_signal: now,
            created: now,
            closed: false,
            net: Default::default(),
            quality: pb::ConnectionQuality::Excellent as i32,
            quality_sent: false,
            quality_score: 100.0,
            sub_perm: None,
            sub_perm_index: None,
            denied: Vec::new(),
            data_tracks: Vec::new(),
            data_subs: Vec::new(),
            next_data_handle: 0,
            auto_subscribe_data_track: params.auto_subscribe_data_track,
            blobs: Vec::new(),
            ice_servers: join_ice,
            forward: None,
            remote_subs: Vec::new(),
        };
        self.parts.insert(pid, p);
        let room = self.rooms.get_mut(&params.room).expect("room exists");
        room.participants.push(pid);
        room.by_identity.insert(identity, pid);
        if sub_host == self.shard {
            room.local_subs += 1;
        }
        if !dependent {
            room.ever_joined = true;
        }
        if recorder {
            self.refresh_active_recording(&params.room);
        }

        let sub_id = self.sub_id(pid);
        if single_pc {
            self.sub_open_single_pc(sub_id, publisher, protocol);
        } else {
            let open = crate::fanout::Relay::Open {
                sub: sub_id,
                server_channels: subscriber_primary,
                data_track: self.cfg.enable_data_tracks,
                ice_lite,
                protocol,
            };
            self.relay(sub_host, open, now);
        }

        // JoinResponse must be the first message on the socket
        let join = self.join_response(pid);
        self.parts[&pid].send(Resp::Join(join));
        self.set_state(pid, ParticipantState::Joined);
        self.refresh_room_counts(&params.room);

        // fast start: existing tracks go into the very first subscriber offer
        if can_subscribe && self.parts[&pid].auto_subscribe {
            let track_keys = self.room_tracks(&params.room, Some(pid));
            for key in track_keys {
                self.subscribe(pid, key);
            }
            self.subscribe_forwarded(pid, now);
        }
        for req in params.add_track_requests {
            self.add_track(pid, req);
        }
        if let Some(offer) = params.publisher_offer {
            self.on_publisher_offer(pid, offer, now);
        }
        self.agents_on_join(pid);
        self.process(now);
        Ok(Joined { pid, sid, signal })
    }

    fn resume(&mut self, pid: Pid, params: &JoinParams, now: Instant) -> Joined {
        let server_info = self.server_info();
        let p = self.parts.get_mut(&pid).expect("participant exists");
        if !params.ice_servers.is_empty() {
            p.ice_servers = params.ice_servers.clone();
        }
        let ice_servers = if p.ice_servers.is_empty() { self.cfg.ice_servers.clone() } else { p.ice_servers.clone() };
        // swap the signal sink: the old WebSocket is done
        p.signal.close();
        let signal = LocalQueue::signal();
        p.signal = signal.clone();
        p.client = params.client.clone();
        p.last_signal = now;
        let sid = p.sid.clone();
        let last_seq = p.last_reliable_seq;
        p.send(Resp::Reconnect(pb::ReconnectResponse {
            ice_servers,
            client_configuration: None,
            server_info: Some(server_info),
            last_message_seq: last_seq,
        }));
        let room = p.room.clone();
        let mut all = Vec::new();
        if let Some(r) = self.rooms.get(&room) {
            for other in &r.participants {
                if let Some(op) = self.parts.get(other)
                    && (!op.hidden || *other == pid) {
                        all.push(self.participant_info(*other));
                    }
            }
        }
        let room_info = self.rooms.get(&room).map(|r| r.info.clone());
        let p = &self.parts[&pid];
        p.send(Resp::Update(pb::ParticipantUpdate { participants: all }));
        if let Some(info) = room_info {
            p.send(Resp::RoomUpdate(pb::RoomUpdate { room: Some(info) }));
        }
        // ICE restart on the subscriber PC
        if let (Some(host), false) = (p.sub_host, p.single_pc) {
            let sub = self.sub_id(pid);
            self.relay(host, crate::fanout::Relay::IceRestart { sub }, now);
        }
        self.process(now);
        Joined { pid, sid, signal }
    }

    pub(crate) fn join_response(&self, pid: Pid) -> pb::JoinResponse {
        let p = &self.parts[&pid];
        let room = &self.rooms[&p.room];
        let others = room
            .participants
            .iter()
            .filter(|o| **o != pid)
            .filter(|o| self.parts.get(o).is_some_and(|op| !op.hidden && !op.closed))
            .map(|o| self.participant_info(*o))
            .collect();
        let video = p.grants.video();
        pb::JoinResponse {
            room: Some(room.info.clone()),
            participant: Some(self.participant_info(pid)),
            other_participants: others,
            server_version: self.cfg.server_version.clone(),
            ice_servers: if p.ice_servers.is_empty() { self.cfg.ice_servers.clone() } else { p.ice_servers.clone() },
            subscriber_primary: p.subscriber_primary,
            alternative_url: String::new(),
            client_configuration: self.client_configuration(p, Instant::now()),
            server_region: self.cfg.region.clone(),
            ping_timeout: PING_TIMEOUT_S,
            ping_interval: PING_INTERVAL_S,
            server_info: Some(self.server_info()),
            sif_trailer: room.sif_trailer.clone().into(),
            enabled_publish_codecs: room.info.enabled_codecs.clone(),
            fast_publish: video.can_publish(),
        }
    }

    /// Current `ParticipantInfo` (with `lk.rtc.*` attributes stripped).
    pub fn participant_info(&self, pid: Pid) -> pb::ParticipantInfo {
        let p = &self.parts[&pid];
        if let Some(f) = &p.forward {
            return self.shadow_info(p, f);
        }
        let tracks = p
            .published
            .iter()
            .filter_map(|k| self.tracks.get(k))
            .map(|t| {
                let mut info = t.info.clone();
                info.muted = t.muted;
                info
            })
            .collect();
        pb::ParticipantInfo {
            sid: p.sid.clone(),
            identity: p.identity.clone(),
            state: p.state as i32,
            tracks,
            metadata: p.metadata.clone(),
            joined_at: p.joined_at_ms / 1000,
            joined_at_ms: p.joined_at_ms,
            name: p.name.clone(),
            version: p.version,
            permission: Some(p.permission.clone()),
            region: self.cfg.region.clone(),
            is_publisher: p.is_publisher,
            kind: p.kind,
            attributes: p
                .attributes
                .iter()
                .filter(|(k, _)| !k.starts_with("lk.rtc."))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            disconnect_reason: p.disconnect_reason,
            kind_details: p.kind_details.clone(),
            client_protocol: p.client.client_protocol,
            data_tracks: p.data_tracks.iter().filter_map(|(_, sid)| self.data_tracks.get(sid)).map(|t| t.info.clone()).collect(),
            ..Default::default()
        }
    }

    /// Send pending ParticipantInfo changes to everyone in the room.
    pub(crate) fn broadcast_info_changes(&mut self) {
        if self.info_changed.is_empty() {
            return;
        }
        let changed = std::mem::take(&mut self.info_changed);
        if !self.forwards.is_empty() || !self.link_forwards.is_empty() {
            let now = Instant::now();
            for pid in &changed {
                if self.forwards.contains_key(pid) {
                    self.forward_changed(*pid, now);
                }
                self.link_forward_changed(*pid);
            }
        }
        let mut by_room: rustc_hash::FxHashMap<String, Vec<pb::ParticipantInfo>> = Default::default();
        let mut now_list = Vec::new();
        for pid in changed {
            let Some(p) = self.parts.get_mut(&pid) else { continue };
            p.info_dirty = false;
            let immediate = std::mem::take(&mut p.info_immediate);
            let room = p.room.clone();
            let hidden = p.hidden;
            let info = self.participant_info(pid);
            if self.cfg.participant_store {
                self.events.push(ServiceEvent::ParticipantUpsert(room.clone(), Box::new(info.clone())));
            }
            // hidden participants' updates only go to themselves
            let mut self_sent = false;
            if !hidden {
                now_list.clear();
                self.push_participant_update(&room, info.clone(), immediate, &mut now_list);
                self_sent = !now_list.is_empty();
                by_room.entry(room).or_default().append(&mut now_list);
            }
            // the participant hears about its own change right away
            if let Some(p) = self.parts.get(&pid)
                && !self_sent
                && p.ready()
                && !p.closed
            {
                p.send(Resp::Update(pb::ParticipantUpdate { participants: vec![info] }));
            }
        }
        for (room, infos) in by_room {
            self.send_participant_updates(&room, infos);
        }
    }

    /// Route one participant's new info to its room (LiveKit
    /// `PushAndDequeueUpdates`): a publisher's or an immediate update goes
    /// out now (into `now`, superseding anything batched for that identity);
    /// a subscriber-only participant's update is batched by identity.
    pub(crate) fn push_participant_update(
        &mut self,
        room: &str,
        info: pb::ParticipantInfo,
        immediate: bool,
        now: &mut Vec<pb::ParticipantInfo>,
    ) {
        let Some(r) = self.rooms.get_mut(room) else { return };
        if let Some(existing) = r.batched_updates.get(&info.identity) {
            if existing.sid == info.sid {
                if info.version < existing.version {
                    return; // out of order
                }
            } else {
                // a newer session of the identity: the older one is gone;
                // send both now to signal the switch
                let mut old = r.batched_updates.remove(&info.identity).expect("present");
                old.state = pb::participant_info::State::Disconnected as i32;
                now.push(old);
                now.push(info);
                return;
            }
        }
        if immediate || info.is_publisher {
            r.batched_updates.remove(&info.identity);
            now.push(info);
        } else {
            r.batched_updates.insert(info.identity.clone(), info);
        }
    }

    /// Send `infos` to every ready participant of `room`, in chunks of about
    /// [`UPDATE_BATCH_TARGET_SIZE`] (each chunk is built once and shared by
    /// every receiver, so it is also encoded once).
    pub(crate) fn send_participant_updates(&self, room: &str, infos: Vec<pb::ParticipantInfo>) {
        if infos.is_empty() {
            return;
        }
        let Some(r) = self.rooms.get(room) else { return };
        let mut chunks: Vec<Vec<pb::ParticipantInfo>> = Vec::new();
        let mut size = 0;
        for i in infos {
            let s = prost::Message::encoded_len(&i);
            if size + s > UPDATE_BATCH_TARGET_SIZE && chunks.last().is_some_and(|c| !c.is_empty()) {
                chunks.push(Vec::new());
                size = 0;
            }
            if chunks.is_empty() {
                chunks.push(Vec::new());
            }
            size += s;
            chunks.last_mut().expect("pushed").push(i);
        }
        let chunks: Vec<_> = chunks
            .into_iter()
            .map(|c| crate::SharedSignal::new(Resp::Update(pb::ParticipantUpdate { participants: c })))
            .collect();
        for recv in &r.participants {
            let Some(rp) = self.parts.get(recv) else { continue };
            if !rp.ready() || rp.closed {
                continue;
            }
            for c in &chunks {
                rp.send_shared(c);
            }
        }
    }

    /// Tick: flush batched participant updates (at most every
    /// [`SUBSCRIBER_UPDATE_INTERVAL`] per room).
    pub(crate) fn flush_batched_updates(&mut self, now: Instant) {
        let due: Vec<String> = self
            .rooms
            .iter()
            .filter(|(_, r)| {
                !r.batched_updates.is_empty()
                    && r.last_batch_flush.is_none_or(|t| now.saturating_duration_since(t) >= SUBSCRIBER_UPDATE_INTERVAL)
            })
            .map(|(k, _)| k.clone())
            .collect();
        for room in due {
            let Some(r) = self.rooms.get_mut(&room) else { continue };
            r.last_batch_flush = Some(now);
            let mut infos: Vec<pb::ParticipantInfo> = r.batched_updates.drain().map(|(_, i)| i).collect();
            infos.sort_by_key(|i| i.joined_at_ms);
            self.send_participant_updates(&room, infos);
        }
    }

    pub(crate) fn on_participant_active(&mut self, pid: Pid, _now: Instant) {
        let p = &self.parts[&pid];
        let room = p.room.clone();
        let info = self.participant_info(pid);
        let room_info = self.rooms.get(&room).map(|r| r.info.clone());
        self.webhook("participant_joined", |e| {
            e.room = room_info;
            e.participant = Some(info);
        });
        // auto-subscribe others to tracks that were waiting for this participant
        self.subscribe_wanted(pid);
        self.auto_subscribe_data_tracks(pid);
    }

    /// Recompute `num_participants`/`num_publishers` and push a RoomUpdate.
    pub(crate) fn refresh_room_counts(&mut self, room: &str) {
        let Some(r) = self.rooms.get(room) else { return };
        let (mut n, mut pubs) = (0u32, 0u32);
        for pid in &r.participants {
            if let Some(p) = self.parts.get(pid) {
                if !p.dependent {
                    n += 1;
                }
                if p.is_publisher {
                    pubs += 1;
                }
            }
        }
        let r = self.rooms.get_mut(room).unwrap();
        if r.info.num_participants != n || r.info.num_publishers != pubs {
            r.info.num_participants = n;
            r.info.num_publishers = pubs;
            r.room_update_pending = true;
        }
    }

    pub(crate) fn send_room_update(&mut self, room: &str) {
        let Some(r) = self.rooms.get_mut(room) else { return };
        r.room_update_pending = false;
        r.last_room_update = Some(Instant::now());
        let info = r.info.clone();
        self.events.push(ServiceEvent::RoomUpsert(info.clone()));
        let msg = crate::SharedSignal::new(Resp::RoomUpdate(pb::RoomUpdate { room: Some(info) }));
        for pid in &r.participants {
            if let Some(p) = self.parts.get(pid)
                && p.ready() {
                    p.send_shared(&msg);
                }
        }
    }

    /// Close a participant: leave, unpublish, unsubscribe, notify the room.
    pub fn close_participant(&mut self, pid: Pid, reason: pb::DisconnectReason, send_leave: bool) {
        let Some(p) = self.parts.get_mut(&pid) else { return };
        if p.closed {
            return;
        }
        if p.forward.is_some() {
            self.remove_shadow(pid, reason, true, Instant::now());
            return;
        }
        tracing::debug!(sid = %p.sid, identity = %p.identity, ?reason, "closing participant");
        p.closed = true;
        p.disconnect_reason = reason as i32;
        if send_leave {
            let leave = leave_request(p.protocol(), reason, pb::leave_request::Action::Disconnect);
            p.send(Resp::Leave(leave));
        }
        p.signal.close();
        let was_active = p.state == ParticipantState::Active;
        p.state = ParticipantState::Disconnected;
        p.version += 1;
        let room = p.room.clone();
        let sim_key = (room.clone(), p.sid.clone());
        let published = std::mem::take(&mut p.published);
        let subscribed: Vec<_> = p.subscribed.clone();
        let (pub_pc, sub_host) = (p.publisher, p.sub_host);
        let now = Instant::now();
        self.simulated_speaker_off.remove(&sim_key);

        for key in published {
            self.unpublish_track(key, false);
        }
        self.close_data_tracks(pid);
        if let Some(identity) = self.parts.get(&pid).map(|p| p.identity.clone()) {
            self.agents_on_leave(&room, &identity);
        }
        for key in subscribed {
            self.unsubscribe(pid, key);
        }
        self.drop_forwarded_subs(pid, now);
        if let Some(identity) = self.parts.get(&pid).map(|p| p.identity.clone()) {
            self.forward_source_closed(pid, &identity, now);
            self.link_forward_closed(pid);
        }
        if let Some(host) = sub_host {
            let sub = self.sub_id(pid);
            self.relay(host, crate::fanout::Relay::Close { sub }, now);
        }
        self.remove_pc(pub_pc);

        let info = self.participant_info(pid);
        let (dependent, hidden) = (self.parts[&pid].dependent, self.parts[&pid].hidden);
        let local_sub = sub_host == Some(self.shard);
        if let Some(r) = self.rooms.get_mut(&room) {
            r.participants.retain(|x| *x != pid);
            if local_sub {
                r.local_subs = r.local_subs.saturating_sub(1);
            }
            if r.by_identity.get(&info.identity) == Some(&pid) {
                r.by_identity.remove(&info.identity);
                if self.cfg.participant_store {
                    self.events.push(ServiceEvent::ParticipantGone { room: room.clone(), identity: info.identity.clone(), store: true });
                }
            }
            if !dependent {
                r.last_left = Some(Instant::now());
            }
        }
        // tell everyone else (batched unless a publisher left)
        if !hidden {
            let mut list = Vec::new();
            self.push_participant_update(&room, info.clone(), false, &mut list);
            self.send_participant_updates(&room, list);
        }
        let room_info = self.rooms.get(&room).map(|r| r.info.clone());
        let ev = if was_active { "participant_left" } else { "participant_connection_aborted" };
        self.webhook(ev, |e| {
            e.room = room_info;
            e.participant = Some(info);
        });
        let was_recorder = self.parts.remove(&pid).is_some_and(|p| p.recorder);
        if was_recorder {
            self.refresh_active_recording(&room);
        }
        self.refresh_room_counts(&room);
    }

    /// See [`Engine::evict_room`].
    pub(crate) fn evict_room_inner(&mut self, name: &str) -> bool {
        let Some(room) = self.rooms.get_mut(name) else { return false };
        room.closed = true;
        let pids = room.participants.clone();
        let reason = pb::DisconnectReason::StateMismatch;
        let first_event = self.events.len();
        for pid in pids {
            if let Some(p) = self.parts.get(&pid)
                && !p.closed
                && p.forward.is_none()
            {
                p.send(Resp::Leave(leave_request(p.protocol(), reason, pb::leave_request::Action::Reconnect)));
            }
            self.close_participant(pid, reason, false);
        }
        for ev in &mut self.events[first_event..] {
            if let ServiceEvent::ParticipantGone { room, store, .. } = ev
                && room == name
            {
                *store = false;
            }
        }
        if self.rooms.remove(name).is_none() {
            return false;
        }
        self.events.push(ServiceEvent::RoomEvicted(name.to_owned()));
        true
    }

    /// Close a room (DeleteRoom / idle). Remaining participants get a Leave.
    pub fn close_room(&mut self, name: &str, reason: pb::DisconnectReason) -> bool {
        let Some(room) = self.rooms.get_mut(name) else { return false };
        room.closed = true;
        let pids = room.participants.clone();
        for pid in pids {
            self.close_participant(pid, reason, true);
        }
        let Some(room) = self.rooms.remove(name) else { return false };
        let end_reason = match reason {
            pb::DisconnectReason::RoomDeleted => pb::RoomEndReason::RoomEndApiDelete,
            pb::DisconnectReason::ServerShutdown => pb::RoomEndReason::RoomEndServerShutdown,
            _ => pb::RoomEndReason::RoomEndIdleTimeout,
        };
        let info = room.info;
        self.events.push(ServiceEvent::RoomClosed(info.name.clone()));
        self.webhook("room_finished", |e| {
            e.room = Some(info);
            e.room_end_reason = end_reason as i32;
        });
        true
    }

    /// Periodic housekeeping (call ~every 100 ms): idle rooms, speakers,
    /// room updates, signal ping timeouts.
    pub fn tick(&mut self, now: Instant) {
        // idle rooms
        let to_close: Vec<String> = self
            .rooms
            .iter()
            .filter(|(_, r)| {
                let n = r.participants.iter().filter(|p| self.parts.get(p).is_some_and(|p| !p.dependent)).count();
                r.should_close(now, n)
            })
            .map(|(k, _)| k.clone())
            .collect();
        for name in to_close {
            self.close_room(&name, pb::DisconnectReason::RoomClosed);
        }
        // participants whose signal connection went silent and never
        // connected media, or that cannot keep up with their signalling
        let stale: Vec<Pid> = self
            .parts
            .values()
            .filter(|p| {
                !p.closed
                    && ((p.state < ParticipantState::Active
                        && now.duration_since(p.created).as_secs() > 60)
                        || (!p.one_shot && now.duration_since(p.last_signal).as_secs() > (PING_TIMEOUT_S as u64) * 2)
                        || p.signal.overflowed())
            })
            .map(|p| p.pid)
            .collect();
        for pid in stale {
            let p = &self.parts[&pid];
            if p.signal.overflowed() {
                tracing::info!(sid = %p.sid, identity = %p.identity, "signal queue overflow: closing slow consumer");
                self.close_participant(pid, pb::DisconnectReason::SignalClose, false);
                continue;
            }
            let reason = if p.state < ParticipantState::Active {
                pb::DisconnectReason::JoinFailure
            } else {
                pb::DisconnectReason::SignalClose
            };
            self.close_participant(pid, reason, true);
        }
        self.update_speakers(now);
        self.update_connection_quality(now);
        self.rpc_tick(now);
        self.kick_downtracks(now);
        self.flush_all_track_settings(now);
        self.dynacast_tick(now);
        if !self.simulated_speaker_off.is_empty() {
            let due: Vec<(String, String)> =
                self.simulated_speaker_off.iter().filter(|(_, t)| **t <= now).map(|(k, _)| k.clone()).collect();
            for key in due {
                self.simulated_speaker_off.remove(&key);
                let (room, sid) = key;
                self.broadcast_speakers(&room, vec![pb::SpeakerInfo { sid, level: 0.0, active: false }]);
            }
        }
        self.flush_batched_updates(now);
        // participant counts: at most every ROOM_UPDATE_INTERVAL per room
        let pending: Vec<String> = self
            .rooms
            .iter()
            .filter(|(_, r)| {
                r.room_update_pending
                    && r.last_room_update.is_none_or(|t| now.saturating_duration_since(t) >= ROOM_UPDATE_INTERVAL)
            })
            .map(|(k, _)| k.clone())
            .collect();
        for r in pending {
            self.send_room_update(&r);
        }
        self.process(now);
    }

    /// The signaling WebSocket serving `queue` closed. Ignored if the
    /// participant has since resumed on a new connection.
    pub fn signal_closed(&mut self, pid: Pid, queue: &crate::SignalQueue, now: Instant) {
        let Some(p) = self.parts.get(&pid) else { return };
        if !p.signal.same(queue) {
            return;
        }
        // a slow consumer is not resumable
        if queue.overflowed() {
            self.close_participant(pid, pb::DisconnectReason::SignalClose, false);
            self.process(now);
            return;
        }
        // keep the session for resume if media is up; otherwise it's gone
        let primary_connected = if p.subscriber_primary {
            p.sub_ever_connected
        } else {
            self.pcs.get(&p.publisher).is_some_and(|pc| pc.ever_connected)
        };
        if !primary_connected {
            self.close_participant(pid, pb::DisconnectReason::SignalClose, false);
        }
        self.process(now);
    }

    pub fn participant_by_identity(&self, room: &str, identity: &str) -> Option<Pid> {
        self.rooms.get(room)?.by_identity.get(identity).copied()
    }
}

/// Agents and egress don't count toward room occupancy.
pub fn is_dependent(g: &ClaimGrants) -> bool {
    let kind = g.participant_kind();
    matches!(kind, pb::participant_info::Kind::Agent | pb::participant_info::Kind::Egress)
        || g.video().agent
        || g.video().recorder
}
