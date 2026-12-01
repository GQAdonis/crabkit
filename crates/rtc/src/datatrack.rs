//! Data tracks: publisher-registered, handle-addressed packet streams on the
//! `_data_track` channel, plus per-participant data blobs.
//!
//! Each publisher picks a 16-bit handle per track; each subscriber gets its
//! own server-assigned handle per subscription (announced with
//! `DataTrackSubscriberHandles`). Forwarding rewrites only the 2-byte handle
//! of the packet header, everything else passes through untouched.

use bytes::{Bytes, BytesMut};
use crabkit_proto as pb;
use pb::request_response::{Reason, Request};
use pb::signal_response::Message as Resp;

use crate::engine::Engine;
use crate::pc::ChannelKind;
use crate::state::{ParticipantState, Pid};

/// Fixed part of the data track packet header.
const HEADER_LEN: usize = 12;
const MAX_NAME_LEN: usize = 256;
/// Data track subscriptions (active and wished-for) per participant.
pub(crate) const MAX_DATA_SUBS: usize = 1024;

/// A published data track.
#[derive(Debug)]
pub struct DataTrack {
    pub info: pb::DataTrackInfo,
    pub publisher: Pid,
    pub room: String,
    /// subscriber and the handle it knows this track by
    pub subscribers: Vec<(Pid, u16)>,
}

/// One data track subscription a participant asked for.
#[derive(Debug, Clone)]
pub struct DataSub {
    pub track_sid: String,
    /// assigned once actually subscribed
    pub handle: Option<u16>,
    /// last permission state reported to the subscriber
    pub allowed: Option<bool>,
}

/// Validate a data track packet header (including extensions) as LiveKit does.
pub fn valid_packet(buf: &[u8]) -> bool {
    if buf.len() < HEADER_LEN {
        return false;
    }
    if buf[0] & 0x04 == 0 {
        return true;
    }
    let Some(sz) = buf.get(HEADER_LEN..HEADER_LEN + 2) else { return false };
    let ext_len = (u16::from_be_bytes([sz[0], sz[1]]) as usize + 1) * 4 - 2;
    let mut i = HEADER_LEN + 2;
    let end = i + ext_len;
    if end > buf.len() {
        return false;
    }
    let mut seen = [false; 256];
    while i < end {
        let id = buf[i];
        if id == 0 {
            return true; // padding to the 4-byte boundary
        }
        if seen[id as usize] || i + 2 > end {
            return false;
        }
        seen[id as usize] = true;
        let len = buf[i + 1] as usize;
        i += 2 + len;
        if i > end {
            return false;
        }
    }
    true
}

/// `packet` re-addressed to `handle`.
fn with_handle(packet: &[u8], handle: u16) -> Bytes {
    let mut out = BytesMut::from(packet);
    out[2..4].copy_from_slice(&handle.to_be_bytes());
    out.freeze()
}

fn blob_key_len(key: &pb::DataBlobKey) -> usize {
    match &key.key {
        Some(pb::data_blob_key::Key::Generic(g)) => g.len(),
        Some(pb::data_blob_key::Key::SchemaId(s)) => s.name.len() + custom_schema_encoding(Some(s)).map_or(0, str::len),
        None => 0,
    }
}

fn custom_frame_encoding(e: Option<&pb::DataTrackFrameEncoding>) -> Option<&str> {
    match e?.value.as_ref()? {
        pb::data_track_frame_encoding::Value::Custom(c) => Some(c),
        _ => None,
    }
}

fn custom_schema_encoding(s: Option<&pb::DataTrackSchemaId>) -> Option<&str> {
    match s?.encoding.as_ref()?.value.as_ref()? {
        pb::data_track_schema_encoding::Value::Custom(c) => Some(c),
        _ => None,
    }
}

impl Engine {
    fn reject(&self, pid: Pid, reason: Reason, message: &str, request: Option<Request>, request_id: u32) {
        if let Some(p) = self.parts.get(&pid) {
            p.send(Resp::RequestResponse(pb::RequestResponse {
                request_id,
                reason: reason as i32,
                message: message.to_owned(),
                request,
            }));
        }
    }

