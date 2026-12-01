//! The shard engine: owns every room, participant and peer connection on one
//! core, and drives their str0m state machines from network input, timers and
//! signaling.
//!
//! Everything is single-threaded. Processing one input may emit RTP into many
//! subscriber connections; those are marked dirty and drained before the
//! batched UDP transmit is flushed, so a fan-out burst becomes one `sendmmsg`.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::net::SocketAddr;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crabkit_proto as pb;
use crabkit_sfu::audio_level::AudioLevelConfig;
use rustc_hash::{FxHashMap, FxHashSet};
use str0m::net::{Protocol, Receive};
use str0m::{Event, IceConnectionState, Input, Output};

use crate::pc::{Pc, PcId, PcRole, RtcSettings};
use crate::queue::Notify;
use crate::room::Room;
use crate::state::{Participant, ParticipantState, Pid, PublishedTrack, TrackKey};
use crate::udp::{TxBatch, stun_server_ufrag};

/// Static configuration shared by all engines.
pub struct EngineConfig {
    pub node_id: String,
    pub region: String,
    pub server_version: String,
    pub room: crabkit_config::RoomConfig,
    pub limit: crabkit_config::LimitConfig,
    pub audio: AudioLevelConfig,
    pub rtc: RtcSettings,
    pub ice_servers: Vec<pb::IceServer>,
    pub enable_data_tracks: bool,
    pub enable_participant_data_blob: bool,
    pub dynacast_pause_delay: Duration,
    /// subscribers of one room kept on its home shard before new subscriber
    /// sessions are spread over the least-loaded shards
    pub fanout_threshold: usize,
    /// emit `ParticipantUpsert` / `ParticipantGone` (cluster participant store)
    pub participant_store: bool,
    /// pause video downtracks the subscriber's bandwidth cannot carry
    /// (`rtc.congestion_control.allow_pause`)
    pub allow_pause: bool,
}

/// Sends a batch of relay messages to another shard on the given lane:
/// [`Lane::Control`](crate::fanout::Lane) must be delivered reliably,
/// [`Lane::Media`](crate::fanout::Lane) may be dropped when the destination
/// is behind (`try_send`). Returns `false` if the batch was dropped.
pub type RelaySender = Box<dyn Fn(u16, Vec<crate::fanout::Relay>, crate::fanout::Lane) -> bool>;

/// Something the service layer must act on (webhooks, token refresh, ...).
#[allow(clippy::large_enum_variant)] // built once per key / event; boxing buys nothing
#[derive(Debug)]
pub enum ServiceEvent {
    Webhook(pb::WebhookEvent),
    /// Participant metadata/permissions changed; service should refresh the token.
    ClaimsChanged { room: String, identity: String },
    /// Room created or its public state changed (cluster room store).
    RoomUpsert(pb::Room),
    /// Room closed on this node (cluster room store / routing).
    RoomClosed(String),
    /// agent jobs wanted (matched with workers by the service)
    LaunchAgents(Vec<crate::agents::LaunchRequest>),
    /// agent jobs to stop
    TerminateJobs(Vec<(String, crate::agents::TerminateReason)>),
    /// auto egress to start (room configuration)
    StartEgress(Box<crabkit_proto::rpc::StartEgressRequest>),
    /// a participant's public state changed (`room_participants:<room>`)
    ParticipantUpsert(String, Box<pb::ParticipantInfo>),
    /// a participant left its room (`store`: drop it from
    /// `room_participants:<room>`; not when the room was evicted, since the
    /// owner's entries live there)
    ParticipantGone { room: String, identity: String, store: bool },
    /// room given up to the node that took it over (see `Engine::evict_room`)
    RoomEvicted(String),
    /// a forward link ended here: close its connection
    LinkClose(crate::link::LinkId),
}

/// A bound media socket and the address advertised for it in ICE candidates
/// (differs from the bind address behind 1:1 NAT).
pub struct MediaSocket {
    pub advertised: SocketAddr,
    pub tx: TxBatch,
}

