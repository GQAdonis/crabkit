//! Pub/sub on a dedicated connection.
//!
//! The driver keeps the wanted channel set and re-subscribes after every
//! reconnect (and, with Sentinel, after a failover moved the primary).
//! Classic `PUBLISH` reaches subscribers on any node of a Redis Cluster, so
//! cluster subscriptions use whichever node answers first (see
//! [`crate::sharded`] for slot-routed `SSUBSCRIBE`).
//!
//! Messages are delivered in order on one receiver. `subscribe` resolves once
//! the server confirmed the subscription, so a request published afterwards
//! cannot miss its reply.
//!
//! Liveness: a subscribed connection only reads, so a peer that vanished
//! without a FIN/RST (partition, instance replaced behind the same address)
//! would otherwise deliver nothing forever. The driver PINGs every
//! [`PING_INTERVAL`] (allowed in subscribed mode; RESP2 answers
//! `["pong", ""]`, RESP3 `+PONG`) and reconnects when no pong arrives within
//! [`PONG_TIMEOUT`].

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use compio::BufResult;
use compio::io::{AsyncReadExt, AsyncWriteExt};
use compio::net::TcpStream;
use crossfire::mpsc::List;
use crossfire::oneshot::TxOneshot;
use crossfire::{AsyncRx, MTx};
use redis_protocol::resp3::decode::complete::decode;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::value::Value;
use crate::{Error, Options, encode};

#[cfg(not(test))]
pub(crate) const PING_INTERVAL: Duration = Duration::from_secs(5);
#[cfg(not(test))]
pub(crate) const PONG_TIMEOUT: Duration = Duration::from_secs(5);
#[cfg(test)]
pub(crate) const PING_INTERVAL: Duration = Duration::from_millis(150);
#[cfg(test)]
pub(crate) const PONG_TIMEOUT: Duration = Duration::from_millis(150);

/// Undelivered messages a receiver may fall behind by before new ones are
/// dropped (and counted in [`crate::PUBSUB_DROPPED`]).
pub(crate) const HIGH_WATER: usize = 65_536;

/// Channels per re-subscribe command, so a connection with tens of
/// thousands of channels does not send Redis one huge command.
pub(crate) const RESUBSCRIBE_CHUNK: usize = 512;

/// Commands are coalesced into writes of about this size.
pub(crate) const WRITE_BATCH: usize = 64 * 1024;

/// One published message.
#[derive(Debug, Clone)]
pub struct Message {
    pub channel: Vec<u8>,
    pub payload: Vec<u8>,
}

/// Where the subscription connection goes (re-resolved on every reconnect).
#[derive(Clone)]
pub(crate) enum Target {
    Addr(String),
    Sentinel(Options),
    Cluster(Vec<String>),
}

pub(crate) enum Ctl {
    Subscribe(Vec<u8>, Option<TxOneshot<()>>),
    Unsubscribe(Vec<u8>),
}

/// Handle to a subscription driver (cheap to clone; the driver stops when
/// every handle is dropped).
#[derive(Clone)]
pub struct PubSub {
    tx: MTx<List<Ctl>>,
}

impl PubSub {
    pub(crate) fn spawn(target: Target, opts: Options) -> (Self, AsyncRx<List<Message>>) {
        let (tx, rx) = crossfire::mpsc::unbounded_async::<Ctl>();
        let (msg_tx, msg_rx) = crossfire::mpsc::unbounded_async::<Message>();
        compio::runtime::spawn(driver(target, opts, rx, msg_tx)).detach();
        (Self { tx }, msg_rx)
    }

    /// A handle sending to an already spawned driver.
    pub(crate) fn from_tx(tx: MTx<List<Ctl>>) -> Self {
        Self { tx }
    }

