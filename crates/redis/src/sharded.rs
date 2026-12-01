//! Redis Cluster sharded pub/sub (`SSUBSCRIBE`, Redis 7+).
//!
//! Classic `PUBLISH` in a cluster is broadcast to every node over the
//! cluster bus, so pub/sub traffic does not scale with the shard count.
//! Sharded channels live in a hash slot like keys: `SPUBLISH` only reaches
//! the shard owning the slot, and subscribers must `SSUBSCRIBE` on that
//! shard's primary.
//!
//! Design:
//! - A **manager** task owns all state: the wanted channels (with their slot,
//!   assigned primary and confirmation state), pending `subscribe` acks, and
//!   one **node** task per primary that owns at least one wanted channel. It
//!   is the only place that creates or drops node tasks, so there is never
//!   more than one connection per primary and a node task is dropped (its
//!   connection closed) exactly when its last channel left.
//! - A node task keeps one dedicated connection (`conn::connect`: timeouts,
//!   keepalive, RESP3 with RESP2 fallback), reconnects with jittered
//!   backoff, re-subscribes its whole channel set on every connect (one
//!   `SSUBSCRIBE` per slot, in bounded chunks, so it can never be
//!   `CROSSSLOT`), PINGs for liveness and delivers `smessage`s straight into
//!   the receiver.
//! - Ownership changes are detected from the server: an **unsolicited
//!   `sunsubscribe`** (Redis 7 sends one when a slot migrated away or the
//!   node was demoted by a failover), a **`-MOVED`/`-ASK`** reply to
//!   `SSUBSCRIBE`, a **lost connection**, or a subscription left
//!   **unconfirmed** for [`CONFIRM_TIMEOUT`]. Each makes the manager refresh
//!   the topology (`CLUSTER SHARDS`, falling back to `CLUSTER SLOTS`;
//!   rate-limited) and **rebalance**: every wanted channel whose slot owner
//!   differs from its current node is unsubscribed there and subscribed on
//!   the owner. Channels that did not move are never touched. `MOVED`
//!   updates the slot table immediately, so it rebalances without waiting
//!   for the refresh. The topology is also refreshed every
//!   [`TOPOLOGY_REFRESH_INTERVAL`], after every [`FAILURE_REFRESH_EVERY`]
//!   consecutive connection failures of a node, and every [`TICK`] while any
//!   subscription is unconfirmed (so a replica's promotion is found within
//!   about a second).
//!
//! A channel moving between primaries is briefly subscribed on both, so a
//! message published at that instant may be delivered twice.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use compio::BufResult;
use compio::io::AsyncReadExt;
use compio::net::TcpStream;
use compio::runtime::JoinHandle;
use crossfire::mpsc::List;
use crossfire::oneshot::TxOneshot;
use crossfire::{AsyncRx, MTx};
use redis_protocol::resp3::decode::complete::decode;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::cluster::{Cluster, SlotTable, owner, parse_redirect};
use crate::conn::jitter;
use crate::pubsub::{
    Ctl, Liveness, Message, PING_INTERVAL, PONG_TIMEOUT, Probe, PubSub, RESUBSCRIBE_CHUNK, chunked, deliver, is_pong,
    write, write_all,
};
use crate::value::Value;
use crate::{Error, Options, encode, hash_slot};

/// Housekeeping period of the manager (confirmation timeouts, periodic refresh).
const TICK: Duration = Duration::from_secs(1);
/// Periodic topology refresh.
pub(crate) const TOPOLOGY_REFRESH_INTERVAL: Duration = Duration::from_secs(30);
/// Minimum spacing of topology refreshes triggered by events.
const MIN_REFRESH_GAP: Duration = Duration::from_millis(250);
/// Minimum spacing of rebalances (bounds a MOVED ping-pong between two nodes
/// that disagree during a failover).
const MIN_REBALANCE_GAP: Duration = Duration::from_millis(100);
/// A subscription not confirmed for this long is sent again (and the
/// topology refreshed).
pub(crate) const CONFIRM_TIMEOUT: Duration = Duration::from_secs(3);
/// Consecutive connection failures of one node that trigger a refresh.
pub(crate) const FAILURE_REFRESH_EVERY: u32 = 3;
const BACKOFF_MIN: Duration = Duration::from_millis(100);
const BACKOFF_MAX: Duration = Duration::from_secs(5);

pub(crate) fn spawn(cluster: Rc<Cluster>, opts: Options) -> (PubSub, AsyncRx<List<Message>>) {
    let (tx, ctl) = crossfire::mpsc::unbounded_async::<Ctl>();
    let (out, msg_rx) = crossfire::mpsc::unbounded_async::<Message>();
    compio::runtime::spawn(run(cluster, opts, ctl, out)).detach();
    (PubSub::from_tx(tx), msg_rx)
}

