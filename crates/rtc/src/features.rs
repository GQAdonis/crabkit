//! Connection quality, subscription permissions and server-initiated RPC.

use std::time::{Duration, Instant};

use crabkit_proto::{self as pb, Message};
use pb::signal_response::Message as Resp;

use crate::engine::Engine;
use crate::pc::ChannelKind;
use crate::state::{Pid, TrackKey};

/// How often connection quality is re-evaluated and pushed (LiveKit: 5 s).
pub const QUALITY_INTERVAL: Duration = Duration::from_secs(5);

/// Network quality inputs collected from WebRTC stats.
#[derive(Debug, Clone, Copy, Default)]
pub struct NetStats {
    pub pub_loss: f32,
    pub pub_rtt_ms: u32,
    pub sub_loss: f32,
    pub sub_rtt_ms: u32,
}

/// Packet-loss weight per media kind (LiveKit: opus 8 → GOOD at 2.5 % loss,
/// video 10 → GOOD at 2 %).
pub fn loss_weight(has_video: bool) -> f64 {
    if has_video { 10.0 } else { 8.0 }
}

/// Simplified E-model R-factor in `[0, 100]` from loss and RTT (LiveKit's
/// `calculatePacketScore` with RTT included).
pub fn packet_score(loss_fraction: f32, rtt_ms: u32, weight: f64) -> f64 {
    let delay = rtt_ms as f64 / 2.0;
    let delay_effect = if delay > 160.0 { (delay - 120.0) / 10.0 } else { delay / 40.0 };
    let loss_effect = loss_fraction as f64 * 100.0 * weight;
    (100.0 - delay_effect - loss_effect).max(0.0)
}

/// Move `prev` toward `target`: slow to recover, quick to degrade, never
/// below 30 so recovery stays fast.
pub fn smooth(prev: f64, target: f64) -> f64 {
    let factor = if target < prev { 0.8 } else { 0.4 };
    (factor * target + (1.0 - factor) * prev).clamp(30.0, 100.0)
}

pub fn quality_of(score: f64) -> pb::ConnectionQuality {
    if score > 80.0 {
        pb::ConnectionQuality::Excellent
    } else if score > 40.0 {
        pb::ConnectionQuality::Good
    } else if score > 20.0 {
        pb::ConnectionQuality::Poor
    } else {
        pb::ConnectionQuality::Lost
    }
}

/// R-factor → MOS in `[1, 4.5]`.
pub fn mos(score: f64) -> f32 {
    if score <= 0.0 {
        1.0
    } else if score >= 100.0 {
        4.5
    } else {
        (1.0 + 0.035 * score + 0.000007 * score * (score - 60.0) * (100.0 - score)) as f32
    }
}

/// Track permission entries honoured per SubscriptionPermission (further
/// entries are ignored: nobody they name gains access).
pub const MAX_TRACK_PERMISSIONS: usize = 4096;
/// Track sids honoured per track permission entry.
pub const MAX_PERMISSION_TRACKS: usize = 1024;

#[derive(Debug, Default, Clone)]
struct PermEntry {
    all_tracks: bool,
    tracks: rustc_hash::FxHashSet<String>,
}

impl PermEntry {
    fn merge(&mut self, tp: &pb::TrackPermission) {
        self.all_tracks |= tp.all_tracks;
        if !self.all_tracks {
            for s in tp.track_sids.iter().take(MAX_PERMISSION_TRACKS) {
                if self.tracks.len() >= MAX_PERMISSION_TRACKS {
                    break;
                }
                self.tracks.insert(s.clone());
            }
        }
    }

    fn allows(&self, track_sid: &str) -> bool {
        self.all_tracks || self.tracks.contains(track_sid)
    }
}

/// A publisher's subscription permissions, indexed by subscriber sid and
/// identity (O(1) per check instead of scanning the permission list).
#[derive(Debug, Default, Clone)]
pub struct SubPermIndex {
    all: bool,
    by_sid: rustc_hash::FxHashMap<String, PermEntry>,
    by_identity: rustc_hash::FxHashMap<String, PermEntry>,
}

