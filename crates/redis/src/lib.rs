//! Redis client for compio shards: standalone, Sentinel and Cluster.
//!
//! - **Protocol**: RESP3 via `HELLO 3` with automatic RESP2 fallback.
//! - **Pipelining**: one driver task per server connection writes every queued
//!   command in a single syscall and matches replies in order.
//! - **Sentinel**: the primary is resolved from the configured sentinels and
//!   re-checked every second (as sockudo does); on failover the connection is
//!   swapped so the next command reaches the new primary.
//! - **Cluster**: CRC16 hash-slot routing (`{hashtag}` aware), `MOVED`/`ASK`
//!   redirections, topology refresh on failures, startup discovery with backoff.
//! - **Sharded pub/sub** (Redis 7+): [`Client::sharded_pubsub`] and
//!   [`Client::spublish`] use `SSUBSCRIBE`/`SPUBLISH` routed to the primary
//!   owning each channel's slot, so a message only crosses the shard that owns
//!   it instead of being broadcast over the whole cluster bus. Outside a
//!   cluster they fall back to classic `SUBSCRIBE`/`PUBLISH`.

mod cluster;
mod conn;
mod pubsub;
mod sharded;
mod slot;
mod value;

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

pub use cluster::Cluster;
pub use conn::{Conn, Protocol};
pub use pubsub::{Message, PubSub};
pub use slot::hash_slot;
pub use value::Value;

const SENTINEL_CHECK_INTERVAL: Duration = Duration::from_secs(1);
const SENTINEL_QUERY_TIMEOUT: Duration = Duration::from_secs(2);
const CLUSTER_CONNECT_ATTEMPTS: u32 = 8;
const CLUSTER_CONNECT_BASE_DELAY: Duration = Duration::from_millis(200);

/// Commands that failed on a connection error or timeout (all clients).
pub static CONNECTION_ERRORS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Pub/sub messages dropped because a receiver fell more than a high-water
/// mark behind (stalled consumer), across all subscriptions (classic and
/// sharded).
pub static PUBSUB_DROPPED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[derive(Debug, thiserror::Error, Clone)]
pub enum Error {
    #[error("redis connection unavailable: {0}")]
    Connection(String),
    #[error("redis error: {0}")]
    Server(String),
    #[error("unexpected redis reply")]
    Unexpected,
}

/// Connection settings (mirrors LiveKit's `redis:` config section).
#[derive(Debug, Clone, Default)]
pub struct Options {
    pub address: String,
    pub username: String,
    pub password: String,
    pub db: u32,
    pub cluster_addresses: Vec<String>,
    pub sentinel_master_name: String,
    pub sentinel_addresses: Vec<String>,
    pub sentinel_username: String,
    pub sentinel_password: String,
}

/// Encode a command as a RESP array of bulk strings (valid for RESP2 and RESP3).
pub fn encode(args: &[&[u8]], out: &mut Vec<u8>) {
    use std::io::Write;
    let _ = write!(out, "*{}\r\n", args.len());
    for a in args {
        let _ = write!(out, "${}\r\n", a.len());
        out.extend_from_slice(a);
        out.extend_from_slice(b"\r\n");
    }
}

enum Inner {
    Single(Conn),
    Sentinel(Rc<SentinelState>),
    Cluster(Rc<Cluster>),
}

struct SentinelState {
    opts: Options,
    master: RefCell<(String, Conn)>,
}

/// Shard-local client handle (cheap to clone).
#[derive(Clone)]
pub struct Client {
    inner: Rc<Inner>,
    opts: Rc<Options>,
}

