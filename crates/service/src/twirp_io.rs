//! Twirp `livekit.Egress`, `livekit.Ingress` and `livekit.SIP`
//! (livekit-server `EgressService`, `IngressService`, `SIPService`).

use std::rc::Rc;

use crabkit_auth::Verified;
use crabkit_http::{Request, Response};
use crabkit_proto::{self as pb, Message, rpc};
use crabkit_psrpc::{Code, Error};

use crate::ctx::ShardState;
use crate::twirp::{Encoding, TwirpError, decode, denied, encode};

type Res = Result<Response, TwirpError>;

fn psrpc_err(e: Error) -> TwirpError {
    e.into()
}

fn bad_route(req: &Request) -> TwirpError {
    TwirpError::new("bad_route", format!("no handler for path \"{}\"", req.path))
}

pub async fn dispatch(st: &Rc<ShardState>, req: &Request, enc: Encoding, v: &Verified, service: &str, method: &str) -> Res {
    match service {
        "Egress" => egress(st, req, enc, v, method).await,
        "Ingress" => ingress(st, req, enc, v, method).await,
        "SIP" => crate::sip::dispatch(st, req, enc, v, method).await,
        _ => Err(bad_route(req)),
    }
}

// ---------------------------------------------------------------- egress

fn egress_not_connected() -> TwirpError {
    psrpc_err(crabkit_io::not_connected("egress"))
}

async fn start(st: &Rc<ShardState>, enc: Encoding, request: rpc::start_egress_request::Request) -> Res {
    if st.io.is_none() {
        return Err(egress_not_connected());
    }
    let req = rpc::StartEgressRequest {
        egress_id: crabkit_io::guid("EG_"),
        request: Some(request),
        ..Default::default()
    };
    let info = crate::psrpc::start_egress(st, req).await.map_err(psrpc_err)?;
    Ok(encode(enc, &info))
}

fn status_name(s: i32) -> &'static str {
    pb::EgressStatus::try_from(s).map_or("UNKNOWN", |s| s.as_str_name())
}

fn live(s: i32) -> bool {
    matches!(pb::EgressStatus::try_from(s), Ok(pb::EgressStatus::EgressStarting | pb::EgressStatus::EgressActive))
}