// ---------------------------------------------------------------------------
// pure routing logic

/// A wanted channel that must be (re)subscribed on `to`, leaving `from`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Move {
    pub ch: Vec<u8>,
    pub from: Option<String>,
    pub to: String,
}

/// Channels (`(name, slot, current node)`) whose slot owner in `table`
/// differs from the node they are on. Channels whose slot has no known owner
/// stay where they are (a momentarily incomplete table must not drop live
/// subscriptions).
pub(crate) fn plan_moves<'a>(chans: impl IntoIterator<Item = (&'a [u8], u16, Option<&'a str>)>, table: &SlotTable) -> Vec<Move> {
    chans
        .into_iter()
        .filter_map(|(ch, slot, cur)| {
            let to = owner(table, slot)?;
            (cur != Some(to)).then(|| Move { ch: ch.to_vec(), from: cur.map(str::to_owned), to: to.to_owned() })
        })
        .collect()
}

/// `SSUBSCRIBE` commands for `chans`: one per slot (multi-channel
/// `SSUBSCRIBE` must stay within one slot), at most `chunk` channels each.
pub(crate) fn ssubscribe_cmds(chans: &[&[u8]], chunk: usize) -> Vec<Vec<u8>> {
    let mut by_slot: BTreeMap<u16, Vec<&[u8]>> = BTreeMap::new();
    for ch in chans {
        by_slot.entry(hash_slot(ch)).or_default().push(ch);
    }
    by_slot.values().flat_map(|v| chunked(b"SSUBSCRIBE", v, chunk)).collect()
}

/// A frame read from a sharded subscription connection.
#[derive(Debug, PartialEq)]
pub(crate) enum Frame {
    Message(Vec<u8>, Vec<u8>),
    Subscribed(Vec<u8>),
    Unsubscribed(Vec<u8>),
    Pong,
    /// `-MOVED` (`moved`) or `-ASK` for `slot`
    Redirect {
        moved: bool,
        slot: u16,
        addr: String,
    },
    Error(String),
    Other,
}

/// Classify a RESP3 push or RESP2 array (`smessage`/`ssubscribe`/
/// `sunsubscribe`), a pong or an error reply.
pub(crate) fn classify(v: Value) -> Frame {
    if is_pong(&v) {
        return Frame::Pong;
    }
    match v {
        Value::Error(e) => match parse_redirect(&e) {
            Some((moved, slot, addr)) => Frame::Redirect { moved, slot, addr },
            None => Frame::Error(e),
        },
        Value::Array(items) => {
            let mut it = items.into_iter();
            let Some(Value::Bytes(kind)) = it.next() else { return Frame::Other };
            let ch = match it.next() {
                Some(Value::Bytes(ch)) => ch,
                _ => return Frame::Other,
            };
            match kind.as_slice() {
                b"smessage" => match it.next().and_then(Value::into_bytes) {
                    Some(payload) => Frame::Message(ch, payload),
                    None => Frame::Other,
                },
                b"ssubscribe" => Frame::Subscribed(ch),
                b"sunsubscribe" => Frame::Unsubscribed(ch),
                _ => Frame::Other,
            }
        }
        _ => Frame::Other,
    }
}

/// Subscription bookkeeping of one node connection.
#[derive(Default)]
pub(crate) struct NodeState {
    /// channels wanted on this node
    channels: FxHashSet<Vec<u8>>,
    /// `SUNSUBSCRIBE`s sent and not yet acknowledged, per channel
    unsub_pending: FxHashMap<Vec<u8>, u32>,
    live: Option<Liveness>,
}

impl NodeState {
    /// Fresh connection: nothing is subscribed server-side yet; returns the
    /// commands re-subscribing everything wanted.
    pub(crate) fn on_connect(&mut self, live: Liveness) -> Vec<Vec<u8>> {
        self.unsub_pending.clear();
        self.live = Some(live);
        let chans: Vec<&[u8]> = self.channels.iter().map(Vec::as_slice).collect();
        ssubscribe_cmds(&chans, RESUBSCRIBE_CHUNK)
    }

    /// Record a command from the manager; returns what to send.
    pub(crate) fn apply(&mut self, cmd: NodeCmd) -> Vec<Vec<u8>> {
        match cmd {
            NodeCmd::Sub(chans) => {
                for ch in &chans {
                    // a re-subscribe supersedes an unsubscribe in flight: its
                    // ack must count as a server-side drop, not be swallowed
                    self.unsub_pending.remove(ch);
                    self.channels.insert(ch.clone());
                }
                let refs: Vec<&[u8]> = chans.iter().map(Vec::as_slice).collect();
                ssubscribe_cmds(&refs, RESUBSCRIBE_CHUNK)
            }
            NodeCmd::Unsub(ch) => {
                if !self.channels.remove(&ch) {
                    return Vec::new();
                }
                let mut cmd = Vec::new();
                encode(&[b"SUNSUBSCRIBE", &ch], &mut cmd);
                *self.unsub_pending.entry(ch).or_default() += 1;
                vec![cmd]
            }
        }
    }

