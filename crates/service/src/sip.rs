//! Twirp `livekit.SIP` (livekit-server `SIPService`): trunks and dispatch
//! rules (`sip.admin`), outbound calls and transfers (`sip.call`) through the
//! SIP service over psrpc.

#![allow(deprecated)] // legacy SIP fields are still part of the API

use std::rc::Rc;
use std::time::Duration;

use crabkit_auth::Verified;
use crabkit_http::{Request, Response};
use crabkit_io::sip as s;
use crabkit_proto::{self as pb, Message, rpc};
use crabkit_psrpc::{Code, Error};

use crate::ctx::ShardState;
use crate::twirp::{Encoding, TwirpError, decode, denied, encode};

type Res = Result<Response, TwirpError>;

fn e(err: Error) -> TwirpError {
    err.into()
}

fn tw(code: &'static str, msg: impl Into<String>) -> TwirpError {
    TwirpError::new(code, msg)
}

fn invalid(err: Error) -> TwirpError {
    tw("invalid_argument", err.msg)
}

/// Twirp `not_found` for a missing trunk/rule, other errors as they are.
fn not_found_or(err: Error) -> TwirpError {
    if err.code == Code::NotFound { tw("not_found", err.msg) } else { e(err) }
}

fn normalize_numbers(nums: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(nums.len());
    for n in nums {
        let n = s::normalize_number(n);
        if !out.contains(&n) {
            out.push(n);
        }
    }
    out
}

fn is_uri_number(n: &str) -> bool {
    let l = n.to_ascii_lowercase();
    l.starts_with("sip:") || l.starts_with("sips:") || l.starts_with("tel:") || n.contains('@')
}

fn no_uri_numbers(nums: &[String], existing: &[String]) -> Result<(), TwirpError> {
    for n in nums {
        if is_uri_number(n) && !existing.contains(n) {
            return Err(tw(
                "invalid_argument",
                format!("inbound trunk number {n:?} is a URI: only numbers or SIP usernames are accepted"),
            ));
        }
    }
    Ok(())
}

/// `X-Twirp-Timeout-Ms`: the caller's deadline.
fn caller_timeout(req: &Request) -> Option<Duration> {
    req.header("x-twirp-timeout-ms").and_then(|v| v.parse::<u64>().ok()).map(Duration::from_millis)
}

