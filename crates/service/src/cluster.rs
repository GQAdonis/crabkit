//! Multi-node clustering over Redis.
//!
//! Keys follow livekit-server's layout so existing tooling keeps working:
//! - `nodes`: node id → `livekit.Node` (heartbeat every 2 s; >10 s stale = dead)
//! - `room_node_map`: room → owning node id (claimed with `HSETNX`)
//! - `rooms`: room → `livekit.Room` (cluster-wide ListRooms)
//! - `crabkit_node_addrs`: node id → `ip:port` for intra-cluster forwarding
//!
//! A request that reaches a node not owning the room is forwarded to the
//! owner: WebSocket signaling as a raw L4 byte splice (no per-message work),
//! Twirp as a single forwarded HTTP request. While the owner's HTTP port
//! cannot be reached (or with `crabkit.cluster_forwarding: psrpc`), and for
//! livekit-server owners, the same requests go over psrpc instead
//! ([`crate::relay`], [`crate::nodes`]). Media flows directly between the
//! client and the owner via the owner's ICE candidates.

use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use compio::BufResult;
use compio::io::{AsyncReadExt, AsyncWriteExt};
use compio::net::TcpStream;
use crabkit_http::{Request, Response};
use crabkit_proto::{self as pb, Message};

use crate::ctx::ShardState;

const NODES: &str = "nodes";
const ROOM_NODE: &str = "room_node_map";
const ROOMS: &str = "rooms";
const ADDRS: &str = "crabkit_node_addrs";
const HEARTBEAT_MIN: Duration = Duration::from_millis(500);
/// direct forwarding: connect timeout, and how long a failed address is
/// skipped (psrpc meanwhile)
const CONNECT_TIMEOUT: Duration = Duration::from_secs(1);
const UNREACHABLE_FOR: Duration = Duration::from_secs(10);
const DEAD_AFTER_S: i64 = 10;
/// Set on forwarded requests so the owner serves them locally (no loops).
pub const FORWARDED: &str = "x-crabkit-forwarded";

pub enum Route {
    Local,
    /// a crabkit node, connected to directly
    Remote(TcpStream),
    /// a livekit-server node (psrpc only) with this id
    Peer(String),
    NotFound,
}

fn unix_s() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

pub fn redis_options(cfg: &crabkit_config::RedisConfig) -> crabkit_redis::Options {
    crabkit_redis::Options {
        address: cfg.address.clone(),
        username: cfg.username.clone(),
        password: cfg.password.clone(),
        db: cfg.db,
        cluster_addresses: cfg.cluster_addresses.clone(),
        sentinel_master_name: cfg.sentinel_master_name.clone(),
        sentinel_addresses: cfg.sentinel_addresses.clone(),
        sentinel_username: String::new(),
        sentinel_password: String::new(),
    }
}

async fn alive_node(redis: &crabkit_redis::Client, id: &str) -> Option<pb::Node> {
    let raw = redis.hget(NODES, id).await.ok()??;
    let node = pb::Node::decode(raw.as_slice()).ok()?;
    let fresh = node.stats.as_ref().is_some_and(|s| unix_s() - s.updated_at <= DEAD_AFTER_S);
    fresh.then_some(node)
}

impl ShardState {
    /// Where `room` lives. With `create`, an unowned room (or one owned by a
    /// dead node) is claimed for the least-loaded live node.
    pub async fn route_room(self: &Rc<Self>, room: &str, create: bool) -> Route {
        self.route_room_on(room, create, "").await
    }

