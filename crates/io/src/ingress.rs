//! Ingress state (livekit-server `RedisStore` ingress keys), validation and
//! its IOInfo handlers.
//!
//! LiveKit updates these keys under `WATCH`; a pipelined connection cannot
//! hold a `WATCH`, so the same optimistic lock is a Lua compare-and-set on
//! the value read before. Every key hashes to the `{ingress}` slot (`ingress`
//! itself has that slot), so the scripts also run on Redis Cluster.

use crabkit_proto::{self as pb, Message, rpc};
use crabkit_psrpc::{Code, Error};
use crabkit_redis::Value;

use crate::{Io, decode_err, redis_err};

pub const INGRESS_KEY: &str = "ingress";
pub const STREAM_KEY_KEY: &str = "{ingress}_stream_key";
pub const INGRESS_STATE_PREFIX: &str = "{ingress}_state:";
pub const ROOM_INGRESS_PREFIX: &str = "room_{ingress}:";
const MAX_RETRIES: usize = 5;

/// KEYS: ingress, stream-key hash, old room set, new room set.
/// ARGV: id, expected old info ("" = must not exist), new info, stream key,
/// old room, new room.
const STORE_SCRIPT: &str = r#"
local cur = redis.call('HGET', KEYS[1], ARGV[1])
if ARGV[2] == '' then
  if cur then return 0 end
elseif cur ~= ARGV[2] then
  return 0
end
redis.call('HSET', KEYS[1], ARGV[1], ARGV[3])
if ARGV[4] ~= '' then redis.call('HSET', KEYS[2], ARGV[4], ARGV[1]) end
if ARGV[5] ~= ARGV[6] then
  if ARGV[5] ~= '' then redis.call('SREM', KEYS[3], ARGV[1]) end
  if ARGV[6] ~= '' then redis.call('SADD', KEYS[4], ARGV[1]) end
end
return 1
"#;

/// KEYS: state key. ARGV: whether a state existed ("1"/"0"), expected old
/// state, new state. (An empty `IngressState` encodes to zero bytes.)
const STATE_SCRIPT: &str = r#"
local cur = redis.call('GET', KEYS[1])
if ARGV[1] == '0' then
  if cur then return 0 end
elseif cur ~= ARGV[2] then
  return 0
end
redis.call('SET', KEYS[1], ARGV[3])
return 1
"#;

/// KEYS: room set, stream-key hash, ingress, state. ARGV: id, stream key.
const DELETE_SCRIPT: &str = r#"
redis.call('SREM', KEYS[1], ARGV[1])
if ARGV[2] ~= '' then redis.call('HDEL', KEYS[2], ARGV[2]) end
redis.call('HDEL', KEYS[3], ARGV[1])
redis.call('DEL', KEYS[4])
return 1
"#;

pub fn not_found() -> Error {
    Error::new(Code::NotFound, "ingress does not exist")
}

pub fn out_of_date() -> Error {
    Error::new(Code::FailedPrecondition, "trying to ovewrite an ingress with an older version")
}

pub fn invalid(s: &str) -> Error {
    Error::new(Code::InvalidArgument, format!("invalid ingress: {s}"))
}

fn invalid_video(s: &str) -> Error {
    Error::new(Code::InvalidArgument, format!("invalid video parameters: {s}"))
}

fn invalid_audio(s: &str) -> Error {
    Error::new(Code::InvalidArgument, format!("invalid audio parameters: {s}"))
}

fn invalid_bypass(s: &str) -> Error {
    Error::new(Code::InvalidArgument, format!("invalid transcoding bypass configuration: {s}"))
}

impl Io {
    async fn raw_ingress(&self, id: &str) -> Result<Option<Vec<u8>>, Error> {
        self.redis.hget(INGRESS_KEY, id).await.map_err(redis_err)
    }

    async fn load_ingress_state(&self, id: &str) -> Result<Option<(Vec<u8>, pb::IngressState)>, Error> {
        match self.redis.get(&format!("{INGRESS_STATE_PREFIX}{id}")).await.map_err(redis_err)? {
            Some(b) => {
                let st = pb::IngressState::decode(b.as_slice()).map_err(decode_err)?;
                Ok(Some((b, st)))
            }
            None => Ok(None),
        }
    }

    /// Info with its state (state `None` when none is stored).
    pub async fn load_ingress(&self, id: &str) -> Result<pb::IngressInfo, Error> {
        let raw = self.raw_ingress(id).await?.ok_or_else(not_found)?;
        let mut info = pb::IngressInfo::decode(raw.as_slice()).map_err(decode_err)?;
        info.state = self.load_ingress_state(id).await?.map(|(_, s)| s);
        Ok(info)
    }