    /// Subscribe and wait until the server confirmed it (or `timeout` passed;
    /// the subscription stays wanted either way and is retried on reconnect).
    pub async fn subscribe(&self, channel: &str, timeout: Duration) -> Result<(), Error> {
        use futures_util::FutureExt;
        let (ack, rx) = crossfire::oneshot::oneshot();
        self.tx
            .send(Ctl::Subscribe(channel.as_bytes().to_vec(), Some(ack)))
            .map_err(|_| Error::Connection("pubsub closed".into()))?;
        let wait = rx.recv_async().fuse();
        let t = compio::time::sleep(timeout).fuse();
        futures_util::pin_mut!(wait, t);
        futures_util::select_biased! {
            r = wait => r.map_err(|_| Error::Connection("pubsub closed".into())),
            _ = t => Err(Error::Connection(format!("subscribe {channel}: no confirmation"))),
        }
    }

    /// Subscribe without waiting for the confirmation.
    pub fn subscribe_nowait(&self, channel: &str) {
        let _ = self.tx.send(Ctl::Subscribe(channel.as_bytes().to_vec(), None));
    }

    pub fn unsubscribe(&self, channel: &str) {
        let _ = self.tx.send(Ctl::Unsubscribe(channel.as_bytes().to_vec()));
    }
}

/// Hand a message to the receiver unless it is [`HIGH_WATER`] messages
/// behind; drops are counted globally and logged at powers of two (per
/// subscription set) so sustained overload does not flood the log.
pub(crate) fn deliver(out: &MTx<List<Message>>, msg: Message, dropped: &Cell<u64>) {
    if out.len() >= HIGH_WATER {
        crate::PUBSUB_DROPPED.fetch_add(1, Ordering::Relaxed);
        let n = dropped.get().saturating_add(1);
        dropped.set(n);
        if n.is_power_of_two() {
            tracing::warn!(dropped = n, high_water = HIGH_WATER, "redis pubsub receiver stalled, dropping messages");
        }
        return;
    }
    let _ = out.send(msg);
}

/// Whether a frame answers a PING: `+PONG` (RESP3, or RESP2 outside
/// subscribed mode) or `["pong", ""]` (RESP2 in subscribed mode).
pub(crate) fn is_pong(v: &Value) -> bool {
    match v {
        Value::Bytes(b) => b.eq_ignore_ascii_case(b"PONG"),
        Value::Array(items) => matches!(items.first(), Some(Value::Bytes(b)) if b.eq_ignore_ascii_case(b"pong")),
        _ => false,
    }
}

/// What the liveness timer wants done now.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Probe {
    Wait,
    SendPing,
    Dead,
}

/// PING/pong bookkeeping for one connection (pure, driven by the caller's
/// clock).
#[derive(Debug)]
pub(crate) struct Liveness {
    interval: Duration,
    timeout: Duration,
    last_ping: Instant,
    outstanding: Option<Instant>,
}

impl Liveness {
    pub(crate) fn new(now: Instant, interval: Duration, timeout: Duration) -> Self {
        Self { interval, timeout, last_ping: now, outstanding: None }
    }

    /// When [`Liveness::poll`] next has something to do.
    pub(crate) fn next_wake(&self) -> Instant {
        match self.outstanding {
            Some(sent) => sent + self.timeout,
            None => self.last_ping + self.interval,
        }
    }

    pub(crate) fn poll(&mut self, now: Instant) -> Probe {
        match self.outstanding {
            Some(sent) if now >= sent + self.timeout => Probe::Dead,
            Some(_) => Probe::Wait,
            None if now >= self.last_ping + self.interval => {
                self.last_ping = now;
                self.outstanding = Some(now);
                Probe::SendPing
            }
            None => Probe::Wait,
        }
    }

    pub(crate) fn pong(&mut self) {
        self.outstanding = None;
    }
}

/// Write `buf` with a deadline: a peer that stopped reading must not wedge
/// the driver (and with it the liveness timer).
pub(crate) async fn write(stream: &TcpStream, buf: Vec<u8>) -> Result<(), Error> {
    let mut s = stream;
    match compio::time::timeout(crate::conn::COMMAND_TIMEOUT, s.write_all(buf)).await {
        Ok(BufResult(r, _)) => r.map_err(|e| Error::Connection(e.to_string())),
        Err(_) => Err(Error::Connection("write timed out".into())),
    }
}

