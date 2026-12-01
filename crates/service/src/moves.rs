//! `MoveParticipant` / `ForwardParticipant` on the source room's node (see
//! `crabkit_rtc::forward` for the engine side).
//!
//! The destination room is placed on this node when nobody owns it yet.
//! - Move: both rooms on one shard → in place (connection kept); otherwise
//!   the participant is told about the destination and reconnects there,
//!   which also works when the destination is on another node, crabkit or
//!   livekit-server.
//! - Forward: a destination on this node (any shard) is fed over the
//!   fan-out relay; one on another crabkit node over a forward link
//!   (`crate::links`).

use std::rc::Rc;

use crabkit_proto::{self as pb};
use crabkit_psrpc::{Code, Error};

use crate::ctx::ShardState;

pub(crate) fn api_err(e: crabkit_rtc::ApiError) -> Error {
    match e {
        crabkit_rtc::ApiError::NotFound(m) => Error::new(Code::NotFound, m),
        crabkit_rtc::ApiError::InvalidArgument(m) => Error::new(Code::InvalidArgument, m),
        crabkit_rtc::ApiError::FailedPrecondition(m) => Error::new(Code::FailedPrecondition, m),
    }
}

fn shard_gone() -> Error {
    Error::new(Code::Unavailable, "shard unavailable")
}

/// The request checks livekit-server's RoomService makes before the RPC.
pub fn validate(room: &str, dest: &str) -> Result<(), Error> {
    if room == dest {
        return Err(Error::new(Code::InvalidArgument, "destination room cannot be the same as source room"));
    }
    if dest.is_empty() {
        return Err(Error::new(Code::InvalidArgument, "destination room is required"));
    }
    Ok(())
}

pub async fn move_participant(st: &Rc<ShardState>, req: pb::MoveParticipantRequest) -> Result<pb::MoveParticipantResponse, Error> {
    validate(&req.room, &req.destination_room)?;
    let (room, identity, dest) = (req.room, req.identity, req.destination_room);
    let src = st.shard_for(&room);
    // the participant's claims, now for the destination room
    let (r, i) = (room.clone(), identity.clone());
    let mut grants = st
        .exec(src, move |e, _| e.participant_claims(&r, &i))
        .await
        .ok_or_else(shard_gone)?
        .ok_or_else(|| Error::new(Code::NotFound, "participant not found"))?;
    if let Some(v) = grants.video.as_mut() {
        v.room = dest.clone();
    }
    let token = crate::rtc::mint_token(st, grants).ok_or_else(|| Error::new(Code::Internal, "no API key to sign with"))?;

    let snapshot = match st.room_owner_or_claim(&dest).await {
        None if st.shard_for(&dest) == src => {
            tracing::info!(%room, %identity, %dest, "moving participant in place");
            let (r, i, d) = (room.clone(), identity.clone(), dest.clone());
            st.exec(src, move |e, now| e.move_participant(&r, &i, &d, token, now)).await.ok_or_else(shard_gone)?.map_err(api_err)?;
            return Ok(pb::MoveParticipantResponse {});
        }
        None => {
            let d = dest.clone();
            st.exec(st.shard_for(&dest), move |e, now| e.move_snapshot(&d, now)).await.ok_or_else(shard_gone)?.map_err(api_err)?
        }
        Some(node) => {
            // another node (crabkit or livekit-server): its node services
            let create = pb::CreateRoomRequest { name: dest.clone(), ..Default::default() };
            let room = crate::nodes::call::<_, pb::Room>(st, "RoomManager", "CreateRoom", node.clone(), &create).await?;
            let list = pb::ListParticipantsRequest { room: dest.clone() };
            let topic = crate::nodes::room_topic(st, &dest, &node);
            let participants = crate::nodes::call::<_, pb::ListParticipantsResponse>(st, "Room", "ListParticipants", topic, &list)
                .await
                .map(|r| r.participants)
                .unwrap_or_default();
            crabkit_rtc::MoveSnapshot { room, participants }
        }
    };
    tracing::info!(%room, %identity, %dest, "moving participant by reconnect");
    let moved = pb::RoomMovedResponse {
        room: Some(snapshot.room),
        token,
        participant: None,
        other_participants: snapshot.participants,
    };
    st.exec(src, move |e, now| e.migrate_participant(&room, &identity, moved, now)).await.ok_or_else(shard_gone)?.map_err(api_err)?;
    Ok(pb::MoveParticipantResponse {})
}

async fn links_forward(st: &Rc<ShardState>, node: &str, req: pb::ForwardParticipantRequest) -> Result<(), Error> {
    crate::links::forward_to_node(st, node, req.room, req.identity, req.destination_room).await
}

pub async fn forward_participant(
    st: &Rc<ShardState>,
    req: pb::ForwardParticipantRequest,
) -> Result<pb::ForwardParticipantResponse, Error> {
    validate(&req.room, &req.destination_room)?;
    if let Some(node) = st.room_owner_or_claim(&req.destination_room).await {
        // another crabkit node: a forward link carries the media there
        links_forward(st, &node, req).await?;
        return Ok(pb::ForwardParticipantResponse {});
    }
    let dest_home = st.shard_for(&req.destination_room).index() as u16;
    tracing::info!(room = %req.room, identity = %req.identity, dest = %req.destination_room, dest_home, "forwarding participant");
    let (room, identity, dest) = (req.room, req.identity, req.destination_room);
    st.exec(st.shard_for(&room), move |e, now| e.forward_participant(&room, &identity, &dest, dest_home, now))
        .await
        .ok_or_else(shard_gone)?
        .map_err(api_err)?;
    Ok(pb::ForwardParticipantResponse {})
}