async fn egress(st: &Rc<ShardState>, req: &Request, enc: Encoding, v: &Verified, method: &str) -> Res {
    use rpc::start_egress_request::Request as R;
    if !v.grants.video().room_record {
        return Err(denied());
    }
    let body = &req.body;
    match method {
        "StartRoomCompositeEgress" => start(st, enc, R::RoomComposite(decode(enc, body)?)).await,
        "StartWebEgress" => start(st, enc, R::Web(decode(enc, body)?)).await,
        "StartParticipantEgress" => start(st, enc, R::Participant(decode(enc, body)?)).await,
        "StartTrackCompositeEgress" => start(st, enc, R::TrackComposite(decode(enc, body)?)).await,
        "StartTrackEgress" => start(st, enc, R::Track(decode(enc, body)?)).await,
        "StartEgress" => start(st, enc, R::Egress(decode(enc, body)?)).await,
        "UpdateLayout" => {
            let r: pb::UpdateLayoutRequest = decode(enc, body)?;
            let io = st.io.clone().ok_or_else(egress_not_connected)?;
            let info = io.load_egress(&r.egress_id).await.map_err(psrpc_err)?;
            let metadata = sonic_rs::to_string(&sonic_rs::json!({ "layout": r.layout })).unwrap_or_default();
            let room = info.room_name.clone();
            let up = pb::UpdateParticipantRequest {
                room: room.clone(),
                identity: info.egress_id.clone(),
                metadata,
                ..Default::default()
            };
            if st.redis.is_some() && !crate::cluster::is_forwarded(req) {
                match st.route_room(&room, false).await {
                    crate::cluster::Route::Local => {}
                    crate::cluster::Route::Remote(owner) => return Ok(crate::cluster::proxy_http(req, owner).await),
                    crate::cluster::Route::Peer(node) => {
                        let topic = crate::nodes::participant_topic_on(st, &room, &info.egress_id, &node);
                        crate::nodes::call::<_, pb::ParticipantInfo>(st, "Participant", "UpdateParticipant", topic, &up).await?;
                        return Ok(encode(enc, &info));
                    }
                    crate::cluster::Route::NotFound => return Err(TwirpError::new("not_found", "room not found")),
                    crate::cluster::Route::Unavailable => return Err(TwirpError::new("unavailable", "room routing unavailable")),
                }
            }
            st.exec(st.shard_for(&room), move |e, now| e.update_participant(&up, now))
                .await
                .ok_or_else(|| TwirpError::new("unavailable", "shard unavailable"))??;
            Ok(encode(enc, &info))
        }
        "UpdateStream" => {
            let r: pb::UpdateStreamRequest = decode(enc, body)?;
            let io = st.io.clone().ok_or_else(egress_not_connected)?;
            match crate::psrpc::handler_rpc(st, "EgressHandler", "UpdateStream", r.egress_id.clone(), r.encode_to_vec()).await {
                Ok(raw) => {
                    let info = pb::EgressInfo::decode(raw).map_err(|e| TwirpError::new("malformed", e.to_string()))?;
                    Ok(encode(enc, &info))
                }
                Err(err) => {
                    let info = io.load_egress(&r.egress_id).await.map_err(psrpc_err)?;
                    if live(info.status) {
                        return Err(psrpc_err(err));
                    }
                    Err(TwirpError::new(
                        "failed_precondition",
                        format!("egress with status {} cannot be updated", status_name(info.status)),
                    ))
                }
            }
        }
        "ListEgress" => {
            let r: pb::ListEgressRequest = decode(enc, body)?;
            let io = st.io.clone().ok_or_else(egress_not_connected)?;
            let res = io.io_list_egress(r).await.map_err(psrpc_err)?;
            Ok(encode(enc, &res))
        }
        "StopEgress" => {
            let r: pb::StopEgressRequest = decode(enc, body)?;
            let io = st.io.clone().ok_or_else(egress_not_connected)?;
            match crate::psrpc::handler_rpc(st, "EgressHandler", "StopEgress", r.egress_id.clone(), r.encode_to_vec()).await {
                Ok(raw) => {
                    let info = pb::EgressInfo::decode(raw).map_err(|e| TwirpError::new("malformed", e.to_string()))?;
                    Ok(encode(enc, &info))
                }
                Err(err) => {
                    let info = io.load_egress(&r.egress_id).await.map_err(psrpc_err)?;
                    if live(info.status) {
                        // no response from servers is reported as a timeout
                        let err = if err.code == Code::Unavailable && err.msg == "no response from servers" {
                            Error::timed_out()
                        } else {
                            err
                        };
                        return Err(psrpc_err(err));
                    }
                    Err(TwirpError::new(
                        "failed_precondition",
                        format!("egress with status {} cannot be stopped", status_name(info.status)),
                    ))
                }
            }
        }
        _ => Err(bad_route(req)),
    }
}

// ---------------------------------------------------------------- ingress

fn ingress_not_connected() -> TwirpError {
    psrpc_err(crabkit_io::not_connected("ingress"))
}

/// `updateEnableTranscoding`: defaults per input type, and the deprecated
/// `bypass_transcoding` kept in step.
#[allow(deprecated)]
fn update_enable_transcoding(info: &mut pb::IngressInfo) {
    if let Some(e) = info.enable_transcoding {
        info.bypass_transcoding = !e;
        return;
    }
    if info.input_type == pb::IngressInput::WhipInput as i32 {
        info.enable_transcoding = Some(false);
        info.bypass_transcoding = true;
    } else {
        info.enable_transcoding = Some(true);
    }
}

