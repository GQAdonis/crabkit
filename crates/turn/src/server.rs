//! Sans-IO TURN server (RFC 8656, UDP relays only).
//!
//! The I/O layer feeds client datagrams/stream frames to [`Server::on_client`]
//! and relay-socket datagrams to [`Server::on_peer`], binds relay sockets
//! when asked ([`ClientAction::Allocate`]) and closes them when told
//! ([`Server::tick`]). Credentials are stateless (see [`crate::auth`]), so any
//! number of independent servers (one per core) can share a listening port.

use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use aws_lc_rs::hmac;
use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use crate::auth::Credentials;
use crate::stun::{self, Class, Message, Writer};

const DEFAULT_LIFETIME: Duration = Duration::from_secs(600);
const MAX_LIFETIME: Duration = Duration::from_secs(3600);
const PERMISSION_LIFETIME: Duration = Duration::from_secs(300);
const CHANNEL_LIFETIME: Duration = Duration::from_secs(600);
const NONCE_LIFETIME_S: u64 = 3600;
const UDP: u8 = 17;
const SOFTWARE: &[u8] = b"crabkit";

/// How a client reaches the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Transport {
    Udp,
    /// a TCP/TLS connection, identified by the I/O layer
    Stream(u64),
}

/// A client's 5-tuple.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Client {
    pub transport: Transport,
    pub local: SocketAddr,
    pub remote: SocketAddr,
}

impl Client {
    fn stream(&self) -> bool {
        matches!(self.transport, Transport::Stream(_))
    }
}

pub type RelayId = u32;

/// Where relays may send: this node's media sockets only.
#[derive(Debug, Clone, Default)]
pub struct RelayPolicy {
    /// addresses the media sockets are reachable at (advertised and bound)
    pub local_ips: Vec<IpAddr>,
    /// inclusive media port ranges
    pub media_ports: Vec<(u16, u16)>,
}

impl RelayPolicy {
    pub fn allows(&self, peer: SocketAddr) -> bool {
        let ip = match peer.ip() {
            IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
            v4 => v4,
        };
        self.local_ips.contains(&ip) && self.media_ports.iter().any(|(a, b)| (*a..=*b).contains(&peer.port()))
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    pub realm: String,
    pub credentials: Credentials,
    /// shared by every server of this node so any of them validates a nonce
    pub nonce_key: [u8; 32],
    pub policy: RelayPolicy,
    pub max_allocations_per_user: usize,
}

/// What the I/O layer must do with a client message.
#[derive(Debug)]
pub enum ClientAction<'a> {
    None,
    /// send these bytes back to the client
    Reply(Vec<u8>),
    /// send `data` from relay `relay` to `peer`
    Relay { relay: RelayId, peer: SocketAddr, data: &'a [u8] },
    /// bind a relay socket of `ipv6`'s family and report it with
    /// [`Server::relay_ready`]
    Allocate { relay: RelayId, ipv6: bool },
}

#[derive(Debug)]
struct Allocation {
    client: Client,
    user: String,
    username: String,
    key: [u8; 16],
    /// advertised relay address once bound
    relayed: Option<SocketAddr>,
    expires: Instant,
    permissions: SmallVec<[(IpAddr, Instant); 4]>,
    channels: SmallVec<[(u16, SocketAddr, Instant); 4]>,
    /// the Allocate transaction (for retransmissions) and its success response
    txid: [u8; 12],
    response: Option<Vec<u8>>,
    lifetime: Duration,
}

impl Allocation {
    fn permitted(&self, ip: IpAddr, now: Instant) -> bool {
        self.permissions.iter().any(|(p, exp)| *p == ip && *exp > now)
    }
}

#[derive(Debug)]
pub struct Server {
    cfg: Config,
    by_client: FxHashMap<Client, RelayId>,
    allocs: FxHashMap<RelayId, Allocation>,
    next_id: RelayId,
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

impl Server {
    pub fn new(cfg: Config) -> Self {
        Self { cfg, by_client: FxHashMap::default(), allocs: FxHashMap::default(), next_id: 1 }
    }

    pub fn allocations(&self) -> usize {
        self.allocs.len()
    }

    // ------------------------------------------------------------ nonces

    fn nonce(&self) -> String {
        let ts = format!("{:016x}", unix_now());
        let tag = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, &self.cfg.nonce_key), ts.as_bytes());
        let mut s = ts;
        for b in &tag.as_ref()[..8] {
            s.push_str(&format!("{b:02x}"));
        }
        s
    }

