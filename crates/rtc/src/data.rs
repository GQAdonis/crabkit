//! Data-channel packets: validation, sender stamping and routing.

use std::time::{Duration, Instant};

use bytes::Bytes;
use crabkit_proto as pb;
use crabkit_proto::Message;
use pb::data_packet::Value;
use str0m::channel::ChannelData;

use crate::engine::Engine;
use crate::pc::{ChannelKind, PcId};
use crate::state::{ParticipantState, Pid};

const NONCE_WINDOW: Duration = Duration::from_secs(10);
/// Nonces remembered per room (oldest forgotten first past this).
const MAX_NONCES: usize = 65_536;
/// Destination identities + sids one data packet may name; packets naming
/// more are dropped.
pub(crate) const MAX_DATA_DESTINATIONS: usize = 1024;
/// Per-participant data packet budget (token bucket refill rate, bytes/s).
/// LiveKit has no per-participant data limit; its `limit.bytes_per_sec` is a
/// node-wide admission limit, so this is a fixed guard against one client
/// flooding a room.
pub(crate) const DATA_BYTES_PER_SEC: f64 = 4.0 * 1024.0 * 1024.0;
/// Token bucket depth (largest burst), bytes.
pub(crate) const DATA_BURST_BYTES: f64 = 8.0 * 1024.0 * 1024.0;

/// Take `n` bytes from a token bucket `(tokens, last refill)`.
pub(crate) fn take_tokens(bucket: &mut (f64, Instant), n: usize, now: Instant) -> bool {
    let elapsed = now.saturating_duration_since(bucket.1).as_secs_f64();
    bucket.0 = (bucket.0 + elapsed * DATA_BYTES_PER_SEC).min(DATA_BURST_BYTES);
    bucket.1 = now;
    let n = n as f64;
    if bucket.0 >= n {
        bucket.0 -= n;
        true
    } else {
        false
    }
}

/// Remember `nonce` in a room's dedupe window; `false` if already seen.
pub(crate) fn remember_nonce(room: &mut crate::room::Room, nonce: &Bytes, now: Instant) -> bool {
    while let Some((t, n)) = room.user_nonces.front() {
        if now.duration_since(*t) <= NONCE_WINDOW && room.user_nonces.len() < MAX_NONCES {
            break;
        }
        room.nonce_set.remove(n);
        room.user_nonces.pop_front();
    }
    if !room.nonce_set.insert(nonce.clone()) {
        return false;
    }
    room.user_nonces.push_back((now, nonce.clone()));
    true
}