    pub async fn load_ingress_from_stream_key(&self, key: &str) -> Result<pb::IngressInfo, Error> {
        match self.redis.hget(STREAM_KEY_KEY, key).await.map_err(redis_err)? {
            Some(id) => self.load_ingress(&String::from_utf8_lossy(&id)).await,
            None => Err(not_found()),
        }
    }

    pub async fn list_ingress(&self, room: &str) -> Result<Vec<pb::IngressInfo>, Error> {
        let raw: Vec<Vec<u8>> = if room.is_empty() {
            self.redis.hgetall(INGRESS_KEY).await.map_err(redis_err)?.into_iter().map(|(_, v)| v).collect()
        } else {
            let ids = self.redis.smembers(&format!("{ROOM_INGRESS_PREFIX}{room}")).await.map_err(redis_err)?;
            let fields: Vec<&[u8]> = ids.iter().map(Vec::as_slice).collect();
            self.redis.hmget(INGRESS_KEY, &fields).await.map_err(redis_err)?.into_iter().flatten().collect()
        };
        let mut out = Vec::with_capacity(raw.len());
        for d in raw {
            let mut info = pb::IngressInfo::decode(d.as_slice()).map_err(decode_err)?;
            info.state = self.load_ingress_state(&info.ingress_id).await?.map(|(_, s)| s);
            out.push(info);
        }
        Ok(out)
    }

    /// Write the info (never its state). With `must_exist`, fail instead of
    /// recreating an ingress deleted since it was loaded.
    async fn store_ingress_info(&self, info: &pb::IngressInfo, must_exist: bool) -> Result<(), Error> {
        if info.ingress_id.is_empty() {
            return Err(Error::new(Code::Unknown, "Missing IngressId"));
        }
        if info.stream_key.is_empty() && info.input_type != pb::IngressInput::UrlInput as i32 {
            return Err(Error::new(Code::Unknown, "Missing StreamKey"));
        }
        let mut copy = info.clone();
        copy.state = None;
        let data = copy.encode_to_vec();
        for _ in 0..MAX_RETRIES {
            let old = self.raw_ingress(&info.ingress_id).await?;
            let old_room = match &old {
                Some(b) => pb::IngressInfo::decode(b.as_slice()).map_err(decode_err)?.room_name,
                None if must_exist => return Err(not_found()),
                None => String::new(),
            };
            let old_set = format!("{ROOM_INGRESS_PREFIX}{old_room}");
            let new_set = format!("{ROOM_INGRESS_PREFIX}{}", info.room_name);
            let keys: [&[u8]; 4] = [INGRESS_KEY.as_bytes(), STREAM_KEY_KEY.as_bytes(), old_set.as_bytes(), new_set.as_bytes()];
            let args: [&[u8]; 6] = [
                info.ingress_id.as_bytes(),
                old.as_deref().unwrap_or_default(),
                &data,
                info.stream_key.as_bytes(),
                old_room.as_bytes(),
                info.room_name.as_bytes(),
            ];
            match self.redis.eval(STORE_SCRIPT, &keys, &args).await.map_err(redis_err)? {
                Value::Int(1) => return Ok(()),
                _ => continue, // lost the optimistic lock
            }
        }
        Err(Error::new(Code::Unavailable, format!("could not store ingress {} after {MAX_RETRIES} attempts", info.ingress_id)))
    }

    async fn store_ingress_state(&self, id: &str, state: Option<&pb::IngressState>) -> Result<(), Error> {
        if id.is_empty() {
            return Err(Error::new(Code::Unknown, "Missing IngressId"));
        }
        let state = state.cloned().unwrap_or_default();
        let data = state.encode_to_vec();
        let key = format!("{INGRESS_STATE_PREFIX}{id}");
        for _ in 0..MAX_RETRIES {
            let old = self.load_ingress_state(id).await?;
            let (existed, old_raw, old_started, old_updated): (&[u8], &[u8], i64, i64) = match &old {
                Some((raw, s)) => (b"1", raw.as_slice(), s.started_at, s.updated_at),
                None => (b"0", &[][..], 0, 0),
            };
            if state.started_at < old_started {
                // never overwrite a more recent session
                return Err(out_of_date());
            }
            if state.started_at == old_started && state.updated_at < old_updated {
                // reordered RPCs from the same ingress server
                return Ok(());
            }
            match self.redis.eval(STATE_SCRIPT, &[key.as_bytes()], &[existed, old_raw, &data]).await.map_err(redis_err)? {
                Value::Int(1) => return Ok(()),
                _ => continue,
            }
        }
        Err(Error::new(Code::Unavailable, format!("could not store ingress state {id} after {MAX_RETRIES} attempts")))
    }