pub struct Engine {
    pub(crate) cfg: Rc<EngineConfig>,
    pub(crate) rooms: FxHashMap<String, Room>,
    pub(crate) parts: FxHashMap<Pid, Participant>,
    pub(crate) pcs: FxHashMap<PcId, Pc>,
    pub(crate) tracks: FxHashMap<TrackKey, PublishedTrack>,
    /// track sid → key (every entry of `tracks`; maintained by
    /// `insert_track` / `remove_track`)
    pub(crate) track_sids: FxHashMap<String, TrackKey>,
    pub(crate) data_tracks: FxHashMap<String, crate::datatrack::DataTrack>,
    /// (publisher pc, ssrc) → (track, layer, codec)
    pub(crate) ssrc_map: FxHashMap<(PcId, u32), (TrackKey, u8, crabkit_sfu::Codec)>,
    addr_map: FxHashMap<SocketAddr, PcId>,
    pub(crate) ufrag_map: FxHashMap<String, PcId>,
    timers: BinaryHeap<Reverse<(Instant, PcId)>>,
    /// one socket per advertised candidate address
    pub(crate) sockets: Vec<MediaSocket>,
    pub(crate) dirty: Vec<PcId>,
    pub(crate) dirty_set: FxHashSet<PcId>,
    pub events: Vec<ServiceEvent>,
    next_id: u64,
    pub timer_notify: Rc<Notify>,
    /// deadline the timer task is currently sleeping until (`None` = idle)
    pub armed_deadline: Option<Instant>,
    /// participants whose ParticipantInfo changed and must be broadcast
    pub(crate) info_changed: Vec<Pid>,
    /// participants with coalesced UpdateTrackSettings waiting for the tick
    pub(crate) settings_dirty: Vec<Pid>,
    pub(crate) started: Instant,
    /// simulated speaker updates to turn off: (room, sid) → when (one per participant)
    pub(crate) simulated_speaker_off: FxHashMap<(String, String), Instant>,
    /// (room, identity) → until when rejoins are forced through TURN/TLS
    pub(crate) tls_fallback: FxHashMap<(String, String), Instant>,
    /// WHIP sessions ended by `DELETE` (no close notification to ingress)
    pub(crate) whip_deleted: rustc_hash::FxHashSet<String>,
    /// ForwardParticipant: source participant → (destination home, room)
    pub(crate) forwards: FxHashMap<Pid, Vec<(u16, String)>>,
    /// ForwardParticipant to other nodes: source participant → its links
    pub(crate) link_forwards: FxHashMap<Pid, Vec<crate::link::LinkId>>,
    pub(crate) links: FxHashMap<crate::link::LinkId, crate::link::LinkEnd>,
    pub(crate) link_tx: Option<crate::link::LinkSender>,

    // ---- multi-core fan-out
    /// this shard's index
    pub(crate) shard: u16,
    /// subscriber sessions hosted here
    pub(crate) subs: FxHashMap<crate::fanout::SubId, crate::fanout::SubSession>,
    pub(crate) sub_by_pc: FxHashMap<PcId, crate::fanout::SubId>,
    /// local subscribers per track
    pub(crate) fan: FxHashMap<crate::fanout::TrackRef, Vec<crate::fanout::SubId>>,
    pub(crate) outbox: Vec<(u16, crate::fanout::Relay)>,
    pub(crate) relay_tx: Option<RelaySender>,
    /// subscriber sessions per shard (shared by all shards)
    pub(crate) load: Arc<[AtomicUsize]>,
    /// connections that may need a (re)negotiation
    pub(crate) neg_queue: Vec<PcId>,
    pub(crate) rx_packets: u64,
    pub(crate) rx_bytes: u64,
    /// media-lane batches / messages the mesh refused (destination behind)
    pub(crate) relay_dropped_batches: u64,
    pub(crate) relay_dropped_msgs: u64,
    /// ICE-TCP frames dropped because the connection's queue was full
    pub(crate) tcp_dropped: u64,
    /// client data packets dropped (rate limit / too many destinations)
    pub(crate) data_dropped: u64,
    /// ICE-TCP: (local advertised, remote) → outgoing frame queue
    tcp_conns: FxHashMap<(SocketAddr, SocketAddr), crate::queue::LocalQueue<Vec<u8>>>,
    tcp_addr_map: FxHashMap<(SocketAddr, SocketAddr), PcId>,
    pub(crate) last_quality: Instant,
    /// server-initiated RPCs awaiting a response, by request id
    pub(crate) rpc_pending: FxHashMap<String, crate::features::PendingRpc>,
}