    /// [`route_room`](Self::route_room), placing a new room on `node` if it
    /// is given and alive (CreateRoom's `node_id`).
    pub async fn route_room_on(self: &Rc<Self>, room: &str, create: bool, node: &str) -> Route {
        let Some(redis) = &self.redis else { return Route::Local };
        let me = &self.svc.node_id;
        for _ in 0..3 {
            let owner = match redis.hget(ROOM_NODE, room).await {
                Ok(o) => o.map(|v| String::from_utf8_lossy(&v).into_owned()),
                Err(e) => {
                    tracing::warn!("redis unavailable, serving {room} locally: {e}");
                    return Route::Local;
                }
            };
            match owner {
                Some(id) if &id == me => return Route::Local,
                Some(id) => {
                    if alive_node(redis, &id).await.is_some() {
                        return match redis.hget(ADDRS, &id).await {
                            Ok(Some(addr)) => self.direct_or_psrpc(id, &addr).await,
                            Ok(None) => Route::Peer(id),
                            Err(_) => Route::Local,
                        };
                    }
                    // owner is dead: take the room over
                    if !create {
                        return Route::NotFound;
                    }
                    tracing::warn!(room, dead = %id, "room owner is dead; reassigning");
                    let _ = redis.hdel(ROOM_NODE, room).await;
                }
                None if !create => return Route::NotFound,
                None => {
                    let target = if !node.is_empty() && alive_node(redis, node).await.is_some() {
                        node.to_owned()
                    } else {
                        self.pick_node(redis).await
                    };
                    match redis.hsetnx(ROOM_NODE, room, target.as_bytes()).await {
                        Ok(true) if &target == me => return Route::Local,
                        Ok(true) => {
                            return match redis.hget(ADDRS, &target).await {
                                Ok(Some(addr)) => self.direct_or_psrpc(target, &addr).await,
                                Ok(None) => Route::Peer(target),
                                Err(_) => Route::Local,
                            };
                        }
                        Ok(false) => continue, // lost the race: re-read the winner
                        Err(_) => return Route::Local,
                    }
                }
            }
        }
        Route::Local
    }