impl SubPermIndex {
    pub fn new(perm: &pb::SubscriptionPermission) -> Self {
        let mut idx = Self { all: perm.all_participants, ..Default::default() };
        if idx.all {
            return idx;
        }
        for tp in perm.track_permissions.iter().take(MAX_TRACK_PERMISSIONS) {
            if !tp.participant_sid.is_empty() {
                idx.by_sid.entry(tp.participant_sid.clone()).or_default().merge(tp);
            }
            if !tp.participant_identity.is_empty() {
                idx.by_identity.entry(tp.participant_identity.clone()).or_default().merge(tp);
            }
        }
        idx
    }

    /// Whether the subscriber (`sid` / `identity`) may receive `track_sid`.
    pub fn allows(&self, sid: &str, identity: &str, track_sid: &str) -> bool {
        self.all
            || self.by_sid.get(sid).is_some_and(|e| e.allows(track_sid))
            || self.by_identity.get(identity).is_some_and(|e| e.allows(track_sid))
    }
}

impl Engine {
    // ------------------------------------------------------------ quality

    pub(crate) fn on_publisher_stats(&mut self, pid: Pid, loss: Option<f32>, rtt: Option<Duration>) {
        if let Some(p) = self.parts.get_mut(&pid) {
            p.net.pub_loss = loss.unwrap_or(0.0);
            p.net.pub_rtt_ms = rtt.map_or(0, |d| d.as_millis() as u32);
        }
    }

    pub(crate) fn on_sub_stats(&mut self, pid: Pid, loss: f32, rtt_ms: u32) {
        if let Some(p) = self.parts.get_mut(&pid) {
            p.net.sub_loss = loss;
            p.net.sub_rtt_ms = rtt_ms;
        }
    }