impl Client {
    /// Connect according to `opts`: cluster if `cluster_addresses` is set,
    /// Sentinel if `sentinel_master_name` is set, standalone otherwise.
    pub async fn connect(opts: Options) -> Result<Self, Error> {
        let inner = if !opts.cluster_addresses.is_empty() {
            let mut delay = CLUSTER_CONNECT_BASE_DELAY;
            let mut attempt = 0;
            loop {
                match Cluster::connect(opts.clone()).await {
                    Ok(c) => break Inner::Cluster(Rc::new(c)),
                    Err(e) if attempt + 1 < CLUSTER_CONNECT_ATTEMPTS => {
                        tracing::warn!("redis cluster discovery failed (attempt {}): {e}", attempt + 1);
                        compio::time::sleep(delay).await;
                        delay = (delay * 2).min(Duration::from_secs(5));
                        attempt += 1;
                    }
                    Err(e) => return Err(e),
                }
            }
        } else if !opts.sentinel_master_name.is_empty() {
            let addr = resolve_master(&opts).await?;
            let conn = Conn::spawn(addr.clone(), opts.clone());
            let st = Rc::new(SentinelState { opts: opts.clone(), master: RefCell::new((addr, conn)) });
            compio::runtime::spawn(watch_master(Rc::downgrade(&st))).detach();
            Inner::Sentinel(st)
        } else {
            Inner::Single(Conn::spawn(opts.address.clone(), opts.clone()))
        };
        Ok(Self { inner: Rc::new(inner), opts: Rc::new(opts) })
    }

    /// A pub/sub connection to the same deployment, and its message stream.
    pub fn pubsub(&self) -> (PubSub, crossfire::AsyncRx<crossfire::mpsc::List<Message>>) {
        let o = &*self.opts;
        let target = if !o.cluster_addresses.is_empty() {
            pubsub::Target::Cluster(o.cluster_addresses.clone())
        } else if !o.sentinel_master_name.is_empty() {
            pubsub::Target::Sentinel(o.clone())
        } else {
            pubsub::Target::Addr(o.address.clone())
        };
        PubSub::spawn(target, o.clone())
    }

    /// A sharded pub/sub subscription set and its message stream.
    ///
    /// On Redis Cluster every channel is subscribed with `SSUBSCRIBE` on the
    /// primary owning its hash slot (one connection per such primary); the
    /// subscription follows slot migrations and failovers. Publish to these
    /// channels with [`Client::spublish`]. Standalone and Sentinel
    /// deployments get exactly [`Client::pubsub`] (classic `SUBSCRIBE`).
    pub fn sharded_pubsub(&self) -> (PubSub, crossfire::AsyncRx<crossfire::mpsc::List<Message>>) {
        match &*self.inner {
            Inner::Cluster(c) => sharded::spawn(c.clone(), (*self.opts).clone()),
            _ => self.pubsub(),
        }
    }

    pub async fn publish(&self, channel: &str, payload: &[u8]) -> Result<(), Error> {
        self.cmd(&[b"PUBLISH", channel.as_bytes(), payload]).await.map(|_| ())
    }

    /// Publish to a sharded channel: `SPUBLISH` routed by the channel's slot
    /// on Redis Cluster, classic `PUBLISH` elsewhere.
    pub async fn spublish(&self, channel: &str, payload: &[u8]) -> Result<(), Error> {
        let verb: &[u8] = if matches!(&*self.inner, Inner::Cluster(_)) { b"SPUBLISH" } else { b"PUBLISH" };
        self.cmd(&[verb, channel.as_bytes(), payload]).await.map(|_| ())
    }

    /// `SET key value NX PX ms`; `true` if the key was set.
    pub async fn set_nx_px(&self, key: &[u8], value: &[u8], ms: u64) -> Result<bool, Error> {
        let ms = ms.to_string();
        Ok(!matches!(self.cmd(&[b"SET", key, value, b"NX", b"PX", ms.as_bytes()]).await?, Value::Nil))
    }

    pub async fn get(&self, key: &str) -> Result<Option<Vec<u8>>, Error> {
        match self.cmd(&[b"GET", key.as_bytes()]).await? {
            Value::Nil => Ok(None),
            v => v.into_bytes().map(Some).ok_or(Error::Unexpected),
        }
    }

    pub async fn sadd(&self, key: &str, member: &str) -> Result<(), Error> {
        self.cmd(&[b"SADD", key.as_bytes(), member.as_bytes()]).await.map(|_| ())
    }

    pub async fn srem(&self, key: &str, member: &str) -> Result<(), Error> {
        self.cmd(&[b"SREM", key.as_bytes(), member.as_bytes()]).await.map(|_| ())
    }

