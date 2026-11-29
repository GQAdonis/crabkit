//! Redis Cluster: hash-slot routing with MOVED/ASK redirection handling.

use std::cell::RefCell;
use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::conn::Conn;
use crate::slot::{SLOTS, hash_slot, join_host_port, normalize_addr};
use crate::value::Value;
use crate::{Error, Options, encode};

const MAX_REDIRECTS: usize = 5;
/// A node that failed a command is asked for the topology last for this long
/// (a host that is down without refusing connections costs a connect timeout).
const FAILED_FOR: Duration = Duration::from_secs(10);

/// Sorted, non-overlapping `(start, end, primary address)` ranges.
pub(crate) type SlotTable = Vec<(u16, u16, String)>;

pub struct Cluster {
    opts: Options,
    seeds: Vec<String>,
    slots: RefCell<SlotTable>,
    conns: RefCell<HashMap<String, Conn>>,
    /// nodes that failed recently, and when
    failed: RefCell<HashMap<String, Instant>>,
}

enum Redirect {
    Moved(u16, String),
    Ask(String),
}

fn redirect(v: &Value) -> Option<Redirect> {
    let Value::Error(e) = v else { return None };
    match parse_redirect(e)? {
        (true, slot, addr) => Some(Redirect::Moved(slot, addr)),
        (false, _, addr) => Some(Redirect::Ask(addr)),
    }
}

/// `MOVED <slot> <addr>` / `ASK <slot> <addr>` -> `(moved, slot, addr)`.
pub(crate) fn parse_redirect(e: &str) -> Option<(bool, u16, String)> {
    let mut parts = e.split_whitespace();
    let moved = match parts.next()? {
        "MOVED" => true,
        "ASK" => false,
        _ => return None,
    };
    let slot: u16 = parts.next()?.parse().ok().filter(|s| *s < SLOTS)?;
    let addr = parts.next()?;
    // Redis 7 may print ":port" for "the host you are connected to"; without
    // knowing that host the target is unusable
    if addr.strip_prefix(':').is_some_and(|p| p.bytes().all(|b| b.is_ascii_digit())) {
        return None;
    }
    Some((moved, slot, normalize_addr(addr)))
}

/// Primary owning `slot` in a sorted, non-overlapping slot table.
pub(crate) fn owner(slots: &[(u16, u16, String)], slot: u16) -> Option<&str> {
    let i = slots.partition_point(|(start, _, _)| *start <= slot);
    let (start, end, addr) = slots.get(i.checked_sub(1)?)?;
    (slot >= *start && slot <= *end).then_some(addr.as_str())
}

/// Key/value pairs of a RESP3 map or a flat RESP2 array.
fn fields(v: &Value) -> Vec<(&Value, &Value)> {
    match v {
        Value::Map(m) => m.iter().map(|(k, v)| (k, v)).collect(),
        Value::Array(a) => a.as_chunks::<2>().0.iter().map(|[k, v]| (k, v)).collect(),
        _ => Vec::new(),
    }
}

fn text(v: &Value) -> Option<&str> {
    match v {
        Value::Bytes(b) => std::str::from_utf8(b).ok(),
        _ => None,
    }
}

fn port(v: &Value) -> Option<u16> {
    v.as_int().and_then(|p| u16::try_from(p).ok()).filter(|p| *p > 0)
}

/// A usable host: empty or `?` mean "unknown", i.e. the node we asked.
fn usable(h: Option<&str>) -> Option<&str> {
    h.filter(|h| !h.is_empty() && *h != "?")
}

/// Drop invalid and overlapping entries and sort by start slot.
fn normalize_table(mut map: SlotTable) -> SlotTable {
    map.retain(|(a, b, _)| a <= b && *b < SLOTS);
    map.sort_by_key(|(s, _, _)| *s);
    let mut out: SlotTable = Vec::with_capacity(map.len());
    for e in map {
        if out.last().is_some_and(|(_, end, _)| e.0 <= *end) {
            continue;
        }
        out.push(e);
    }
    out
}