    fn nonce_valid(&self, nonce: &str) -> bool {
        if nonce.len() != 32 || !nonce.is_ascii() {
            return false;
        }
        let (ts, mac) = nonce.split_at(16);
        let Ok(t) = u64::from_str_radix(ts, 16) else { return false };
        if unix_now().saturating_sub(t) > NONCE_LIFETIME_S {
            return false;
        }
        let tag = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, &self.cfg.nonce_key), ts.as_bytes());
        let mut want = String::with_capacity(16);
        for b in &tag.as_ref()[..8] {
            want.push_str(&format!("{b:02x}"));
        }
        aws_lc_rs::constant_time::verify_slices_are_equal(want.as_bytes(), mac.as_bytes()).is_ok()
    }

    // ---------------------------------------------------------- responses

    fn error(&self, m: &Message, code: u16, reason: &str, key: Option<&[u8]>, challenge: bool) -> Vec<u8> {
        let mut out = Vec::with_capacity(128);
        let mut w = Writer::new(&mut out, m.method, Class::Error, m.txid);
        w.error(code, reason);
        if challenge {
            w.attr(stun::ATTR_REALM, self.cfg.realm.as_bytes());
            w.attr(stun::ATTR_NONCE, self.nonce().as_bytes());
        }
        w.attr(stun::ATTR_SOFTWARE, SOFTWARE);
        if let Some(k) = key {
            w.integrity(k);
        }
        w.fingerprint();
        out
    }

    /// Long-term credential check. Returns `(user, username, key)`.
    fn authenticate(&self, m: &Message, allocating: bool) -> Result<(String, String, [u8; 16]), Vec<u8>> {
        let (Some(username), true) = (m.string(stun::ATTR_USERNAME), m.has(stun::ATTR_MESSAGE_INTEGRITY)) else {
            return Err(self.error(m, 401, "Unauthorized", None, true));
        };
        if m.string(stun::ATTR_REALM) != Some(self.cfg.realm.as_str()) {
            return Err(self.error(m, 401, "Unauthorized", None, true));
        }
        if !m.string(stun::ATTR_NONCE).is_some_and(|n| self.nonce_valid(n)) {
            return Err(self.error(m, 438, "Stale Nonce", None, true));
        }
        let Some((user, password)) = self.cfg.credentials.password_for(username, allocating, unix_now()) else {
            return Err(self.error(m, 401, "Unauthorized", None, true));
        };
        let key = stun::long_term_key(username, &self.cfg.realm, &password);
        if !m.check_integrity(&key) {
            return Err(self.error(m, 401, "Unauthorized", None, true));
        }
        Ok((user, username.to_owned(), key))
    }

    // ------------------------------------------------------------- client

    /// Handle one STUN message or ChannelData frame from a client.
    /// `buf` holds exactly one message/frame.
    pub fn on_client<'a>(&mut self, client: Client, buf: &'a [u8], now: Instant) -> ClientAction<'a> {
        if let Some((ch, data, _)) = stun::parse_channel_data(buf, client.stream()) {
            let Some(id) = self.by_client.get(&client) else { return ClientAction::None };
            let Some(a) = self.allocs.get(id) else { return ClientAction::None };
            let Some(&(_, peer, exp)) = a.channels.iter().find(|(c, _, _)| *c == ch) else {
                return ClientAction::None;
            };
            if exp <= now || !a.permitted(peer.ip(), now) {
                return ClientAction::None;
            }
            return ClientAction::Relay { relay: *id, peer, data };
        }
        let Some((m, _)) = Message::parse(buf) else { return ClientAction::None };
        match (m.method, m.class) {
            (stun::BINDING, Class::Request) => {
                let mut out = Vec::with_capacity(64);
                Writer::new(&mut out, stun::BINDING, Class::Success, m.txid)
                    .xor_address(stun::ATTR_XOR_MAPPED_ADDRESS, client.remote)
                    .attr(stun::ATTR_SOFTWARE, SOFTWARE)
                    .fingerprint();
                ClientAction::Reply(out)
            }
            (stun::SEND, Class::Indication) => {
                let Some(id) = self.by_client.get(&client) else { return ClientAction::None };
                let (Some(a), Some(peer), Some(data)) =
                    (self.allocs.get(id), m.xor_address(stun::ATTR_XOR_PEER_ADDRESS), m.get(stun::ATTR_DATA))
                else {
                    return ClientAction::None;
                };
                if a.relayed.is_none() || !a.permitted(peer.ip(), now) || !self.cfg.policy.allows(peer) {
                    return ClientAction::None;
                }
                ClientAction::Relay { relay: *id, peer, data }
            }
            (_, Class::Request) => {
                let unknown = m.unknown_required();
                if !unknown.is_empty() {
                    let mut out = Vec::with_capacity(64);
                    let list: Vec<u8> = unknown.iter().flat_map(|t| t.to_be_bytes()).collect();
                    Writer::new(&mut out, m.method, Class::Error, m.txid)
                        .error(420, "Unknown Attribute")
                        .attr(stun::ATTR_UNKNOWN_ATTRIBUTES, &list)
                        .fingerprint();
                    return ClientAction::Reply(out);
                }
                match m.method {
                    stun::ALLOCATE => self.allocate(client, &m, now),
                    stun::REFRESH => ClientAction::Reply(self.refresh(client, &m, now)),
                    stun::CREATE_PERMISSION => ClientAction::Reply(self.create_permission(client, &m, now)),
                    stun::CHANNEL_BIND => ClientAction::Reply(self.channel_bind(client, &m, now)),
                    _ => ClientAction::Reply(self.error(&m, 400, "Bad Request", None, false)),
                }
            }
            _ => ClientAction::None,
        }
    }

    fn allocate<'a>(&mut self, client: Client, m: &Message, now: Instant) -> ClientAction<'a> {
        if let Some(a) = self.by_client.get(&client).and_then(|id| self.allocs.get(id)) {
            // retransmission of the request that created it
            if a.txid == m.txid {
                return a.response.clone().map_or(ClientAction::None, ClientAction::Reply);
            }
            return ClientAction::Reply(self.error(m, 437, "Allocation Mismatch", None, false));
        }
        let (user, username, key) = match self.authenticate(m, true) {
            Ok(v) => v,
            Err(e) => return ClientAction::Reply(e),
        };
        let err = |code, reason: &str| ClientAction::Reply(self.error(m, code, reason, Some(&key), false));
        match m.get(stun::ATTR_REQUESTED_TRANSPORT).and_then(|v| v.first()) {
            None => return err(400, "Bad Request"),
            Some(&UDP) => {}
            Some(_) => return err(442, "Unsupported Transport Protocol"),
        }
        // reserved port pairs are not supported (nor used by WebRTC clients)
        if m.has(stun::ATTR_RESERVATION_TOKEN) {
            return err(508, "Insufficient Capacity");
        }
        let ipv6 = match m.get(stun::ATTR_REQUESTED_ADDRESS_FAMILY).and_then(|v| v.first()) {
            None | Some(0x01) => false,
            Some(0x02) => true,
            Some(_) => return err(440, "Address Family not Supported"),
        };
        let max = self.cfg.max_allocations_per_user;
        if max > 0 && self.allocs.values().filter(|a| a.user == user).count() >= max {
            return err(486, "Allocation Quota Reached");
        }
        let lifetime = m
            .u32(stun::ATTR_LIFETIME)
            .map_or(DEFAULT_LIFETIME, |s| Duration::from_secs(s.into()).clamp(DEFAULT_LIFETIME, MAX_LIFETIME));
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.allocs.insert(
            id,
            Allocation {
                client,
                user,
                username,
                key,
                relayed: None,
                expires: now + Duration::from_secs(30), // until the relay is bound
                permissions: SmallVec::new(),
                channels: SmallVec::new(),
                txid: m.txid,
                response: None,
                lifetime,
            },
        );
        self.by_client.insert(client, id);
        ClientAction::Allocate { relay: id, ipv6 }
    }

    /// The I/O layer bound (or failed to bind) the relay socket for `relay`.
    /// Returns the client and the Allocate response to send it.
    pub fn relay_ready(&mut self, relay: RelayId, addr: Option<SocketAddr>, now: Instant) -> Option<(Client, Vec<u8>)> {
        let a = self.allocs.get_mut(&relay)?;
        let client = a.client;
        let mut out = Vec::with_capacity(128);
        let Some(addr) = addr else {
            let mut w = Writer::new(&mut out, stun::ALLOCATE, Class::Error, a.txid);
            w.error(508, "Insufficient Capacity").attr(stun::ATTR_SOFTWARE, SOFTWARE).integrity(&a.key).fingerprint();
            self.allocs.remove(&relay);
            self.by_client.remove(&client);
            return Some((client, out));
        };
        a.relayed = Some(addr);
        a.expires = now + a.lifetime;
        Writer::new(&mut out, stun::ALLOCATE, Class::Success, a.txid)
            .xor_address(stun::ATTR_XOR_RELAYED_ADDRESS, addr)
            .u32(stun::ATTR_LIFETIME, a.lifetime.as_secs() as u32)
            .xor_address(stun::ATTR_XOR_MAPPED_ADDRESS, client.remote)
            .attr(stun::ATTR_SOFTWARE, SOFTWARE)
            .integrity(&a.key)
            .fingerprint();
        a.response = Some(out.clone());
        Some((client, out))
    }

    /// Common prologue: the client's allocation, authenticated as its owner.
    fn owned(&self, client: Client, m: &Message) -> Result<(RelayId, [u8; 16]), Vec<u8>> {
        let Some(&id) = self.by_client.get(&client) else {
            return Err(self.error(m, 437, "Allocation Mismatch", None, false));
        };
        let (_, username, key) = self.authenticate(m, false)?;
        let a = &self.allocs[&id];
        if a.username != username {
            return Err(self.error(m, 441, "Wrong Credentials", Some(&key), false));
        }
        if a.relayed.is_none() {
            return Err(self.error(m, 437, "Allocation Mismatch", Some(&key), false));
        }
        Ok((id, key))
    }

    fn success(m: &Message, key: &[u8], extra: impl FnOnce(&mut Writer)) -> Vec<u8> {
        let mut out = Vec::with_capacity(96);
        let mut w = Writer::new(&mut out, m.method, Class::Success, m.txid);
        extra(&mut w);
        w.attr(stun::ATTR_SOFTWARE, SOFTWARE).integrity(key).fingerprint();
        out
    }

    fn refresh(&mut self, client: Client, m: &Message, now: Instant) -> Vec<u8> {
        let (id, key) = match self.owned(client, m) {
            Ok(v) => v,
            Err(e) => return e,
        };
        let requested = m.u32(stun::ATTR_LIFETIME).map(|s| Duration::from_secs(s.into()));
        let lifetime = match requested {
            Some(Duration::ZERO) => Duration::ZERO,
            Some(d) => d.clamp(DEFAULT_LIFETIME, MAX_LIFETIME),
            None => DEFAULT_LIFETIME,
        };
        if let Some(a) = self.allocs.get_mut(&id) {
            // a zero lifetime frees the allocation on the next tick
            a.expires = now + lifetime;
        }
        Self::success(m, &key, |w| {
            w.u32(stun::ATTR_LIFETIME, lifetime.as_secs() as u32);
        })
    }

    fn create_permission(&mut self, client: Client, m: &Message, now: Instant) -> Vec<u8> {
        let (id, key) = match self.owned(client, m) {
            Ok(v) => v,
            Err(e) => return e,
        };
        let peers: SmallVec<[SocketAddr; 4]> = m.xor_addresses(stun::ATTR_XOR_PEER_ADDRESS).flatten().collect();
        if peers.is_empty() {
            return self.error(m, 400, "Bad Request", Some(&key), false);
        }
        // permissions are per IP; the port is checked when relaying
        if !peers.iter().all(|p| self.cfg.policy.local_ips.contains(&p.ip())) {
            return self.error(m, 403, "Forbidden", Some(&key), false);
        }
        let a = self.allocs.get_mut(&id).expect("owned allocation");
        for p in peers {
            match a.permissions.iter_mut().find(|(ip, _)| *ip == p.ip()) {
                Some(e) => e.1 = now + PERMISSION_LIFETIME,
                None => a.permissions.push((p.ip(), now + PERMISSION_LIFETIME)),
            }
        }
        Self::success(m, &key, |_| {})
    }

    fn channel_bind(&mut self, client: Client, m: &Message, now: Instant) -> Vec<u8> {
        let (id, key) = match self.owned(client, m) {
            Ok(v) => v,
            Err(e) => return e,
        };
        let ch = m.get(stun::ATTR_CHANNEL_NUMBER).and_then(|v| v.get(..2)).map(|v| u16::from_be_bytes([v[0], v[1]]));
        let (Some(ch), Some(peer)) = (ch, m.xor_address(stun::ATTR_XOR_PEER_ADDRESS)) else {
            return self.error(m, 400, "Bad Request", Some(&key), false);
        };
        if !(0x4000..=0x7FFF).contains(&ch) {
            return self.error(m, 400, "Bad Request", Some(&key), false);
        }
        if !self.cfg.policy.allows(peer) {
            return self.error(m, 403, "Forbidden", Some(&key), false);
        }
        let a = self.allocs.get_mut(&id).expect("owned allocation");
        // a channel maps to one peer and a peer to one channel
        if a.channels.iter().any(|(c, p, _)| (*c == ch) != (*p == peer)) {
            return self.error(m, 400, "Bad Request", Some(&key), false);
        }
        match a.channels.iter_mut().find(|(c, _, _)| *c == ch) {
            Some(e) => e.2 = now + CHANNEL_LIFETIME,
            None => a.channels.push((ch, peer, now + CHANNEL_LIFETIME)),
        }
        match a.permissions.iter_mut().find(|(ip, _)| *ip == peer.ip()) {
            Some(e) => e.1 = now + PERMISSION_LIFETIME,
            None => a.permissions.push((peer.ip(), now + PERMISSION_LIFETIME)),
        }
        Self::success(m, &key, |_| {})
    }

    // --------------------------------------------------------------- peer

    /// A datagram from `peer` arrived on relay socket `relay`. Writes the
    /// framed packet for the client into `out` and returns the client.
    pub fn on_peer(&self, relay: RelayId, peer: SocketAddr, data: &[u8], now: Instant, out: &mut Vec<u8>) -> Option<Client> {
        let a = self.allocs.get(&relay)?;
        if !a.permitted(peer.ip(), now) {
            return None;
        }
        out.clear();
        match a.channels.iter().find(|(_, p, exp)| *p == peer && *exp > now) {
            Some(&(ch, _, _)) => stun::write_channel_data(out, ch, data, a.client.stream()),
            None => {
                let txid: [u8; 12] = fastrand::u128(..).to_le_bytes()[..12].try_into().ok()?;
                Writer::new(out, stun::DATA, Class::Indication, txid)
                    .xor_address(stun::ATTR_XOR_PEER_ADDRESS, peer)
                    .attr(stun::ATTR_DATA, data);
            }
        }
        Some(a.client)
    }

    // -------------------------------------------------------------- timers

    /// Expire allocations; returns relays whose sockets must be closed.
    pub fn tick(&mut self, now: Instant) -> Vec<RelayId> {
        let expired: Vec<RelayId> = self.allocs.iter().filter(|(_, a)| a.expires <= now).map(|(id, _)| *id).collect();
        for id in &expired {
            if let Some(a) = self.allocs.remove(id) {
                self.by_client.remove(&a.client);
            }
        }
        for a in self.allocs.values_mut() {
            a.permissions.retain(|(_, exp)| *exp > now);
            a.channels.retain(|(_, _, exp)| *exp > now);
        }
        expired
    }

    /// A stream client went away: drop its allocation.
    pub fn client_closed(&mut self, client: Client) -> Option<RelayId> {
        let id = self.by_client.remove(&client)?;
        self.allocs.remove(&id);
        Some(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn server() -> Server {
        let credentials = Credentials::new(HashMap::from([("key".into(), "secret".into())]), 300);
        Server::new(Config {
            realm: crate::REALM.into(),
            credentials,
            nonce_key: [9; 32],
            policy: RelayPolicy { local_ips: vec!["10.0.0.1".parse().unwrap()], media_ports: vec![(7882, 7890)] },
            max_allocations_per_user: 2,
        })
    }

    fn reply(a: ClientAction) -> Vec<u8> {
        match a {
            ClientAction::Reply(b) => b,
            other => panic!("expected reply, got {other:?}"),
        }
    }

    struct Session {
        username: String,
        key: [u8; 16],
        nonce: String,
    }

    fn request(s: &Session, method: u16, txid: u8, f: impl FnOnce(&mut Writer)) -> Vec<u8> {
        let mut out = Vec::new();
        let mut w = Writer::new(&mut out, method, Class::Request, [txid; 12]);
        f(&mut w);
        w.attr(stun::ATTR_USERNAME, s.username.as_bytes())
            .attr(stun::ATTR_REALM, crate::REALM.as_bytes())
            .attr(stun::ATTR_NONCE, s.nonce.as_bytes())
            .integrity(&s.key);
        out
    }

    fn class_of(b: &[u8]) -> (Class, Option<u16>) {
        let (m, _) = Message::parse(b).unwrap();
        let code = m.get(stun::ATTR_ERROR_CODE).map(|v| u16::from(v[2]) * 100 + u16::from(v[3]));
        (m.class, code)
    }

    #[test]
    fn allocation_lifecycle() {
        let mut srv = server();
        let now = Instant::now();
        let client =
            Client { transport: Transport::Udp, local: "10.0.0.1:3478".parse().unwrap(), remote: "203.0.113.5:5000".parse().unwrap() };
        let creds = Credentials::new(HashMap::from([("key".into(), "secret".into())]), 300);
        let (username, password) = creds.issue("key", "alice", unix_now()).unwrap();

        // unauthenticated Allocate → 401 with realm + nonce
        let mut out = Vec::new();
        Writer::new(&mut out, stun::ALLOCATE, Class::Request, [1; 12]).attr(stun::ATTR_REQUESTED_TRANSPORT, &[UDP, 0, 0, 0]);
        let r = reply(srv.on_client(client, &out, now));
        let (m, _) = Message::parse(&r).unwrap();
        assert_eq!(class_of(&r), (Class::Error, Some(401)));
        let nonce = m.string(stun::ATTR_NONCE).unwrap().to_owned();
        let key = stun::long_term_key(&username, crate::REALM, &password);
        let s = Session { username, key, nonce };

        // wrong password → 401
        let bad = Session { key: stun::long_term_key(&s.username, crate::REALM, "x"), ..Session { ..s_clone(&s) } };
        let req = request(&bad, stun::ALLOCATE, 2, |w| {
            w.attr(stun::ATTR_REQUESTED_TRANSPORT, &[UDP, 0, 0, 0]);
        });
        assert_eq!(class_of(&reply(srv.on_client(client, &req, now))), (Class::Error, Some(401)));

        // TCP relay → 442
        let req = request(&s, stun::ALLOCATE, 3, |w| {
            w.attr(stun::ATTR_REQUESTED_TRANSPORT, &[6, 0, 0, 0]);
        });
        assert_eq!(class_of(&reply(srv.on_client(client, &req, now))), (Class::Error, Some(442)));

        // good Allocate → bind a relay → success with relayed address
        let req = request(&s, stun::ALLOCATE, 4, |w| {
            w.attr(stun::ATTR_REQUESTED_TRANSPORT, &[UDP, 0, 0, 0]);
        });
        let ClientAction::Allocate { relay, ipv6: false } = srv.on_client(client, &req, now) else { panic!() };
        let relayed: SocketAddr = "10.0.0.1:30001".parse().unwrap();
        let (to, r) = srv.relay_ready(relay, Some(relayed), now).unwrap();
        assert_eq!(to, client);
        let (m, _) = Message::parse(&r).unwrap();
        assert_eq!(m.class, Class::Success);
        assert_eq!(m.xor_address(stun::ATTR_XOR_RELAYED_ADDRESS), Some(relayed));
        assert!(m.check_integrity(&s.key));
        // retransmission gets the same answer, a new transaction a 437
        assert_eq!(reply(srv.on_client(client, &req, now)), r);
        let again = request(&s, stun::ALLOCATE, 5, |w| {
            w.attr(stun::ATTR_REQUESTED_TRANSPORT, &[UDP, 0, 0, 0]);
        });
        assert_eq!(class_of(&reply(srv.on_client(client, &again, now))), (Class::Error, Some(437)));

        // permissions: only this node's media
        let sfu: SocketAddr = "10.0.0.1:7882".parse().unwrap();
        let req = request(&s, stun::CREATE_PERMISSION, 6, |w| {
            w.xor_address(stun::ATTR_XOR_PEER_ADDRESS, "8.8.8.8:53".parse().unwrap());
        });
        assert_eq!(class_of(&reply(srv.on_client(client, &req, now))), (Class::Error, Some(403)));
        let req = request(&s, stun::CREATE_PERMISSION, 7, |w| {
            w.xor_address(stun::ATTR_XOR_PEER_ADDRESS, sfu);
        });
        assert_eq!(class_of(&reply(srv.on_client(client, &req, now))), (Class::Success, None));

        // Send indication → relayed; to a non-media port → dropped
        let mut ind = Vec::new();
        Writer::new(&mut ind, stun::SEND, Class::Indication, [8; 12])
            .xor_address(stun::ATTR_XOR_PEER_ADDRESS, sfu)
            .attr(stun::ATTR_DATA, b"hello");
        match srv.on_client(client, &ind, now) {
            ClientAction::Relay { relay: r, peer, data } => assert_eq!((r, peer, data), (relay, sfu, &b"hello"[..])),
            other => panic!("{other:?}"),
        }
        let mut ind = Vec::new();
        Writer::new(&mut ind, stun::SEND, Class::Indication, [9; 12])
            .xor_address(stun::ATTR_XOR_PEER_ADDRESS, "10.0.0.1:22".parse().unwrap())
            .attr(stun::ATTR_DATA, b"x");
        assert!(matches!(srv.on_client(client, &ind, now), ClientAction::None));

        // peer → client without a channel: Data indication
        let mut buf = Vec::new();
        assert_eq!(srv.on_peer(relay, sfu, b"pong", now, &mut buf), Some(client));
        {
            let (m, _) = Message::parse(&buf).unwrap();
            assert_eq!((m.method, m.class), (stun::DATA, Class::Indication));
            assert_eq!(m.get(stun::ATTR_DATA), Some(&b"pong"[..]));
        }
        // unknown peers are filtered
        assert_eq!(srv.on_peer(relay, "10.0.0.9:7882".parse().unwrap(), b"x", now, &mut buf), None);

        // channel bind → ChannelData both ways
        let req = request(&s, stun::CHANNEL_BIND, 10, |w| {
            w.attr(stun::ATTR_CHANNEL_NUMBER, &[0x40, 0x01, 0, 0]).xor_address(stun::ATTR_XOR_PEER_ADDRESS, sfu);
        });
        assert_eq!(class_of(&reply(srv.on_client(client, &req, now))), (Class::Success, None));
        let mut cd = Vec::new();
        stun::write_channel_data(&mut cd, 0x4001, b"media", false);
        match srv.on_client(client, &cd, now) {
            ClientAction::Relay { peer, data, .. } => assert_eq!((peer, data), (sfu, &b"media"[..])),
            other => panic!("{other:?}"),
        }
        assert_eq!(srv.on_peer(relay, sfu, b"back", now, &mut buf), Some(client));
        assert_eq!(stun::parse_channel_data(&buf, false).map(|(c, d, _)| (c, d.to_vec())), Some((0x4001, b"back".to_vec())));

        // quota: 2 per user
        let other = Client { remote: "203.0.113.5:5001".parse().unwrap(), ..client };
        let req = request(&s, stun::ALLOCATE, 11, |w| {
            w.attr(stun::ATTR_REQUESTED_TRANSPORT, &[UDP, 0, 0, 0]);
        });
        assert!(matches!(srv.on_client(other, &req, now), ClientAction::Allocate { .. }));
        let third = Client { remote: "203.0.113.5:5002".parse().unwrap(), ..client };
        assert_eq!(class_of(&reply(srv.on_client(third, &req, now))), (Class::Error, Some(486)));

        // refresh with lifetime 0 frees the allocation on the next tick
        let req = request(&s, stun::REFRESH, 12, |w| {
            w.u32(stun::ATTR_LIFETIME, 0);
        });
        assert_eq!(class_of(&reply(srv.on_client(client, &req, now))), (Class::Success, None));
        assert!(srv.tick(now).contains(&relay));
        assert!(srv.on_peer(relay, sfu, b"x", now, &mut buf).is_none());
    }

    fn s_clone(s: &Session) -> Session {
        Session { username: s.username.clone(), key: s.key, nonce: s.nonce.clone() }
    }

    /// Authenticated requests of every method with random attributes, plus
    /// mutated and random datagrams/streams (release builds abort on panic).
    #[test]
    fn fuzz_client_messages() {
        let iters = std::env::var("FUZZ_ITERS").ok().and_then(|v| v.parse().ok()).unwrap_or(30_000usize);
        let seed = std::env::var("FUZZ_SEED").ok().and_then(|v| v.parse().ok()).unwrap_or_else(|| fastrand::u64(..));
        eprintln!("fuzz seed {seed}");
        let mut rng = fastrand::Rng::with_seed(seed);
        let mut srv = server();
        let mut now = Instant::now();
        let creds = Credentials::new(HashMap::from([("key".into(), "secret".into())]), 300);
        let (username, password) = creds.issue("key", "alice", unix_now()).unwrap();
        let udp = Client { transport: Transport::Udp, local: "10.0.0.1:3478".parse().unwrap(), remote: "203.0.113.5:5000".parse().unwrap() };
        let tcp = Client { transport: Transport::Stream(1), ..udp };
        let mut out = Vec::new();
        Writer::new(&mut out, stun::ALLOCATE, Class::Request, [1; 12]).attr(stun::ATTR_REQUESTED_TRANSPORT, &[UDP, 0, 0, 0]);
        let r = reply(srv.on_client(udp, &out, now));
        let (m, _) = Message::parse(&r).unwrap();
        let nonce = m.string(stun::ATTR_NONCE).unwrap().to_owned();
        let s = Session { key: stun::long_term_key(&username, crate::REALM, &password), username, nonce };
        let methods = [stun::BINDING, stun::ALLOCATE, stun::REFRESH, stun::SEND, stun::CREATE_PERMISSION, stun::CHANNEL_BIND, 0x3ff];
        let attrs = [
            stun::ATTR_CHANNEL_NUMBER,
            stun::ATTR_LIFETIME,
            stun::ATTR_XOR_PEER_ADDRESS,
            stun::ATTR_DATA,
            stun::ATTR_REQUESTED_ADDRESS_FAMILY,
            stun::ATTR_EVEN_PORT,
            stun::ATTR_REQUESTED_TRANSPORT,
            stun::ATTR_DONT_FRAGMENT,
            stun::ATTR_RESERVATION_TOKEN,
            0x7777,
        ];
        let peers: [SocketAddr; 3] = ["10.0.0.1:7882".parse().unwrap(), "8.8.8.8:53".parse().unwrap(), "[::1]:7882".parse().unwrap()];
        let mut corpus: Vec<Vec<u8>> = vec![out];
        let mut relays = Vec::new();
        for i in 0..iters {
            let buf = match rng.u8(..4) {
                0 => {
                    let method = methods[rng.usize(..methods.len())];
                    request(&s, method, rng.u8(..), |w| {
                        for _ in 0..rng.usize(..4) {
                            let t = attrs[rng.usize(..attrs.len())];
                            if t == stun::ATTR_XOR_PEER_ADDRESS {
                                w.xor_address(t, peers[rng.usize(..peers.len())]);
                            } else {
                                let v: Vec<u8> = (0..rng.usize(..12)).map(|_| rng.u8(..)).collect();
                                w.attr(t, &v);
                            }
                        }
                    })
                }
                1 => {
                    let mut b = corpus[rng.usize(..corpus.len())].clone();
                    for _ in 0..rng.usize(1..5) {
                        if !b.is_empty() {
                            let j = rng.usize(..b.len());
                            b[j] = rng.u8(..);
                        }
                    }
                    if rng.bool() {
                        b.truncate(rng.usize(..=b.len()));
                    }
                    b
                }
                2 => {
                    // ChannelData
                    let mut b = vec![0x40 | rng.u8(..0x3f), rng.u8(..), 0, 0];
                    let n = rng.usize(..64);
                    b[2..4].copy_from_slice(&(n as u16).to_be_bytes());
                    b.extend((0..rng.usize(..80)).map(|_| rng.u8(..)));
                    b
                }
                _ => (0..rng.usize(..300)).map(|_| rng.u8(..)).collect(),
            };
            let client = if rng.bool() { udp } else { tcp };
            if let ClientAction::Allocate { relay, .. } = srv.on_client(client, &buf, now) {
                let addr: SocketAddr = format!("10.0.0.1:{}", 30000 + (i % 1000)).parse().unwrap();
                let _ = srv.relay_ready(relay, rng.bool().then_some(addr), now);
                relays.push(relay);
            }
            let _ = stun::parse_channel_data(&buf, rng.bool());
            if let Some(&relay) = relays.last() {
                let mut sink = Vec::new();
                let _ = srv.on_peer(relay, peers[rng.usize(..peers.len())], &buf, now, &mut sink);
            }
            if corpus.len() < 64 {
                corpus.push(buf);
            }
            now += Duration::from_millis(rng.u64(..5000));
            if i % 100 == 0 {
                let _ = srv.tick(now);
            }
        }
    }

    #[test]
    fn binding_and_stale_nonce() {
        let mut srv = server();
        let now = Instant::now();
        let client =
            Client { transport: Transport::Udp, local: "10.0.0.1:3478".parse().unwrap(), remote: "198.51.100.7:4000".parse().unwrap() };
        let mut out = Vec::new();
        Writer::new(&mut out, stun::BINDING, Class::Request, [3; 12]);
        let r = reply(srv.on_client(client, &out, now));
        let (m, _) = Message::parse(&r).unwrap();
        assert_eq!(m.xor_address(stun::ATTR_XOR_MAPPED_ADDRESS), Some(client.remote));

        let creds = Credentials::new(HashMap::from([("key".into(), "secret".into())]), 300);
        let (username, password) = creds.issue("key", "bob", unix_now()).unwrap();
        let s = Session { key: stun::long_term_key(&username, crate::REALM, &password), username, nonce: "0".repeat(32) };
        let req = request(&s, stun::ALLOCATE, 4, |w| {
            w.attr(stun::ATTR_REQUESTED_TRANSPORT, &[UDP, 0, 0, 0]);
        });
        assert_eq!(class_of(&reply(srv.on_client(client, &req, now))), (Class::Error, Some(438)));
    }
}