    /// A `sunsubscribe` arrived; `true` if the server dropped a channel we
    /// still want (slot migrated away, failover), `false` if it acknowledges
    /// our own `SUNSUBSCRIBE`.
    pub(crate) fn on_unsubscribed(&mut self, ch: &[u8]) -> bool {
        if let Some(n) = self.unsub_pending.get_mut(ch) {
            *n -= 1;
            if *n == 0 {
                self.unsub_pending.remove(ch);
            }
            return false;
        }
        self.channels.remove(ch)
    }

    /// The node redirected a command for `slot`: it does not serve that slot,
    /// so every channel of it we wanted here is dropped and returned.
    pub(crate) fn reject_slot(&mut self, slot: u16) -> Vec<Vec<u8>> {
        let gone: Vec<Vec<u8>> = self.channels.iter().filter(|ch| hash_slot(ch) == slot).cloned().collect();
        for ch in &gone {
            self.channels.remove(ch);
        }
        gone
    }

    pub(crate) fn is_wanted(&self, ch: &[u8]) -> bool {
        self.channels.contains(ch)
    }
}

// ---------------------------------------------------------------------------
// tasks

pub(crate) enum NodeCmd {
    Sub(Vec<Vec<u8>>),
    Unsub(Vec<u8>),
}

/// A node task instance (address plus a generation, so events of a task
/// that was replaced are ignored).
#[derive(Clone, Debug)]
struct NodeRef {
    addr: String,
    id: u64,
}

enum Ev {
    Confirmed { node: NodeRef, ch: Vec<u8> },
    /// The node no longer serves these channels: server-side `sunsubscribe`
    /// (`redirect` = None) or a `MOVED`/`ASK` reply.
    Dropped { node: NodeRef, chans: Vec<Vec<u8>>, redirect: Option<(bool, u16, String)> },
    ServerError { node: NodeRef, msg: String },
    Lost { node: NodeRef, failures: u32 },
    Refreshed(Result<(), Error>),
}

struct Chan {
    slot: u16,
    node: Option<String>,
    confirmed: bool,
    /// when the last `SSUBSCRIBE` was requested
    since: Instant,
}

struct Node {
    id: u64,
    tx: MTx<List<NodeCmd>>,
    /// wanted channels assigned to this node
    count: usize,
    /// dropping it cancels the task and closes the connection
    _task: JoinHandle<()>,
}

struct Manager {
    cluster: Rc<Cluster>,
    opts: Options,
    out: MTx<List<Message>>,
    ev_tx: MTx<List<Ev>>,
    dropped: Rc<Cell<u64>>,
    chans: FxHashMap<Vec<u8>, Chan>,
    acks: FxHashMap<Vec<u8>, Vec<TxOneshot<()>>>,
    nodes: FxHashMap<String, Node>,
    next_id: u64,
    refreshing: Option<JoinHandle<()>>,
    refresh_wanted: bool,
    rebalance_wanted: bool,
    last_refresh: Instant,
    next_refresh: Instant,
    next_rebalance: Instant,
}

async fn run(cluster: Rc<Cluster>, opts: Options, ctl: AsyncRx<List<Ctl>>, out: MTx<List<Message>>) {
    use futures_util::FutureExt;
    let (ev_tx, ev_rx) = crossfire::mpsc::unbounded_async::<Ev>();
    let now = Instant::now();
    let mut m = Manager {
        cluster,
        opts,
        out,
        ev_tx,
        dropped: Rc::new(Cell::new(0)),
        chans: FxHashMap::default(),
        acks: FxHashMap::default(),
        nodes: FxHashMap::default(),
        next_id: 0,
        refreshing: None,
        refresh_wanted: false,
        rebalance_wanted: false,
        last_refresh: now,
        next_refresh: now,
        next_rebalance: now,
    };
    let mut next_tick = now + TICK;
    loop {
        let now = Instant::now();
        if now >= next_tick {
            m.tick(now);
            next_tick = now + TICK;
        }
        let wake = m.flush(now).map_or(next_tick, |w| w.min(next_tick));
        let c = ctl.recv().fuse();
        let e = ev_rx.recv().fuse();
        let t = compio::time::sleep_until(wake).fuse();
        futures_util::pin_mut!(c, e, t);
        futures_util::select_biased! {
            c = c => {
                // every PubSub handle dropped: stop (drops every node task)
                let Ok(c) = c else { return };
                m.on_ctl(c);
                while let Ok(c) = ctl.try_recv() {
                    m.on_ctl(c);
                }
            }
            e = e => {
                if let Ok(e) = e {
                    m.on_event(e);
                    while let Ok(e) = ev_rx.try_recv() {
                        m.on_event(e);
                    }
                }
            }
            _ = t => {}
        }
    }
}