pub(crate) fn unix_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

impl Engine {
    pub fn new(cfg: Rc<EngineConfig>, sockets: Vec<MediaSocket>) -> std::io::Result<Self> {
        Ok(Self {
            cfg,
            rooms: FxHashMap::default(),
            parts: FxHashMap::default(),
            pcs: FxHashMap::default(),
            tracks: FxHashMap::default(),
            track_sids: FxHashMap::default(),
            data_tracks: FxHashMap::default(),
            ssrc_map: FxHashMap::default(),
            addr_map: FxHashMap::default(),
            ufrag_map: FxHashMap::default(),
            timers: BinaryHeap::new(),
            sockets,
            dirty: Vec::new(),
            dirty_set: FxHashSet::default(),
            events: Vec::new(),
            next_id: 1,
            timer_notify: Rc::new(Notify::default()),
            armed_deadline: None,
            info_changed: Vec::new(),
            settings_dirty: Vec::new(),
            started: Instant::now(),
            simulated_speaker_off: FxHashMap::default(),
            tls_fallback: FxHashMap::default(),
            whip_deleted: Default::default(),
            forwards: Default::default(),
            link_forwards: Default::default(),
            links: Default::default(),
            link_tx: None,
            shard: 0,
            subs: FxHashMap::default(),
            sub_by_pc: FxHashMap::default(),
            fan: FxHashMap::default(),
            outbox: Vec::new(),
            relay_tx: None,
            load: Arc::from([AtomicUsize::new(0)]),
            neg_queue: Vec::new(),
            rx_packets: 0,
            rx_bytes: 0,
            relay_dropped_batches: 0,
            relay_dropped_msgs: 0,
            tcp_dropped: 0,
            data_dropped: 0,
            tcp_conns: FxHashMap::default(),
            tcp_addr_map: FxHashMap::default(),
            last_quality: Instant::now(),
            rpc_pending: FxHashMap::default(),
        })
    }

    /// Connect this engine to the other shards.
    pub fn set_mesh(&mut self, shard: u16, load: Arc<[AtomicUsize]>, tx: RelaySender) {
        self.shard = shard;
        self.load = load;
        self.relay_tx = Some(tx);
    }

    /// Apply a batch of relay messages from another shard.
    pub fn on_relay_batch(&mut self, msgs: Vec<crate::fanout::Relay>, now: Instant) {
        for m in msgs {
            self.on_relay(m, now);
        }
        self.process(now);
    }

    /// Where to host a new subscriber session for `room`.
    pub(crate) fn place_sub(&self, room: &str) -> u16 {
        let local = self.rooms.get(room).map_or(0, |r| r.local_subs);
        let host = if self.load.len() <= 1 || local < self.cfg.fanout_threshold {
            self.shard
        } else {
            let mine = self.load[self.shard as usize].load(Ordering::Relaxed);
            let (best, best_load) = self
                .load
                .iter()
                .enumerate()
                .map(|(i, l)| (i as u16, l.load(Ordering::Relaxed)))
                .min_by_key(|(_, l)| *l)
                .unwrap_or((self.shard, mine));
            if best_load < mine { best } else { self.shard }
        };
        self.load[host as usize].fetch_add(1, Ordering::Relaxed);
        host
    }