/// Write encoded commands, coalesced into writes of about [`WRITE_BATCH`].
pub(crate) async fn write_all(stream: &TcpStream, cmds: Vec<Vec<u8>>) -> Result<(), Error> {
    let mut buf = Vec::new();
    for cmd in cmds {
        buf.extend_from_slice(&cmd);
        if buf.len() >= WRITE_BATCH {
            write(stream, std::mem::take(&mut buf)).await?;
        }
    }
    if !buf.is_empty() {
        write(stream, buf).await?;
    }
    Ok(())
}

#[derive(Default)]
struct State {
    wanted: FxHashSet<Vec<u8>>,
    /// confirmations awaited, per channel
    acks: FxHashMap<Vec<u8>, Vec<TxOneshot<()>>>,
    /// liveness of the current connection
    live: Option<Liveness>,
    dropped: Cell<u64>,
}

async fn resolve(target: &Target, round: usize) -> Result<String, Error> {
    match target {
        Target::Addr(a) => Ok(a.clone()),
        Target::Sentinel(opts) => crate::resolve_master(opts).await,
        Target::Cluster(nodes) if !nodes.is_empty() => Ok(nodes[round % nodes.len()].clone()),
        Target::Cluster(_) => Err(Error::Connection("no cluster nodes".into())),
    }
}

async fn driver(target: Target, opts: Options, ctl: AsyncRx<List<Ctl>>, out: MTx<List<Message>>) {
    let state = Rc::new(RefCell::new(State::default()));
    let mut backoff = Duration::from_millis(100);
    let mut round = 0usize;
    loop {
        if ctl.is_disconnected() && ctl.is_empty() {
            return;
        }
        let conn = match resolve(&target, round).await {
            Ok(addr) => crate::conn::connect(&addr, &opts).await.map(|c| (addr, c)),
            Err(e) => Err(e),
        };
        round += 1;
        match conn {
            Ok((addr, (stream, _proto, buf))) => {
                tracing::debug!(%addr, "redis pubsub connected");
                backoff = Duration::from_millis(100);
                match serve(&stream, buf, &ctl, &out, &state).await {
                    Ok(()) => return,
                    Err(e) => tracing::warn!(%addr, "redis pubsub connection lost: {e}"),
                }
            }
            Err(e) => {
                tracing::warn!("redis pubsub connect: {e}");
                // take control messages so subscriptions keep being recorded
                while let Ok(c) = ctl.try_recv() {
                    apply(&state, c);
                }
            }
        }
        compio::time::sleep(crate::conn::jitter(backoff)).await;
        backoff = (backoff * 2).min(Duration::from_secs(5));
    }
}

/// Record a control message; returns the command to send, if any.
fn apply(state: &RefCell<State>, c: Ctl) -> Option<Vec<u8>> {
    let mut st = state.borrow_mut();
    match c {
        Ctl::Subscribe(ch, ack) => {
            if let Some(a) = ack {
                st.acks.entry(ch.clone()).or_default().push(a);
            }
            let mut cmd = Vec::new();
            encode(&[b"SUBSCRIBE", &ch], &mut cmd);
            st.wanted.insert(ch);
            Some(cmd)
        }
        Ctl::Unsubscribe(ch) => {
            if !st.wanted.remove(&ch) {
                return None;
            }
            let mut cmd = Vec::new();
            encode(&[b"UNSUBSCRIBE", &ch], &mut cmd);
            Some(cmd)
        }
    }
}

/// `verb ch1 ch2 ..` commands for `channels`, at most `chunk` per command.
pub(crate) fn chunked(verb: &[u8], channels: &[&[u8]], chunk: usize) -> Vec<Vec<u8>> {
    channels
        .chunks(chunk.max(1))
        .map(|chunk| {
            let mut args: Vec<&[u8]> = Vec::with_capacity(chunk.len() + 1);
            args.push(verb);
            args.extend_from_slice(chunk);
            let mut cmd = Vec::new();
            encode(&args, &mut cmd);
            cmd
        })
        .collect()
}