impl Manager {
    fn is_current(&self, n: &NodeRef) -> bool {
        self.nodes.get(&n.addr).is_some_and(|x| x.id == n.id)
    }

    /// The node task for `addr`, started if there is none (never a second).
    fn node(&mut self, addr: &str) -> &mut Node {
        let Self { nodes, next_id, opts, ev_tx, out, dropped, .. } = self;
        nodes.entry(addr.to_owned()).or_insert_with(|| {
            *next_id += 1;
            let me = NodeRef { addr: addr.to_owned(), id: *next_id };
            let (tx, rx) = crossfire::mpsc::unbounded_async::<NodeCmd>();
            let task = compio::runtime::spawn(node_task(me, opts.clone(), rx, ev_tx.clone(), out.clone(), dropped.clone()));
            tracing::debug!(node = %addr, "redis sharded pubsub: new node connection");
            Node { id: *next_id, tx, count: 0, _task: task }
        })
    }

    /// Subscribe `chans` (already in `self.chans`) on `addr`.
    fn assign(&mut self, addr: &str, chans: Vec<Vec<u8>>) {
        if chans.is_empty() {
            return;
        }
        let now = Instant::now();
        for ch in &chans {
            if let Some(c) = self.chans.get_mut(ch) {
                c.node = Some(addr.to_owned());
                c.confirmed = false;
                c.since = now;
            }
        }
        let node = self.node(addr);
        node.count += chans.len();
        let _ = node.tx.send(NodeCmd::Sub(chans));
    }

    /// `ch` leaves `addr`; the node is dropped with its last channel.
    fn release(&mut self, addr: &str, ch: &[u8], send_unsub: bool) {
        let Some(node) = self.nodes.get_mut(addr) else { return };
        node.count = node.count.saturating_sub(1);
        if node.count == 0 {
            tracing::debug!(node = %addr, "redis sharded pubsub: closing idle node connection");
            self.nodes.remove(addr);
        } else if send_unsub {
            let _ = node.tx.send(NodeCmd::Unsub(ch.to_vec()));
        }
    }

    fn on_ctl(&mut self, c: Ctl) {
        match c {
            Ctl::Subscribe(ch, ack) => {
                if let Some(a) = ack {
                    self.acks.entry(ch.clone()).or_default().push(a);
                }
                let now = Instant::now();
                if let Some(c) = self.chans.get_mut(&ch) {
                    // already wanted: send it again (like SUBSCRIBE twice),
                    // its confirmation resolves the new ack
                    c.confirmed = false;
                    c.since = now;
                    match c.node.as_ref().and_then(|a| self.nodes.get(a)) {
                        Some(n) => {
                            let _ = n.tx.send(NodeCmd::Sub(vec![ch]));
                        }
                        None => self.refresh_wanted = true,
                    }
                    return;
                }
                let slot = hash_slot(&ch);
                self.chans.insert(ch.clone(), Chan { slot, node: None, confirmed: false, since: now });
                match self.cluster.addr_for_slot(slot) {
                    Some(addr) => self.assign(&addr, vec![ch]),
                    None => self.refresh_wanted = true,
                }
            }
            Ctl::Unsubscribe(ch) => {
                if let Some(Chan { node: Some(addr), .. }) = self.chans.remove(&ch) {
                    self.release(&addr, &ch, true);
                }
            }
        }
    }