    /// Flag a connection for (re)negotiation at the end of this step.
    pub(crate) fn want_negotiation(&mut self, id: PcId) {
        if let Some(pc) = self.pcs.get_mut(&id) {
            pc.negotiation_needed = true;
            self.neg_queue.push(id);
        }
    }

    pub fn config(&self) -> &EngineConfig {
        &self.cfg
    }

    pub(crate) fn next_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    pub(crate) fn add_pc(&mut self, id: PcId, mut pc: Pc) {
        self.ufrag_map.insert(pc.ufrag.clone(), id);
        pc.ufrags = vec![pc.ufrag.clone()];
        self.timers.push(Reverse((pc.next_timeout, id)));
        self.pcs.insert(id, pc);
        self.mark_dirty(id);
    }

    /// Remove a connection and every demux entry pointing at it (by the keys
    /// it recorded: no scan of the shard-wide maps).
    pub(crate) fn remove_pc(&mut self, id: PcId) {
        if let Some(mut pc) = self.pcs.remove(&id) {
            pc.rtc.disconnect();
            for u in &pc.ufrags {
                if self.ufrag_map.get(u) == Some(&id) {
                    self.ufrag_map.remove(u);
                }
            }
            for a in &pc.remote_addrs {
                if self.addr_map.get(a) == Some(&id) {
                    self.addr_map.remove(a);
                }
            }
            for s in &pc.ssrcs {
                self.ssrc_map.remove(&(id, *s));
            }
        }
    }

    /// Route STUN for `ufrag` to connection `id` (a new local ufrag after an
    /// ICE restart). The previous ufrag stays routable until the client
    /// switches over; older ones are dropped.
    pub(crate) fn add_ufrag(&mut self, id: PcId, ufrag: String) {
        let Some(pc) = self.pcs.get_mut(&id) else { return };
        if !pc.ufrags.contains(&ufrag) {
            pc.ufrags.push(ufrag.clone());
        }
        while pc.ufrags.len() > crate::pc::MAX_UFRAGS {
            let old = pc.ufrags.remove(0);
            if self.ufrag_map.get(&old) == Some(&id) {
                self.ufrag_map.remove(&old);
            }
        }
        self.ufrag_map.insert(ufrag.clone(), id);
        pc.ufrag = ufrag;
    }

    /// Re-read a connection's local ICE ufrag (it rotates on ICE restart) and
    /// keep the STUN demux map in sync.
    pub(crate) fn sync_ufrag(&mut self, id: PcId) {
        let Some(pc) = self.pcs.get_mut(&id) else { return };
        let current = pc.rtc.direct_api().local_ice_credentials().ufrag;
        if current != pc.ufrag {
            self.add_ufrag(id, current);
        }
    }

    #[inline]
    pub(crate) fn mark_dirty(&mut self, id: PcId) {
        if self.dirty_set.insert(id) {
            self.dirty.push(id);
        }
    }

    /// Earliest time any connection wants a timeout.
    pub fn next_deadline(&mut self) -> Option<Instant> {
        while let Some(Reverse((t, id))) = self.timers.peek().copied() {
            match self.pcs.get(&id) {
                Some(pc) if pc.next_timeout == t => return Some(t),
                _ => {
                    self.timers.pop();
                }
            }
        }
        None
    }

