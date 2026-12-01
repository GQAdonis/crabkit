//! Where cluster state lives in Redis.
//!
//! Two layouts, chosen with `crabkit.cluster_keyspace`:
//!
//! - **`livekit`** (default): livekit-server's keys, so crabkit and
//!   livekit-server nodes can share a cluster. `nodes`, `room_node_map` and
//!   `rooms` are single hashes holding every node and every room, so they sit
//!   on one Redis shard and each placement reads the whole node list.
//! - **`native`**: crabkit-only keys with nothing global on the hot path.
//!   Every room has its own key, every node a lease that expires, and
//!   placement samples a few nodes instead of reading them all, so Redis
//!   Cluster spreads the load over all its shards.
//!
//! Native keys (`{…}` is the Redis Cluster hash tag):
//!
//! | key | type | content |
//! |---|---|---|
//! | `ck:room:{<room>}` | hash | `owner` node id, `info` `livekit.Room` |
//! | `ck:room:{<room>}:participants` | hash | identity → `livekit.ParticipantInfo` |
//! | `ck:node:{<id>}` | hash, TTL | `node` `livekit.Node`, `addr` host:port; refreshed by the heartbeat |
//! | `ck:node:{<id>}:rooms` | set | rooms the node owns (cleanup after a crash, cluster-wide listing) |
//! | `ck:nodes:{all}` / `ck:nodes:{region:<r>}` | sorted set | node id scored by last heartbeat (ms) |
//!
//! Room ownership is written when a room is created, taken over or closed;
//! nothing is rewritten per room on each heartbeat.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crabkit_config::ClusterKeyspace;
use crabkit_proto::{self as pb, Message};
use crabkit_redis::{Client, Error, Value};

// livekit-server's layout
const NODES: &str = "nodes";
const ROOM_NODE: &str = "room_node_map";
const ROOMS: &str = "rooms";
const ADDRS: &str = "crabkit_node_addrs";
const PARTICIPANTS_PREFIX: &str = "room_participants:";

/// Nodes sampled per placement in native mode.
const SAMPLE: usize = 8;

/// `HGET k f == expected` → `HSET k f new` (atomic takeover).
const CAS_FIELD: &str = "if redis.call('HGET', KEYS[1], ARGV[1]) == ARGV[2] then \
redis.call('HSET', KEYS[1], ARGV[1], ARGV[3]) return 1 end return 0";
/// `HGET k f == expected` → `HDEL k f` (forget a room only if we still own it).
const CAS_DEL_FIELD: &str = "if redis.call('HGET', KEYS[1], ARGV[1]) == ARGV[2] then \
redis.call('HDEL', KEYS[1], ARGV[1]) return 1 end return 0";
/// native layout: delete a room's keys if `me` still owns it.
const RELEASE_NATIVE: &str = "if redis.call('HGET', KEYS[1], 'owner') == ARGV[1] then \
redis.call('DEL', KEYS[1], KEYS[2]) return 1 end return 0";
/// native layout: record the room's info, claiming it for `me` if unowned.
const PUT_ROOM_NATIVE: &str = "redis.call('HSETNX', KEYS[1], 'owner', ARGV[1]) \
if redis.call('HGET', KEYS[1], 'owner') == ARGV[1] then redis.call('HSET', KEYS[1], 'info', ARGV[2]) return 1 end return 0";
/// native layout: heartbeat (node record + lease).
const HEARTBEAT_NATIVE: &str = "redis.call('HSET', KEYS[1], 'node', ARGV[1], 'addr', ARGV[2]) \
redis.call('PEXPIRE', KEYS[1], ARGV[3]) return 1";

fn unix_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// A name made safe inside a `{hash tag}`: braces would end the tag early
/// (and split one room's keys over two slots), so they are escaped.
fn tag(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '{' => out.push_str("%7B"),
            '}' => out.push_str("%7D"),
            '%' => out.push_str("%25"),
            c => out.push(c),
        }
    }
    out
}

fn room_key(room: &str) -> String {
    format!("ck:room:{{{}}}", tag(room))
}
fn participants_key_native(room: &str) -> String {
    format!("ck:room:{{{}}}:participants", tag(room))
}
fn node_key(id: &str) -> String {
    format!("ck:node:{{{}}}", tag(id))
}
fn node_rooms_key(id: &str) -> String {
    format!("ck:node:{{{}}}:rooms", tag(id))
}
const ALL_NODES: &str = "ck:nodes:{all}";
fn region_key(region: &str) -> String {
    format!("ck:nodes:{{region:{}}}", tag(region))
}

fn decode_node(raw: &[u8]) -> Option<pb::Node> {
    pb::Node::decode(raw).ok()
}