    fn on_event(&mut self, e: Ev) {
        match e {
            Ev::Confirmed { node, ch } => {
                if !self.is_current(&node) {
                    return;
                }
                let Some(c) = self.chans.get_mut(&ch) else { return };
                if c.node.as_deref() != Some(node.addr.as_str()) {
                    return;
                }
                c.confirmed = true;
                for a in self.acks.remove(&ch).into_iter().flatten() {
                    a.send(());
                }
            }
            Ev::Dropped { node, chans, redirect } => {
                if !self.is_current(&node) {
                    return;
                }
                let why = match &redirect {
                    Some((true, ..)) => "MOVED",
                    Some((false, ..)) => "ASK",
                    None => "server unsubscribed",
                };
                tracing::info!(node = %node.addr, channels = chans.len(), why, "redis sharded pubsub: channels left node, re-resolving owner");
                for ch in chans {
                    let Some(c) = self.chans.get_mut(&ch) else { continue };
                    if c.node.as_deref() != Some(node.addr.as_str()) {
                        continue;
                    }
                    c.node = None;
                    c.confirmed = false;
                    self.release(&node.addr, &ch, false);
                }
                if let Some((true, slot, addr)) = redirect {
                    // the redirect names the owner: move now, refresh anyway
                    self.cluster.note_moved(slot, addr);
                    self.rebalance_wanted = true;
                }
                self.refresh_wanted = true;
            }
            Ev::ServerError { node, msg } => {
                if self.is_current(&node) {
                    tracing::warn!(node = %node.addr, "redis sharded pubsub: {msg}");
                    self.refresh_wanted = true;
                }
            }
            Ev::Lost { node, failures } => {
                if !self.is_current(&node) {
                    return;
                }
                let now = Instant::now();
                for c in self.chans.values_mut().filter(|c| c.node.as_deref() == Some(node.addr.as_str())) {
                    c.confirmed = false;
                    c.since = now;
                }
                if failures == 1 || failures % FAILURE_REFRESH_EVERY == 0 {
                    self.refresh_wanted = true;
                }
            }
            Ev::Refreshed(r) => {
                self.refreshing = None;
                let now = Instant::now();
                self.last_refresh = now;
                match r {
                    Ok(()) => self.rebalance_wanted = true,
                    Err(e) => {
                        tracing::warn!("redis sharded pubsub: topology refresh failed: {e}");
                        self.next_refresh = now + jitter(Duration::from_secs(1));
                    }
                }
            }
        }
    }

    fn tick(&mut self, now: Instant) {
        if now >= self.last_refresh + TOPOLOGY_REFRESH_INTERVAL {
            self.refresh_wanted = true;
        }
        // while subscriptions are down (a primary lost, its replica not yet
        // promoted), look for the new owner every tick instead of waiting
        // for the failing node's backoff
        if now >= self.last_refresh + TICK && self.chans.values().any(|c| !c.confirmed) {
            self.refresh_wanted = true;
        }
        let mut resend: FxHashMap<String, Vec<Vec<u8>>> = FxHashMap::default();
        for (ch, c) in &mut self.chans {
            match &c.node {
                None => self.refresh_wanted = true,
                Some(addr) if !c.confirmed && now >= c.since + CONFIRM_TIMEOUT => {
                    c.since = now;
                    resend.entry(addr.clone()).or_default().push(ch.clone());
                }
                Some(_) => {}
            }
        }
        if !resend.is_empty() {
            self.refresh_wanted = true;
        }
        for (addr, chans) in resend {
            tracing::debug!(node = %addr, channels = chans.len(), "redis sharded pubsub: re-sending unconfirmed subscriptions");
            if let Some(n) = self.nodes.get(&addr) {
                let _ = n.tx.send(NodeCmd::Sub(chans));
            }
        }
    }

    /// Start a wanted refresh / run a wanted rebalance when their rate limit
    /// allows; returns when to come back for one that had to wait.
    fn flush(&mut self, now: Instant) -> Option<Instant> {
        let mut wake: Option<Instant> = None;
        if self.refresh_wanted && self.refreshing.is_none() {
            if now >= self.next_refresh {
                self.refresh_wanted = false;
                self.next_refresh = now + MIN_REFRESH_GAP;
                let (cluster, tx) = (self.cluster.clone(), self.ev_tx.clone());
                self.refreshing = Some(compio::runtime::spawn(async move {
                    let r = cluster.refresh().await;
                    let _ = tx.send(Ev::Refreshed(r));
                }));
            } else {
                wake = Some(self.next_refresh);
            }
        }
        if self.rebalance_wanted {
            if now >= self.next_rebalance {
                self.rebalance_wanted = false;
                self.next_rebalance = now + MIN_REBALANCE_GAP;
                self.rebalance();
            } else {
                wake = Some(wake.map_or(self.next_rebalance, |w| w.min(self.next_rebalance)));
            }
        }
        wake
    }

    fn rebalance(&mut self) {
        let table = self.cluster.slots_snapshot();
        let moves = plan_moves(self.chans.iter().map(|(ch, c)| (ch.as_slice(), c.slot, c.node.as_deref())), &table);
        if moves.is_empty() {
            return;
        }
        tracing::info!(channels = moves.len(), "redis sharded pubsub: moving channels to their slot owners");
        let mut by_target: FxHashMap<String, Vec<Vec<u8>>> = FxHashMap::default();
        for m in moves {
            if let Some(from) = &m.from {
                self.release(from, &m.ch, true);
            }
            by_target.entry(m.to).or_default().push(m.ch);
        }
        for (addr, chans) in by_target {
            self.assign(&addr, chans);
        }
    }
}