    /// Network input received on socket `sock` (index into the shard's sockets).
    pub fn on_datagram(&mut self, now: Instant, sock: usize, source: SocketAddr, data: &[u8]) {
        self.rx_packets += 1;
        self.rx_bytes += data.len() as u64;
        let destination = self.sockets[sock].advertised;
        let id = match self.addr_map.get(&source) {
            Some(id) => *id,
            None => {
                let Some(id) = stun_server_ufrag(data).and_then(|u| self.ufrag_map.get(u)).copied()
                else {
                    return;
                };
                // learned before STUN integrity is checked: bound per
                // connection, oldest address evicted
                let Some(pc) = self.pcs.get_mut(&id) else { return };
                if pc.remote_addrs.len() >= crate::pc::MAX_REMOTE_ADDRS {
                    let old = pc.remote_addrs.remove(0);
                    if self.addr_map.get(&old) == Some(&id) {
                        self.addr_map.remove(&old);
                    }
                }
                pc.remote_addrs.push(source);
                self.addr_map.insert(source, id);
                id
            }
        };
        let Some(pc) = self.pcs.get_mut(&id) else {
            self.addr_map.remove(&source);
            return;
        };
        let Ok(contents) = data.try_into() else { return };
        let input = Input::Receive(
            now,
            Receive { proto: Protocol::Udp, source, destination, contents },
        );
        if let Err(e) = pc.rtc.handle_input(input) {
            tracing::debug!(?id, "rtc input error: {e}");
        }
        self.mark_dirty(id);
        self.process(now);
    }

    /// A new ICE-TCP connection; frames to send are pushed into the returned
    /// queue (RFC 4571 framing already applied). The queue is bounded at
    /// [`MEDIA_QUEUE_MAX_BYTES`](crate::queue::MEDIA_QUEUE_MAX_BYTES): frames
    /// that do not fit are dropped.
    pub fn tcp_open(&mut self, local: SocketAddr, remote: SocketAddr) -> crate::queue::LocalQueue<Vec<u8>> {
        let q = crate::queue::LocalQueue::media(crate::queue::MEDIA_QUEUE_MAX_BYTES);
        self.tcp_conns.insert((local, remote), q.clone());
        q
    }

    pub fn tcp_closed(&mut self, local: SocketAddr, remote: SocketAddr) {
        if let Some(q) = self.tcp_conns.remove(&(local, remote)) {
            q.close();
        }
        self.tcp_addr_map.remove(&(local, remote));
    }

    /// One de-framed ICE-TCP packet.
    pub fn on_tcp_frame(&mut self, now: Instant, local: SocketAddr, remote: SocketAddr, data: &[u8]) {
        self.rx_packets += 1;
        self.rx_bytes += data.len() as u64;
        let key = (local, remote);
        tracing::trace!(%local, %remote, len = data.len(), stun = ?stun_server_ufrag(data), "ice-tcp frame");
        let id = match self.tcp_addr_map.get(&key) {
            Some(id) => *id,
            None => {
                let Some(id) = stun_server_ufrag(data).and_then(|u| self.ufrag_map.get(u)).copied() else { return };
                self.tcp_addr_map.insert(key, id);
                id
            }
        };
        let Some(pc) = self.pcs.get_mut(&id) else {
            self.tcp_addr_map.remove(&key);
            return;
        };
        let Ok(contents) = data.try_into() else { return };
        let input = Input::Receive(now, Receive { proto: Protocol::Tcp, source: remote, destination: local, contents });
        if let Err(e) = pc.rtc.handle_input(input) {
            tracing::debug!(?id, "rtc tcp input error: {e}");
        }
        self.mark_dirty(id);
        self.process(now);
    }

    /// Fire every due connection timeout.
    pub fn on_timeout(&mut self, now: Instant) {
        while let Some(Reverse((t, id))) = self.timers.peek().copied() {
            if t > now {
                break;
            }
            self.timers.pop();
            let Some(pc) = self.pcs.get_mut(&id) else { continue };
            if pc.next_timeout != t {
                continue;
            }
            if let Err(e) = pc.rtc.handle_input(Input::Timeout(now)) {
                tracing::debug!(?id, "rtc timeout error: {e}");
            }
            self.mark_dirty(id);
        }
        self.process(now);
    }

    /// Drain every dirty connection, run negotiations, flush UDP.
    pub fn process(&mut self, now: Instant) {
        loop {
            while let Some(id) = self.dirty.pop() {
                self.dirty_set.remove(&id);
                self.drive(id, now);
            }
            self.run_negotiations(now);
            self.broadcast_info_changes();
            if self.dirty.is_empty() {
                break;
            }
        }
        for s in &mut self.sockets {
            s.tx.flush();
        }
        self.flush_outbox();
    }

