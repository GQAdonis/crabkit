//! Egress, room side: auto egress from the room configuration
//! (`RoomEgress`: room composite on creation, participant egress on a
//! participant's first track, track egress per published track) and the
//! room's `active_recording` flag. The service layer starts the egress
//! ([`ServiceEvent::StartEgress`]).

use crabkit_proto::{self as pb, rpc};

use crate::engine::{Engine, ServiceEvent};
use crate::state::Pid;

/// LiveKit `IsRecorder`: egress participants and `recorder` grants.
pub fn is_recorder(g: &crabkit_auth::ClaimGrants) -> bool {
    g.participant_kind() == pb::participant_info::Kind::Egress || g.video().recorder
}

/// `getFilePath`: make room for `{track_id}` in a track egress path.
pub fn track_file_path(path: &str) -> String {
    if path.is_empty() || path.ends_with('/') || path.contains("{track_id}") {
        return path.to_owned();
    }
    match path.find('.') {
        None => format!("{path}-{{track_id}}"),
        Some(i) => format!("{}-{{track_id}}{}", &path[..i], &path[i..]),
    }
}

impl Engine {
    /// A new room: keep its participant/track egress config, start its room
    /// composite egress.
    pub(crate) fn egress_on_room_created(&mut self, room: &str, egress: Option<&pb::RoomEgress>) {
        let Some(egress) = egress else { return };
        let Some(r) = self.rooms.get_mut(room) else { return };
        r.participant_egress = egress.participant.clone();
        r.track_egress = egress.tracks.clone();
        if let Some(rc) = &egress.room {
            let mut rc = rc.clone();
            rc.room_name = room.to_owned();
            let req = rpc::StartEgressRequest {
                request: Some(rpc::start_egress_request::Request::RoomComposite(rc)),
                room_id: r.info.sid.clone(),
                ..Default::default()
            };
            self.events.push(ServiceEvent::StartEgress(Box::new(req)));
        }
    }

    /// A track was published: participant egress (once per identity) and
    /// track egress (once per track, not for egress participants).
    pub(crate) fn egress_on_publish(&mut self, pid: Pid, track_sid: &str) {
        let Some(p) = self.parts.get(&pid) else { return };
        let (room, identity) = (p.room.clone(), p.identity.clone());
        let is_egress = p.kind == pb::participant_info::Kind::Egress as i32;
        let Some(r) = self.rooms.get_mut(&room) else { return };
        let room_id = r.info.sid.clone();
        if let Some(opts) = r.participant_egress.clone()
            && r.launched_participant_egress.insert(identity.clone()) {
                use pb::auto_participant_egress::Options as O;
                use pb::participant_egress_request::Options as P;
                let req = pb::ParticipantEgressRequest {
                    room_name: room.clone(),
                    identity: identity.clone(),
                    file_outputs: opts.file_outputs.clone(),
                    segment_outputs: opts.segment_outputs.clone(),
                    options: match opts.options {
                        Some(O::Preset(p)) => Some(P::Preset(p)),
                        Some(O::Advanced(a)) => Some(P::Advanced(a)),
                        None => None,
                    },
                    ..Default::default()
                };
                self.events.push(ServiceEvent::StartEgress(Box::new(rpc::StartEgressRequest {
                    request: Some(rpc::start_egress_request::Request::Participant(req)),
                    room_id: room_id.clone(),
                    ..Default::default()
                })));
            }
        let Some(r) = self.rooms.get_mut(&room) else { return };
        if let (Some(opts), false) = (r.track_egress.clone(), is_egress)
            && r.launched_track_egress.insert((identity, track_sid.to_owned())) {
                use pb::auto_track_egress::Output as A;
                use pb::direct_file_output::Output as D;
                let output = pb::DirectFileOutput {
                    filepath: track_file_path(&opts.filepath),
                    output: match opts.output {
                        Some(A::S3(s)) => Some(D::S3(s)),
                        Some(A::Gcp(g)) => Some(D::Gcp(g)),
                        Some(A::Azure(a)) => Some(D::Azure(a)),
                        _ => None,
                    },
                    ..Default::default()
                };
                let req = pb::TrackEgressRequest {
                    room_name: room.clone(),
                    track_id: track_sid.to_owned(),
                    output: Some(pb::track_egress_request::Output::File(output)),
                    ..Default::default()
                };
                self.events.push(ServiceEvent::StartEgress(Box::new(rpc::StartEgressRequest {
                    request: Some(rpc::start_egress_request::Request::Track(req)),
                    room_id,
                    ..Default::default()
                })));
            }
    }

    /// Recompute `active_recording` (a recorder joined or left).
    pub(crate) fn refresh_active_recording(&mut self, room: &str) {
        let Some(r) = self.rooms.get(room) else { return };
        let active = r.participants.iter().any(|pid| self.parts.get(pid).is_some_and(|p| !p.closed && p.recorder));
        let r = self.rooms.get_mut(room).expect("checked");
        if r.info.active_recording != active {
            r.info.active_recording = active;
            r.room_update_pending = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::track_file_path;

    #[test]
    fn track_paths() {
        assert_eq!(track_file_path(""), "");
        assert_eq!(track_file_path("dir/"), "dir/");
        assert_eq!(track_file_path("a/{track_id}.ogg"), "a/{track_id}.ogg");
        assert_eq!(track_file_path("rec"), "rec-{track_id}");
        assert_eq!(track_file_path("rec.ogg"), "rec-{track_id}.ogg");
    }
}