    pub async fn store_ingress(&self, info: &pb::IngressInfo) -> Result<(), Error> {
        self.store_ingress_info(info, false).await?;
        self.store_ingress_state(&info.ingress_id, None).await
    }

    pub async fn update_ingress(&self, info: &pb::IngressInfo) -> Result<(), Error> {
        self.store_ingress_info(info, true).await
    }

    pub async fn update_ingress_state(&self, id: &str, state: Option<&pb::IngressState>) -> Result<(), Error> {
        self.store_ingress_state(id, state).await
    }

    pub async fn delete_ingress(&self, info: &pb::IngressInfo) -> Result<(), Error> {
        let set = format!("{ROOM_INGRESS_PREFIX}{}", info.room_name);
        let state = format!("{INGRESS_STATE_PREFIX}{}", info.ingress_id);
        let keys: [&[u8]; 4] = [set.as_bytes(), STREAM_KEY_KEY.as_bytes(), INGRESS_KEY.as_bytes(), state.as_bytes()];
        self.redis
            .eval(DELETE_SCRIPT, &keys, &[info.ingress_id.as_bytes(), info.stream_key.as_bytes()])
            .await
            .map_err(redis_err)?;
        Ok(())
    }

    fn ingress_webhook(&self, event: &str, info: &pb::IngressInfo) {
        let info = info.clone();
        self.webhook(event, "", &info.room_name.clone(), move |e| e.ingress_info = Some(info));
    }

    // --- IOInfo ---

    pub async fn io_create_ingress(&self, info: pb::IngressInfo) -> Result<rpc::CreateIngressResponse, Error> {
        self.store_ingress(&info).await?;
        Ok(rpc::CreateIngressResponse { info: Some(info) })
    }

    pub async fn io_get_ingress_info(&self, req: rpc::GetIngressInfoRequest) -> Result<rpc::GetIngressInfoResponse, Error> {
        let info = if !req.ingress_id.is_empty() {
            self.load_ingress(&req.ingress_id).await?
        } else if !req.stream_key.is_empty() {
            self.load_ingress_from_stream_key(&req.stream_key).await?
        } else {
            return Err(Error::new(Code::Unknown, "request needs to specify either IngressId or StreamKey"));
        };
        Ok(rpc::GetIngressInfoResponse { info: Some(info), ..Default::default() })
    }

    pub async fn io_update_ingress_state(&self, req: rpc::UpdateIngressStateRequest) -> Result<(), Error> {
        let mut info = self.load_ingress(&req.ingress_id).await?;
        let old = info.state.take().unwrap_or_default();
        self.update_ingress_state(&req.ingress_id, req.state.as_ref()).await?;
        let new = req.state.unwrap_or_default();
        let status = new.status;
        info.state = Some(new);
        use pb::ingress_state::Status as S;
        if old.status != status {
            match S::try_from(status) {
                Ok(S::EndpointError | S::EndpointInactive | S::EndpointComplete) => {
                    self.ingress_webhook("ingress_ended", &info);
                    tracing::info!(ingress = %req.ingress_id, "ingress ended");
                }
                Ok(S::EndpointPublishing) => {
                    self.ingress_webhook("ingress_started", &info);
                    tracing::info!(ingress = %req.ingress_id, "ingress started");
                }
                _ => {}
            }
        }
        Ok(())
    }
}

/// `ingress.Validate`: also requires a room.
pub fn validate(info: &pb::IngressInfo) -> Result<(), Error> {
    if info.room_name.is_empty() {
        return Err(invalid("no room name"));
    }
    validate_for_serialization(info)
}