    /// Offers for connections queued by [`Engine::want_negotiation`] (and any
    /// connection flagged directly).
    fn run_negotiations(&mut self, now: Instant) {
        if self.neg_queue.is_empty() {
            return;
        }
        let mut queue = std::mem::take(&mut self.neg_queue);
        queue.sort_unstable();
        queue.dedup();
        for id in queue.drain(..) {
            let Some(pc) = self.pcs.get(&id) else { continue };
            if !pc.negotiation_needed || pc.pending.is_some() {
                continue;
            }
            let single = self.sub_by_pc.get(&id).and_then(|s| self.subs.get(s)).is_some_and(|s| s.single_pc);
            if single {
                self.request_media_sections(id, now);
            } else if self.sub_by_pc.contains_key(&id) {
                self.negotiate_sub(id, now);
            } else if let Some(pc) = self.pcs.get_mut(&id) {
                pc.negotiation_needed = false;
            }
        }
        if self.neg_queue.is_empty() {
            self.neg_queue = queue; // keep the allocation
        }
    }

    fn drive(&mut self, id: PcId, now: Instant) {
        loop {
            let Some(pc) = self.pcs.get_mut(&id) else { return };
            let out = match pc.rtc.poll_output() {
                Ok(o) => o,
                Err(e) => {
                    tracing::debug!(?id, "poll_output: {e}");
                    pc.rtc.disconnect();
                    self.on_pc_failed(id, now);
                    return;
                }
            };
            match out {
                Output::Transmit(t) if t.proto != Protocol::Udp => {
                    tracing::trace!(src = %t.source, dst = %t.destination, proto = ?t.proto, known = self.tcp_conns.contains_key(&(t.source, t.destination)), "ice-tcp transmit");
                    if let Some(q) = self.tcp_conns.get(&(t.source, t.destination)) {
                        let data: Vec<u8> = t.contents.into();
                        let mut framed = Vec::with_capacity(data.len() + 2);
                        framed.extend_from_slice(&(data.len() as u16).to_be_bytes());
                        framed.extend_from_slice(&data);
                        // bounded by bytes: a stalled TCP peer loses frames, not memory
                        if !q.push(framed) {
                            self.tcp_dropped += 1;
                        }
                    }
                }
                Output::Transmit(t) => {
                    let idx = self.sockets.iter().position(|s| s.advertised == t.source).unwrap_or(0);
                    if let Some(s) = self.sockets.get_mut(idx) {
                        s.tx.push(t.destination, t.contents.into());
                    }
                }
                Output::Timeout(t) => {
                    if pc.next_timeout != t {
                        // wake the timer task iff it sleeps past this deadline
                        let earlier = self.armed_deadline.is_none_or(|armed| t < armed);
                        pc.next_timeout = t;
                        self.timers.push(Reverse((t, id)));
                        if earlier {
                            self.armed_deadline = Some(t);
                            self.timer_notify.notify();
                        }
                    }
                    if !pc.rtc.is_alive() {
                        self.on_pc_failed(id, now);
                    }
                    return;
                }
                Output::Event(e) => self.on_event(id, e, now),
            }
        }
    }