async fn serve(
    stream: &TcpStream,
    inbuf: Vec<u8>,
    ctl: &AsyncRx<List<Ctl>>,
    out: &MTx<List<Message>>,
    state: &Rc<RefCell<State>>,
) -> Result<(), Error> {
    use futures_util::FutureExt;
    // re-subscribe everything wanted, in bounded chunks
    let resubscribe: Vec<Vec<u8>> = {
        let mut st = state.borrow_mut();
        st.live = Some(Liveness::new(Instant::now(), PING_INTERVAL, PONG_TIMEOUT));
        let wanted: Vec<&[u8]> = st.wanted.iter().map(Vec::as_slice).collect();
        chunked(b"SUBSCRIBE", &wanted, RESUBSCRIBE_CHUNK)
    };
    write_all(stream, resubscribe).await?;
    let reader = compio::runtime::spawn(read_loop(stream.clone(), inbuf, out.clone(), state.clone())).fuse();
    futures_util::pin_mut!(reader);
    loop {
        let wake = state.borrow().live.as_ref().map_or_else(|| Instant::now() + PING_INTERVAL, Liveness::next_wake);
        let next = ctl.recv().fuse();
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
                let mut buf = apply(state, c).unwrap_or_default();
                while let Ok(c) = ctl.try_recv() {
                    if let Some(cmd) = apply(state, c) {
                        buf.extend_from_slice(&cmd);
                    }
                }
                if !buf.is_empty() {
                    write(stream, buf).await?;
                }
            }
            _ = tick => {
                let probe = state.borrow_mut().live.as_mut().map_or(Probe::Wait, |l| l.poll(Instant::now()));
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

/// Decode frames until the connection fails; returns the error.
async fn read_loop(stream: TcpStream, mut buf: Vec<u8>, out: MTx<List<Message>>, state: Rc<RefCell<State>>) -> Error {
    let mut s = &stream;
    loop {
        loop {
            match decode(&buf) {
                Ok(Some((frame, used))) => {
                    buf.drain(..used);
                    on_frame(Value::from(frame), &out, &state);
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

fn on_frame(v: Value, out: &MTx<List<Message>>, state: &RefCell<State>) {
    if is_pong(&v) {
        if let Some(l) = state.borrow_mut().live.as_mut() {
            l.pong();
        }
        return;
    }
    let Value::Array(mut items) = v else { return };
    if items.is_empty() {
        return;
    }
    let kind = match &items[0] {
        Value::Bytes(b) => b.clone(),
        _ => return,
    };
    match kind.as_slice() {
        b"message" if items.len() >= 3 => {
            let payload = std::mem::replace(&mut items[2], Value::Nil).into_bytes().unwrap_or_default();
            let channel = std::mem::replace(&mut items[1], Value::Nil).into_bytes().unwrap_or_default();
            deliver(out, Message { channel, payload }, &state.borrow().dropped);
        }
        b"subscribe" if items.len() >= 2 => {
            if let Value::Bytes(ch) = &items[1] {
                let acks = state.borrow_mut().acks.remove(ch);
                for a in acks.into_iter().flatten() {
                    a.send(());
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};

    use super::*;

    #[test]
    fn liveness_pings_and_expires() {
        let t0 = Instant::now();
        let s = Duration::from_secs(1);
        let mut l = Liveness::new(t0, 5 * s, 3 * s);
        assert_eq!(l.next_wake(), t0 + 5 * s);
        assert_eq!(l.poll(t0 + s), Probe::Wait);
        assert_eq!(l.poll(t0 + 5 * s), Probe::SendPing);
        assert_eq!(l.next_wake(), t0 + 8 * s);
        assert_eq!(l.poll(t0 + 6 * s), Probe::Wait);
        l.pong();
        assert_eq!(l.next_wake(), t0 + 10 * s);
        assert_eq!(l.poll(t0 + 9 * s), Probe::Wait);
        assert_eq!(l.poll(t0 + 10 * s), Probe::SendPing);
        // no pong this time
        assert_eq!(l.poll(t0 + 12 * s), Probe::Wait);
        assert_eq!(l.poll(t0 + 13 * s), Probe::Dead);
    }

    #[test]
    fn recognises_pongs() {
        assert!(is_pong(&Value::Bytes(b"PONG".to_vec())));
        assert!(is_pong(&Value::Array(vec![Value::Bytes(b"pong".to_vec()), Value::Bytes(Vec::new())])));
        assert!(!is_pong(&Value::Array(vec![Value::Bytes(b"message".to_vec())])));
        assert!(!is_pong(&Value::Array(vec![])));
        assert!(!is_pong(&Value::Int(1)));
    }

    #[test]
    fn drops_past_high_water() {
        let (tx, rx) = crossfire::mpsc::unbounded_async::<Message>();
        let dropped = Cell::new(0);
        let before = crate::PUBSUB_DROPPED.load(Ordering::Relaxed);
        for _ in 0..HIGH_WATER + 10 {
            deliver(&tx, Message { channel: b"c".to_vec(), payload: Vec::new() }, &dropped);
        }
        assert_eq!(rx.len(), HIGH_WATER);
        assert_eq!(dropped.get(), 10);
        assert!(crate::PUBSUB_DROPPED.load(Ordering::Relaxed) >= before + 10);
        // once drained, delivery resumes
        while rx.try_recv().is_ok() {}
        deliver(&tx, Message { channel: b"c".to_vec(), payload: Vec::new() }, &dropped);
        assert_eq!(rx.len(), 1);
    }

    #[test]
    fn chunks_commands() {
        let chans: Vec<&[u8]> = vec![b"a", b"b", b"c"];
        let cmds = chunked(b"SUBSCRIBE", &chans, 2);
        assert_eq!(cmds.len(), 2);
        assert_eq!(cmds[0], b"*3\r\n$9\r\nSUBSCRIBE\r\n$1\r\na\r\n$1\r\nb\r\n");
        assert_eq!(cmds[1], b"*2\r\n$9\r\nSUBSCRIBE\r\n$1\r\nc\r\n");
        assert!(chunked(b"SUBSCRIBE", &[], 2).is_empty());
    }

    /// A RESP2 server that confirms SUBSCRIBE but never answers PING: the
    /// driver must give up on the connection and resubscribe on a new one.
    #[compio::test]
    async fn missed_pong_reconnects_and_resubscribes() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let (seen_tx, seen_rx) = std::sync::mpsc::channel::<String>();
        std::thread::spawn(move || {
            for conn in 0..2 {
                let Ok((mut s, _)) = listener.accept() else { return };
                s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                let mut buf = [0u8; 4096];
                let mut seen = String::new();
                loop {
                    let n = match s.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    seen.push_str(&String::from_utf8_lossy(&buf[..n]));
                    if seen.contains("HELLO") && !seen.contains("#hello-done") {
                        s.write_all(b"-ERR unknown command 'HELLO'\r\n").unwrap();
                        seen.push_str("#hello-done");
                    }
                    if seen.contains("SUBSCRIBE") && !seen.contains("#sub-done") {
                        s.write_all(b"*3\r\n$9\r\nsubscribe\r\n$2\r\nch\r\n:1\r\n").unwrap();
                        seen.push_str("#sub-done");
                        let _ = seen_tx.send(format!("conn{conn} subscribed"));
                    }
                    if seen.contains("PING") && conn == 1 {
                        s.write_all(b"*2\r\n$4\r\npong\r\n$0\r\n\r\n").unwrap();
                        let _ = seen_tx.send("conn1 pinged".into());
                        break;
                    }
                }
            }
        });
        let (ps, _rx) = PubSub::spawn(Target::Addr(addr), Options::default());
        ps.subscribe("ch", Duration::from_secs(2)).await.unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut events = Vec::new();
        while events.len() < 3 && Instant::now() < deadline {
            match seen_rx.try_recv() {
                Ok(e) => events.push(e),
                Err(_) => compio::time::sleep(Duration::from_millis(20)).await,
            }
        }
        assert_eq!(events, vec!["conn0 subscribed", "conn1 subscribed", "conn1 pinged"]);
    }
}
