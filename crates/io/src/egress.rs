//! Egress state (livekit-server `RedisStore` egress keys) and its IOInfo
//! handlers.

use std::time::Duration;

use crabkit_proto::{self as pb, Message};
use crabkit_psrpc::{Code, Error};

use crate::{Io, decode_err, redis_err};

pub const EGRESS_KEY: &str = "egress";
pub const ENDED_EGRESS_KEY: &str = "ended_egress";
pub const ROOM_EGRESS_PREFIX: &str = "egress:room:";

/// How long ended egress records are kept.
const RETENTION: Duration = Duration::from_secs(24 * 3600);
/// How often the sweeper runs.
pub const SWEEP_INTERVAL: Duration = Duration::from_secs(30 * 60);

pub fn not_found() -> Error {
    Error::new(Code::NotFound, "egress does not exist")
}

fn is_active(info: &pb::EgressInfo) -> bool {
    info.status < pb::EgressStatus::EgressComplete as i32
}

impl Io {
    pub async fn store_egress(&self, info: &pb::EgressInfo) -> Result<(), Error> {
        let data = info.encode_to_vec();
        self.redis.hset(EGRESS_KEY, &info.egress_id, &data).await.map_err(redis_err)?;
        self.redis.sadd(&format!("{ROOM_EGRESS_PREFIX}{}", info.room_name), &info.egress_id).await.map_err(redis_err)
    }

    pub async fn load_egress(&self, egress_id: &str) -> Result<pb::EgressInfo, Error> {
        match self.redis.hget(EGRESS_KEY, egress_id).await.map_err(redis_err)? {
            Some(b) => pb::EgressInfo::decode(b.as_slice()).map_err(decode_err),
            None => Err(not_found()),
        }
    }

    pub async fn list_egress(&self, room: &str, active: bool) -> Result<Vec<pb::EgressInfo>, Error> {
        let raw: Vec<Vec<u8>> = if room.is_empty() {
            self.redis.hgetall(EGRESS_KEY).await.map_err(redis_err)?.into_iter().map(|(_, v)| v).collect()
        } else {
            let ids = self.redis.smembers(&format!("{ROOM_EGRESS_PREFIX}{room}")).await.map_err(redis_err)?;
            let fields: Vec<&[u8]> = ids.iter().map(Vec::as_slice).collect();
            self.redis.hmget(EGRESS_KEY, &fields).await.map_err(redis_err)?.into_iter().flatten().collect()
        };
        let mut out = Vec::with_capacity(raw.len());
        for d in raw {
            let info = pb::EgressInfo::decode(d.as_slice()).map_err(decode_err)?;
            if !active || is_active(&info) {
                out.push(info);
            }
        }
        Ok(out)
    }

    pub async fn update_egress(&self, info: &pb::EgressInfo) -> Result<(), Error> {
        let data = info.encode_to_vec();
        self.redis.hset(EGRESS_KEY, &info.egress_id, &data).await.map_err(redis_err)?;
        if info.ended_at != 0 {
            let v = format!("{}|{}", info.room_name, info.ended_at);
            self.redis.hset(ENDED_EGRESS_KEY, &info.egress_id, v.as_bytes()).await.map_err(redis_err)?;
        }
        Ok(())
    }

    /// Delete egress records 24 h after they ended.
    pub async fn clean_ended_egress(&self) -> Result<(), Error> {
        let values = self.redis.hgetall(ENDED_EGRESS_KEY).await.map_err(redis_err)?;
        let expiry = crate::unix_nanos() - RETENTION.as_nanos() as i64;
        for (id, v) in values {
            let (Ok(id), Ok(v)) = (String::from_utf8(id), String::from_utf8(v)) else { continue };
            let Some((room, ended)) = v.rsplit_once('|') else {
                return Err(Error::new(Code::Internal, "invalid egressEnded value"));
            };
            let ended: i64 = ended.parse().map_err(decode_err)?;
            if ended < expiry {
                self.redis.srem(&format!("{ROOM_EGRESS_PREFIX}{room}"), &id).await.map_err(redis_err)?;
                self.redis.hdel(EGRESS_KEY, &id).await.map_err(redis_err)?;
                // last, so a partial failure is retried by the next sweep
                self.redis.hdel(ENDED_EGRESS_KEY, &id).await.map_err(redis_err)?;
            }
        }
        Ok(())
    }

    /// `egress_started` / `egress_updated` / `egress_ended` (with the
    /// request's own webhooks).
    pub fn egress_webhook(&self, event: &str, info: &pb::EgressInfo) {
        let extra = self.extra_webhooks(egress_webhooks(info));
        let ev = pb::WebhookEvent {
            event: event.to_owned(),
            id: crate::guid("EV_"),
            created_at: crate::unix_secs(),
            room: Some(pb::Room { sid: info.room_id.clone(), name: info.room_name.clone(), ..Default::default() }),
            egress_info: Some(info.clone()),
            ..Default::default()
        };
        if extra.is_empty() {
            self.webhooks.notify(ev);
        } else {
            self.webhooks.notify_with(ev, extra);
        }
    }

    // --- IOInfo ---

    pub async fn io_create_egress(&self, info: pb::EgressInfo) -> Result<(), Error> {
        // a known egress was already announced (no duplicate egress_started)
        if self.load_egress(&info.egress_id).await.is_ok() {
            return Ok(());
        }
        self.store_egress(&info).await?;
        self.egress_webhook("egress_started", &info);
        Ok(())
    }

    pub async fn io_update_egress(&self, info: pb::EgressInfo) -> Result<(), Error> {
        let res = self.update_egress(&info).await;
        use pb::EgressStatus as S;
        match S::try_from(info.status) {
            Ok(S::EgressActive | S::EgressEnding) => self.egress_webhook("egress_updated", &info),
            Ok(S::EgressComplete | S::EgressFailed | S::EgressAborted | S::EgressLimitReached) => {
                self.egress_webhook("egress_ended", &info)
            }
            _ => {}
        }
        res
    }

    pub async fn io_list_egress(&self, req: pb::ListEgressRequest) -> Result<pb::ListEgressResponse, Error> {
        if !req.egress_id.is_empty() {
            let info = self.load_egress(&req.egress_id).await?;
            return Ok(pb::ListEgressResponse { items: vec![info], ..Default::default() });
        }
        let items = self.list_egress(&req.room_name, req.active).await?;
        Ok(pb::ListEgressResponse { items, ..Default::default() })
    }
}

/// The request's own `webhooks` (LiveKit `GetEgressNotifyOptions`).
pub fn egress_webhooks(info: &pb::EgressInfo) -> &[pb::WebhookConfig] {
    use pb::egress_info::Request as R;
    match &info.request {
        Some(R::Egress(r)) => &r.webhooks,
        Some(R::Replay(r)) => &r.webhooks,
        Some(R::RoomComposite(r)) => &r.webhooks,
        Some(R::Web(r)) => &r.webhooks,
        Some(R::Participant(r)) => &r.webhooks,
        Some(R::TrackComposite(r)) => &r.webhooks,
        Some(R::Track(r)) => &r.webhooks,
        None => &[],
    }
}