    /// A crabkit owner: its HTTP port directly, or psrpc (configured, or
    /// while the port cannot be reached, so a cluster whose nodes only
    /// share Redis still works, as livekit-server's does).
    async fn direct_or_psrpc(&self, node: String, addr: &[u8]) -> Route {
        if self.svc.config.crabkit.cluster_forwarding == crabkit_config::ClusterForwarding::Psrpc {
            return Route::Peer(node);
        }
        let addr = String::from_utf8_lossy(addr).into_owned();
        let now = Instant::now();
        if self.nodes.unreachable.borrow().get(&addr).is_some_and(|until| *until > now) {
            return Route::Peer(node);
        }
        match compio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(&addr)).await {
            Ok(Ok(s)) => {
                self.nodes.unreachable.borrow_mut().remove(&addr);
                Route::Remote(s)
            }
            res => {
                let err = match res {
                    Ok(Err(e)) => e.to_string(),
                    _ => "connect timed out".to_owned(),
                };
                let first = self.nodes.unreachable.borrow_mut().insert(addr.clone(), now + UNREACHABLE_FOR).is_none();
                if first {
                    tracing::warn!(%node, %addr, "node unreachable ({err}); forwarding over psrpc");
                }
                Route::Peer(node)
            }
        }
    }

    /// The node that owns `room` (None = this one or no cluster); an unowned
    /// room, or one on a dead node, is claimed for this node.
    pub async fn room_owner_or_claim(&self, room: &str) -> Option<String> {
        let redis = self.redis.as_ref()?;
        let me = &self.svc.node_id;
        for _ in 0..3 {
            match redis.hget(ROOM_NODE, room).await {
                Ok(Some(v)) => {
                    let id = String::from_utf8_lossy(&v).into_owned();
                    if &id == me {
                        return None;
                    }
                    if alive_node(redis, &id).await.is_some() {
                        return Some(id);
                    }
                    let _ = redis.hdel(ROOM_NODE, room).await;
                }
                Ok(None) => match redis.hsetnx(ROOM_NODE, room, me.as_bytes()).await {
                    Ok(true) | Err(_) => return None,
                    Ok(false) => continue,
                },
                Err(_) => return None,
            }
        }
        None
    }

    /// A crabkit node's address for direct connections.
    pub async fn node_addr(&self, node: &str) -> Option<String> {
        let v = self.redis.as_ref()?.hget(ADDRS, node).await.ok()??;
        Some(String::from_utf8_lossy(&v).into_owned())
    }

    /// Least-loaded live node (by clients, then rooms); ourselves on ties.
    async fn pick_node(&self, redis: &crabkit_redis::Client) -> String {
        let me = self.svc.node_id.clone();
        let Ok(all) = redis.hgetall(NODES).await else { return me };
        let now = unix_s();
        let mut best: Option<(i32, i32, String)> = None;
        for (id, raw) in all {
            let Ok(node) = pb::Node::decode(raw.as_slice()) else { continue };
            let Some(s) = node.stats else { continue };
            if now - s.updated_at > DEAD_AFTER_S || node.state != pb::NodeState::Serving as i32 {
                continue;
            }
            let id = String::from_utf8_lossy(&id).into_owned();
            let key = (s.num_clients, s.num_rooms);
            let better = match &best {
                None => true,
                Some((c, r, bid)) => key < (*c, *r) || (key == (*c, *r) && id == me && *bid != me),
            };
            if better {
                best = Some((key.0, key.1, id));
            }
        }
        best.map_or(me, |(_, _, id)| id)
    }

    /// Publish room state / ownership changes (from engine events).
    pub fn cluster_event(self: &Rc<Self>, ev: crabkit_rtc::ServiceEvent) {
        let Some(redis) = self.redis.clone() else { return };
        let me = self.svc.node_id.clone();
        compio::runtime::spawn(async move {
            match ev {
                crabkit_rtc::ServiceEvent::RoomUpsert(room) => {
                    let _ = redis.hset(ROOMS, &room.name, &room.encode_to_vec()).await;
                    // rooms created locally (e.g. single-node path) are ours
                    let _ = redis.hsetnx(ROOM_NODE, &room.name, me.as_bytes()).await;
                }
                crabkit_rtc::ServiceEvent::RoomClosed(name) => {
                    let _ = redis.hdel(ROOMS, &name).await;
                    if let Ok(Some(owner)) = redis.hget(ROOM_NODE, &name).await
                        && owner == me.as_bytes()
                    {
                        let _ = redis.hdel(ROOM_NODE, &name).await;
                    }
                }
                _ => {}
            }
        })
        .detach();
    }

    /// Cluster-wide room listing from the `rooms` hash.
    pub async fn cluster_rooms(&self, names: &[String]) -> Option<Vec<pb::Room>> {
        let redis = self.redis.as_ref()?;
        let all = redis.hgetall(ROOMS).await.ok()?;
        Some(
            all.into_iter()
                .filter_map(|(_, v)| pb::Room::decode(v.as_slice()).ok())
                .filter(|r| names.is_empty() || names.contains(&r.name))
                .collect(),
        )
    }
}

/// System load for `NodeStats` (livekit `hwstats`: CPU over the last
/// interval, load averages, memory).
#[derive(Default)]
struct SysStats {
    /// (busy, total) jiffies at the previous sample
    last_cpu: Option<(u64, u64)>,
}

impl SysStats {
    fn cpu_load(&mut self) -> f32 {
        let Ok(stat) = std::fs::read_to_string("/proc/stat") else { return 0.0 };
        let Some(line) = stat.lines().next().and_then(|l| l.strip_prefix("cpu ")) else { return 0.0 };
        let v: Vec<u64> = line.split_whitespace().filter_map(|x| x.parse().ok()).collect();
        if v.len() < 4 {
            return 0.0;
        }
        let total: u64 = v.iter().take(8).sum();
        let idle = v[3] + v.get(4).copied().unwrap_or(0);
        let busy = total - idle;
        let load = match self.last_cpu {
            Some((b, t)) if total > t => (busy.saturating_sub(b)) as f32 / (total - t) as f32,
            _ => 0.0,
        };
        self.last_cpu = Some((busy, total));
        load.clamp(0.0, 1.0)
    }