    pub async fn smembers(&self, key: &str) -> Result<Vec<Vec<u8>>, Error> {
        match self.cmd(&[b"SMEMBERS", key.as_bytes()]).await? {
            Value::Array(v) => Ok(v.into_iter().filter_map(Value::into_bytes).collect()),
            Value::Nil => Ok(Vec::new()),
            _ => Err(Error::Unexpected),
        }
    }

    /// `HMGET`: one entry per field, `None` where missing.
    pub async fn hmget(&self, key: &str, fields: &[&[u8]]) -> Result<Vec<Option<Vec<u8>>>, Error> {
        if fields.is_empty() {
            return Ok(Vec::new());
        }
        let mut args: Vec<&[u8]> = Vec::with_capacity(fields.len() + 2);
        args.push(b"HMGET");
        args.push(key.as_bytes());
        args.extend_from_slice(fields);
        match self.cmd(&args).await? {
            Value::Array(v) => Ok(v.into_iter().map(Value::into_bytes).collect()),
            _ => Err(Error::Unexpected),
        }
    }

    /// `EVAL script numkeys keys... args...` (keys must share a slot in a cluster).
    pub async fn eval(&self, script: &str, keys: &[&[u8]], args: &[&[u8]]) -> Result<Value, Error> {
        let n = keys.len().to_string();
        let mut v: Vec<&[u8]> = Vec::with_capacity(3 + keys.len() + args.len());
        v.push(b"EVAL");
        v.push(script.as_bytes());
        v.push(n.as_bytes());
        v.extend_from_slice(keys);
        v.extend_from_slice(args);
        self.cmd(&v).await
    }

    pub async fn cmd(&self, args: &[&[u8]]) -> Result<Value, Error> {
        let reply = match &*self.inner {
            Inner::Single(c) => c.cmd(args).await?,
            Inner::Sentinel(s) => {
                let conn = s.master.borrow().1.clone();
                conn.cmd(args).await?
            }
            Inner::Cluster(c) => c.cmd(args).await?,
        };
        match reply {
            Value::Error(e) => Err(Error::Server(e)),
            v => Ok(v),
        }
    }

    pub async fn hget(&self, key: &str, field: &str) -> Result<Option<Vec<u8>>, Error> {
        match self.cmd(&[b"HGET", key.as_bytes(), field.as_bytes()]).await? {
            Value::Nil => Ok(None),
            v => v.into_bytes().map(Some).ok_or(Error::Unexpected),
        }
    }

    pub async fn hset(&self, key: &str, field: &str, value: &[u8]) -> Result<(), Error> {
        self.cmd(&[b"HSET", key.as_bytes(), field.as_bytes(), value]).await.map(|_| ())
    }

    /// `true` if the field was created (it did not exist).
    pub async fn hsetnx(&self, key: &str, field: &str, value: &[u8]) -> Result<bool, Error> {
        self.cmd(&[b"HSETNX", key.as_bytes(), field.as_bytes(), value]).await?.as_int().map(|n| n == 1).ok_or(Error::Unexpected)
    }

    pub async fn hdel(&self, key: &str, field: &str) -> Result<(), Error> {
        self.cmd(&[b"HDEL", key.as_bytes(), field.as_bytes()]).await.map(|_| ())
    }

    pub async fn hgetall(&self, key: &str) -> Result<Vec<(Vec<u8>, Vec<u8>)>, Error> {
        self.cmd(&[b"HGETALL", key.as_bytes()]).await?.into_pairs().ok_or(Error::Unexpected)
    }
}

/// One connection per configured sentinel.
fn sentinel_conns(opts: &Options) -> Vec<(String, Conn)> {
    let sopts = Options {
        username: opts.sentinel_username.clone(),
        password: opts.sentinel_password.clone(),
        ..Default::default()
    };
    opts.sentinel_addresses.iter().map(|s| (s.clone(), Conn::spawn(s.clone(), sopts.clone()))).collect()
}

/// Ask each sentinel for the current primary; first answer wins.
pub(crate) async fn resolve_master(opts: &Options) -> Result<String, Error> {
    resolve_master_with(opts, &sentinel_conns(opts)).await
}