/// `ingress.ValidateForSerialization`.
pub fn validate_for_serialization(info: &pb::IngressInfo) -> Result<(), Error> {
    use pb::IngressInput as I;
    let input = I::try_from(info.input_type).ok();
    match input {
        Some(I::RtmpInput | I::WhipInput) => {
            if info.stream_key.is_empty() {
                return Err(invalid("no stream key"));
            }
        }
        Some(I::UrlInput) => {
            if info.url.is_empty() {
                return Err(invalid("no source URL"));
            }
            if info.enabled == Some(false) {
                return Err(invalid("disabled non reusable ingress"));
            }
        }
        None => return Err(invalid("unsupported input type")),
    }
    if info.participant_identity.is_empty() {
        return Err(invalid("no participant identity"));
    }
    let whip = input == Some(I::WhipInput);
    let video_enc = info.video.as_ref().is_some_and(|v| v.encoding_options.is_some());
    let audio_enc = info.audio.as_ref().is_some_and(|a| a.encoding_options.is_some());
    #[allow(deprecated)]
    if info.bypass_transcoding {
        if !whip {
            return Err(invalid_bypass("bypassing transcoding impossible with selected input type"));
        }
        if video_enc {
            return Err(invalid_bypass("video encoding options must be empty if transcoding bypass is selected"));
        }
        if audio_enc {
            return Err(invalid_bypass("audio encoding options must be empty if transcoding bypass is selected"));
        }
    }
    let enable = if whip {
        info.enable_transcoding.unwrap_or(false)
    } else {
        if info.enable_transcoding == Some(false) {
            return Err(invalid_bypass("bypassing transcoding impossible with selected input type"));
        }
        true
    };
    if !enable {
        if video_enc {
            return Err(invalid_bypass("video encoding options must be empty if transcoding is disabled"));
        }
        if audio_enc {
            return Err(invalid_bypass("audio encoding options must be empty if transcoding is disabled"));
        }
    }
    if let Some(v) = &info.video {
        validate_video(v)?;
    }
    if let Some(a) = &info.audio {
        validate_audio(a)?;
    }
    Ok(())
}

fn validate_video(o: &pb::IngressVideoOptions) -> Result<(), Error> {
    use pb::TrackSource as T;
    if !matches!(T::try_from(o.source), Ok(T::Unknown | T::Camera | T::ScreenShare)) {
        return Err(invalid_video("invalid track source"));
    }
    use pb::ingress_video_options::EncodingOptions as E;
    match &o.encoding_options {
        None => Ok(()),
        Some(E::Preset(p)) => {
            if pb::IngressVideoEncodingPreset::try_from(*p).is_err() {
                return Err(invalid_video("invalid preset"));
            }
            Ok(())
        }
        Some(E::Options(opts)) => {
            if opts.frame_rate < 0.0 {
                return Err(invalid_video("invalid framerate"));
            }
            use pb::VideoCodec as C;
            if !matches!(C::try_from(opts.video_codec), Ok(C::DefaultVc | C::H264Baseline | C::Vp8)) {
                return Err(invalid_video("video codec unsupported"));
            }
            let mut by_quality: rustc_hash::FxHashMap<i32, &pb::VideoLayer> = Default::default();
            for l in &opts.layers {
                if l.height == 0 || l.width == 0 {
                    return Err(invalid_video("invalid output media dimensions"));
                }
                if l.width % 2 == 1 {
                    return Err(invalid("layer width must be even"));
                }
                if l.height % 2 == 1 {
                    return Err(invalid("layer height must be even"));
                }
                if by_quality.insert(l.quality, l).is_some() {
                    return Err(invalid_video("more than one layer with the same quality level"));
                }
            }
            let (mut w, mut h) = (0, 0);
            for q in [pb::VideoQuality::Low, pb::VideoQuality::Medium, pb::VideoQuality::High] {
                let Some(l) = by_quality.get(&(q as i32)) else { continue };
                if l.height < h {
                    return Err(invalid_video("video layers do not have increasing height with increasing quality"));
                }
                if l.width < w {
                    return Err(invalid_video("video layers do not have increasing width with increasing quality"));
                }
                (w, h) = (l.width, l.height);
            }
            Ok(())
        }
    }
}

fn validate_audio(o: &pb::IngressAudioOptions) -> Result<(), Error> {
    use pb::TrackSource as T;
    if !matches!(T::try_from(o.source), Ok(T::Unknown | T::Microphone | T::ScreenShareAudio)) {
        return Err(invalid_audio("invalid track source"));
    }
    use pb::ingress_audio_options::EncodingOptions as E;
    match &o.encoding_options {
        None => Ok(()),
        Some(E::Preset(p)) => {
            if pb::IngressAudioEncodingPreset::try_from(*p).is_err() {
                return Err(invalid_audio("invalid preset"));
            }
            Ok(())
        }
        Some(E::Options(opts)) => {
            use pb::AudioCodec as C;
            if !matches!(C::try_from(opts.audio_codec), Ok(C::DefaultAc | C::Opus)) {
                return Err(invalid_audio("audio codec unsupported"));
            }
            if opts.channels > 2 {
                return Err(invalid_audio("invalid audio channel count"));
            }
            Ok(())
        }
    }
}