impl Engine {
    pub(crate) fn on_channel_data(&mut self, pc_id: PcId, d: ChannelData, now: Instant) {
        let pid = pc_id.pid();
        let Some(pc) = self.pcs.get(&pc_id) else { return };
        let kind = pc.channels.iter().find(|(c, _)| *c == d.id).map_or(ChannelKind::Unlabeled, |(_, k)| *k);
        let Some(p) = self.parts.get_mut(&pid) else { return };
        if p.closed || !p.permission.can_publish_data {
            return;
        }
        if !take_tokens(&mut p.data_tokens, d.data.len(), now) {
            self.data_dropped += 1;
            return;
        }
        let mut dp = match kind {
            ChannelKind::Unlabeled => pb::DataPacket {
                value: Some(Value::User(pb::UserPacket { payload: d.data.into(), ..Default::default() })),
                ..Default::default()
            },
            ChannelKind::DataTrack => {
                self.on_data_track_packet(pid, &d.data, now);
                return;
            }
            _ => match pb::DataPacket::decode(d.data.as_slice()) {
                Ok(dp) => dp,
                Err(_) => return,
            },
        };
        let dp_kind = if kind == ChannelKind::Lossy { pb::data_packet::Kind::Lossy } else { pb::data_packet::Kind::Reliable };
        #[allow(deprecated)]
        {
            dp.kind = dp_kind as i32;
        }
        if kind == ChannelKind::Reliable && dp.sequence > 0 {
            if dp.sequence <= p.last_reliable_seq {
                return;
            }
            p.last_reliable_seq = dp.sequence;
        }
        if let Some(v) = &dp.value
            && self.take_rpc_reply(pid, v) {
                return;
            }
        let Some(p) = self.parts.get_mut(&pid) else { return };
        let (sid, identity) = if p.hidden { (String::new(), String::new()) } else { (p.sid.clone(), p.identity.clone()) };
        let is_agent = p.kind == pb::participant_info::Kind::Agent as i32;
        dp.participant_sid = p.sid.clone();
        let room = p.room.clone();
        let mut keep_identity = false;
        match dp.value.as_mut() {
            Some(Value::User(u)) => {
                u.participant_sid = sid.clone();
                u.participant_identity = identity.clone();
                if !u.destination_identities.is_empty() && dp.destination_identities.is_empty() {
                    dp.destination_identities = u.destination_identities.clone();
                } else if u.destination_identities.is_empty() {
                    u.destination_identities = dp.destination_identities.clone();
                }
            }
            Some(Value::ChatMessage(_)) | Some(Value::StreamHeader(_)) if is_agent && !dp.participant_identity.is_empty() => {
                keep_identity = true;
            }
            Some(Value::Transcription(_)) if !is_agent => return,
            Some(Value::Metrics(_)) => return,
            None => return,
            _ => {}
        }
        if !keep_identity {
            dp.participant_identity = identity;
        }
        #[allow(deprecated)]
        let n_dest = dp.destination_identities.len()
            + match &dp.value {
                Some(Value::User(u)) => u.destination_sids.len(),
                _ => 0,
            };
        if n_dest > MAX_DATA_DESTINATIONS {
            self.data_dropped += 1;
            return;
        }
        // de-duplicate user packets by nonce
        if let Some(Value::User(u)) = &dp.value
            && !u.nonce.is_empty()
            && let Some(r) = self.rooms.get_mut(&room)
            && !remember_nonce(r, &u.nonce, now)
        {
            return;
        }
        let mut dest_identities = dp.destination_identities.clone();
        #[allow(deprecated)]
        if let Some(Value::User(u)) = &dp.value
            && !u.destination_sids.is_empty()
            && let Some(r) = self.rooms.get(&room)
        {
            // one pass over the room, not one per destination sid
            let sids: rustc_hash::FxHashSet<&str> = u.destination_sids.iter().map(String::as_str).collect();
            let mut have: rustc_hash::FxHashSet<String> = dest_identities.iter().cloned().collect();
            for o in &r.participants {
                if let Some(op) = self.parts.get(o)
                    && sids.contains(op.sid.as_str())
                    && have.insert(op.identity.clone())
                {
                    dest_identities.push(op.identity.clone());
                }
            }
        }
        let payload = Bytes::from(dp.encode_to_vec());
        self.forward_data(pid, &dest_identities, kind, &payload, now);
        self.link_forward_data(pid, &dest_identities, kind, &payload);
        self.route_data(&room, Some(pid), &dest_identities, kind, payload);
    }

    /// Deliver an encoded DataPacket to `dest` identities (all if empty).
    pub(crate) fn route_data(
        &mut self,
        room: &str,
        sender: Option<Pid>,
        dest: &[String],
        kind: ChannelKind,
        payload: Bytes,
    ) {
        let Some(r) = self.rooms.get(room) else { return };
        let wanted: rustc_hash::FxHashSet<&str> = dest.iter().map(String::as_str).collect();
        let targets: Vec<Pid> = r
            .participants
            .iter()
            .copied()
            .filter(|o| Some(*o) != sender)
            .filter(|o| {
                self.parts.get(o).is_some_and(|op| {
                    !op.closed
                        && op.ready()
                        && (dest.is_empty() || wanted.contains(op.identity.as_str()))
                        && (kind != ChannelKind::Lossy || op.state == ParticipantState::Active)
                })
            })
            .collect();
        let now = std::time::Instant::now();
        let ch_kind = if kind == ChannelKind::Unlabeled { ChannelKind::Reliable } else { kind };
        for t in targets {
            let p = &self.parts[&t];
            // a mirror: data addressed to it goes to its source (room
            // broadcasts stay in this room)
            if p.forward.is_some() {
                if !dest.is_empty() {
                    self.data_to_mirror(t, kind, &payload, now);
                }
                continue;
            }
            // downstream data rides the primary connection: the (possibly
            // remote) subscriber session when subscriber-primary
            if p.subscriber_primary {
                if let Some(host) = p.sub_host {
                    let sub = self.sub_id(t);
                    self.relay(host, crate::fanout::Relay::Data { sub, kind: ch_kind, payload: payload.clone() }, now);
                }
                continue;
            }
            let pc_id = p.publisher;
            let Some(pc) = self.pcs.get_mut(&pc_id) else { continue };
            pc.send_data(ch_kind, &payload);
            self.mark_dirty(pc_id);
        }
    }
}