/// Parse a `CLUSTER SHARDS` reply (RESP3 maps or RESP2 flat arrays) into a
/// slot table. Per node, `endpoint` (what ElastiCache/Valkey advertise) wins
/// over `ip`; the plaintext `port` wins over `tls-port`, which is used only
/// for TLS-only nodes (`port` 0). After a failover the failed primary is
/// still listed (`role master`, `health fail`) beside the promoted replica,
/// so a healthy primary wins over one that is not. `None` if the reply
/// names no primary.
pub(crate) fn parse_shards(v: &Value, fallback_host: &str) -> Option<SlotTable> {
    let Value::Array(shards) = v else { return None };
    let mut map = Vec::new();
    let mut primaries = 0;
    for shard in shards {
        let mut ranges: Vec<(u16, u16)> = Vec::new();
        // (address, healthy)
        let mut primary: Option<(String, bool)> = None;
        for (k, v) in fields(shard) {
            match text(k) {
                Some("slots") => {
                    let Value::Array(nums) = v else { continue };
                    let nums: Vec<Option<u16>> = nums.iter().map(|n| n.as_int().and_then(|n| u16::try_from(n).ok())).collect();
                    for pair in nums.as_chunks::<2>().0 {
                        if let [Some(a), Some(b)] = *pair {
                            ranges.push((a, b));
                        }
                    }
                }
                Some("nodes") => {
                    let Value::Array(nodes) = v else { continue };
                    for node in nodes {
                        let (mut ip, mut endpoint, mut plain, mut tls, mut role, mut health) =
                            (None, None, None, None, None, None);
                        for (k, v) in fields(node) {
                            match text(k) {
                                Some("ip") => ip = text(v),
                                Some("endpoint") => endpoint = text(v),
                                Some("port") => plain = port(v),
                                Some("tls-port") => tls = port(v),
                                Some("role") => role = text(v),
                                Some("health") => health = text(v),
                                _ => {}
                            }
                        }
                        if !matches!(role, Some("master" | "primary")) {
                            continue;
                        }
                        let healthy = health.is_none_or(|h| h == "online");
                        if primary.as_ref().is_some_and(|(_, h)| *h || !healthy) {
                            continue;
                        }
                        let host = usable(endpoint).or(usable(ip)).or(usable(Some(fallback_host)));
                        if let (Some(h), Some(p)) = (host, plain.or(tls)) {
                            primary = Some((join_host_port(h, p), healthy));
                        }
                    }
                }
                _ => {}
            }
        }
        if let Some((p, _)) = primary {
            primaries += 1;
            map.extend(ranges.into_iter().map(|(a, b)| (a, b, p.clone())));
        }
    }
    (primaries > 0).then(|| normalize_table(map))
}

/// Parse a `CLUSTER SLOTS` reply: `[[start, end, [host, port, id, ..], replicas..], ..]`.
pub(crate) fn parse_slots(v: &Value, fallback_host: &str) -> Option<SlotTable> {
    let Value::Array(ranges) = v else { return None };
    let mut map = Vec::with_capacity(ranges.len());
    for r in ranges {
        let Value::Array(r) = r else { continue };
        let (Some(start), Some(end)) = (r.first().and_then(Value::as_int), r.get(1).and_then(Value::as_int)) else {
            continue;
        };
        let (Ok(start), Ok(end)) = (u16::try_from(start), u16::try_from(end)) else { continue };
        let Some(Value::Array(master)) = r.get(2) else { continue };
        let host = usable(master.first().and_then(text)).or(usable(Some(fallback_host)));
        let (Some(host), Some(p)) = (host, master.get(1).and_then(port)) else { continue };
        map.push((start, end, join_host_port(host, p)));
    }
    Some(normalize_table(map))
}

impl Cluster {
    pub async fn connect(opts: Options) -> Result<Self, Error> {
        let c = Self {
            seeds: opts.cluster_addresses.clone(),
            opts,
            slots: RefCell::new(Vec::new()),
            conns: RefCell::new(HashMap::new()),
            failed: RefCell::new(HashMap::new()),
        };
        c.refresh().await?;
        Ok(c)
    }

    fn conn(&self, addr: &str) -> Conn {
        self.conns.borrow_mut().entry(addr.to_owned()).or_insert_with(|| Conn::spawn(addr.to_owned(), self.opts.clone())).clone()
    }