    fn custom_encoding_ok(&self, custom: Option<&str>) -> bool {
        let max = self.cfg.limit.max_data_track_custom_encoding_length;
        custom.is_none_or(|c| !c.is_empty() && (max == 0 || c.len() <= max))
    }

    // ------------------------------------------------------------ publish

    pub(crate) fn on_publish_data_track(&mut self, pid: Pid, req: pb::PublishDataTrackRequest) {
        let Some(p) = self.parts.get(&pid) else { return };
        let req_echo = || Some(Request::PublishDataTrack(req.clone()));
        if !p.permission.can_publish_data || !self.cfg.enable_data_tracks {
            return self.reject(pid, Reason::NotAllowed, "does not have permission to publish data", req_echo(), 0);
        }
        if req.pub_handle == 0 || req.pub_handle > u32::from(u16::MAX) {
            return self.reject(pid, Reason::InvalidHandle, "handle should be > 0 AND < 65536", req_echo(), 0);
        }
        if req.name.is_empty() || req.name.len() > MAX_NAME_LEN {
            return self.reject(
                pid,
                Reason::InvalidName,
                "name should not be empty and should not exceed 256 characters",
                req_echo(),
                0,
            );
        }
        if !self.custom_encoding_ok(custom_frame_encoding(req.frame_encoding.as_ref()))
            || !self.custom_encoding_ok(custom_schema_encoding(req.schema.as_ref()))
        {
            return self.reject(
                pid,
                Reason::InvalidRequest,
                "encoding identifier is empty or exceeds the maximum length",
                req_echo(),
                0,
            );
        }
        for (handle, sid) in &p.data_tracks {
            let (reason, msg) = if u32::from(*handle) == req.pub_handle {
                (Reason::DuplicateHandle, "a data track with same handle already exists")
            } else if self.data_tracks.get(sid).is_some_and(|t| t.info.name == req.name) {
                (Reason::DuplicateName, "a data track with same name already exists")
            } else {
                continue;
            };
            return self.reject(pid, reason, msg, req_echo(), 0);
        }

        let info = pb::DataTrackInfo {
            pub_handle: req.pub_handle,
            sid: crate::ids::new_id("DTR_"),
            name: req.name,
            encryption: req.encryption,
            frame_encoding: req.frame_encoding,
            schema: req.schema,
        };
        let room = p.room.clone();
        let sid = info.sid.clone();
        tracing::debug!(?pid, %sid, name = %info.name, handle = info.pub_handle, "data track published");
        self.data_tracks.insert(
            sid.clone(),
            DataTrack { info: info.clone(), publisher: pid, room: room.clone(), subscribers: Vec::new() },
        );
        let Some(p) = self.parts.get_mut(&pid) else { return };
        p.data_tracks.push((info.pub_handle as u16, sid.clone()));
        p.send(Resp::PublishDataTrackResponse(pb::PublishDataTrackResponse { info: Some(info) }));
        let became_publisher = !p.is_publisher;
        p.is_publisher = true;
        self.touch_info(pid);
        if became_publisher {
            self.refresh_room_counts(&room);
        }
        // auto-subscribe active participants that asked for it, and satisfy
        // subscriptions requested before the track existed
        let others: Vec<Pid> = self.rooms.get(&room).map(|r| r.participants.clone()).unwrap_or_default();
        for o in others {
            if o == pid {
                continue;
            }
            let Some(op) = self.parts.get(&o) else { continue };
            let wanted = op.data_subs.iter().any(|s| s.track_sid == sid);
            if wanted || (op.auto_subscribe_data_track && op.state == ParticipantState::Active) {
                self.subscribe_data(o, &sid);
            }
        }
    }

    pub(crate) fn on_unpublish_data_track(&mut self, pid: Pid, req: pb::UnpublishDataTrackRequest) {
        if req.pub_handle == 0 || req.pub_handle > u32::from(u16::MAX) {
            let echo = Some(Request::UnpublishDataTrack(req));
            return self.reject(pid, Reason::InvalidHandle, "handle should be > 0 AND < 65536", echo, 0);
        }
        let sid = self
            .parts
            .get(&pid)
            .and_then(|p| p.data_tracks.iter().find(|(h, _)| u32::from(*h) == req.pub_handle))
            .map(|(_, s)| s.clone());
        let Some(sid) = sid else {
            return self.reject(pid, Reason::NotFound, "", Some(Request::UnpublishDataTrack(req)), 0);
        };
        if let Some(info) = self.remove_data_track(&sid)
            && let Some(p) = self.parts.get(&pid) {
                p.send(Resp::UnpublishDataTrackResponse(pb::UnpublishDataTrackResponse { info: Some(info) }));
            }
        self.touch_info(pid);
    }