pub async fn dispatch(st: &Rc<ShardState>, req: &Request, enc: Encoding, v: &Verified, method: &str) -> Res {
    let sip = v.grants.sip.clone().unwrap_or_default();
    let body = &req.body;
    match method {
        "CreateSIPParticipant" | "TransferSIPParticipant" => {
            if !sip.call {
                return Err(denied());
            }
        }
        _ => {
            if !sip.admin {
                return Err(denied());
            }
        }
    }
    let io = || st.io.clone().ok_or_else(|| e(crabkit_io::not_connected("sip")));
    match method {
        "CreateSIPTrunk" => {
            let r: pb::CreateSipTrunkRequest = decode(enc, body)?;
            let io = io()?;
            if !r.inbound_numbers_regex.is_empty() {
                return Err(tw("invalid_argument", "Trunks with InboundNumbersRegex are deprecated. Use InboundNumbers instead."));
            }
            let mut info = pb::SipTrunkInfo {
                inbound_addresses: r.inbound_addresses,
                outbound_address: r.outbound_address,
                outbound_number: r.outbound_number,
                inbound_numbers: r.inbound_numbers,
                inbound_username: r.inbound_username,
                inbound_password: r.inbound_password,
                outbound_username: r.outbound_username,
                outbound_password: r.outbound_password,
                name: r.name,
                metadata: r.metadata,
                ..Default::default()
            };
            let mut all = io.list_sip_inbound_trunks(&Default::default()).await.map_err(e)?;
            all.extend(s::legacy_as_inbound(&info));
            s::validate_trunks(&all).map_err(e)?;
            info.sip_trunk_id = crabkit_io::guid("ST_");
            io.store_sip_trunk(&info).await.map_err(e)?;
            Ok(encode(enc, &info))
        }
        "CreateSIPInboundTrunk" => {
            let r: pb::CreateSipInboundTrunkRequest = decode(enc, body)?;
            let io = io()?;
            let Some(mut info) = r.trunk else { return Err(tw("invalid_argument", "missing trunk")) };
            if !info.sip_trunk_id.is_empty() {
                return Err(tw("invalid_argument", "trunk id must not be set"));
            }
            s::validate_inbound(&info, true).map_err(invalid)?;
            let requested = info.numbers.clone();
            info.numbers = normalize_numbers(&info.numbers);
            no_uri_numbers(&info.numbers, &[])?;
            let mut all = io
                .list_sip_inbound_trunks(&pb::ListSipInboundTrunkRequest { numbers: requested, ..Default::default() })
                .await
                .map_err(e)?;
            all.push(info.clone());
            s::validate_trunks(&all).map_err(e)?;
            info.sip_trunk_id = crabkit_io::guid("ST_");
            io.store_sip_inbound_trunk(&info).await.map_err(e)?;
            Ok(encode(enc, &info))
        }
        "CreateSIPOutboundTrunk" => {
            let r: pb::CreateSipOutboundTrunkRequest = decode(enc, body)?;
            let io = io()?;
            let Some(mut info) = r.trunk else { return Err(tw("invalid_argument", "missing trunk")) };
            if !info.sip_trunk_id.is_empty() {
                return Err(tw("invalid_argument", "trunk id must not be set"));
            }
            s::validate_outbound(&info).map_err(invalid)?;
            info.sip_trunk_id = crabkit_io::guid("ST_");
            io.store_sip_outbound_trunk(&info).await.map_err(e)?;
            Ok(encode(enc, &info))
        }
        "UpdateSIPInboundTrunk" => {
            let mut r: pb::UpdateSipInboundTrunkRequest = decode(enc, body)?;
            let io = io()?;
            if r.sip_trunk_id.is_empty() {
                return Err(tw("invalid_argument", "trunk id must be set"));
            }
            use pb::update_sip_inbound_trunk_request::Action as A;
            match &r.action {
                None => return Err(tw("invalid_argument", "missing or unsupported update action")),
                Some(A::Replace(t)) => {
                    if !t.sip_trunk_id.is_empty() && t.sip_trunk_id != r.sip_trunk_id {
                        return Err(tw("invalid_argument", "trunk id in the info must be empty or match the id in the update"));
                    }
                    s::validate_inbound(t, true).map_err(invalid)?;
                }
                Some(A::Update(_)) => {}
            }
            let mut info = io.load_sip_inbound_trunk(&r.sip_trunk_id).await.map_err(not_found_or)?;
            info.numbers = normalize_numbers(&info.numbers);
            match r.action.as_mut() {
                Some(A::Replace(t)) => t.numbers = normalize_numbers(&t.numbers),
                Some(A::Update(u)) => {
                    if let Some(n) = u.numbers.as_mut() {
                        n.set = normalize_numbers(&n.set);
                        n.add = normalize_numbers(&n.add);
                        n.remove = normalize_numbers(&n.remove);
                    }
                }
                None => {}
            }
            let prev = info.numbers.clone();
            let info = s::apply_inbound_update(&info, &r.sip_trunk_id, r.action.as_ref().expect("checked")).map_err(invalid)?;
            no_uri_numbers(&info.numbers, &prev)?;
            let all = io
                .list_sip_inbound_trunks(&pb::ListSipInboundTrunkRequest { numbers: info.numbers.clone(), ..Default::default() })
                .await
                .map_err(e)?;
            let replaced: Vec<pb::SipInboundTrunkInfo> =
                all.into_iter().map(|t| if t.sip_trunk_id == r.sip_trunk_id { info.clone() } else { t }).collect();
            s::validate_trunks(&replaced).map_err(e)?;
            io.store_sip_inbound_trunk(&info).await.map_err(e)?;
            Ok(encode(enc, &info))
        }
        "UpdateSIPOutboundTrunk" => {
            let r: pb::UpdateSipOutboundTrunkRequest = decode(enc, body)?;
            let io = io()?;
            if r.sip_trunk_id.is_empty() {
                return Err(tw("invalid_argument", "trunk id must be set"));
            }
            use pb::update_sip_outbound_trunk_request::Action as A;
            match &r.action {
                None => return Err(tw("invalid_argument", "missing or unsupported update action")),
                Some(A::Replace(t)) => {
                    if !t.sip_trunk_id.is_empty() && t.sip_trunk_id != r.sip_trunk_id {
                        return Err(tw("invalid_argument", "trunk id in the info must be empty or match the id in the update"));
                    }
                    s::validate_outbound(t).map_err(invalid)?;
                }
                Some(A::Update(_)) => {}
            }
            let info = io.load_sip_outbound_trunk(&r.sip_trunk_id).await.map_err(not_found_or)?;
            let info = s::apply_outbound_update(&info, r.action.as_ref().expect("checked")).map_err(invalid)?;
            io.store_sip_outbound_trunk(&info).await.map_err(e)?;
            Ok(encode(enc, &info))
        }
        "GetSIPInboundTrunk" => {
            let r: pb::GetSipInboundTrunkRequest = decode(enc, body)?;
            let io = io()?;
            if r.sip_trunk_id.is_empty() {
                return Err(tw("invalid_argument", "trunk ID is required"));
            }
            let trunk = io.load_sip_inbound_trunk(&r.sip_trunk_id).await.map_err(not_found_or)?;
            Ok(encode(enc, &pb::GetSipInboundTrunkResponse { trunk: Some(trunk) }))
        }
        "GetSIPOutboundTrunk" => {
            let r: pb::GetSipOutboundTrunkRequest = decode(enc, body)?;
            let io = io()?;
            if r.sip_trunk_id.is_empty() {
                return Err(tw("invalid_argument", "trunk ID is required"));
            }
            let trunk = io.load_sip_outbound_trunk(&r.sip_trunk_id).await.map_err(not_found_or)?;
            Ok(encode(enc, &pb::GetSipOutboundTrunkResponse { trunk: Some(trunk) }))
        }
        "ListSIPTrunk" => {
            let _r: pb::ListSipTrunkRequest = decode(enc, body)?;
            let items = io()?.list_sip_trunks().await.map_err(e)?;
            Ok(encode(enc, &pb::ListSipTrunkResponse { items }))
        }
        "ListSIPInboundTrunk" => {
            let r: pb::ListSipInboundTrunkRequest = decode(enc, body)?;
            let items = io()?.list_sip_inbound_trunks(&r).await.map_err(e)?;
            Ok(encode(enc, &pb::ListSipInboundTrunkResponse { items }))
        }
        "ListSIPOutboundTrunk" => {
            let r: pb::ListSipOutboundTrunkRequest = decode(enc, body)?;
            let items = io()?.list_sip_outbound_trunks(&r).await.map_err(e)?;
            Ok(encode(enc, &pb::ListSipOutboundTrunkResponse { items }))
        }
        "DeleteSIPTrunk" => {
            let r: pb::DeleteSipTrunkRequest = decode(enc, body)?;
            let io = io()?;
            if r.sip_trunk_id.is_empty() {
                return Err(tw("invalid_argument", "trunk ID is required"));
            }
            io.delete_sip_trunk(&r.sip_trunk_id).await.map_err(e)?;
            Ok(encode(enc, &pb::SipTrunkInfo { sip_trunk_id: r.sip_trunk_id, ..Default::default() }))
        }
        "CreateSIPDispatchRule" => {
            let mut r: pb::CreateSipDispatchRuleRequest = decode(enc, body)?;
            let io = io()?;
            if let Some(d) = r.dispatch_rule.as_mut() {
                s::upgrade_media(&mut d.media, d.media_encryption);
                if !d.sip_dispatch_rule_id.is_empty() {
                    return Err(tw("invalid_argument", "rule id must not be set"));
                }
            }
            let mut info = s::create_rule_info(&r);
            s::validate_rule(&info).map_err(invalid)?;
            info.sip_dispatch_rule_id.clear();
            let mut all = io
                .list_sip_dispatch_rules(&pb::ListSipDispatchRuleRequest { trunk_ids: r.trunk_ids.clone(), ..Default::default() })
                .await
                .map_err(e)?;
            all.push(info.clone());
            s::validate_rules(&all).map_err(e)?;
            info.sip_dispatch_rule_id = crabkit_io::guid("SDR_");
            io.store_sip_dispatch_rule(&info).await.map_err(e)?;
            Ok(encode(enc, &info))
        }
        "UpdateSIPDispatchRule" => {
            let r: pb::UpdateSipDispatchRuleRequest = decode(enc, body)?;
            let io = io()?;
            if r.sip_dispatch_rule_id.is_empty() {
                return Err(tw("invalid_argument", "rule id must be set"));
            }
            use pb::update_sip_dispatch_rule_request::Action as A;
            match &r.action {
                None => return Err(tw("invalid_argument", "missing or unsupported update action")),
                Some(A::Replace(d)) => {
                    if !d.sip_dispatch_rule_id.is_empty() && d.sip_dispatch_rule_id != r.sip_dispatch_rule_id {
                        return Err(tw("invalid_argument", "rule id in the info must be empty or match the id in the update"));
                    }
                    s::validate_rule(d).map_err(invalid)?;
                }
                Some(A::Update(u)) => s::validate_list_update(&u.trunk_ids).map_err(invalid)?,
            }
            let info = io.load_sip_dispatch_rule(&r.sip_dispatch_rule_id).await.map_err(not_found_or)?;
            let info = s::apply_rule_update(&info, r.action.as_ref().expect("checked")).map_err(e)?;
            let all = io
                .list_sip_dispatch_rules(&pb::ListSipDispatchRuleRequest { trunk_ids: info.trunk_ids.clone(), ..Default::default() })
                .await
                .map_err(e)?;
            let replaced: Vec<pb::SipDispatchRuleInfo> = all
                .into_iter()
                .map(|d| if d.sip_dispatch_rule_id == r.sip_dispatch_rule_id { info.clone() } else { d })
                .collect();
            s::validate_rules(&replaced).map_err(e)?;
            io.store_sip_dispatch_rule(&info).await.map_err(e)?;
            Ok(encode(enc, &info))
        }
        "ListSIPDispatchRule" => {
            let r: pb::ListSipDispatchRuleRequest = decode(enc, body)?;
            let items = io()?.list_sip_dispatch_rules(&r).await.map_err(e)?;
            Ok(encode(enc, &pb::ListSipDispatchRuleResponse { items }))
        }
        "DeleteSIPDispatchRule" => {
            let r: pb::DeleteSipDispatchRuleRequest = decode(enc, body)?;
            let io = io()?;
            if r.sip_dispatch_rule_id.is_empty() {
                return Err(tw("invalid_argument", "dispatch rule ID is required"));
            }
            let info = io.load_sip_dispatch_rule(&r.sip_dispatch_rule_id).await.map_err(not_found_or)?;
            io.delete_sip_dispatch_rule(&info.sip_dispatch_rule_id).await.map_err(e)?;
            Ok(encode(enc, &info))
        }
        "CreateSIPParticipant" => {
            let r: pb::CreateSipParticipantRequest = decode(enc, body)?;
            if !r.sip_source_call_id.is_empty() {
                return Err(e(Error::new(Code::Unimplemented, "sip_source_call_id is not supported")));
            }
            let io = io()?;
            s::validate_create_participant(&r).map_err(invalid)?;
            let trunk = if r.sip_trunk_id.is_empty() {
                None
            } else {
                Some(io.load_sip_outbound_trunk(&r.sip_trunk_id).await.map_err(not_found_or)?)
            };
            let from_host = match (&trunk, &r.trunk) {
                (Some(t), _) if !t.from_host.is_empty() => t.from_host.clone(),
                (_, Some(t)) if !t.from_host.is_empty() => t.from_host.clone(),
                _ => String::new(),
            };
            let call_id = crabkit_io::guid("SCL_");
            let ireq = s::internal_create_request(&call_id, &from_host, &r, trunk.as_ref()).map_err(e)?;
            let timeout = caller_timeout(req).unwrap_or(if r.wait_until_answered {
                Duration::from_secs(80)
            } else {
                Duration::from_secs(30)
            });
            let mut opts = st.psrpc_opts();
            opts.timeout = timeout;
            let body = ireq.encode_to_vec();
            let raw = st
                .with_bus(move |_, bus| async move {
                    bus.request("SIPInternal", "CreateSIPParticipant", &[""], &body, &opts).await
                })
                .await
                .map_err(e)?;
            let resp = rpc::InternalCreateSipParticipantResponse::decode(raw).map_err(|x| tw("malformed", x.to_string()))?;
            Ok(encode(
                enc,
                &pb::SipParticipantInfo {
                    participant_id: resp.participant_id,
                    participant_identity: resp.participant_identity,
                    room_name: r.room_name,
                    sip_call_id: call_id,
                },
            ))
        }
        "TransferSIPParticipant" => {
            let mut r: pb::TransferSipParticipantRequest = decode(enc, body)?;
            if r.room_name.is_empty() {
                return Err(e(Error::new(Code::InvalidArgument, "Missing room name")));
            }
            if r.participant_identity.is_empty() {
                return Err(e(Error::new(Code::InvalidArgument, "Missing participant identity")));
            }
            let g = v.grants.video();
            if !(g.room_admin && g.room == r.room_name) {
                return Err(denied());
            }
            s::validate_transfer(&mut r).map_err(invalid)?;
            let room = r.room_name.clone();
            let mut peer: Option<String> = None;
            if st.redis.is_some() && !crate::cluster::is_forwarded(req) {
                match st.route_room(&room, false).await {
                    crate::cluster::Route::Local => {}
                    crate::cluster::Route::Remote(owner) => return Ok(crate::cluster::proxy_http(req, owner).await),
                    crate::cluster::Route::Peer(node) => peer = Some(node),
                    crate::cluster::Route::NotFound => return Err(tw("not_found", "participant does not exist")),
                    crate::cluster::Route::Unavailable => return Err(tw("unavailable", "room routing unavailable")),
                }
            }
            let identity = r.participant_identity.clone();
            let rm = room.clone();
            let p = if let Some(node) = &peer {
                // the room is on a livekit-server node (or a crabkit node over psrpc)
                let q = pb::RoomParticipantIdentity { room: rm, identity, ..Default::default() };
                let topic = crate::nodes::room_topic(st, &room, node);
                crate::nodes::call::<_, pb::ParticipantInfo>(st, "Room", "GetParticipant", topic, &q)
                    .await
                    .map_err(|_| tw("not_found", "participant does not exist"))?
            } else {
                st.exec(st.shard_for(&room), move |e, _| e.get_participant(&rm, &identity))
                    .await
                    .ok_or_else(|| tw("unavailable", "shard unavailable"))?
                    .map_err(|_| tw("not_found", "participant does not exist"))?
            };
            let Some(call_id) = p.attributes.get(s::ATTR_CALL_ID).cloned() else {
                return Err(e(Error::new(Code::InvalidArgument, "no SIP session associated with participant")));
            };
            let mut timeout = r.ringing_timeout.map_or(Duration::from_secs(30), |d| {
                Duration::new(d.seconds.max(0) as u64, d.nanos.max(0) as u32)
            });
            if let Some(t) = caller_timeout(req) {
                timeout = timeout.min(t);
            }
            let ireq = rpc::InternalTransferSipParticipantRequest {
                sip_call_id: call_id.clone(),
                transfer_to: r.transfer_to.clone(),
                play_dialtone: r.play_dialtone,
                dialtone: s::upgrade_dialtone(r.dialtone, r.play_dialtone),
                headers: r.headers.clone(),
                ringing_timeout: Some(prost_types_duration(timeout)),
                ..Default::default()
            };
            let mut opts = st.psrpc_opts();
            opts.timeout = timeout;
            let body = ireq.encode_to_vec();
            let raw = st
                .with_bus(move |_, bus| async move {
                    bus.request("SIPInternal", "TransferSIPParticipant", &[&call_id], &body, &opts).await
                })
                .await
                .map_err(e)?;
            let resp = rpc::InternalTransferSipParticipantResponse::decode(raw).map_err(|x| tw("malformed", x.to_string()))?;
            Ok(encode(
                enc,
                &pb::TransferSipParticipantResponse {
                    transfer_id: resp.transfer_id,
                    status: resp.status,
                    reason: resp.reason,
                    sip_status: resp.sip_status,
                },
            ))
        }
        _ => Err(tw("bad_route", format!("no handler for path \"{}\"", req.path))),
    }
}

fn prost_types_duration(d: Duration) -> crabkit_proto::prost_types::Duration {
    crabkit_proto::prost_types::Duration { seconds: d.as_secs() as i64, nanos: d.subsec_nanos() as i32 }
}