async fn node_task(
    me: NodeRef,
    opts: Options,
    cmds: AsyncRx<List<NodeCmd>>,
    ev: MTx<List<Ev>>,
    out: MTx<List<Message>>,
    dropped: Rc<Cell<u64>>,
) {
    let st = Rc::new(RefCell::new(NodeState::default()));
    let mut backoff = BACKOFF_MIN;
    let mut failures = 0u32;
    loop {
        // record what arrived while disconnected; on_connect sends it all
        while let Ok(c) = cmds.try_recv() {
            st.borrow_mut().apply(c);
        }
        if cmds.is_disconnected() {
            return;
        }
        match crate::conn::connect(&me.addr, &opts).await {
            Ok((stream, _proto, buf)) => {
                tracing::debug!(node = %me.addr, "redis sharded pubsub connected");
                failures = 0;
                backoff = BACKOFF_MIN;
                match node_serve(&me, &stream, buf, &cmds, &ev, &out, &dropped, &st).await {
                    Ok(()) => return,
                    Err(e) => tracing::warn!(node = %me.addr, "redis sharded pubsub connection lost: {e}"),
                }
            }
            Err(e) => tracing::warn!(node = %me.addr, "redis sharded pubsub connect: {e}"),
        }
        failures = failures.saturating_add(1);
        let _ = ev.send(Ev::Lost { node: me.clone(), failures });
        compio::time::sleep(jitter(backoff)).await;
        backoff = (backoff * 2).min(BACKOFF_MAX);
    }
}

#[allow(clippy::too_many_arguments)]
async fn node_serve(
    me: &NodeRef,
    stream: &TcpStream,
    inbuf: Vec<u8>,
    cmds: &AsyncRx<List<NodeCmd>>,
    ev: &MTx<List<Ev>>,
    out: &MTx<List<Message>>,
    dropped: &Rc<Cell<u64>>,
    st: &Rc<RefCell<NodeState>>,
) -> Result<(), Error> {
    use futures_util::FutureExt;
    let resubscribe = st.borrow_mut().on_connect(Liveness::new(Instant::now(), PING_INTERVAL, PONG_TIMEOUT));
    write_all(stream, resubscribe).await?;
    let reader = compio::runtime::spawn(node_read_loop(
        me.clone(),
        stream.clone(),
        inbuf,
        ev.clone(),
        out.clone(),
        dropped.clone(),
        st.clone(),
    ))
    .fuse();
    futures_util::pin_mut!(reader);
    loop {
        let wake = st.borrow().live.as_ref().map_or_else(|| Instant::now() + PING_INTERVAL, Liveness::next_wake);
        let next = cmds.recv().fuse();
        let tick = compio::time::sleep_until(wake).fuse();
        futures_util::pin_mut!(next, tick);
        futures_util::select_biased! {
            r = reader => {
                return Err(match r {
                    Ok(e) => e,
                    Err(_) => Error::Connection("pubsub reader panicked".into()),
                });
            }
            c = next => {
                let Ok(c) = c else { return Ok(()) };
                let mut out_cmds = st.borrow_mut().apply(c);
                while let Ok(c) = cmds.try_recv() {
                    out_cmds.extend(st.borrow_mut().apply(c));
                }
                write_all(stream, out_cmds).await?;
            }
            _ = tick => {
                let probe = st.borrow_mut().live.as_mut().map_or(Probe::Wait, |l| l.poll(Instant::now()));
                match probe {
                    Probe::Wait => {}
                    Probe::SendPing => {
                        let mut cmd = Vec::with_capacity(14);
                        encode(&[b"PING"], &mut cmd);
                        write(stream, cmd).await?;
                    }
                    Probe::Dead => return Err(Error::Connection("no pong within the liveness timeout".into())),
                }
            }
        }
    }
}

async fn node_read_loop(
    me: NodeRef,
    stream: TcpStream,
    mut buf: Vec<u8>,
    ev: MTx<List<Ev>>,
    out: MTx<List<Message>>,
    dropped: Rc<Cell<u64>>,
    st: Rc<RefCell<NodeState>>,
) -> Error {
    let mut s = &stream;
    loop {
        loop {
            match decode(&buf) {
                Ok(Some((frame, used))) => {
                    buf.drain(..used);
                    on_node_frame(&me, classify(Value::from(frame)), &ev, &out, &dropped, &st);
                }
                Ok(None) => break,
                Err(e) => return Error::Connection(format!("protocol: {e:?}")),
            }
        }
        buf.reserve(16 * 1024);
        let BufResult(r, b) = s.append(std::mem::take(&mut buf)).await;
        buf = b;
        match r {
            Ok(n) if n > 0 => {}
            Ok(_) => return Error::Connection("closed".into()),
            Err(e) => return Error::Connection(e.to_string()),
        }
    }
}