    fn on_event(&mut self, id: PcId, e: Event, now: Instant) {
        match e {
            Event::Connected => self.on_pc_connected(id, now),
            Event::IceConnectionStateChange(IceConnectionState::Disconnected) => {
                // before the first connection "disconnected" only means "no pair
                // to check yet": ICE-TCP/peer-reflexive pairs appear when the
                // client's checks arrive. Never-connected sessions are reaped by
                // the join timeout instead.
                if self.pcs.get(&id).is_some_and(|pc| pc.ever_connected) {
                    self.on_pc_failed(id, now)
                } else {
                    tracing::debug!(?id, "ice disconnected before first connection; waiting for checks");
                }
            }
            Event::IceConnectionStateChange(s) => tracing::debug!(?id, ?s, "ice state"),
            Event::MediaAdded(m) if id.role() == PcRole::Publisher => {
                self.on_media_added(id, m.mid, m.kind, m.direction, now)
            }
            Event::MediaChanged(m) if id.role() == PcRole::Publisher => {
                self.on_media_changed(id, m.mid, m.direction, now)
            }
            Event::RtpPacket(pkt) if id.role() == PcRole::Publisher => {
                self.on_rtp(id, pkt, now)
            }
            Event::KeyframeRequest(req) => self.on_sub_keyframe_request(id, req.mid, now),
            Event::StreamPaused(p) if id.role() == PcRole::Publisher => {
                self.on_stream_paused(id, p.ssrc, p.mid, p.paused)
            }
            Event::ChannelOpen(cid, label) => {
                if let Some(pc) = self.pcs.get_mut(&id) {
                    let kind = crate::pc::ChannelKind::from_label(&label);
                    if !pc.channels.iter().any(|(c, _)| *c == cid) {
                        pc.channels.push((cid, kind));
                    }
                    pc.flush_pending_data(kind);
                }
            }
            Event::ChannelClose(cid) => {
                if let Some(pc) = self.pcs.get_mut(&id) {
                    pc.channels.retain(|(c, _)| *c != cid);
                }
            }
            Event::ChannelData(d) => self.on_channel_data(id, d, now),
            Event::EgressBitrateEstimate(str0m::bwe::BweKind::Twcc { estimate, .. }) => {
                self.on_sub_bwe(id, estimate.as_u64())
            }
            Event::PeerStats(st) => {
                if let Some(sub) = self.sub_by_pc.get(&id).copied() {
                    let loss = st.egress_loss_fraction.unwrap_or(0.0);
                    let rtt = st.rtt.map_or(0, |d| d.as_millis() as u32);
                    self.relay(sub.home, crate::fanout::Relay::SubStats { sub, loss, rtt_ms: rtt }, now);
                }
                if id.role() == PcRole::Publisher {
                    self.on_publisher_stats(id.pid(), st.ingress_loss_fraction, st.rtt);
                }
            }
            Event::Closed => self.on_pc_failed(id, now),
            _ => {}
        }
    }

    fn on_pc_connected(&mut self, id: PcId, now: Instant) {
        tracing::debug!(?id, "pc connected");
        let Some(pc) = self.pcs.get_mut(&id) else { return };
        pc.connected = true;
        pc.ever_connected = true;
        if id.role() == PcRole::Subscriber {
            self.on_sub_pc_connected(id, true, now);
            return;
        }
        let pid = id.pid();
        let Some(p) = self.parts.get(&pid) else { return };
        if !p.subscriber_primary && p.state < ParticipantState::Active {
            self.set_state(pid, ParticipantState::Active);
            self.on_participant_active(pid, now);
        }
    }

    fn on_pc_failed(&mut self, id: PcId, now: Instant) {
        let Some(pc) = self.pcs.get_mut(&id) else { return };
        tracing::debug!(?id, role = ?id.role(), alive = pc.rtc.is_alive(), connected = pc.connected, "peer connection failed");
        let was_connected = pc.connected;
        pc.connected = false;
        if id.role() == PcRole::Subscriber {
            self.on_sub_pc_connected(id, false, now);
            return;
        }
        let pid = id.pid();
        let Some(p) = self.parts.get(&pid) else { return };
        if p.closed {
            return;
        }
        // a dead primary transport ends the session (clients do a full
        // reconnect / resume over signaling)
        if !p.subscriber_primary || was_connected {
            self.close_participant(pid, pb::DisconnectReason::ConnectionTimeout, true);
        }
    }