fn bytes_list(v: Value) -> Vec<Vec<u8>> {
    match v {
        Value::Array(items) => items.into_iter().filter_map(Value::into_bytes).collect(),
        _ => Vec::new(),
    }
}

/// The cluster's key layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Keyspace {
    pub mode: ClusterKeyspace,
}

impl Keyspace {
    pub fn new(mode: ClusterKeyspace) -> Self {
        Self { mode }
    }

    pub fn native(&self) -> bool {
        self.mode == ClusterKeyspace::Native
    }

    // ------------------------------------------------------------- nodes

    /// A node's registry record and advertised address (either may be missing).
    pub async fn node(&self, r: &Client, id: &str) -> Result<Option<pb::Node>, Error> {
        if self.native() {
            Ok(r.hget(&node_key(id), "node").await?.and_then(|b| decode_node(&b)))
        } else {
            Ok(r.hget(NODES, id).await?.and_then(|b| decode_node(&b)))
        }
    }

    pub async fn node_addr(&self, r: &Client, id: &str) -> Result<Option<Vec<u8>>, Error> {
        if self.native() { r.hget(&node_key(id), "addr").await } else { r.hget(ADDRS, id).await }
    }

    /// Publish this node's record. `lease` is how long it stays readable
    /// without a newer heartbeat (native mode).
    pub async fn heartbeat(&self, r: &Client, node: &pb::Node, addr: &str, lease: Duration) -> Result<(), Error> {
        let raw = node.encode_to_vec();
        if self.native() {
            let ms = lease.as_millis().max(1000).to_string();
            r.eval(HEARTBEAT_NATIVE, &[node_key(&node.id).as_bytes()], &[&raw, addr.as_bytes(), ms.as_bytes()]).await?;
            let now = unix_ms().to_string();
            r.cmd(&[b"ZADD", ALL_NODES.as_bytes(), now.as_bytes(), node.id.as_bytes()]).await?;
            r.cmd(&[b"ZADD", region_key(&node.region).as_bytes(), now.as_bytes(), node.id.as_bytes()]).await?;
            Ok(())
        } else {
            r.hset(NODES, &node.id, &raw).await?;
            r.hset(ADDRS, &node.id, addr.as_bytes()).await
        }
    }

    /// Leave the registry (graceful shutdown).
    pub async fn unregister(&self, r: &Client, id: &str, region: &str) -> Result<(), Error> {
        if self.native() {
            r.cmd(&[b"DEL", node_key(id).as_bytes()]).await?;
            r.cmd(&[b"ZREM", ALL_NODES.as_bytes(), id.as_bytes()]).await?;
            r.cmd(&[b"ZREM", region_key(region).as_bytes(), id.as_bytes()]).await?;
            // rooms were closed (and released) before this
            r.cmd(&[b"DEL", node_rooms_key(id).as_bytes()]).await?;
            Ok(())
        } else {
            r.hdel(NODES, id).await?;
            r.hdel(ADDRS, id).await
        }
    }

    /// Every registered node (list-nodes, pruning). Native: nodes whose
    /// lease has expired are left out.
    pub async fn all_nodes(&self, r: &Client) -> Result<Vec<(String, pb::Node)>, Error> {
        if self.native() {
            let ids = bytes_list(r.cmd(&[b"ZRANGE", ALL_NODES.as_bytes(), b"0", b"-1"]).await?);
            self.fetch_nodes(r, ids).await
        } else {
            Ok(r
                .hgetall(NODES)
                .await?
                .into_iter()
                .filter_map(|(id, raw)| Some((String::from_utf8_lossy(&id).into_owned(), decode_node(&raw)?)))
                .collect())
        }
    }