fn update_info_from_request(r: &pb::UpdateIngressRequest, info: &mut pb::IngressInfo) -> Result<(), Error> {
    if !r.name.is_empty() {
        info.name = r.name.clone();
    }
    if !r.room_name.is_empty() {
        info.room_name = r.room_name.clone();
    }
    if !r.participant_identity.is_empty() {
        info.participant_identity = r.participant_identity.clone();
    }
    if !r.participant_name.is_empty() {
        info.participant_name = r.participant_name.clone();
    }
    if r.enable_transcoding.is_some() {
        info.enable_transcoding = r.enable_transcoding;
    }
    if !r.participant_metadata.is_empty() {
        info.participant_metadata = r.participant_metadata.clone();
    }
    if r.audio.is_some() {
        info.audio = r.audio.clone();
    }
    if r.video.is_some() {
        info.video = r.video.clone();
    }
    if r.enabled.is_some() {
        info.enabled = r.enabled;
    }
    crabkit_io::ingress::validate_for_serialization(info)?;
    update_enable_transcoding(info);
    Ok(())
}

fn url_scheme(url: &str) -> Option<&str> {
    let (scheme, rest) = url.split_once(':')?;
    let ok = !scheme.is_empty()
        && scheme.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    (ok && !rest.is_empty()).then_some(scheme)
}

fn active(info: &pb::IngressInfo) -> bool {
    use pb::ingress_state::Status as S;
    matches!(
        info.state.as_ref().map(|s| S::try_from(s.status)),
        Some(Ok(S::EndpointBuffering | S::EndpointPublishing))
    )
}

