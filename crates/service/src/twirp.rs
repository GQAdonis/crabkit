//! Twirp `livekit.RoomService` (protobuf and JSON).

use std::rc::Rc;

use crabkit_auth::Verified;
use crabkit_http::{Method, Request, Response};
use crabkit_proto::{self as pb, Message, prost::Name};
use crabkit_protojson::Style;
use crabkit_rtc::ApiError;

use crate::ctx::ShardState;


#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Encoding {
    Json,
    Protobuf,
}

pub struct TwirpError {
    code: &'static str,
    msg: String,
    /// Twirp `meta` (string map)
    pub(crate) meta: Vec<(String, String)>,
}

impl TwirpError {
    pub(crate) fn new(code: &'static str, msg: impl Into<String>) -> Self {
        Self { code, msg: msg.into(), meta: Vec::new() }
    }

    fn status(&self) -> u16 {
        match self.code {
            "invalid_argument" | "malformed" | "out_of_range" => 400,
            "unauthenticated" => 401,
            "permission_denied" => 403,
            "not_found" | "bad_route" => 404,
            "canceled" | "deadline_exceeded" => 408,
            "already_exists" | "aborted" => 409,
            "failed_precondition" => 412,
            "resource_exhausted" => 429,
            "unimplemented" => 501,
            "unavailable" => 503,
            _ => 500,
        }
    }

    pub(crate) fn response(&self) -> Response {
        // Twirp's field order: code, msg, meta
        #[derive(serde::Serialize)]
        struct Body<'a> {
            code: &'a str,
            msg: &'a str,
            #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
            meta: std::collections::BTreeMap<&'a str, &'a str>,
        }
        let meta = self.meta.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let body = sonic_rs::to_vec(&Body { code: self.code, msg: &self.msg, meta }).unwrap_or_default();
        Response::bytes(self.status(), "application/json", body)
    }
}

/// `google.rpc.Status` (Twirp `error_details` meta).
#[derive(Clone, PartialEq, prost::Message)]
struct RpcStatus {
    #[prost(int32, tag = "1")]
    code: i32,
    #[prost(string, tag = "2")]
    message: String,
    #[prost(message, repeated, tag = "3")]
    details: Vec<crabkit_proto::prost_types::Any>,
}

fn grpc_code(c: crabkit_psrpc::Code) -> i32 {
    use crabkit_psrpc::Code as C;
    match c {
        C::Canceled => 1,
        C::InvalidArgument | C::MalformedRequest | C::UpstreamClientError => 3,
        C::DeadlineExceeded => 4,
        C::NotFound => 5,
        C::AlreadyExists => 6,
        C::PermissionDenied => 7,
        C::ResourceExhausted => 8,
        C::FailedPrecondition => 9,
        C::Aborted => 10,
        C::OutOfRange => 11,
        C::Unimplemented => 12,
        C::Internal | C::MalformedResponse | C::UpstreamServerError => 13,
        C::Unavailable => 14,
        C::DataLoss => 15,
        C::Unauthenticated => 16,
        C::Unknown | C::NotAcceptable | C::UnprocessableEntity => 2,
    }
}

fn twirp_from_grpc(code: i32) -> &'static str {
    match code {
        1 => "canceled",
        3 => "invalid_argument",
        4 => "deadline_exceeded",
        5 => "not_found",
        6 => "already_exists",
        7 => "permission_denied",
        8 => "resource_exhausted",
        9 => "failed_precondition",
        10 => "aborted",
        11 => "out_of_range",
        12 => "unimplemented",
        13 => "internal",
        14 => "unavailable",
        15 => "dataloss",
        16 => "unauthenticated",
        _ => "unknown",
    }
}

fn sip_status_meta(st: &pb::SipStatus, meta: &mut Vec<(String, String)>) {
    let status = if st.status.is_empty() {
        pb::SipStatusCode::try_from(st.code).map_or_else(|_| st.code.to_string(), |c| c.as_str_name().to_owned())
    } else {
        st.status.clone()
    };
    meta.push(("sip_status_code".into(), st.code.to_string()));
    meta.push(("sip_status".into(), status));
}

