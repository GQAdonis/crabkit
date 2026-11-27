//! Agent dispatch, room side: which agents a room wants and when to ask for
//! them. The service layer matches requests with registered workers
//! ([`ServiceEvent::LaunchAgents`]) and reports the started jobs back
//! ([`Engine::record_agent_jobs`]).

use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crabkit_proto as pb;

use crate::api::ApiError;
use crate::engine::{Engine, ServiceEvent};
use crate::state::Pid;

/// Why a job is being terminated (`rpc.JobTerminateReason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminateReason {
    Requested,
    AgentLeftRoom,
}

/// A request for agent jobs of one dispatch.
#[derive(Debug, Clone)]
pub struct LaunchRequest {
    /// shard owning the room (where the jobs are recorded)
    pub room: pb::Room,
    pub dispatch: pb::AgentDispatch,
    pub job_type: pb::JobType,
    pub participant: Option<pb::ParticipantInfo>,
}

fn unix_nanos() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos() as i64)
}

impl Engine {
    /// Dispatches for a new room: its configured agents, else (LiveKit's
    /// backward compatibility) one dispatch for unnamed agents.
    pub(crate) fn init_room_dispatches(&mut self, room: &str, agents: &[pb::RoomAgentDispatch]) {
        let default = [pb::RoomAgentDispatch::default()];
        let agents = if agents.is_empty() { &default[..] } else { agents };
        let Some(r) = self.rooms.get_mut(room) else { return };
        for a in agents {
            r.agent_dispatches.push(pb::AgentDispatch {
                id: crate::ids::new_id("AD_"),
                agent_name: a.agent_name.clone(),
                room: room.to_owned(),
                metadata: a.metadata.clone(),
                state: Some(pb::AgentDispatchState { created_at: unix_nanos(), ..Default::default() }),
                restart_policy: a.restart_policy,
                deployment: a.deployment.clone(),
                attributes: a.attributes.clone(),
                thread_id: a.thread_id.clone(),
            });
        }
        let ids: Vec<String> = r.agent_dispatches.iter().map(|d| d.id.clone()).collect();
        self.launch_agents(room, &ids, pb::JobType::JtRoom, None);
    }

    /// Ask for jobs of `dispatch_ids` (all when empty is not allowed: pass ids).
    fn launch_agents(&mut self, room: &str, dispatch_ids: &[String], job_type: pb::JobType, target: Option<Pid>) {
        let Some(r) = self.rooms.get(room) else { return };
        let participant = match target {
            Some(pid) => match self.parts.get(&pid) {
                Some(p) if !p.dependent => Some(self.participant_info(pid)),
                _ => return,
            },
            None => None,
        };
        let reqs: Vec<LaunchRequest> = r
            .agent_dispatches
            .iter()
            .filter(|d| dispatch_ids.contains(&d.id))
            .map(|d| LaunchRequest {
                room: r.info.clone(),
                dispatch: pb::AgentDispatch { state: None, ..d.clone() },
                job_type,
                participant: participant.clone(),
            })
            .collect();
        if !reqs.is_empty() {
            self.events.push(ServiceEvent::LaunchAgents(reqs));
        }
    }

    fn all_dispatch_ids(&self, room: &str) -> Vec<String> {
        self.rooms.get(room).map(|r| r.agent_dispatches.iter().map(|d| d.id.clone()).collect()).unwrap_or_default()
    }

    /// A (non-agent) participant joined: participant-scoped agents.
    pub(crate) fn agents_on_join(&mut self, pid: Pid) {
        let Some(room) = self.parts.get(&pid).map(|p| p.room.clone()) else { return };
        let ids = self.all_dispatch_ids(&room);
        self.launch_agents(&room, &ids, pb::JobType::JtParticipant, Some(pid));
    }

    /// First publication of an identity in this room: publisher agents.
    pub(crate) fn agents_on_first_publish(&mut self, pid: Pid) {
        let Some((room, identity)) = self.parts.get(&pid).map(|p| (p.room.clone(), p.identity.clone())) else {
            return;
        };
        let Some(r) = self.rooms.get_mut(&room) else { return };
        if !r.has_published.insert(identity) {
            return;
        }
        let ids = self.all_dispatch_ids(&room);
        self.launch_agents(&room, &ids, pb::JobType::JtPublisher, Some(pid));
    }

    /// An agent participant left: its job ends as failed.
    pub(crate) fn agents_on_leave(&mut self, room: &str, identity: &str) {
        let Some(r) = self.rooms.get_mut(room) else { return };
        if let Some(job) = r.agent_jobs.remove(identity) {
            self.events.push(ServiceEvent::TerminateJobs(vec![(job, TerminateReason::AgentLeftRoom)]));
        }
    }