    async fn fetch_nodes(&self, r: &Client, ids: Vec<Vec<u8>>) -> Result<Vec<(String, pb::Node)>, Error> {
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            let id = String::from_utf8_lossy(&id).into_owned();
            if let Some(n) = self.node(r, &id).await? {
                out.push((id, n));
            }
        }
        Ok(out)
    }

    /// Candidate nodes for a new room. livekit: every node. Native: a random
    /// sample from this region (or the whole cluster when the region has
    /// none), so the cost does not grow with the fleet.
    pub async fn candidates(&self, r: &Client, region: &str) -> Result<Vec<(String, pb::Node)>, Error> {
        if !self.native() {
            return self.all_nodes(r).await;
        }
        let n = SAMPLE.to_string();
        let mut ids = bytes_list(r.cmd(&[b"ZRANDMEMBER", region_key(region).as_bytes(), n.as_bytes()]).await?);
        if ids.is_empty() {
            ids = bytes_list(r.cmd(&[b"ZRANDMEMBER", ALL_NODES.as_bytes(), n.as_bytes()]).await?);
        }
        self.fetch_nodes(r, ids).await
    }

    /// Forget nodes whose last heartbeat is older than `dead_after_s`; in
    /// native mode also release the rooms they still own.
    pub async fn prune(&self, r: &Client, dead_after_s: i64) -> Result<(), Error> {
        if self.native() {
            let cutoff = (unix_ms() - dead_after_s * 1000).to_string();
            let dead = bytes_list(r.cmd(&[b"ZRANGEBYSCORE", ALL_NODES.as_bytes(), b"-inf", cutoff.as_bytes()]).await?);
            for id in dead {
                let id = String::from_utf8_lossy(&id).into_owned();
                let rooms = r.smembers(&node_rooms_key(&id)).await?;
                for room in &rooms {
                    let room = String::from_utf8_lossy(room);
                    let (k1, k2) = (room_key(&room), participants_key_native(&room));
                    r.eval(RELEASE_NATIVE, &[k1.as_bytes(), k2.as_bytes()], &[id.as_bytes()]).await?;
                }
                tracing::info!(node = %id, rooms = rooms.len(), "pruning dead node from the cluster registry");
                let region = self.node(r, &id).await.ok().flatten().map(|n| n.region).unwrap_or_default();
                r.cmd(&[b"DEL", node_rooms_key(&id).as_bytes(), node_key(&id).as_bytes()]).await?;
                r.cmd(&[b"ZREM", ALL_NODES.as_bytes(), id.as_bytes()]).await?;
                r.cmd(&[b"ZREM", region_key(&region).as_bytes(), id.as_bytes()]).await?;
            }
            Ok(())
        } else {
            let now = unix_ms() / 1000;
            for (id, raw) in r.hgetall(NODES).await? {
                let stale = decode_node(&raw).is_none_or(|n| n.stats.is_none_or(|s| now - s.updated_at > dead_after_s));
                if stale {
                    let id = String::from_utf8_lossy(&id).into_owned();
                    tracing::info!(node = %id, "pruning dead node from the cluster registry");
                    r.hdel(NODES, &id).await?;
                    r.hdel(ADDRS, &id).await?;
                }
            }
            Ok(())
        }
    }

    // ------------------------------------------------------------- rooms

    pub async fn room_owner(&self, r: &Client, room: &str) -> Result<Option<String>, Error> {
        let v = if self.native() { r.hget(&room_key(room), "owner").await? } else { r.hget(ROOM_NODE, room).await? };
        Ok(v.map(|v| String::from_utf8_lossy(&v).into_owned()))
    }

    /// Claim an unowned room for `node`; `false` if someone owns it already.
    pub async fn claim_room(&self, r: &Client, room: &str, node: &str) -> Result<bool, Error> {
        if self.native() {
            let won = r.hsetnx(&room_key(room), "owner", node.as_bytes()).await?;
            if won {
                r.sadd(&node_rooms_key(node), room).await?;
            }
            Ok(won)
        } else {
            r.hsetnx(ROOM_NODE, room, node.as_bytes()).await
        }
    }

    /// Move `room` from the dead node `from` to `to`, atomically.
    pub async fn take_over_room(&self, r: &Client, room: &str, from: &str, to: &str) -> Result<bool, Error> {
        let won = if self.native() {
            let k = room_key(room);
            r.eval(CAS_FIELD, &[k.as_bytes()], &[b"owner", from.as_bytes(), to.as_bytes()]).await?
        } else {
            r.eval(CAS_FIELD, &[ROOM_NODE.as_bytes()], &[room.as_bytes(), from.as_bytes(), to.as_bytes()]).await?
        };
        let won = won.as_int() == Some(1);
        if won && self.native() {
            r.sadd(&node_rooms_key(to), room).await?;
            r.srem(&node_rooms_key(from), room).await?;
        }
        Ok(won)
    }

    /// Room created or changed on `me` (claims it if unowned).
    pub async fn put_room(&self, r: &Client, room: &pb::Room, me: &str) -> Result<(), Error> {
        let raw = room.encode_to_vec();
        if self.native() {
            let k = room_key(&room.name);
            let won = r.eval(PUT_ROOM_NATIVE, &[k.as_bytes()], &[me.as_bytes(), &raw]).await?;
            if won.as_int() == Some(1) {
                r.sadd(&node_rooms_key(me), &room.name).await?;
            }
            Ok(())
        } else {
            // a node that has taken the room over owns its info too
            r.hsetnx(ROOM_NODE, &room.name, me.as_bytes()).await?;
            if r.hget(ROOM_NODE, &room.name).await?.is_some_and(|o| o == me.as_bytes()) {
                r.hset(ROOMS, &room.name, &raw).await?;
            }
            Ok(())
        }
    }

    /// Room closed on `me`: forget it, unless another node owns it by now.
    pub async fn release_room(&self, r: &Client, room: &str, me: &str) -> Result<(), Error> {
        if self.native() {
            let (k1, k2) = (room_key(room), participants_key_native(room));
            r.eval(RELEASE_NATIVE, &[k1.as_bytes(), k2.as_bytes()], &[me.as_bytes()]).await?;
            r.srem(&node_rooms_key(me), room).await
        } else {
            // `rooms` and `room_node_map` may sit in different cluster slots:
            // one script per key; `rooms` goes only if no other node owns the room
            let released = r.eval(CAS_DEL_FIELD, &[ROOM_NODE.as_bytes()], &[room.as_bytes(), me.as_bytes()]).await?;
            if released.as_int() == Some(1) || r.hget(ROOM_NODE, room).await?.is_none() {
                r.hdel(ROOMS, room).await?;
            }
            Ok(())
        }
    }

    pub async fn room_info(&self, r: &Client, room: &str) -> Result<Option<pb::Room>, Error> {
        let v = if self.native() { r.hget(&room_key(room), "info").await? } else { r.hget(ROOMS, room).await? };
        Ok(v.and_then(|b| pb::Room::decode(b.as_slice()).ok()))
    }

    /// Rooms across the cluster (`names` empty: all of them).
    pub async fn rooms(&self, r: &Client, names: &[String]) -> Result<Vec<pb::Room>, Error> {
        if !self.native() {
            return Ok(r
                .hgetall(ROOMS)
                .await?
                .into_iter()
                .filter_map(|(_, v)| pb::Room::decode(v.as_slice()).ok())
                .filter(|room| names.is_empty() || names.contains(&room.name))
                .collect());
        }
        let mut out = Vec::new();
        if !names.is_empty() {
            for n in names {
                if let Some(room) = self.room_info(r, n).await? {
                    out.push(room);
                }
            }
            return Ok(out);
        }
        // every live node's rooms (expensive with many rooms; ListRooms
        // without names is an admin call)
        for (id, _) in self.all_nodes(r).await? {
            for name in r.smembers(&node_rooms_key(&id)).await? {
                if let Some(room) = self.room_info(r, &String::from_utf8_lossy(&name)).await? {
                    out.push(room);
                }
            }
        }
        Ok(out)
    }

    // ------------------------------------------------------------- participants

    /// The hash of a room's participants (livekit `room_participants:<room>`).
    pub fn participants_key(&self, room: &str) -> String {
        if self.native() { participants_key_native(room) } else { format!("{PARTICIPANTS_PREFIX}{room}") }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Redis Cluster key slot (CRC16/XMODEM of the hash tag, mod 16384).
    fn slot(key: &[u8]) -> u16 {
        let k = match key.iter().position(|&b| b == b'{') {
            Some(o) => match key[o + 1..].iter().position(|&b| b == b'}') {
                Some(l) if l > 0 => &key[o + 1..o + 1 + l],
                _ => key,
            },
            None => key,
        };
        let mut crc: u16 = 0;
        for &b in k {
            crc ^= u16::from(b) << 8;
            for _ in 0..8 {
                crc = if crc & 0x8000 != 0 { (crc << 1) ^ 0x1021 } else { crc << 1 };
            }
        }
        crc % 16384
    }

    #[test]
    fn slot_matches_redis() {
        assert_eq!(slot(b"foo"), 12182);
        assert_eq!(slot(b"{user1000}.following"), slot(b"{user1000}.followers"));
    }

    #[test]
    fn room_keys_share_a_slot() {
        for room in ["plain", "with{brace", "}lead", "a}b{c", "{}", "100%", "😀 room"] {
            let a = slot(room_key(room).as_bytes());
            let b = slot(participants_key_native(room).as_bytes());
            assert_eq!(a, b, "{room}");
        }
        // distinct rooms stay distinct keys
        assert_ne!(room_key("a{b"), room_key("a%7Bb"));
    }

    #[test]
    fn node_keys_share_a_slot() {
        let id = "ND_abc123";
        assert_eq!(
            slot(node_key(id).as_bytes()),
            slot(node_rooms_key(id).as_bytes())
        );
    }

    #[test]
    fn rooms_spread_over_slots() {
        let slots: std::collections::HashSet<u16> =
            (0..2000).map(|i| slot(room_key(&format!("room-{i}")).as_bytes())).collect();
        assert!(slots.len() > 1800, "{}", slots.len());
    }
}