async fn ingress(st: &Rc<ShardState>, req: &Request, enc: Encoding, v: &Verified, method: &str) -> Res {
    if !v.grants.video().ingress_admin {
        return Err(denied());
    }
    let body = &req.body;
    let cfg = &st.svc.config.ingress;
    match method {
        "CreateIngress" => {
            let r: pb::CreateIngressRequest = decode(enc, body)?;
            let io = st.io.clone().ok_or_else(ingress_not_connected)?;
            use pb::IngressInput as I;
            let input = I::try_from(r.input_type).ok();
            let mut url = match input {
                Some(I::RtmpInput) => cfg.rtmp_base_url.clone(),
                Some(I::WhipInput) => cfg.whip_base_url.clone(),
                Some(I::UrlInput) => String::new(),
                None => return Err(psrpc_err(Error::new(Code::InvalidArgument, "invalid ingress type"))),
            };
            if input == Some(I::UrlInput) {
                if r.url.is_empty() {
                    return Err(psrpc_err(crabkit_io::ingress::invalid("missing URL parameter")));
                }
                let scheme = url_scheme(&r.url).map(str::to_ascii_lowercase).unwrap_or_default();
                match scheme.as_str() {
                    "http" | "https" | "srt" => {}
                    "udp" if cfg.enable_udp_url_pull => {}
                    "udp" => return Err(psrpc_err(crabkit_io::ingress::invalid("udp url pull is not enabled"))),
                    s => return Err(psrpc_err(crabkit_io::ingress::invalid(&format!("invalid url scheme {s}")))),
                }
                url = r.url.clone();
            }
            let mut info = pb::IngressInfo {
                ingress_id: crabkit_io::guid("IN_"),
                name: r.name,
                stream_key: if input == Some(I::UrlInput) { String::new() } else { crabkit_io::guid("") },
                url,
                input_type: r.input_type,
                audio: r.audio,
                video: r.video,
                enable_transcoding: r.enable_transcoding,
                room_name: r.room_name,
                participant_identity: r.participant_identity,
                participant_name: r.participant_name,
                participant_metadata: r.participant_metadata,
                state: Some(pb::IngressState::default()),
                enabled: r.enabled,
                ..Default::default()
            };
            if input == Some(I::UrlInput) {
                crabkit_io::ingress::validate(&info).map_err(psrpc_err)?;
            } else {
                info.reusable = true;
                crabkit_io::ingress::validate_for_serialization(&info).map_err(psrpc_err)?;
            }
            update_enable_transcoding(&mut info);
            if input == Some(I::UrlInput) {
                // the ingress service records URL-pull ingresses itself
                let start = rpc::StartIngressRequest { info: Some(info.clone()), ..Default::default() };
                let mut opts = st.psrpc_opts();
                opts.selection = crabkit_psrpc::Selection::AFFINITY;
                let body = start.encode_to_vec();
                let raw = st
                    .with_bus(move |_, bus| async move {
                        bus.request("IngressInternal", "StartIngress", &[], &body, &opts).await
                    })
                    .await
                    .map_err(psrpc_err)?;
                let info = pb::IngressInfo::decode(raw).map_err(|e| TwirpError::new("malformed", e.to_string()))?;
                return Ok(encode(enc, &info));
            }
            match io.io_create_ingress(info.clone()).await {
                Ok(res) => Ok(encode(enc, &res.info.unwrap_or(info))),
                Err(e) if e.code == Code::FailedPrecondition => Ok(encode(enc, &info)),
                Err(e) => {
                    tracing::error!("could not create ingress object: {e}");
                    Err(psrpc_err(e))
                }
            }
        }
        "UpdateIngress" => {
            let r: pb::UpdateIngressRequest = decode(enc, body)?;
            let io = st.io.clone().ok_or_else(ingress_not_connected)?;
            let mut info = io.load_ingress(&r.ingress_id).await.map_err(psrpc_err)?;
            let mut state = info.state.take().unwrap_or_default();
            if !info.reusable {
                return Err(psrpc_err(Error::new(
                    Code::InvalidArgument,
                    "ingress is not reusable and cannot be modified",
                )));
            }
            use pb::ingress_state::Status as S;
            match S::try_from(state.status) {
                Ok(S::EndpointError) => {
                    state.status = S::EndpointInactive as i32;
                    if let Err(e) = io.update_ingress_state(&r.ingress_id, Some(&state)).await {
                        tracing::warn!("could not store ingress state: {e}");
                    }
                    info.state = Some(state);
                    update_info_from_request(&r, &mut info).map_err(psrpc_err)?;
                }
                Ok(S::EndpointInactive) => {
                    info.state = Some(state);
                    update_info_from_request(&r, &mut info).map_err(psrpc_err)?;
                }
                Ok(S::EndpointBuffering | S::EndpointPublishing) => {
                    info.state = Some(state);
                    update_info_from_request(&r, &mut info).map_err(psrpc_err)?;
                    if let Err(e) =
                        crate::psrpc::handler_rpc(st, "IngressHandler", "UpdateIngress", r.ingress_id.clone(), r.encode_to_vec())
                            .await
                    {
                        tracing::warn!("could not update active ingress: {e}");
                    }
                }
                _ => info.state = Some(state),
            }
            io.update_ingress(&info).await.map_err(|e| {
                tracing::error!("could not update ingress info: {e}");
                psrpc_err(e)
            })?;
            Ok(encode(enc, &info))
        }
        "ListIngress" => {
            let r: pb::ListIngressRequest = decode(enc, body)?;
            let io = st.io.clone().ok_or_else(ingress_not_connected)?;
            let items = if !r.ingress_id.is_empty() {
                vec![io.load_ingress(&r.ingress_id).await.map_err(psrpc_err)?]
            } else {
                io.list_ingress(&r.room_name).await.map_err(psrpc_err)?
            };
            Ok(encode(enc, &pb::ListIngressResponse { items, ..Default::default() }))
        }
        "DeleteIngress" => {
            let r: pb::DeleteIngressRequest = decode(enc, body)?;
            let io = st.io.clone().ok_or_else(ingress_not_connected)?;
            let mut info = io.load_ingress(&r.ingress_id).await.map_err(psrpc_err)?;
            if active(&info)
                && let Err(e) =
                    crate::psrpc::handler_rpc(st, "IngressHandler", "DeleteIngress", r.ingress_id.clone(), r.encode_to_vec()).await
                {
                    tracing::warn!("could not stop active ingress: {e}");
                }
            io.delete_ingress(&info).await.map_err(psrpc_err)?;
            info.state.get_or_insert_with(Default::default).status = pb::ingress_state::Status::EndpointInactive as i32;
            Ok(encode(enc, &info))
        }
        _ => Err(bad_route(req)),
    }
}