    /// Home side: the participant's (possibly remote) subscriber connection
    /// changed state.
    pub(crate) fn on_sub_state(&mut self, pid: Pid, connected: bool, now: Instant) {
        let Some(p) = self.parts.get_mut(&pid) else { return };
        if p.closed {
            return;
        }
        p.sub_connected = connected;
        if connected {
            p.sub_ever_connected = true;
            if p.subscriber_primary && p.state < ParticipantState::Active {
                self.set_state(pid, ParticipantState::Active);
                self.on_participant_active(pid, now);
            }
        } else if p.subscriber_primary {
            self.close_participant(pid, pb::DisconnectReason::ConnectionTimeout, true);
        }
    }

    /// Queue a broadcast of this participant's info at the end of the batch.
    pub(crate) fn touch_info(&mut self, pid: Pid) {
        if let Some(p) = self.parts.get_mut(&pid)
            && !p.info_dirty {
                p.info_dirty = true;
                p.version += 1;
                self.info_changed.push(pid);
            }
    }

    /// Like [`Engine::touch_info`], but the room hears about it without
    /// batching (LiveKit: metadata / permission changes are immediate).
    pub(crate) fn touch_info_now(&mut self, pid: Pid) {
        self.touch_info(pid);
        if let Some(p) = self.parts.get_mut(&pid) {
            p.info_immediate = true;
        }
    }

    pub(crate) fn set_state(&mut self, pid: Pid, state: ParticipantState) {
        if let Some(p) = self.parts.get_mut(&pid)
            && state > p.state {
                p.state = state;
                self.touch_info(pid);
            }
    }

    /// Webhook helper.
    pub(crate) fn webhook(&mut self, event: &str, f: impl FnOnce(&mut pb::WebhookEvent)) {
        let mut ev = pb::WebhookEvent {
            event: event.to_owned(),
            id: crate::ids::new_id(crate::ids::EVENT_PREFIX),
            created_at: unix_ms() / 1000,
            ..Default::default()
        };
        f(&mut ev);
        self.events.push(ServiceEvent::Webhook(ev));
    }

    /// Diagnostics.
    pub fn stats(&self) -> EngineStats {
        EngineStats {
            rooms: self.rooms.len(),
            participants: self.parts.values().filter(|p| p.forward.is_none()).count(),
            peer_connections: self.pcs.len(),
            tracks: self.tracks.len(),
            subscriber_sessions: self.subs.len(),
            downtracks: self.subs.values().map(|s| s.downtracks.len()).sum(),
            publishers: self.parts.values().filter(|p| p.is_publisher).count(),
            udp_rx_packets: self.rx_packets,
            udp_rx_bytes: self.rx_bytes,
            udp_sent_packets: self.sockets.iter().map(|s| s.tx.sent_packets).sum(),
            udp_sent_bytes: self.sockets.iter().map(|s| s.tx.sent_bytes).sum(),
            udp_dropped: self.sockets.iter().map(|s| s.tx.dropped).sum(),
            udp_unroutable: self.sockets.iter().map(|s| s.tx.unroutable).sum(),
            relay_dropped_batches: self.relay_dropped_batches,
            relay_dropped_msgs: self.relay_dropped_msgs,
            tcp_dropped: self.tcp_dropped,
            data_dropped: self.data_dropped,
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct EngineStats {
    pub rooms: usize,
    pub participants: usize,
    pub peer_connections: usize,
    pub tracks: usize,
    pub subscriber_sessions: usize,
    pub downtracks: usize,
    pub publishers: usize,
    pub udp_rx_packets: u64,
    pub udp_rx_bytes: u64,
    pub udp_sent_packets: u64,
    pub udp_sent_bytes: u64,
    pub udp_dropped: u64,
    pub udp_unroutable: u64,
    /// cross-shard media batches dropped because the destination's media
    /// mailbox was full
    pub relay_dropped_batches: u64,
    /// messages (mostly RTP packets) in those batches
    pub relay_dropped_msgs: u64,
    /// ICE-TCP frames dropped (connection send queue full)
    pub tcp_dropped: u64,
    /// client data packets dropped (per-participant rate limit, too many
    /// destinations)
    pub data_dropped: u64,
}