/// psrpc errors become Twirp errors the way LiveKit's
/// `xtwirp.ServerPassErrorDetails` does it: the code goes through gRPC, and
/// details travel as `error_details` (base64 `google.rpc.Status`) plus their
/// own meta (SIP status, SIP transfer).
impl From<crabkit_psrpc::Error> for TwirpError {
    fn from(e: crabkit_psrpc::Error) -> Self {
        use base64::Engine as _;
        let grpc = grpc_code(e.code);
        let mut meta = Vec::new();
        for d in &e.details {
            if d.type_url.ends_with("/livekit.SIPStatus") {
                if let Ok(st) = pb::SipStatus::decode(d.value.as_slice()) {
                    sip_status_meta(&st, &mut meta);
                }
            } else if d.type_url.ends_with("/livekit.SIPTransferError")
                && let Ok(te) = pb::SipTransferError::decode(d.value.as_slice()) {
                    let reason = pb::SipTransferReason::try_from(te.reason).map_or("", |r| r.as_str_name());
                    meta.push(("sip_transfer_reason".into(), reason.to_owned()));
                    if !te.transfer_id.is_empty() {
                        meta.push(("sip_transfer_id".into(), te.transfer_id.clone()));
                    }
                    if let Some(st) = &te.sip_status {
                        sip_status_meta(st, &mut meta);
                    }
                }
        }
        if !e.details.is_empty() {
            let st = RpcStatus { code: grpc, message: e.msg.clone(), details: e.details.clone() };
            meta.push(("error_details".into(), base64::engine::general_purpose::STANDARD.encode(st.encode_to_vec())));
        }
        Self { code: twirp_from_grpc(grpc), msg: e.msg, meta }
    }
}

impl From<ApiError> for TwirpError {
    fn from(e: ApiError) -> Self {
        match e {
            ApiError::NotFound(m) => Self::new("not_found", m),
            ApiError::InvalidArgument(m) => Self::new("invalid_argument", m),
            ApiError::FailedPrecondition(m) => Self::new("failed_precondition", m),
        }
    }
}

pub(crate) fn denied() -> TwirpError {
    TwirpError::new("unauthenticated", "permissions denied")
}

pub(crate) fn decode<M: Message + Name + Default>(enc: Encoding, body: &[u8]) -> Result<M, TwirpError> {
    match enc {
        Encoding::Protobuf => M::decode(body).map_err(|e| TwirpError::new("malformed", format!("the request could not be decoded: {e}"))),
        Encoding::Json => crabkit_protojson::from_slice(body)
            .map_err(|e| TwirpError::new("malformed", format!("the json request could not be decoded: {e}"))),
    }
}

pub(crate) fn encode<M: Message + Name>(enc: Encoding, msg: &M) -> Response {
    match enc {
        Encoding::Protobuf => Response::bytes(200, "application/protobuf", msg.encode_to_vec()),
        Encoding::Json => match crabkit_protojson::to_vec(msg, Style::Twirp) {
            Ok(b) => Response::bytes(200, "application/json", b),
            Err(e) => TwirpError::new("internal", e.to_string()).response(),
        },
    }
}

/// livekit-server's `twirp.InvalidArgumentError(ErrDestinationSameAsSourceRoom, "")`.
fn same_room_check(room: &str, dest: &str) -> Result<(), TwirpError> {
    const MSG: &str = "destination room cannot be the same as source room";
    if room != dest {
        return Ok(());
    }
    let mut e = TwirpError::new("invalid_argument", format!("{MSG} "));
    e.meta.push(("argument".into(), MSG.into()));
    Err(e)
}

/// livekit `EnsureDestRoomPermission`: admin of the source room and the
/// `destinationRoom` grant naming the destination.
fn require_dest_permission(v: &Verified, room: &str, dest: &str) -> Result<(), TwirpError> {
    let g = v.grants.video();
    if g.room_admin && g.room == room && g.destination_room == dest { Ok(()) } else { Err(denied()) }
}