    /// Online CPUs of the machine (this thread is pinned to one core, so
    /// its affinity mask says nothing).
    fn num_cpus() -> u32 {
        let online = std::fs::read_to_string("/sys/devices/system/cpu/online").unwrap_or_default();
        let n: u32 = online
            .trim()
            .split(',')
            .filter_map(|r| match r.split_once('-') {
                Some((a, b)) => Some(b.parse::<u32>().ok()? - a.parse::<u32>().ok()? + 1),
                None => r.parse::<u32>().ok().map(|_| 1),
            })
            .sum();
        if n > 0 { n } else { std::thread::available_parallelism().map_or(1, |n| n.get() as u32) }
    }

    fn load_avg() -> [f32; 3] {
        let s = std::fs::read_to_string("/proc/loadavg").unwrap_or_default();
        let mut it = s.split_whitespace().map(|x| x.parse::<f32>().unwrap_or(0.0));
        [it.next().unwrap_or(0.0), it.next().unwrap_or(0.0), it.next().unwrap_or(0.0)]
    }

    /// (used, total) bytes
    fn memory() -> (u64, u64) {
        let s = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
        let kb = |key: &str| {
            s.lines()
                .find_map(|l| l.strip_prefix(key))
                .and_then(|r| r.trim().trim_end_matches("kB").trim().parse::<u64>().ok())
                .map_or(0, |v| v * 1024)
        };
        let (total, avail) = (kb("MemTotal:"), kb("MemAvailable:"));
        (total.saturating_sub(avail), total)
    }
}

fn per_sec(earlier: u64, later: u64, elapsed: i64) -> f32 {
    later.saturating_sub(earlier) as f32 / elapsed as f32
}

/// livekit `getNodeStatsRate`: rates over `history` (oldest first), CPU and
/// memory weighted by time.
fn stats_rate(history: &[&pb::NodeStats]) -> Option<pb::NodeStatsRate> {
    let (first, last) = (history.first()?, history.last()?);
    let elapsed = last.updated_at - first.updated_at;
    if elapsed <= 0 {
        return None;
    }
    let (mut cpu, mut used, mut total, mut load) = (0f32, 0f32, 0f32, 0f32);
    for w in history.windows(2) {
        let span = (w[1].updated_at - w[0].updated_at) as f32;
        if span <= 0.0 {
            continue;
        }
        cpu += w[1].cpu_load * span;
        used += w[1].memory_used as f32 * span;
        total += w[1].memory_total as f32 * span;
        if w[1].memory_total > 0 {
            load += w[1].memory_used as f32 / w[1].memory_total as f32 * span;
        }
    }
    let e = elapsed as f32;
    Some(pb::NodeStatsRate {
        started_at: first.updated_at,
        ended_at: last.updated_at,
        duration: elapsed,
        bytes_in: per_sec(first.bytes_in, last.bytes_in, elapsed),
        bytes_out: per_sec(first.bytes_out, last.bytes_out, elapsed),
        packets_in: per_sec(first.packets_in, last.packets_in, elapsed),
        packets_out: per_sec(first.packets_out, last.packets_out, elapsed),
        sys_packets_out: per_sec(u64::from(first.sys_packets_out), u64::from(last.sys_packets_out), elapsed),
        sys_packets_dropped: per_sec(u64::from(first.sys_packets_dropped), u64::from(last.sys_packets_dropped), elapsed),
        cpu_load: cpu / e,
        memory_load: load / e,
        memory_used: used / e,
        memory_total: total / e,
        ..Default::default()
    })
}