    /// Drop a data track and every subscription to it.
    pub(crate) fn remove_data_track(&mut self, sid: &str) -> Option<pb::DataTrackInfo> {
        let t = self.data_tracks.remove(sid)?;
        if let Some(p) = self.parts.get_mut(&t.publisher) {
            p.data_tracks.retain(|(_, s)| s != sid);
        }
        for (sub, _) in &t.subscribers {
            if let Some(sp) = self.parts.get_mut(sub) {
                sp.data_subs.retain(|s| s.track_sid != sid);
            }
            self.send_data_handles(*sub);
        }
        Some(t.info)
    }

    // ---------------------------------------------------------- subscribe

    pub(crate) fn on_update_data_subscription(&mut self, pid: Pid, req: pb::UpdateDataSubscription) {
        for u in req.updates.into_iter().take(MAX_DATA_SUBS) {
            if u.subscribe {
                self.subscribe_data(pid, &u.track_sid);
            } else {
                self.unsubscribe_data(pid, &u.track_sid);
            }
        }
    }

    /// Subscribe `pid` to a data track (or remember the wish until it is
    /// published / permitted).
    pub(crate) fn subscribe_data(&mut self, pid: Pid, sid: &str) {
        let Some(p) = self.parts.get_mut(&pid) else { return };
        if !p.data_subs.iter().any(|s| s.track_sid == sid) {
            if p.data_subs.len() >= MAX_DATA_SUBS {
                return;
            }
            p.data_subs.push(DataSub { track_sid: sid.to_owned(), handle: None, allowed: None });
        }
        if !p.permission.can_subscribe {
            return;
        }
        let Some(t) = self.data_tracks.get(sid) else { return };
        let (publisher, publisher_sid) = (t.publisher, self.parts.get(&t.publisher).map(|p| p.sid.clone()));
        let allowed = self.permits(publisher, pid, sid);
        let Some(p) = self.parts.get_mut(&pid) else { return };
        let Some(i) = p.data_subs.iter().position(|s| s.track_sid == sid) else { return };
        if p.data_subs[i].allowed != Some(allowed) {
            p.data_subs[i].allowed = Some(allowed);
            p.send(Resp::SubscriptionPermissionUpdate(pb::SubscriptionPermissionUpdate {
                participant_sid: publisher_sid.unwrap_or_default(),
                track_sid: sid.to_owned(),
                allowed,
            }));
        }
        if !allowed || p.data_subs[i].handle.is_some() {
            return;
        }
        p.next_data_handle = p.next_data_handle.wrapping_add(1).max(1);
        let handle = p.next_data_handle;
        p.data_subs[i].handle = Some(handle);
        if let Some(t) = self.data_tracks.get_mut(sid) {
            t.subscribers.push((pid, handle));
        }
        self.send_data_handles(pid);
    }

    pub(crate) fn unsubscribe_data(&mut self, pid: Pid, sid: &str) {
        let Some(p) = self.parts.get_mut(&pid) else { return };
        let Some(i) = p.data_subs.iter().position(|s| s.track_sid == sid) else { return };
        let was_subscribed = p.data_subs.swap_remove(i).handle.is_some();
        if let Some(t) = self.data_tracks.get_mut(sid) {
            t.subscribers.retain(|(s, _)| *s != pid);
        }
        if was_subscribed {
            self.send_data_handles(pid);
        }
    }