fn require_room_admin(v: &Verified, room: &str) -> Result<(), TwirpError> {
    let g = v.grants.video();
    if g.room_admin && g.room == room { Ok(()) } else { Err(denied()) }
}

pub async fn handle(st: &Rc<ShardState>, req: &Request) -> Response {
    match dispatch(st, req).await {
        Ok(r) => r,
        Err(e) => e.response(),
    }
}

async fn dispatch(st: &Rc<ShardState>, req: &Request) -> Result<Response, TwirpError> {
    let (service, method) = req.path.strip_prefix("/twirp/livekit.").and_then(|p| p.split_once('/')).unwrap_or(("", ""));
    let agent_dispatch = service == "AgentDispatchService";
    if req.method != Method::Post {
        return Err(TwirpError::new("bad_route", format!("unsupported method {:?} (only POST is allowed)", req.method)));
    }
    let ct = req.header("content-type").unwrap_or("").split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    let enc = match ct.as_str() {
        "application/json" => Encoding::Json,
        "application/protobuf" | "application/x-protobuf" => Encoding::Protobuf,
        _ => return Err(TwirpError::new("bad_route", format!("unexpected Content-Type: {ct:?}"))),
    };
    let v = match crate::auth::authenticate(&st.svc, req) {
        Ok(Some(v)) => v,
        Ok(None) => return Err(denied()),
        Err(resp) => return Ok(resp),
    };
    if matches!(service, "Egress" | "Ingress" | "SIP") {
        return crate::twirp_io::dispatch(st, req, enc, &v, service, method).await;
    }
    let body = &req.body;
    let st = st.clone();
    let forwarded = crate::cluster::is_forwarded(req);
    // cluster: run room-scoped calls on the room's node
    // a room on a livekit-server node: its node services over psrpc
    macro_rules! route {
        ($room:expr, $create:expr, |$node:ident| $peer:expr) => {
            route!($room, $create, "", |$node| $peer)
        };
        ($room:expr, $create:expr, $on:expr, |$node:ident| $peer:expr) => {
            if st.redis.is_some() && !forwarded {
                match st.route_room_on($room, $create, $on).await {
                    crate::cluster::Route::Local => {}
                    crate::cluster::Route::Remote(owner) => return Ok(crate::cluster::proxy_http(req, owner).await),
                    #[allow(unused_variables)]
                    crate::cluster::Route::Peer($node) => return $peer,
                    crate::cluster::Route::NotFound => return Err(TwirpError::new("not_found", "room not found")),
                    crate::cluster::Route::Unavailable => return Err(TwirpError::new("unavailable", "room routing unavailable")),
                }
            }
        };
    }
    macro_rules! peer {
        ($svc:literal, $method:literal, $topic:expr, $req:expr, $resp:ty) => {
            crate::nodes::call::<_, $resp>(&st, $svc, $method, $topic, $req)
                .await
                .map(|r| encode(enc, &r))
                .map_err(TwirpError::from)
        };
    }
    macro_rules! on_room {
        ($room:expr, |$e:ident, $now:ident| $body:expr) => {{
            let room: String = $room;
            st.exec(st.shard_for(&room), move |$e, $now| $body)
                .await
                .ok_or_else(|| TwirpError::new("unavailable", "shard unavailable"))?
        }};
    }
    if agent_dispatch {
        return match method {
            "CreateDispatch" => {
                let r: pb::CreateAgentDispatchRequest = decode(enc, body)?;
                require_room_admin(&v, &r.room)?;
                let lim = &st.svc.config.limit;
                if lim.max_room_name_length > 0 && r.room.len() > lim.max_room_name_length {
                    return Err(TwirpError::new("invalid_argument", "room name length exceeds limits"));
                }
                if lim.max_metadata_size > 0 && r.metadata.len() > lim.max_metadata_size as usize {
                    return Err(TwirpError::new("invalid_argument", "metadata exceeds limits"));
                }
                route!(&r.room, st.svc.config.room.auto_create, |node| {
                    if st.svc.config.room.auto_create {
                        let create = pb::CreateRoomRequest { name: r.room.clone(), ..Default::default() };
                        crate::nodes::call::<_, pb::Room>(&st, "RoomManager", "CreateRoom", node.clone(), &create).await?;
                    }
                    let d = pb::AgentDispatch {
                        id: crabkit_psrpc::new_id("AD_"),
                        agent_name: r.agent_name.clone(),
                        room: r.room.clone(),
                        metadata: r.metadata.clone(),
                        restart_policy: r.restart_policy,
                        deployment: r.deployment.clone(),
                        attributes: r.attributes.clone(),
                        thread_id: r.thread_id.clone(),
                        state: None,
                    };
                    peer!("AgentDispatchInternal", "CreateDispatch", crate::nodes::room_topic(&st, &r.room, &node), &d, pb::AgentDispatch)
                });
                let d = on_room!(r.room.clone(), |e, now| e.create_dispatch(&r, now))?;
                Ok(encode(enc, &d))
            }
            "DeleteDispatch" => {
                let r: pb::DeleteAgentDispatchRequest = decode(enc, body)?;
                require_room_admin(&v, &r.room)?;
                route!(&r.room, false, |node| peer!("AgentDispatchInternal", "DeleteDispatch", crate::nodes::room_topic(&st, &r.room, &node), &r, pb::AgentDispatch));
                let d = on_room!(r.room.clone(), |e, now| e.delete_dispatch(&r.room, &r.dispatch_id, now))?;
                Ok(encode(enc, &d))
            }
            "ListDispatch" => {
                let r: pb::ListAgentDispatchRequest = decode(enc, body)?;
                require_room_admin(&v, &r.room)?;
                route!(&r.room, false, |node| {
                    peer!("AgentDispatchInternal", "ListDispatch", crate::nodes::room_topic(&st, &r.room, &node), &r, pb::ListAgentDispatchResponse)
                });
                let agent_dispatches = on_room!(r.room.clone(), |e, _now| e.list_dispatch(&r.room, &r.dispatch_id))?;
                Ok(encode(enc, &pb::ListAgentDispatchResponse { agent_dispatches }))
            }
            _ => Err(TwirpError::new("bad_route", format!("no handler for path \"{}\"", req.path))),
        };
    }
    match method {
        "CreateRoom" => {
            let r: pb::CreateRoomRequest = decode(enc, body)?;
            if !v.grants.video().room_create {
                return Err(denied());
            }
            let lim = &st.svc.config.limit;
            if lim.max_room_name_length > 0 && r.name.len() > lim.max_room_name_length {
                return Err(TwirpError::new("invalid_argument", "room name length exceeds limits"));
            }
            if r.name.is_empty() {
                return Err(TwirpError::new("invalid_argument", "room name cannot be empty"));
            }
            route!(&r.name, true, &r.node_id, |node| peer!("RoomManager", "CreateRoom", node, &r, pb::Room));
            let room = crate::psrpc::create_room_with_egress(&st, r).await?;
            Ok(encode(enc, &room))
        }
        "ListRooms" => {
            let r: pb::ListRoomsRequest = decode(enc, body)?;
            if !v.grants.video().room_list {
                return Err(denied());
            }
            if let Some(rooms) = st.cluster_rooms(&r.names).await {
                return Ok(encode(enc, &pb::ListRoomsResponse { rooms }));
            }
            let names = r.names.clone();
            let rooms: Vec<pb::Room> =
                st.exec_all(move |e, _| e.list_rooms(&names)).await.into_iter().flatten().collect();
            Ok(encode(enc, &pb::ListRoomsResponse { rooms }))
        }
        "DeleteRoom" => {
            let r: pb::DeleteRoomRequest = decode(enc, body)?;
            if !v.grants.video().room_create {
                return Err(denied());
            }
            route!(&r.room, false, |node| {
                // livekit-server loads the room on its node first
                let create = pb::CreateRoomRequest { name: r.room.clone(), ..Default::default() };
                crate::nodes::call::<_, pb::Room>(&st, "RoomManager", "CreateRoom", node.clone(), &create).await?;
                peer!("Room", "DeleteRoom", crate::nodes::room_topic(&st, &r.room, &node), &r, pb::DeleteRoomResponse)
            });
            on_room!(r.room.clone(), |e, now| e.delete_room(&r.room, now))?;
            Ok(encode(enc, &pb::DeleteRoomResponse {}))
        }
        "ListParticipants" => {
            let r: pb::ListParticipantsRequest = decode(enc, body)?;
            require_room_admin(&v, &r.room)?;
            route!(&r.room, false, |node| peer!("Room", "ListParticipants", crate::nodes::room_topic(&st, &r.room, &node), &r, pb::ListParticipantsResponse));
            let participants = on_room!(r.room.clone(), |e, _now| e.list_participants(&r.room))?;
            Ok(encode(enc, &pb::ListParticipantsResponse { participants }))
        }
        "GetParticipant" => {
            let r: pb::RoomParticipantIdentity = decode(enc, body)?;
            require_room_admin(&v, &r.room)?;
            route!(&r.room, false, |node| peer!("Room", "GetParticipant", crate::nodes::room_topic(&st, &r.room, &node), &r, pb::ParticipantInfo));
            let p = on_room!(r.room.clone(), |e, _now| e.get_participant(&r.room, &r.identity))?;
            Ok(encode(enc, &p))
        }
        "RemoveParticipant" => {
            let r: pb::RoomParticipantIdentity = decode(enc, body)?;
            require_room_admin(&v, &r.room)?;
            route!(&r.room, false, |node| {
                if !crate::nodes::has_participant(&st, &r.room, &r.identity).await {
                    return Err(TwirpError::new("not_found", "participant not found"));
                }
                let topic = crate::nodes::participant_topic_on(&st, &r.room, &r.identity, &node);
                peer!("Participant", "RemoveParticipant", topic, &r, pb::RemoveParticipantResponse)
            });
            on_room!(r.room.clone(), |e, now| e.remove_participant(&r.room, &r.identity, now))?;
            Ok(encode(enc, &pb::RemoveParticipantResponse {}))
        }
        "MutePublishedTrack" => {
            let r: pb::MuteRoomTrackRequest = decode(enc, body)?;
            require_room_admin(&v, &r.room)?;
            route!(&r.room, false, |node| {
                let topic = crate::nodes::participant_topic_on(&st, &r.room, &r.identity, &node);
                peer!("Participant", "MutePublishedTrack", topic, &r, pb::MuteRoomTrackResponse)
            });
            let track = on_room!(r.room.clone(), |e, now| e.mute_published_track(
                &r.room,
                &r.identity,
                &r.track_sid,
                r.muted,
                now
            ))?;
            Ok(encode(enc, &pb::MuteRoomTrackResponse { track: Some(track) }))
        }
        "UpdateParticipant" => {
            let r: pb::UpdateParticipantRequest = decode(enc, body)?;
            require_room_admin(&v, &r.room)?;
            route!(&r.room, false, |node| {
                let topic = crate::nodes::participant_topic_on(&st, &r.room, &r.identity, &node);
                peer!("Participant", "UpdateParticipant", topic, &r, pb::ParticipantInfo)
            });
            let p = on_room!(r.room.clone(), |e, now| e.update_participant(&r, now))?;
            Ok(encode(enc, &p))
        }
        "UpdateSubscriptions" => {
            let r: pb::UpdateSubscriptionsRequest = decode(enc, body)?;
            require_room_admin(&v, &r.room)?;
            route!(&r.room, false, |node| {
                let topic = crate::nodes::participant_topic_on(&st, &r.room, &r.identity, &node);
                peer!("Participant", "UpdateSubscriptions", topic, &r, pb::UpdateSubscriptionsResponse)
            });
            on_room!(r.room.clone(), |e, now| e.update_subscriptions(&r, now))?;
            Ok(encode(enc, &pb::UpdateSubscriptionsResponse {}))
        }
        "SendData" => {
            let r: pb::SendDataRequest = decode(enc, body)?;
            require_room_admin(&v, &r.room)?;
            route!(&r.room, false, |node| peer!("Room", "SendData", crate::nodes::room_topic(&st, &r.room, &node), &r, pb::SendDataResponse));
            on_room!(r.room.clone(), |e, now| e.send_data(&r, now))?;
            Ok(encode(enc, &pb::SendDataResponse {}))
        }
        "UpdateRoomMetadata" => {
            let r: pb::UpdateRoomMetadataRequest = decode(enc, body)?;
            require_room_admin(&v, &r.room)?;
            let lim = st.svc.config.limit.max_metadata_size as usize;
            if lim > 0 && r.metadata.len() > lim {
                return Err(TwirpError::new("invalid_argument", "metadata exceeds limits"));
            }
            route!(&r.room, false, |node| peer!("Room", "UpdateRoomMetadata", crate::nodes::room_topic(&st, &r.room, &node), &r, pb::Room));
            let room = on_room!(r.room.clone(), |e, now| e.update_room_metadata(&r.room, &r.metadata, now))?;
            Ok(encode(enc, &room))
        }
        "PerformRpc" => {
            let r: pb::PerformRpcRequest = decode(enc, body)?;
            require_room_admin(&v, &r.room)?;
            if r.destination_identity.is_empty() {
                return Err(TwirpError::new("invalid_argument", "destination identity is required"));
            }
            route!(&r.room, false, |node| {
                let topic = crate::nodes::participant_topic_on(&st, &r.room, &r.destination_identity, &node);
                peer!("Participant", "PerformRpc", topic, &r, pb::PerformRpcResponse)
            });
            // a forwarded participant's mirror: the RPC goes to its source
            let (mr, mi) = (r.room.clone(), r.destination_identity.clone());
            if st.exec(st.shard_for(&mr), move |e, _| e.mirror_source(&mr, &mi).is_some()).await.unwrap_or(false) {
                let res = crate::nodes::perform_rpc(&st, r).await?;
                return Ok(encode(enc, &res));
            }
            let rx = on_room!(r.room.clone(), |e, now| e.perform_rpc(&r, now))?;
            // the engine always resolves (response, timeout or disconnect)
            match rx.recv_async().await {
                Ok(Ok(payload)) => Ok(encode(enc, &pb::PerformRpcResponse { payload })),
                Ok(Err(e)) => Err(TwirpError::new(e.twirp_code(), e.to_string())),
                Err(_) => Err(TwirpError::new("unavailable", "shard unavailable")),
            }
        }
        "ForwardParticipant" => {
            let r: pb::ForwardParticipantRequest = decode(enc, body)?;
            require_dest_permission(&v, &r.room, &r.destination_room)?;
            same_room_check(&r.room, &r.destination_room)?;
            route!(&r.room, false, |node| {
                let topic = crate::nodes::participant_topic_on(&st, &r.room, &r.identity, &node);
                peer!("Participant", "ForwardParticipant", topic, &r, pb::ForwardParticipantResponse)
            });
            let res = crate::moves::forward_participant(&st, r).await?;
            Ok(encode(enc, &res))
        }
        "MoveParticipant" => {
            let r: pb::MoveParticipantRequest = decode(enc, body)?;
            require_dest_permission(&v, &r.room, &r.destination_room)?;
            same_room_check(&r.room, &r.destination_room)?;
            route!(&r.room, false, |node| {
                let topic = crate::nodes::participant_topic_on(&st, &r.room, &r.identity, &node);
                peer!("Participant", "MoveParticipant", topic, &r, pb::MoveParticipantResponse)
            });
            let res = crate::moves::move_participant(&st, r).await?;
            Ok(encode(enc, &res))
        }
        _ => Err(TwirpError::new("bad_route", format!("no handler for path \"{}\"", req.path))),
    }
}