fn on_node_frame(
    me: &NodeRef,
    f: Frame,
    ev: &MTx<List<Ev>>,
    out: &MTx<List<Message>>,
    dropped: &Cell<u64>,
    st: &RefCell<NodeState>,
) {
    match f {
        Frame::Message(channel, payload) => deliver(out, Message { channel, payload }, dropped),
        Frame::Pong => {
            if let Some(l) = st.borrow_mut().live.as_mut() {
                l.pong();
            }
        }
        Frame::Subscribed(ch) => {
            if st.borrow().is_wanted(&ch) {
                let _ = ev.send(Ev::Confirmed { node: me.clone(), ch });
            }
        }
        Frame::Unsubscribed(ch) => {
            if st.borrow_mut().on_unsubscribed(&ch) {
                let _ = ev.send(Ev::Dropped { node: me.clone(), chans: vec![ch], redirect: None });
            }
        }
        Frame::Redirect { moved, slot, addr } => {
            let chans = st.borrow_mut().reject_slot(slot);
            if !chans.is_empty() || moved {
                let _ = ev.send(Ev::Dropped { node: me.clone(), chans, redirect: Some((moved, slot, addr)) });
            }
        }
        Frame::Error(msg) => {
            let _ = ev.send(Ev::ServerError { node: me.clone(), msg });
        }
        Frame::Other => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(s: &str) -> Value {
        Value::Bytes(s.as_bytes().to_vec())
    }

    /// Channel names landing in distinct slots of the given ranges.
    fn chan_in(range: std::ops::RangeInclusive<u16>, n: usize) -> Vec<Vec<u8>> {
        (0..).map(|i| format!("ch-{i}").into_bytes()).filter(|c| range.contains(&hash_slot(c))).take(n).collect()
    }

    fn table() -> SlotTable {
        vec![(0, 5460, "a:1".into()), (5461, 10922, "b:1".into()), (10923, 16383, "c:1".into())]
    }

    #[test]
    fn plans_only_channels_whose_owner_changed() {
        let on_a = chan_in(0..=5460, 3);
        let on_b = chan_in(5461..=10922, 1);
        let migrated_slot = hash_slot(&on_a[0]);
        let mut t = table();
        // slot of on_a[0] migrated a -> b
        t = crate::cluster::with_slot_moved(t, migrated_slot, "b:1".into());
        let chans: Vec<(&[u8], u16, Option<&str>)> = vec![
            (&on_a[0], migrated_slot, Some("a:1")),
            (&on_a[1], hash_slot(&on_a[1]), Some("a:1")),
            (&on_a[2], hash_slot(&on_a[2]), None), // unassigned
            (&on_b[0], hash_slot(&on_b[0]), Some("b:1")),
        ];
        let mut moves = plan_moves(chans, &t);
        moves.sort_by(|x, y| x.ch.cmp(&y.ch));
        let mut want = vec![
            Move { ch: on_a[0].clone(), from: Some("a:1".into()), to: "b:1".into() },
            Move { ch: on_a[2].clone(), from: None, to: "a:1".into() },
        ];
        want.sort_by(|x, y| x.ch.cmp(&y.ch));
        // on_a[1] stayed on a: untouched (sockudo bug (a) would drop it)
        assert_eq!(moves, want);
    }

    #[test]
    fn unknown_owner_keeps_subscription() {
        let ch = chan_in(0..=5460, 1).remove(0);
        let t: SlotTable = vec![(5461, 16383, "b:1".into())];
        assert!(plan_moves([(ch.as_slice(), hash_slot(&ch), Some("a:1"))], &t).is_empty());
        assert!(plan_moves([(ch.as_slice(), hash_slot(&ch), None)], &t).is_empty());
    }

    #[test]
    fn ssubscribe_groups_by_slot() {
        let tagged: Vec<&[u8]> = vec![b"{room}.a", b"{room}.b", b"{room}.c", b"other"];
        let cmds = ssubscribe_cmds(&tagged, 2);
        // {room}: 3 channels -> 2 chunks; other: 1
        assert_eq!(cmds.len(), 3);
        let all = String::from_utf8(cmds.concat()).unwrap();
        assert_eq!(all.matches("SSUBSCRIBE").count(), 3);
        for c in &cmds {
            let s = String::from_utf8_lossy(c);
            let slots: FxHashSet<u16> = tagged.iter().filter(|ch| s.contains(std::str::from_utf8(ch).unwrap())).map(|ch| hash_slot(ch)).collect();
            assert_eq!(slots.len(), 1, "{s}");
        }
    }

    #[test]
    fn classifies_resp2_and_resp3_frames() {
        let arr = |v: Vec<Value>| Value::Array(v);
        assert_eq!(classify(arr(vec![b("smessage"), b("c"), b("p")])), Frame::Message(b"c".to_vec(), b"p".to_vec()));
        assert_eq!(classify(arr(vec![b("ssubscribe"), b("c"), Value::Int(1)])), Frame::Subscribed(b"c".to_vec()));
        assert_eq!(classify(arr(vec![b("sunsubscribe"), b("c"), Value::Int(0)])), Frame::Unsubscribed(b"c".to_vec()));
        assert_eq!(classify(arr(vec![b("pong"), b("")])), Frame::Pong);
        assert_eq!(classify(b("PONG")), Frame::Pong);
        assert_eq!(
            classify(Value::Error("MOVED 12182 127.0.0.1:7103".into())),
            Frame::Redirect { moved: true, slot: 12182, addr: "127.0.0.1:7103".into() }
        );
        assert_eq!(classify(Value::Error("CLUSTERDOWN".into())), Frame::Error("CLUSTERDOWN".into()));
        // malformed input never panics
        assert_eq!(classify(arr(vec![b("sunsubscribe"), Value::Nil, Value::Int(0)])), Frame::Other);
        assert_eq!(classify(arr(vec![b("smessage"), b("c")])), Frame::Other);
        assert_eq!(classify(arr(vec![Value::Int(3)])), Frame::Other);
        assert_eq!(classify(arr(vec![])), Frame::Other);
        assert_eq!(classify(Value::Nil), Frame::Other);
        // a RESP3 push decodes like a RESP2 array
        let push = redis_protocol::resp3::types::OwnedFrame::Push {
            data: vec![
                redis_protocol::resp3::types::OwnedFrame::BlobString { data: b"smessage".to_vec(), attributes: None },
                redis_protocol::resp3::types::OwnedFrame::BlobString { data: b"c".to_vec(), attributes: None },
                redis_protocol::resp3::types::OwnedFrame::BlobString { data: b"p".to_vec(), attributes: None },
            ],
            attributes: None,
        };
        assert_eq!(classify(Value::from(push)), Frame::Message(b"c".to_vec(), b"p".to_vec()));
    }

    fn live() -> Liveness {
        Liveness::new(Instant::now(), PING_INTERVAL, PONG_TIMEOUT)
    }

    #[test]
    fn node_tells_solicited_from_unsolicited_sunsubscribe() {
        let mut n = NodeState::default();
        assert_eq!(n.apply(NodeCmd::Sub(vec![b"x".to_vec(), b"y".to_vec()])).len(), 2);
        // our own SUNSUBSCRIBE: its ack is not a server-side drop
        assert_eq!(n.apply(NodeCmd::Unsub(b"x".to_vec())).len(), 1);
        assert!(!n.on_unsubscribed(b"x"));
        // the server dropped y (slot migrated / failover)
        assert!(n.on_unsubscribed(b"y"));
        assert!(!n.is_wanted(b"y"));
        // unknown channel
        assert!(!n.on_unsubscribed(b"z"));
        // unsubscribing something not subscribed sends nothing
        assert!(n.apply(NodeCmd::Unsub(b"q".to_vec())).is_empty());
    }

    #[test]
    fn resubscribe_overrides_inflight_unsubscribe() {
        let mut n = NodeState::default();
        n.apply(NodeCmd::Sub(vec![b"x".to_vec()]));
        n.apply(NodeCmd::Unsub(b"x".to_vec()));
        n.apply(NodeCmd::Sub(vec![b"x".to_vec()]));
        // the late ack of the SUNSUBSCRIBE is treated as a drop so the
        // channel gets re-resolved rather than silently lost
        assert!(n.on_unsubscribed(b"x"));
    }

    #[test]
    fn reconnect_resubscribes_everything_and_forgets_pending_unsubs() {
        let mut n = NodeState::default();
        let chans: Vec<Vec<u8>> = (0..1200).map(|i| format!("{{tag}}.{i}").into_bytes()).collect();
        n.apply(NodeCmd::Sub(chans));
        n.apply(NodeCmd::Unsub(b"{tag}.0".to_vec()));
        let cmds = n.on_connect(live());
        // 1199 channels of one slot in chunks of RESUBSCRIBE_CHUNK
        assert_eq!(cmds.len(), 1199usize.div_ceil(RESUBSCRIBE_CHUNK));
        assert!(n.unsub_pending.is_empty());
        assert!(n.on_unsubscribed(b"{tag}.1"));
    }

    #[test]
    fn redirect_rejects_only_that_slot() {
        let mut n = NodeState::default();
        let a = chan_in(0..=5460, 2);
        let other = chan_in(5461..=16383, 1);
        n.apply(NodeCmd::Sub(vec![a[0].clone(), a[1].clone(), other[0].clone()]));
        let slot = hash_slot(&a[0]);
        let gone = n.reject_slot(slot);
        assert!(gone.contains(&a[0]));
        assert!(gone.iter().all(|c| hash_slot(c) == slot));
        assert!(n.is_wanted(&other[0]));
        assert!(n.reject_slot(slot).is_empty());
    }
}