    /// Re-check data track subscriptions after a publisher changed permissions.
    pub(crate) fn recheck_data_permissions(&mut self, publisher: Pid) {
        let sids: Vec<String> =
            self.parts.get(&publisher).map(|p| p.data_tracks.iter().map(|(_, s)| s.clone()).collect()).unwrap_or_default();
        for sid in sids {
            let Some(room) = self.data_tracks.get(&sid).map(|t| t.room.clone()) else { continue };
            let members: Vec<Pid> = self.rooms.get(&room).map(|r| r.participants.clone()).unwrap_or_default();
            for m in members {
                let Some(entry) = self.parts.get(&m).and_then(|p| p.data_subs.iter().find(|s| s.track_sid == sid)) else {
                    continue;
                };
                let subscribed = entry.handle.is_some();
                let allowed = self.permits(publisher, m, &sid);
                if subscribed && !allowed {
                    if let Some(t) = self.data_tracks.get_mut(&sid) {
                        t.subscribers.retain(|(s, _)| *s != m);
                    }
                    if let Some(e) = self.parts.get_mut(&m).and_then(|p| p.data_subs.iter_mut().find(|s| s.track_sid == sid)) {
                        e.handle = None;
                    }
                    self.send_data_handles(m);
                }
                // reports the change and (re)subscribes when now allowed
                self.subscribe_data(m, &sid);
            }
        }
    }

    /// Tell `pid` which handle maps to which track.
    fn send_data_handles(&self, pid: Pid) {
        let Some(p) = self.parts.get(&pid) else { return };
        let sub_handles = p
            .data_subs
            .iter()
            .filter_map(|s| {
                let t = self.data_tracks.get(&s.track_sid)?;
                let publisher = self.parts.get(&t.publisher)?;
                Some((
                    u32::from(s.handle?),
                    pb::data_track_subscriber_handles::PublishedDataTrack {
                        publisher_identity: publisher.identity.clone(),
                        publisher_sid: publisher.sid.clone(),
                        track_sid: s.track_sid.clone(),
                    },
                ))
            })
            .collect();
        p.send(Resp::DataTrackSubscriberHandles(pb::DataTrackSubscriberHandles { sub_handles }));
    }

    /// A participant becomes active: subscribe it to existing data tracks if
    /// it asked for automatic data track subscription.
    pub(crate) fn auto_subscribe_data_tracks(&mut self, pid: Pid) {
        let Some(p) = self.parts.get(&pid) else { return };
        if !p.auto_subscribe_data_track {
            return;
        }
        let room = p.room.clone();
        let sids: Vec<String> = self
            .data_tracks
            .values()
            .filter(|t| t.room == room && t.publisher != pid)
            .map(|t| t.info.sid.clone())
            .collect();
        for sid in sids {
            self.subscribe_data(pid, &sid);
        }
    }

    /// Participant leaving: its tracks go away, its subscriptions end.
    pub(crate) fn close_data_tracks(&mut self, pid: Pid) {
        let Some(p) = self.parts.get_mut(&pid) else { return };
        let own: Vec<String> = p.data_tracks.iter().map(|(_, s)| s.clone()).collect();
        let subs = std::mem::take(&mut p.data_subs);
        for sid in own {
            self.remove_data_track(&sid);
        }
        for s in subs {
            if let Some(t) = self.data_tracks.get_mut(&s.track_sid) {
                t.subscribers.retain(|(x, _)| *x != pid);
            }
        }
    }

    // ------------------------------------------------------------ packets

    /// A packet on a publisher's `_data_track` channel.
    pub(crate) fn on_data_track_packet(&mut self, pid: Pid, packet: &[u8], now: std::time::Instant) {
        if !valid_packet(packet) {
            return;
        }
        let handle = u16::from_be_bytes([packet[2], packet[3]]);
        let Some(p) = self.parts.get(&pid) else { return };
        let Some((_, sid)) = p.data_tracks.iter().find(|(h, _)| *h == handle) else { return };
        let Some(t) = self.data_tracks.get_mut(sid) else { return };
        if t.subscribers.is_empty() {
            return;
        }
        // borrow the list out while relaying (no per-packet allocation)
        let subs = std::mem::take(&mut t.subscribers);
        let track_sid = t.info.sid.clone();
        for &(sub, sub_handle) in &subs {
            let Some(host) = self.parts.get(&sub).and_then(|sp| sp.sub_host) else { continue };
            let payload = with_handle(packet, sub_handle);
            self.relay(host, crate::fanout::Relay::Data { sub: self.sub_id(sub), kind: ChannelKind::DataTrack, payload }, now);
        }
        if let Some(t) = self.data_tracks.get_mut(&track_sid) {
            t.subscribers = subs;
        }
    }