/// Heartbeat this node into `nodes` (runs on shard 0).
pub async fn heartbeat(st: Rc<ShardState>, advertise: String) {
    let Some(redis) = st.redis.clone() else { return };
    let started = unix_s();
    let num_cpus = SysStats::num_cpus();
    let ip = advertise.rsplit_once(':').map(|(h, _)| h.trim_matches(['[', ']']).to_owned()).unwrap_or_default();
    let mut sys = SysStats::default();
    let ns = st.svc.config.node_stats.clone();
    let keep = ns.stats_rate_measurement_intervals.iter().max().copied().unwrap_or_default().max(ns.stats_max_delay);
    let mut history: std::collections::VecDeque<pb::NodeStats> = Default::default();
    loop {
        if st.svc.stopping.load(std::sync::atomic::Ordering::Acquire) {
            return;
        }
        let stats = st.exec_all(|e, _| e.stats()).await;
        let (load, mem) = (SysStats::load_avg(), SysStats::memory());
        let node = pb::Node {
            id: st.svc.node_id.clone(),
            ip: ip.clone(),
            num_cpus,
            stats: Some(pb::NodeStats {
                started_at: started,
                updated_at: unix_s(),
                num_rooms: stats.iter().map(|s| s.rooms as i32).sum(),
                num_clients: stats.iter().map(|s| s.participants as i32).sum(),
                num_tracks_in: stats.iter().map(|s| s.tracks as i32).sum(),
                num_tracks_out: stats.iter().map(|s| s.downtracks as i32).sum(),
                num_cpus,
                cpu_load: sys.cpu_load(),
                load_avg_last1min: load[0],
                load_avg_last5min: load[1],
                load_avg_last15min: load[2],
                memory_used: mem.0,
                memory_total: mem.1,
                bytes_in: stats.iter().map(|s| s.udp_rx_bytes).sum(),
                bytes_out: stats.iter().map(|s| s.udp_sent_bytes).sum(),
                packets_in: stats.iter().map(|s| s.udp_rx_packets).sum(),
                packets_out: stats.iter().map(|s| s.udp_sent_packets).sum(),
                // livekit reads these from the qdisc; here: the media sockets' sends
                sys_packets_out: stats.iter().map(|s| s.udp_sent_packets as u32).sum(),
                sys_packets_dropped: stats.iter().map(|s| s.udp_dropped as u32).sum(),
                ..Default::default()
            }),
            r#type: pb::NodeType::Server as i32,
            state: if st.svc.draining.load(std::sync::atomic::Ordering::Acquire) {
                pb::NodeState::ShuttingDown
            } else {
                pb::NodeState::Serving
            } as i32,
            region: st.svc.config.region.clone(),
        };
        let mut node = node;
        if let Some(cur) = node.stats.as_mut() {
            // rate windows over the previous reports (livekit `GetNodeStats`)
            for iv in &ns.stats_rate_measurement_intervals {
                let iv = iv.as_secs() as i64;
                if let Some(idx) = history.iter().rposition(|p| cur.updated_at - p.updated_at >= iv) {
                    let window: Vec<&pb::NodeStats> = history.iter().skip(idx).chain(std::iter::once(&*cur)).collect();
                    if let Some(rate) = stats_rate(&window) {
                        cur.rates.push(rate);
                    }
                }
            }
            let mut plain = cur.clone();
            plain.rates.clear();
            history.push_back(plain);
            while history.front().is_some_and(|p| cur.updated_at - p.updated_at > keep.as_secs() as i64 + 2) {
                history.pop_front();
            }
        }
        if let Err(e) = redis.hset(NODES, &node.id, &node.encode_to_vec()).await {
            tracing::warn!("node heartbeat failed: {e}");
        }
        let _ = redis.hset(ADDRS, &node.id, advertise.as_bytes()).await;
        compio::time::sleep(ns.stats_update_interval.max(HEARTBEAT_MIN)).await;
    }
}

/// Remove this node from the cluster registry (shutdown).
pub async fn unregister(st: &ShardState) {
    if let Some(redis) = &st.redis {
        let _ = redis.hdel(NODES, &st.svc.node_id).await;
        let _ = redis.hdel(ADDRS, &st.svc.node_id).await;
    }
}