    /// Push `connection_quality` to everyone whose view changed.
    pub(crate) fn update_connection_quality(&mut self, now: Instant) {
        if now.duration_since(self.last_quality) < QUALITY_INTERVAL {
            return;
        }
        self.last_quality = now;
        let rooms: Vec<String> = self.rooms.keys().cloned().collect();
        for room in rooms {
            let pids = self.rooms[&room].participants.clone();
            let mut infos: Vec<(Pid, pb::ConnectionQualityInfo, bool)> = Vec::new();
            for pid in &pids {
                let Some(p) = self.parts.get_mut(pid) else { continue };
                if p.state != crate::state::ParticipantState::Active {
                    continue;
                }
                let tracks = &self.tracks;
                let has_video = p
                    .published
                    .iter()
                    .chain(p.subscribed.iter())
                    .any(|k| tracks.get(k).is_some_and(|t| t.info.r#type == pb::TrackType::Video as i32));
                let w = loss_weight(has_video);
                let up = if p.is_publisher { packet_score(p.net.pub_loss, p.net.pub_rtt_ms, w) } else { 100.0 };
                let down = packet_score(p.net.sub_loss, p.net.sub_rtt_ms.max(p.net.pub_rtt_ms), w);
                p.quality_score = smooth(p.quality_score, up.min(down));
                let q = quality_of(p.quality_score);
                let mos = mos(p.quality_score);
                let changed = p.quality != q as i32 || !p.quality_sent;
                p.quality = q as i32;
                p.quality_sent = true;
                infos.push((*pid, pb::ConnectionQualityInfo { participant_sid: p.sid.clone(), quality: q as i32, score: mos }, changed));
            }
            if !infos.iter().any(|(_, _, c)| *c) {
                continue;
            }
            let by_pid: rustc_hash::FxHashMap<Pid, usize> = infos.iter().enumerate().map(|(i, (p, _, _))| (*p, i)).collect();
            let mut publishers: Vec<Pid> = Vec::new();
            for recv in &pids {
                let Some(r) = self.parts.get(recv) else { continue };
                if !r.ready() || r.protocol() <= 4 {
                    continue;
                }
                // self + publishers this receiver subscribes to (deduped)
                publishers.clear();
                publishers.push(*recv);
                publishers.extend(r.subscribed.iter().filter_map(|k| self.tracks.get(k)).map(|t| t.publisher));
                publishers.sort_unstable();
                publishers.dedup();
                let mut updates: Vec<pb::ConnectionQualityInfo> =
                    publishers.iter().filter_map(|p| by_pid.get(p)).map(|i| infos[*i].1.clone()).collect();
                if r.protocol() <= 10 {
                    for u in &mut updates {
                        if u.quality == pb::ConnectionQuality::Lost as i32 {
                            u.quality = pb::ConnectionQuality::Poor as i32;
                        }
                    }
                }
                if !updates.is_empty() {
                    r.send(Resp::ConnectionQuality(pb::ConnectionQualityUpdate { updates }));
                }
            }
        }
    }

    // ------------------------------------------------- subscription permissions

    /// Whether `sub` may subscribe to `key` under the publisher's permissions.
    pub(crate) fn may_subscribe(&self, sub: Pid, key: TrackKey) -> bool {
        let Some(t) = self.tracks.get(&key) else { return false };
        self.permits(t.publisher, sub, &t.info.sid)
    }

    /// Whether `publisher`'s subscription permissions let `sub` receive the
    /// (media or data) track `track_sid`.
    pub(crate) fn permits(&self, publisher: Pid, sub: Pid, track_sid: &str) -> bool {
        let (Some(p), Some(s)) = (self.parts.get(&publisher), self.parts.get(&sub)) else { return false };
        // recorders are exempt: auto egress has no context to ask for permission
        if s.recorder {
            return true;
        }
        let Some(perm) = &p.sub_perm_index else { return true };
        perm.allows(&s.sid, &s.identity, track_sid)
    }

    pub(crate) fn send_permission_update(&self, sub: Pid, key: TrackKey, allowed: bool) {
        let (Some(t), Some(s)) = (self.tracks.get(&key), self.parts.get(&sub)) else { return };
        let publisher_sid = self.parts.get(&t.publisher).map(|p| p.sid.clone()).unwrap_or_default();
        s.send(Resp::SubscriptionPermissionUpdate(pb::SubscriptionPermissionUpdate {
            participant_sid: publisher_sid,
            track_sid: t.info.sid.clone(),
            allowed,
        }));
    }

    /// A publisher changed who may subscribe to its tracks.
    pub(crate) fn on_subscription_permission(&mut self, publisher: Pid, perm: pb::SubscriptionPermission) {
        let Some(p) = self.parts.get_mut(&publisher) else { return };
        p.set_sub_perm(Some(perm));
        self.recheck_data_permissions(publisher);
        let Some(p) = self.parts.get(&publisher) else { return };
        let room = p.room.clone();
        let published = p.published.clone();
        let others: Vec<Pid> = self.rooms.get(&room).map(|r| r.participants.clone()).unwrap_or_default();
        for key in published {
            for &o in &others {
                if o == publisher {
                    continue;
                }
                let subscribed = self.parts.get(&o).is_some_and(|op| op.subscribed.contains(&key));
                let denied = self.parts.get(&o).is_some_and(|op| op.denied.contains(&key));
                let allowed = self.may_subscribe(o, key);
                if subscribed && !allowed {
                    self.unsubscribe(o, key);
                    if let Some(op) = self.parts.get_mut(&o) {
                        op.denied.push(key);
                    }
                    self.send_permission_update(o, key, false);
                } else if denied && allowed {
                    if let Some(op) = self.parts.get_mut(&o) {
                        op.denied.retain(|k| *k != key);
                    }
                    self.send_permission_update(o, key, true);
                    self.subscribe(o, key);
                }
            }
        }
    }

    // ---------------------------------------------------------------- RPC

    /// Server-initiated RPC (`RoomService.PerformRpc`): send the request to
    /// the destination and hand back a receiver for the outcome. Timeouts and
    /// disconnects resolve the receiver from [`Engine::rpc_tick`].
    pub fn perform_rpc(
        &mut self,
        req: &pb::PerformRpcRequest,
        now: Instant,
    ) -> Result<crossfire::oneshot::RxOneshot<RpcResult>, crate::ApiError> {
        if !self.rooms.contains_key(&req.room) {
            return Err(crate::ApiError::NotFound("room not found"));
        }
        let dest = self
            .participant_by_identity(&req.room, &req.destination_identity)
            .ok_or(crate::ApiError::NotFound("participant not found"))?;
        let (tx, rx) = crossfire::oneshot::oneshot();
        if req.payload.len() > RPC_MAX_PAYLOAD {
            tx.send(Err(RpcError::builtin(RPC_REQUEST_PAYLOAD_TOO_LARGE)));
            return Ok(rx);
        }
        let response_timeout =
            Duration::from_millis(if req.response_timeout_ms == 0 { 15_000 } else { req.response_timeout_ms as u64 });
        let rtt = self.parts.get(&dest).map_or(0, |p| p.net.pub_rtt_ms.max(p.net.sub_rtt_ms)) as u64;
        let mut request_timeout = response_timeout.as_millis() as u64;
        if rtt < request_timeout {
            request_timeout -= rtt;
        }
        let id = uuid_v4();
        // the request id doubles as the sender identity: the client answers to it
        let dp = pb::DataPacket {
            kind: pb::data_packet::Kind::Reliable as i32,
            participant_identity: id.clone(),
            value: Some(pb::data_packet::Value::RpcRequest(pb::RpcRequest {
                id: id.clone(),
                method: req.method.clone(),
                payload: req.payload.clone(),
                response_timeout_ms: request_timeout as u32,
                version: 1,
                ..Default::default()
            })),
            ..Default::default()
        };
        self.rpc_pending.insert(
            id,
            PendingRpc { tx, dest, acked: false, ack_deadline: now + RPC_MAX_ROUND_TRIP, deadline: now + response_timeout },
        );
        let room = req.room.clone();
        self.route_data(&room, None, std::slice::from_ref(&req.destination_identity), ChannelKind::Reliable, dp.encode_to_vec().into());
        self.process(now);
        Ok(rx)
    }

    /// Consume RPC acks/responses that answer a server-initiated request.
    /// Returns `true` if the packet was consumed.
    pub(crate) fn take_rpc_reply(&mut self, from: Pid, value: &pb::data_packet::Value) -> bool {
        match value {
            pb::data_packet::Value::RpcAck(a) => match self.rpc_pending.get_mut(&a.request_id) {
                Some(p) if p.dest == from => {
                    p.acked = true;
                    true
                }
                _ => false,
            },
            pb::data_packet::Value::RpcResponse(r) => {
                if !self.rpc_pending.get(&r.request_id).is_some_and(|p| p.dest == from) {
                    return false;
                }
                let result = match &r.value {
                    Some(pb::rpc_response::Value::Payload(p)) => Ok(p.clone()),
                    Some(pb::rpc_response::Value::Error(e)) => {
                        Err(RpcError { code: e.code, message: e.message.clone(), data: e.data.clone() })
                    }
                    // unknown encodings are forwarded untouched, like LiveKit
                    Some(pb::rpc_response::Value::CompressedPayload(_)) | None => return false,
                };
                if let Some(p) = self.rpc_pending.remove(&r.request_id) {
                    p.tx.send(result);
                }
                true
            }
            _ => false,
        }
    }

    /// Expire unanswered RPCs and fail those whose recipient left.
    pub(crate) fn rpc_tick(&mut self, now: Instant) {
        if self.rpc_pending.is_empty() {
            return;
        }
        let parts = &self.parts;
        let expired: Vec<(String, u32)> = self
            .rpc_pending
            .iter()
            .filter_map(|(id, p)| {
                let code = if !parts.get(&p.dest).is_some_and(|d| !d.closed) {
                    RPC_RECIPIENT_DISCONNECTED
                } else if !p.acked && now >= p.ack_deadline {
                    RPC_CONNECTION_TIMEOUT
                } else if now >= p.deadline {
                    RPC_RESPONSE_TIMEOUT
                } else {
                    return None;
                };
                Some((id.clone(), code))
            })
            .collect();
        for (id, code) in expired {
            if let Some(p) = self.rpc_pending.remove(&id) {
                p.tx.send(Err(RpcError::builtin(code)));
            }
        }
    }
}

pub(crate) struct PendingRpc {
    tx: crossfire::oneshot::TxOneshot<RpcResult>,
    dest: Pid,
    acked: bool,
    ack_deadline: Instant,
    deadline: Instant,
}

pub const RPC_MAX_ROUND_TRIP: Duration = Duration::from_secs(7);
pub const RPC_MAX_PAYLOAD: usize = 15 * 1024;
pub const RPC_APPLICATION_ERROR: u32 = 1500;
pub const RPC_CONNECTION_TIMEOUT: u32 = 1501;
pub const RPC_RESPONSE_TIMEOUT: u32 = 1502;
pub const RPC_RECIPIENT_DISCONNECTED: u32 = 1503;
pub const RPC_RESPONSE_PAYLOAD_TOO_LARGE: u32 = 1504;
pub const RPC_SEND_FAILED: u32 = 1505;
pub const RPC_CONNECTION_CLOSED: u32 = 1506;
pub const RPC_UNSUPPORTED_METHOD: u32 = 1400;
pub const RPC_RECIPIENT_NOT_FOUND: u32 = 1401;
pub const RPC_REQUEST_PAYLOAD_TOO_LARGE: u32 = 1402;
pub const RPC_UNSUPPORTED_SERVER: u32 = 1403;
pub const RPC_UNSUPPORTED_VERSION: u32 = 1404;

/// An RPC failure, as reported by the recipient or by the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RpcError {
    pub code: u32,
    pub message: String,
    pub data: String,
}

impl RpcError {
    pub fn builtin(code: u32) -> Self {
        let message = match code {
            RPC_APPLICATION_ERROR => "Application error in method handler",
            RPC_CONNECTION_TIMEOUT => "Connection timeout",
            RPC_RESPONSE_TIMEOUT => "Response timeout",
            RPC_RECIPIENT_DISCONNECTED => "Recipient disconnected",
            RPC_RESPONSE_PAYLOAD_TOO_LARGE => "Response payload too large",
            RPC_SEND_FAILED => "Failed to send",
            RPC_CONNECTION_CLOSED => "Connection closed",
            RPC_UNSUPPORTED_METHOD => "Method not supported at destination",
            RPC_RECIPIENT_NOT_FOUND => "Recipient not found",
            RPC_REQUEST_PAYLOAD_TOO_LARGE => "Request payload too large",
            RPC_UNSUPPORTED_SERVER => "RPC not supported by server",
            RPC_UNSUPPORTED_VERSION => "Unsupported RPC version",
            _ => "",
        };
        Self { code, message: message.to_owned(), data: String::new() }
    }