    /// Reload the slot map from any reachable node: `CLUSTER SHARDS`
    /// (Redis 7+), falling back to `CLUSTER SLOTS` on older servers.
    pub async fn refresh(&self) -> Result<(), Error> {
        let mut candidates: Vec<String> = Vec::new();
        for addr in self.slots.borrow().iter().map(|(_, _, a)| a).chain(self.seeds.iter()) {
            if !candidates.contains(addr) {
                candidates.push(addr.clone());
            }
        }
        // nodes that just failed go last (stable: otherwise in table order)
        candidates.sort_by_key(|a| self.recently_failed(a));
        let mut last = Error::Connection("no cluster nodes".into());
        for addr in candidates {
            let conn = self.conn(&addr);
            let host = addr.rsplit_once(':').map_or("", |(h, _)| h.trim_start_matches('[').trim_end_matches(']'));
            let shards = match conn.cmd(&[b"CLUSTER", b"SHARDS"]).await {
                Ok(v) => parse_shards(&v, host),
                Err(e) => {
                    if matches!(e, Error::Connection(_)) {
                        self.mark_failed(&addr);
                    }
                    last = e;
                    continue;
                }
            };
            let map = match shards {
                Some(m) => Ok(m),
                // pre-7.0 server (unknown command) or an unparsable reply
                None => match conn.cmd(&[b"CLUSTER", b"SLOTS"]).await {
                    Ok(Value::Error(e)) => Err(Error::Server(e)),
                    Ok(v) => parse_slots(&v, host).ok_or(Error::Unexpected),
                    Err(e) => Err(e),
                },
            };
            match map {
                Ok(map) => {
                    // drop connections to nodes that serve no slot any more (a
                    // failed primary): their drivers stop reconnecting
                    self.conns.borrow_mut().retain(|a, _| map.iter().any(|(_, _, o)| o == a));
                    *self.slots.borrow_mut() = map;
                    return Ok(());
                }
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    fn mark_failed(&self, addr: &str) {
        let mut failed = self.failed.borrow_mut();
        let now = Instant::now();
        failed.retain(|_, at| now.duration_since(*at) < FAILED_FOR);
        failed.insert(addr.to_owned(), now);
    }

    fn recently_failed(&self, addr: &str) -> bool {
        self.failed.borrow().get(addr).is_some_and(|at| at.elapsed() < FAILED_FOR)
    }

    pub(crate) fn addr_for_slot(&self, slot: u16) -> Option<String> {
        owner(&self.slots.borrow(), slot).map(str::to_owned)
    }

    /// Copy of the current slot table.
    pub(crate) fn slots_snapshot(&self) -> SlotTable {
        self.slots.borrow().clone()
    }

    /// Record a `MOVED` redirection: `slot` is now served by `addr`.
    pub(crate) fn note_moved(&self, slot: u16, addr: String) {
        let mut slots = self.slots.borrow_mut();
        if owner(&slots, slot) == Some(addr.as_str()) {
            return;
        }
        *slots = with_slot_moved(std::mem::take(&mut *slots), slot, addr);
    }

    pub async fn cmd(&self, args: &[&[u8]]) -> Result<Value, Error> {
        // EVAL/EVALSHA name their keys after the script and key count
        let key = match args.first() {
            Some(c) if c.eq_ignore_ascii_case(b"EVAL") || c.eq_ignore_ascii_case(b"EVALSHA") => args.get(3),
            _ => args.get(1),
        };
        let slot = key.map_or(0, |k| hash_slot(k));
        let mut ask: Option<String> = None;
        for attempt in 0..MAX_REDIRECTS {
            let mut target = None;
            let reply = if let Some(addr) = ask.take() {
                // ASKING must immediately precede the command on that node
                let mut buf = Vec::with_capacity(64);
                encode(&[b"ASKING"], &mut buf);
                encode(args, &mut buf);
                self.conn(&addr).raw(buf, 2).await.map(|mut v| v.pop().unwrap_or(Value::Nil))
            } else {
                let addr = match self.addr_for_slot(slot) {
                    Some(a) => a,
                    None => {
                        self.refresh().await?;
                        self.addr_for_slot(slot).ok_or_else(|| Error::Connection(format!("no node for slot {slot}")))?
                    }
                };
                target = Some(addr.clone());
                self.conn(&addr).cmd(args).await
            };
            match reply {
                Ok(v) => match redirect(&v) {
                    Some(Redirect::Moved(s, addr)) => {
                        tracing::debug!(slot = s, %addr, "redis MOVED");
                        self.note_moved(s, addr);
                        // topology changed: reload in the background of this call
                        let _ = self.refresh().await;
                    }
                    Some(Redirect::Ask(addr)) => ask = Some(addr),
                    None => return Ok(v),
                },
                Err(Error::Connection(_)) => {
                    // node down / failover: reload topology and retry, backing
                    // off so a command can ride out a replica's promotion
                    if let Some(addr) = target {
                        self.mark_failed(&addr);
                    }
                    let _ = self.refresh().await;
                    if attempt + 1 < MAX_REDIRECTS {
                        compio::time::sleep(Duration::from_millis(50 << attempt)).await;
                    }
                }
                Err(e) => return Err(e),
            }
        }
        Err(Error::Connection("too many cluster redirections".into()))
    }
}

/// `slots` with `slot` reassigned to `addr`, splitting the range that held
/// it so its neighbours keep their owner.
pub(crate) fn with_slot_moved(slots: SlotTable, slot: u16, addr: String) -> SlotTable {
    let mut next = Vec::with_capacity(slots.len() + 2);
    for (a, b, owner) in slots {
        if slot < a || slot > b {
            next.push((a, b, owner));
            continue;
        }
        if a < slot {
            next.push((a, slot - 1, owner.clone()));
        }
        if slot < b {
            next.push((slot + 1, b, owner));
        }
    }
    next.push((slot, slot, addr));
    next.sort_by_key(|(st, _, _)| *st);
    next
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(s: &str) -> Value {
        Value::Bytes(s.as_bytes().to_vec())
    }

    fn node3(ip: &str, port: i64, role: &str, extra: Vec<(Value, Value)>) -> Value {
        let mut m = vec![(b("id"), b("abc")), (b("port"), Value::Int(port)), (b("ip"), b(ip)), (b("role"), b(role))];
        m.extend(extra);
        m.push((b("health"), b("online")));
        Value::Map(m)
    }

    #[test]
    fn parses_cluster_shards_resp3() {
        let shards = Value::Array(vec![
            Value::Map(vec![
                (b("slots"), Value::Array(vec![Value::Int(0), Value::Int(5460), Value::Int(10923), Value::Int(10923)])),
                (
                    b("nodes"),
                    Value::Array(vec![
                        node3("10.0.0.2", 7001, "replica", vec![]),
                        node3("10.0.0.1", 7000, "master", vec![(b("endpoint"), b("10.0.0.1"))]),
                    ]),
                ),
            ]),
            Value::Map(vec![
                (b("slots"), Value::Array(vec![Value::Int(5461), Value::Int(10922)])),
                (b("nodes"), Value::Array(vec![node3("10.0.0.3", 7002, "master", vec![])])),
            ]),
            // a shard without a primary (mid-failover) contributes nothing
            Value::Map(vec![
                (b("slots"), Value::Array(vec![Value::Int(10924), Value::Int(16383)])),
                (b("nodes"), Value::Array(vec![node3("10.0.0.4", 7003, "replica", vec![])])),
            ]),
        ]);
        let t = parse_shards(&shards, "seed").unwrap();
        assert_eq!(
            t,
            vec![
                (0, 5460, "10.0.0.1:7000".to_owned()),
                (5461, 10922, "10.0.0.3:7002".to_owned()),
                (10923, 10923, "10.0.0.1:7000".to_owned()),
            ]
        );
        assert_eq!(owner(&t, 10923), Some("10.0.0.1:7000"));
        assert_eq!(owner(&t, 10924), None);
    }

    #[test]
    fn failed_primary_loses_to_the_promoted_replica() {
        // as Redis lists a shard right after a failover: the old primary
        // first, still `master` but `health fail`
        let failed = Value::Map(vec![
            (b("port"), Value::Int(7102)),
            (b("ip"), b("127.0.0.1")),
            (b("role"), b("master")),
            (b("health"), b("fail")),
        ]);
        let shards = Value::Array(vec![Value::Map(vec![
            (b("slots"), Value::Array(vec![Value::Int(0), Value::Int(16383)])),
            (b("nodes"), Value::Array(vec![failed.clone(), node3("127.0.0.1", 7105, "master", vec![])])),
        ])]);
        let t = parse_shards(&shards, "seed").unwrap();
        assert_eq!(t, vec![(0, 16383, "127.0.0.1:7105".to_owned())]);
        // only the failed primary (no replica promoted yet): keep it
        let shards = Value::Array(vec![Value::Map(vec![
            (b("slots"), Value::Array(vec![Value::Int(0), Value::Int(16383)])),
            (b("nodes"), Value::Array(vec![failed])),
        ])]);
        assert_eq!(parse_shards(&shards, "seed").unwrap(), vec![(0, 16383, "127.0.0.1:7102".to_owned())]);
    }

    #[test]
    fn parses_cluster_shards_resp2_endpoint_and_tls_port() {
        // RESP2: flat key/value arrays; ElastiCache-style endpoint hostname
        let flat = |kv: Vec<(&str, Value)>| Value::Array(kv.into_iter().flat_map(|(k, v)| [b(k), v]).collect());
        let shards = Value::Array(vec![
            flat(vec![
                ("slots", Value::Array(vec![b("0"), b("8191")])),
                (
                    "nodes",
                    Value::Array(vec![flat(vec![
                        ("id", b("x")),
                        ("port", Value::Int(6379)),
                        ("tls-port", Value::Int(6380)),
                        ("ip", b("172.31.0.5")),
                        ("endpoint", b("shard-0001.cache.amazonaws.com")),
                        ("role", b("primary")),
                    ])]),
                ),
            ]),
            flat(vec![
                ("slots", Value::Array(vec![Value::Int(8192), Value::Int(16383)])),
                (
                    "nodes",
                    Value::Array(vec![flat(vec![
                        // TLS-only node: plaintext port 0
                        ("port", Value::Int(0)),
                        ("tls-port", Value::Int(6380)),
                        ("ip", b("172.31.0.6")),
                        ("endpoint", b("?")),
                        ("role", b("master")),
                    ])]),
                ),
            ]),
        ]);
        let t = parse_shards(&shards, "seed").unwrap();
        assert_eq!(
            t,
            vec![
                (0, 8191, "shard-0001.cache.amazonaws.com:6379".to_owned()),
                (8192, 16383, "172.31.0.6:6380".to_owned()),
            ]
        );
    }

    #[test]
    fn shards_without_primary_or_error_fall_back() {
        assert_eq!(parse_shards(&Value::Error("ERR unknown subcommand 'SHARDS'".into()), "h"), None);
        assert_eq!(parse_shards(&Value::Array(vec![]), "h"), None);
        // garbage never panics
        let junk = Value::Array(vec![Value::Int(1), Value::Map(vec![(b("slots"), Value::Int(3))]), Value::Array(vec![b("nodes")])]);
        assert_eq!(parse_shards(&junk, "h"), None);
    }

    #[test]
    fn parses_cluster_slots() {
        let r = |a: i64, z: i64, host: &str, port: i64| {
            Value::Array(vec![
                Value::Int(a),
                Value::Int(z),
                Value::Array(vec![b(host), Value::Int(port), b("id")]),
                Value::Array(vec![b("10.9.9.9"), Value::Int(1), b("replica")]),
            ])
        };
        let v = Value::Array(vec![
            r(5461, 10922, "10.0.0.2", 7001),
            r(0, 5460, "", 7000),
            r(10923, 16383, "?", 7002),
            r(10000, 12000, "10.0.0.9", 7009), // overlaps: dropped
            r(1, 70000, "x", 1),               // out of range: dropped
            Value::Array(vec![Value::Int(1)]),
        ]);
        let t = parse_slots(&v, "seed.local").unwrap();
        assert_eq!(
            t,
            vec![
                (0, 5460, "seed.local:7000".to_owned()),
                (5461, 10922, "10.0.0.2:7001".to_owned()),
                (10923, 16383, "seed.local:7002".to_owned()),
            ]
        );
    }

    #[test]
    fn redirects() {
        assert_eq!(parse_redirect("MOVED 3999 127.0.0.1:6381"), Some((true, 3999, "127.0.0.1:6381".into())));
        assert_eq!(parse_redirect("ASK 3999 ::1:6381"), Some((false, 3999, "[::1]:6381".into())));
        assert_eq!(parse_redirect("MOVED 99999 127.0.0.1:6381"), None);
        assert_eq!(parse_redirect("MOVED 1 :6381"), None);
        assert_eq!(parse_redirect("MOVED"), None);
        assert_eq!(parse_redirect("ERR CROSSSLOT"), None);
    }

    #[test]
    fn moved_splits_ranges() {
        let t = vec![(0, 100, "a".to_owned()), (101, 200, "b".to_owned())];
        let t = with_slot_moved(t, 50, "c".into());
        assert_eq!(t, vec![(0, 49, "a".into()), (50, 50, "c".into()), (51, 100, "a".into()), (101, 200, "b".into())]);
        let t = with_slot_moved(t, 0, "c".into());
        assert_eq!(owner(&t, 0), Some("c"));
        assert_eq!(owner(&t, 1), Some("a"));
        let t = with_slot_moved(t, 200, "d".into());
        assert_eq!(owner(&t, 199), Some("b"));
        assert_eq!(owner(&t, 200), Some("d"));
        // a slot nobody owned yet
        let t = with_slot_moved(t, 300, "e".into());
        assert_eq!(owner(&t, 300), Some("e"));
        assert_eq!(owner(&t, 301), None);
    }
}