    // -------------------------------------------------------------- blobs

    pub(crate) fn on_store_data_blob(&mut self, pid: Pid, req: pb::StoreDataBlobRequest) {
        let id = req.request_id;
        if !self.cfg.enable_participant_data_blob {
            return self.reject(pid, Reason::NotAllowed, "data blob not enabled", None, id);
        }
        let lim = &self.cfg.limit;
        let Some(blob) = req.blob else {
            return self.reject(pid, Reason::InvalidRequest, "data blob is invalid", None, id);
        };
        let key = match &blob.key {
            Some(k) if blob_key_len(k) > 0 && (lim.max_data_blob_key_length == 0 || blob_key_len(k) <= lim.max_data_blob_key_length) => k.clone(),
            _ => return self.reject(pid, Reason::InvalidRequest, "data blob is invalid", None, id),
        };
        let schema = match &key.key {
            Some(pb::data_blob_key::Key::SchemaId(s)) => Some(s),
            _ => None,
        };
        if !self.custom_encoding_ok(custom_schema_encoding(schema)) {
            return self.reject(pid, Reason::InvalidRequest, "encoding identifier is empty or exceeds the maximum length", None, id);
        }
        if blob.contents.is_empty() {
            return self.reject(pid, Reason::InvalidRequest, "data blob is empty", None, id);
        }
        let max = lim.max_data_blobs_size as usize;
        let Some(p) = self.parts.get_mut(&pid) else { return };
        if max > 0 {
            let others: usize = p
                .blobs
                .iter()
                .filter(|b| b.key.as_ref() != Some(&key))
                .map(|b| b.key.as_ref().map_or(0, blob_key_len) + b.contents.len())
                .sum();
            if others + blob_key_len(&key) + blob.contents.len() > max {
                return self.reject(pid, Reason::LimitExceeded, "async attribute definition exceeds limit", None, id);
            }
        }
        p.blobs.retain(|b| b.key.as_ref() != Some(&key));
        p.blobs.push(blob);
        p.send(Resp::StoreDataBlobResponse(pb::StoreDataBlobResponse { request_id: id, key: Some(key) }));
    }

    pub(crate) fn on_get_data_blob(&mut self, pid: Pid, req: pb::GetDataBlobRequest) {
        let id = req.request_id;
        let Some(key) = req.key else {
            return self.reject(pid, Reason::InvalidRequest, "data blob key is required", None, id);
        };
        let Some(room) = self.parts.get(&pid).map(|p| p.room.clone()) else { return };
        let Some(owner) = self.participant_by_identity(&room, &req.participant_identity) else {
            return self.reject(pid, Reason::NotFound, "participant not found", None, id);
        };
        let blob = self.parts.get(&owner).and_then(|o| o.blobs.iter().find(|b| b.key.as_ref() == Some(&key))).cloned();
        match blob {
            Some(blob) => {
                if let Some(p) = self.parts.get(&pid) {
                    p.send(Resp::GetDataBlobResponse(pb::GetDataBlobResponse { request_id: id, blob: Some(blob) }));
                }
            }
            None => self.reject(pid, Reason::NotFound, "data blob not found", None, id),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packet_validation() {
        let mut p = vec![0u8; 12];
        assert!(valid_packet(&p));
        assert!(!valid_packet(&p[..11]));
        // X bit with one extension (id 2, 8 bytes) + padding: size field = 2 → 10 bytes
        p[0] |= 0x04;
        p.extend_from_slice(&[0, 2, 2, 8, 1, 2, 3, 4, 5, 6, 7, 8, 0, 0]);
        assert!(valid_packet(&p));
        // extension overrunning the declared size
        let mut bad = p.clone();
        bad[15] = 20;
        assert!(!valid_packet(&bad));
        // truncated
        assert!(!valid_packet(&p[..20]));
    }

    #[test]
    fn handle_rewrite() {
        let p = [0x10, 0, 0, 7, 0, 1, 0, 2, 0, 0, 0, 3, 0xaa];
        let out = with_handle(&p, 0x1234);
        assert_eq!(&out[..], &[0x10, 0, 0x12, 0x34, 0, 1, 0, 2, 0, 0, 0, 3, 0xaa]);
    }
}
