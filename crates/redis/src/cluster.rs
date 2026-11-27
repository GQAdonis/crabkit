//! Redis Cluster: hash-slot routing with MOVED/ASK redirection handling.

use std::cell::RefCell;
use std::collections::HashMap;

use redis_protocol::redis_keyslot;

use crate::conn::Conn;
use crate::value::Value;
use crate::{Error, Options, encode};

const MAX_REDIRECTS: usize = 5;

pub struct Cluster {
    opts: Options,
    seeds: Vec<String>,
    /// sorted, non-overlapping (start, end, master address)
    slots: RefCell<Vec<(u16, u16, String)>>,
    conns: RefCell<HashMap<String, Conn>>,
}

enum Redirect {
    Moved(u16, String),
    Ask(String),
}

fn redirect(v: &Value) -> Option<Redirect> {
    let Value::Error(e) = v else { return None };
    let mut parts = e.split_whitespace();
    let kind = parts.next()?;
    let slot: u16 = parts.next()?.parse().ok()?;
    let addr = parts.next()?.to_owned();
    match kind {
        "MOVED" => Some(Redirect::Moved(slot, addr)),
        "ASK" => Some(Redirect::Ask(addr)),
        _ => None,
    }
}

impl Cluster {
    pub async fn connect(opts: Options) -> Result<Self, Error> {
        let c = Self {
            seeds: opts.cluster_addresses.clone(),
            opts,
            slots: RefCell::new(Vec::new()),
            conns: RefCell::new(HashMap::new()),
        };
        c.refresh().await?;
        Ok(c)
    }

    fn conn(&self, addr: &str) -> Conn {
        self.conns.borrow_mut().entry(addr.to_owned()).or_insert_with(|| Conn::spawn(addr.to_owned(), self.opts.clone())).clone()
    }

    /// Reload the slot map from any reachable node (`CLUSTER SLOTS`).
    pub async fn refresh(&self) -> Result<(), Error> {
        let mut candidates: Vec<String> = self.slots.borrow().iter().map(|(_, _, a)| a.clone()).collect();
        candidates.extend(self.seeds.iter().cloned());
        candidates.dedup();
        let mut last = Error::Connection("no cluster nodes".into());
        for addr in candidates {
            match self.conn(&addr).cmd(&[b"CLUSTER", b"SLOTS"]).await {
                Ok(Value::Array(ranges)) => {
                    let mut map = Vec::with_capacity(ranges.len());
                    for r in ranges {
                        let Value::Array(r) = r else { continue };
                        let (Some(start), Some(end)) = (r.first().and_then(Value::as_int), r.get(1).and_then(Value::as_int)) else {
                            continue;
                        };
                        let Some(Value::Array(master)) = r.get(2) else { continue };
                        let (Some(ip), Some(port)) =
                            (master.first().cloned().and_then(Value::into_bytes), master.get(1).and_then(Value::as_int))
                        else {
                            continue;
                        };
                        let mut ip = String::from_utf8_lossy(&ip).into_owned();
                        if ip.is_empty() {
                            ip = addr.rsplit_once(':').map(|(h, _)| h.to_owned()).unwrap_or_default();
                        }
                        map.push((start as u16, end as u16, format!("{ip}:{port}")));
                    }
                    map.sort_by_key(|(s, _, _)| *s);
                    *self.slots.borrow_mut() = map;
                    return Ok(());
                }
                Ok(Value::Error(e)) => last = Error::Server(e),
                Ok(_) => last = Error::Unexpected,
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    fn addr_for_slot(&self, slot: u16) -> Option<String> {
        let slots = self.slots.borrow();
        let i = slots.partition_point(|(start, _, _)| *start <= slot);
        let (start, end, addr) = slots.get(i.checked_sub(1)?)?;
        (slot >= *start && slot <= *end).then(|| addr.clone())
    }

    pub async fn cmd(&self, args: &[&[u8]]) -> Result<Value, Error> {
        // EVAL/EVALSHA name their keys after the script and key count
        let key = match args.first() {
            Some(c) if c.eq_ignore_ascii_case(b"EVAL") || c.eq_ignore_ascii_case(b"EVALSHA") => args.get(3),
            _ => args.get(1),
        };
        let slot = key.map_or(0, |k| redis_keyslot(k));
        let mut ask: Option<String> = None;
        for _ in 0..MAX_REDIRECTS {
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
                self.conn(&addr).cmd(args).await
            };
            match reply {
                Ok(v) => match redirect(&v) {
                    Some(Redirect::Moved(s, addr)) => {
                        tracing::debug!(slot = s, %addr, "redis MOVED");
                        {
                            let mut slots = self.slots.borrow_mut();
                            slots.retain(|(a, b, _)| !(s >= *a && s <= *b));
                            slots.push((s, s, addr));
                            slots.sort_by_key(|(st, _, _)| *st);
                        }
                        // topology changed: reload in the background of this call
                        let _ = self.refresh().await;
                    }
                    Some(Redirect::Ask(addr)) => ask = Some(addr),
                    None => return Ok(v),
                },
                Err(Error::Connection(_)) => {
                    // node down / failover: reload topology and retry
                    let _ = self.refresh().await;
                }
                Err(e) => return Err(e),
            }
        }
        Err(Error::Connection("too many cluster redirections".into()))
    }
}
