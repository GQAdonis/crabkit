//! Claim grants carried inside a LiveKit access token.
//!
#![allow(deprecated)] // proto `recorder`/`agent` permission flags are deprecated but still on the wire
//! Field names and defaulting rules mirror `github.com/livekit/protocol/auth`
//! exactly; tokens minted by any LiveKit server SDK verify here unchanged.

use crabkit_proto::{ParticipantPermission, TrackSource, participant_info};
use serde::{Deserialize, Serialize};

/// Everything a token grants to its bearer.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ClaimGrants {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub identity: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub kind: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub kind_details: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub video: Option<VideoGrant>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sip: Option<SipGrant>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<AgentGrant>,
    /// `RoomConfiguration` in protojson form. Kept raw: it is only decoded when a
    /// room is auto-created from a join, which keeps protojson out of the hot path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub room_config: Option<sonic_rs::OwnedLazyValue>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub room_preset: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub sha256: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub metadata: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attributes: Option<std::collections::HashMap<String, String>>,
}

impl ClaimGrants {
    /// Participant kind (`STANDARD` when absent or unknown).
    pub fn participant_kind(&self) -> participant_info::Kind {
        participant_info::Kind::from_str_name(&self.kind.to_ascii_uppercase())
            .unwrap_or(participant_info::Kind::Standard)
    }

    pub fn kind_details(&self) -> Vec<participant_info::KindDetail> {
        self.kind_details
            .iter()
            .filter_map(|d| participant_info::KindDetail::from_str_name(&d.to_ascii_uppercase()))
            .collect()
    }

    pub fn video(&self) -> &VideoGrant {
        static EMPTY: VideoGrant = VideoGrant::EMPTY;
        self.video.as_ref().unwrap_or(&EMPTY)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct VideoGrant {
    #[serde(skip_serializing_if = "is_false")]
    pub room_create: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub room_list: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub room_record: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub room_admin: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub room_join: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub room: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub can_publish: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub can_subscribe: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub can_publish_data: Option<bool>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub can_publish_sources: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub can_update_own_metadata: Option<bool>,
    #[serde(skip_serializing_if = "is_false")]
    pub ingress_admin: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub hidden: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub recorder: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub agent: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub can_subscribe_metrics: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub can_manage_agent_session: Option<bool>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub destination_room: String,
}

#[inline]
fn is_false(b: &bool) -> bool {
    !*b
}

impl VideoGrant {
    pub const EMPTY: VideoGrant = VideoGrant {
        room_create: false,
        room_list: false,
        room_record: false,
        room_admin: false,
        room_join: false,
        room: String::new(),
        can_publish: None,
        can_subscribe: None,
        can_publish_data: None,
        can_publish_sources: Vec::new(),
        can_update_own_metadata: None,
        ingress_admin: false,
        hidden: false,
        recorder: false,
        agent: false,
        can_subscribe_metrics: None,
        can_manage_agent_session: None,
        destination_room: String::new(),
    };

    /// Unset defaults to granted.
    pub fn can_publish(&self) -> bool {
        self.can_publish.unwrap_or(true)
    }

    pub fn can_publish_source(&self, source: TrackSource) -> bool {
        if !self.can_publish() {
            return false;
        }
        if self.can_publish_sources.is_empty() {
            return true;
        }
        let want = source_to_str(source);
        self.can_publish_sources.iter().any(|s| s == want)
    }

    pub fn can_publish_sources(&self) -> Vec<TrackSource> {
        self.can_publish_sources.iter().map(|s| source_from_str(s)).collect()
    }

    /// Unset defaults to the effective `can_publish`.
    pub fn can_publish_data(&self) -> bool {
        self.can_publish_data.unwrap_or_else(|| self.can_publish())
    }

    pub fn can_subscribe(&self) -> bool {
        self.can_subscribe.unwrap_or(true)
    }

    pub fn can_update_own_metadata(&self) -> bool {
        self.can_update_own_metadata.unwrap_or(false)
    }

    pub fn can_subscribe_metrics(&self) -> bool {
        self.can_subscribe_metrics.unwrap_or(false)
    }

    pub fn can_manage_agent_session(&self) -> bool {
        self.can_manage_agent_session.unwrap_or(false)
    }

    /// The participant permission implied by this grant.
    pub fn to_permission(&self) -> ParticipantPermission {
        ParticipantPermission {
            can_subscribe: self.can_subscribe(),
            can_publish: self.can_publish(),
            can_publish_data: self.can_publish_data(),
            can_publish_sources: self
                .can_publish_sources()
                .into_iter()
                .map(|s| s as i32)
                .collect(),
            hidden: self.hidden,
            recorder: self.recorder,
            can_update_metadata: self.can_update_own_metadata(),
            agent: self.agent,
            can_subscribe_metrics: self.can_subscribe_metrics(),
            can_manage_agent_session: self.can_manage_agent_session(),
        }
    }

    /// Mirror of Go's `UpdateFromPermission`.
    pub fn update_from_permission(&mut self, p: &ParticipantPermission) {
        self.can_publish = Some(p.can_publish);
        self.can_publish_data = Some(p.can_publish_data);
        self.can_subscribe = Some(p.can_subscribe);
        self.can_update_own_metadata = Some(p.can_update_metadata);
        self.can_subscribe_metrics = Some(p.can_subscribe_metrics);
        self.can_manage_agent_session = Some(p.can_manage_agent_session);
        self.hidden = p.hidden;
        self.recorder = p.recorder;
        self.agent = p.agent;
        self.can_publish_sources = p
            .can_publish_sources
            .iter()
            .filter_map(|&s| TrackSource::try_from(s).ok())
            .map(|s| source_to_str(s).to_owned())
            .collect();
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct SipGrant {
    #[serde(skip_serializing_if = "is_false")]
    pub admin: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub call: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentGrant {
    #[serde(skip_serializing_if = "is_false")]
    pub admin: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub simulation_admin: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub dispatch_admin: bool,
}

/// Lower-cased proto enum name, as LiveKit stores sources in tokens.
pub fn source_to_str(source: TrackSource) -> &'static str {
    match source {
        TrackSource::Unknown => "unknown",
        TrackSource::Camera => "camera",
        TrackSource::Microphone => "microphone",
        TrackSource::ScreenShare => "screen_share",
        TrackSource::ScreenShareAudio => "screen_share_audio",
    }
}

pub fn source_from_str(s: &str) -> TrackSource {
    TrackSource::from_str_name(&s.to_ascii_uppercase()).unwrap_or(TrackSource::Unknown)
}