async fn resolve_master_with(opts: &Options, conns: &[(String, Conn)]) -> Result<String, Error> {
    use futures_util::FutureExt;
    let mut last = Error::Connection("no sentinels configured".into());
    for (s, conn) in conns {
        let args: [&[u8]; 3] = [b"SENTINEL", b"get-master-addr-by-name", opts.sentinel_master_name.as_bytes()];
        let query = conn.cmd(&args).fuse();
        let timeout = compio::time::sleep(SENTINEL_QUERY_TIMEOUT).fuse();
        futures_util::pin_mut!(query, timeout);
        let reply = futures_util::select_biased! {
            r = query => r,
            _ = timeout => Err(Error::Connection(format!("sentinel {s} timed out"))),
        };
        match reply {
            Ok(Value::Array(v)) if v.len() >= 2 => {
                let host = v[0].clone().into_bytes().map(|b| String::from_utf8_lossy(&b).into_owned());
                let port = v[1].as_int();
                if let (Some(h), Some(p)) = (host, port) {
                    return Ok(format!("{h}:{p}"));
                }
                last = Error::Unexpected;
            }
            Ok(Value::Nil) => last = Error::Server(format!("sentinel {s}: unknown master")),
            Ok(_) => last = Error::Unexpected,
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// Re-resolve the primary every second; swap the connection on failover.
async fn watch_master(state: std::rc::Weak<SentinelState>) {
    // persistent sentinel connections: re-checking every second over fresh
    // connections would cost nodes x cores TCP+HELLO handshakes per second
    let conns = match state.upgrade() {
        Some(st) => sentinel_conns(&st.opts),
        None => return,
    };
    loop {
        compio::time::sleep(SENTINEL_CHECK_INTERVAL).await;
        let Some(st) = state.upgrade() else { return };
        match resolve_master_with(&st.opts, &conns).await {
            Ok(addr) if addr != st.master.borrow().0 => {
                tracing::warn!(new_primary = %addr, "redis sentinel primary changed, reconnecting");
                let conn = Conn::spawn(addr.clone(), st.opts.clone());
                *st.master.borrow_mut() = (addr, conn);
            }
            Ok(_) => {}
            Err(e) => tracing::debug!("sentinel check failed: {e}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_resp() {
        let mut v = Vec::new();
        encode(&[b"HGET", b"k", b"f"], &mut v);
        assert_eq!(v, b"*3\r\n$4\r\nHGET\r\n$1\r\nk\r\n$1\r\nf\r\n");
    }

    #[test]
    fn keyslots_follow_hashtags() {
        assert_eq!(hash_slot(b"{user1000}.following"), hash_slot(b"{user1000}.followers"));
        assert_eq!(hash_slot(b"123456789"), 12739);
    }

    /// Needs a local redis-server on 6379; skipped when unavailable.
    #[compio::test]
    async fn standalone_resp3_roundtrip() {
        if std::net::TcpStream::connect("127.0.0.1:6379").is_err() {
            return;
        }
        let c = Client::connect(Options { address: "127.0.0.1:6379".into(), ..Default::default() }).await.unwrap();
        c.cmd(&[b"DEL", b"crabkit_test"]).await.unwrap();
        assert!(c.hsetnx("crabkit_test", "a", b"1").await.unwrap());
        assert!(!c.hsetnx("crabkit_test", "a", b"2").await.unwrap());
        assert_eq!(c.hget("crabkit_test", "a").await.unwrap(), Some(b"1".to_vec()));
        // pipelining: concurrent commands share one connection
        let futs: Vec<_> = (0..100)
            .map(|i| {
                let c = c.clone();
                async move { c.hset("crabkit_test", &format!("k{i}"), b"v").await }
            })
            .collect();
        futures_util::future::join_all(futs).await.into_iter().for_each(|r| r.unwrap());
        // RESP3 map reply
        assert_eq!(c.hgetall("crabkit_test").await.unwrap().len(), 101);
        c.cmd(&[b"DEL", b"crabkit_test"]).await.unwrap();
    }
}