/// Serialize a request head for forwarding (marked as forwarded).
fn request_head(req: &Request, body_len: Option<usize>) -> Vec<u8> {
    let method = match req.method {
        crabkit_http::Method::Get => "GET",
        crabkit_http::Method::Post => "POST",
        crabkit_http::Method::Put => "PUT",
        crabkit_http::Method::Delete => "DELETE",
        crabkit_http::Method::Head => "HEAD",
        crabkit_http::Method::Options => "OPTIONS",
        crabkit_http::Method::Patch => "PATCH",
        crabkit_http::Method::Other => "GET",
    };
    let mut out = Vec::with_capacity(512);
    out.extend_from_slice(method.as_bytes());
    out.push(b' ');
    out.extend_from_slice(req.path.as_bytes());
    if !req.query.is_empty() {
        out.push(b'?');
        out.extend_from_slice(req.query.as_bytes());
    }
    out.extend_from_slice(b" HTTP/1.1\r\n");
    for (k, v) in &req.headers {
        if body_len.is_some() && (k == "content-length" || k == "transfer-encoding" || k == "connection") {
            continue;
        }
        out.extend_from_slice(k.as_bytes());
        out.extend_from_slice(b": ");
        out.extend_from_slice(v.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    if let Some(n) = body_len {
        out.extend_from_slice(format!("content-length: {n}\r\nconnection: close\r\n").as_bytes());
    }
    out.extend_from_slice(FORWARDED.as_bytes());
    out.extend_from_slice(b": 1\r\n\r\n");
    out
}

/// Forward a WebSocket upgrade to the owner and splice both directions.
pub async fn proxy_ws(client: TcpStream, leftover: Vec<u8>, req: &Request, upstream: TcpStream) {
    let _ = upstream.set_nodelay(true);
    let mut head = request_head(req, None);
    head.extend_from_slice(&leftover);
    let mut up = &upstream;
    if up.write_all(head).await.0.is_err() {
        return;
    }
    let a = splice(client.clone(), upstream.clone());
    let b = splice(upstream, client);
    let _ = futures_util::future::join(a, b).await;
}

async fn splice(from: TcpStream, to: TcpStream) {
    let mut buf = Vec::with_capacity(16 * 1024);
    let (mut r, mut w) = (&from, &to);
    loop {
        buf.clear();
        let BufResult(res, b) = r.append(buf).await;
        buf = b;
        match res {
            Ok(n) if n > 0 => {}
            _ => break,
        }
        let BufResult(res, b) = w.write_all(buf).await;
        buf = b;
        if res.is_err() {
            break;
        }
    }
    let _ = compio::io::AsyncWrite::shutdown(&mut w).await;
}

/// Forward one HTTP request (Twirp) to the owner and return its response.
pub async fn proxy_http(req: &Request, stream: TcpStream) -> Response {
    let fail = || Response::text(503, "room node unavailable");
    let mut out = request_head(req, Some(req.body.len()));
    out.extend_from_slice(&req.body);
    let mut s = &stream;
    if s.write_all(out).await.0.is_err() {
        return fail();
    }
    // read until close (we sent `connection: close`)
    let mut buf = Vec::with_capacity(8 * 1024);
    loop {
        buf.reserve(8 * 1024);
        let BufResult(res, b) = s.append(buf).await;
        buf = b;
        match res {
            Ok(n) if n > 0 => {}
            _ => break,
        }
    }
    let mut headers = [httparse::EMPTY_HEADER; 32];
    let mut parsed = httparse::Response::new(&mut headers);
    let Ok(httparse::Status::Complete(head)) = parsed.parse(&buf) else { return fail() };
    let mut resp = Response::new(parsed.code.unwrap_or(502));
    // the end-to-end headers crabkit's handlers set (WHIP: Location, ETag,
    // Link; CORS)
    const KEEP: [&str; 9] = [
        "content-type",
        "location",
        "etag",
        "link",
        "access-control-allow-origin",
        "access-control-allow-headers",
        "access-control-allow-methods",
        "access-control-expose-headers",
        "access-control-max-age",
    ];
    for h in parsed.headers.iter() {
        if let Some(name) = KEEP.iter().find(|k| h.name.eq_ignore_ascii_case(k)) {
            resp = resp.header(name, String::from_utf8_lossy(h.value).into_owned());
        }
    }
    resp.body(buf[head..].to_vec())
}