    /// Jobs the service started for `dispatch_id`.
    pub fn record_agent_jobs(&mut self, room: &str, dispatch_id: &str, jobs: Vec<pb::Job>) {
        let Some(r) = self.rooms.get_mut(room) else { return };
        for job in jobs {
            if let Some(identity) = job.state.as_ref().map(|s| s.participant_identity.clone()).filter(|i| !i.is_empty()) {
                r.agent_jobs.insert(identity, job.id.clone());
            }
            if let Some(d) = r.agent_dispatches.iter_mut().find(|d| d.id == dispatch_id) {
                d.state.get_or_insert_with(Default::default).jobs.push(job);
            }
        }
    }

    // --------------------------------------------------------------- API

    /// `AgentDispatchService.CreateDispatch`.
    pub fn create_dispatch(&mut self, req: &pb::CreateAgentDispatchRequest, now: Instant) -> Result<pb::AgentDispatch, ApiError> {
        self.create_dispatch_with_id(req, crate::ids::new_id("AD_"), now)
    }

    /// [`create_dispatch`](Self::create_dispatch) with the caller's id
    /// (`AgentDispatchInternal.CreateDispatch` from another node).
    pub fn create_dispatch_with_id(
        &mut self,
        req: &pb::CreateAgentDispatchRequest,
        id: String,
        now: Instant,
    ) -> Result<pb::AgentDispatch, ApiError> {
        if !self.rooms.contains_key(&req.room) {
            if !self.cfg.room.auto_create {
                return Err(ApiError::NotFound("room not found"));
            }
            self.get_or_create_room(&pb::CreateRoomRequest { name: req.room.clone(), ..Default::default() }, now);
        }
        let d = pb::AgentDispatch {
            id,
            agent_name: req.agent_name.clone(),
            room: req.room.clone(),
            metadata: req.metadata.clone(),
            state: Some(pb::AgentDispatchState { created_at: unix_nanos(), ..Default::default() }),
            restart_policy: req.restart_policy,
            deployment: req.deployment.clone(),
            attributes: req.attributes.clone(),
            thread_id: req.thread_id.clone(),
        };
        let Some(r) = self.rooms.get_mut(&req.room) else { return Err(ApiError::NotFound("room not found")) };
        r.agent_dispatches.push(d.clone());
        let pids = r.participants.clone();
        let ids = [d.id.clone()];
        self.launch_agents(&req.room, &ids, pb::JobType::JtRoom, None);
        for pid in pids {
            let published = self.parts.get(&pid).is_some_and(|p| p.is_publisher);
            if published {
                self.launch_agents(&req.room, &ids, pb::JobType::JtPublisher, Some(pid));
            }
            self.launch_agents(&req.room, &ids, pb::JobType::JtParticipant, Some(pid));
        }
        self.process(now);
        Ok(d)
    }

    /// `AgentDispatchService.DeleteDispatch`: its jobs are terminated.
    pub fn delete_dispatch(&mut self, room: &str, id: &str, now: Instant) -> Result<pb::AgentDispatch, ApiError> {
        let r = self.rooms.get_mut(room).ok_or(ApiError::NotFound("room not found"))?;
        let i = r.agent_dispatches.iter().position(|d| d.id == id).ok_or(ApiError::NotFound("dispatch ID not found"))?;
        let mut d = r.agent_dispatches.remove(i);
        let jobs: Vec<String> = d.state.as_ref().map(|s| s.jobs.iter().map(|j| j.id.clone()).collect()).unwrap_or_default();
        r.agent_jobs.retain(|_, job| !jobs.contains(job));
        if let Some(s) = d.state.as_mut() {
            s.deleted_at = unix_nanos();
        }
        if !jobs.is_empty() {
            self.events.push(ServiceEvent::TerminateJobs(jobs.into_iter().map(|j| (j, TerminateReason::Requested)).collect()));
        }
        self.process(now);
        Ok(d)
    }

    /// `AgentDispatchService.ListDispatch`.
    pub fn list_dispatch(&self, room: &str, id: &str) -> Result<Vec<pb::AgentDispatch>, ApiError> {
        let r = self.rooms.get(room).ok_or(ApiError::NotFound("room not found"))?;
        Ok(r.agent_dispatches.iter().filter(|d| id.is_empty() || d.id == id).cloned().collect())
    }
}