    /// Twirp error code LiveKit reports for this RPC error (via psrpc).
    pub fn twirp_code(&self) -> &'static str {
        match self.code {
            RPC_CONNECTION_TIMEOUT | RPC_RESPONSE_TIMEOUT => "canceled",
            RPC_RECIPIENT_DISCONNECTED | RPC_CONNECTION_CLOSED => "unavailable",
            RPC_RESPONSE_PAYLOAD_TOO_LARGE | RPC_REQUEST_PAYLOAD_TOO_LARGE => "malformed",
            RPC_UNSUPPORTED_METHOD => "invalid_argument",
            RPC_RECIPIENT_NOT_FOUND => "not_found",
            RPC_UNSUPPORTED_SERVER | RPC_UNSUPPORTED_VERSION => "unimplemented",
            _ => "internal",
        }
    }
}

impl std::fmt::Display for RpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.data.is_empty() {
            write!(f, "RpcError {}: {}", self.code, self.message)
        } else {
            write!(f, "RpcError {}: {}: {}", self.code, self.message, self.data)
        }
    }
}

/// Outcome of a server-initiated RPC: the response payload or an error.
pub type RpcResult = Result<String, RpcError>;

/// Random RFC 4122 v4 UUID (the format clients expect for RPC ids).
fn uuid_v4() -> String {
    let mut b = fastrand::u128(..).to_be_bytes();
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h = |r: std::ops::Range<usize>| b[r].iter().map(|x| format!("{x:02x}")).collect::<String>();
    format!("{}-{}-{}-{}-{}", h(0..4), h(4..6), h(6..8), h(8..10), h(10..16))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uuid_format() {
        let u = uuid_v4();
        assert_eq!(u.len(), 36);
        assert_eq!(&u[14..15], "4");
        assert!(matches!(&u[19..20], "8" | "9" | "a" | "b"));
    }

    #[test]
    fn scoring() {
        let q = |loss, rtt, video| quality_of(packet_score(loss, rtt, loss_weight(video)));
        assert_eq!(q(0.0, 40, false), pb::ConnectionQuality::Excellent);
        // LiveKit's documented inflection points
        assert_eq!(q(0.03, 0, false), pb::ConnectionQuality::Good);
        assert_eq!(q(0.08, 0, false), pb::ConnectionQuality::Poor);
        assert_eq!(q(0.025, 0, true), pb::ConnectionQuality::Good);
        assert_eq!(q(0.0, 800, true), pb::ConnectionQuality::Good);
        assert_eq!(mos(100.0), 4.5);
        // degrade fast, recover slowly, floor at 30
        assert!(smooth(100.0, 0.0) <= 30.0 + f64::EPSILON);
        assert!((smooth(30.0, 100.0) - 58.0).abs() < 1e-9);
    }
}
