//! Pub/sub on a dedicated connection.
//!
//! The driver keeps the wanted channel set and re-subscribes after every
//! reconnect (and, with Sentinel, after a failover moved the primary).
//! Classic `PUBLISH` reaches subscribers on any node of a Redis Cluster, so
//! cluster subscriptions use whichever node answers first.
//!
//! Messages are delivered in order on one receiver. `subscribe` resolves once
//! the server confirmed the subscription, so a request published afterwards
//! cannot miss its reply.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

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

enum Ctl {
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

#[derive(Default)]
struct State {
    wanted: FxHashSet<Vec<u8>>,
    /// confirmations awaited, per channel
    acks: FxHashMap<Vec<u8>, Vec<TxOneshot<()>>>,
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
        compio::time::sleep(backoff).await;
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

async fn serve(
    stream: &TcpStream,
    inbuf: Vec<u8>,
    ctl: &AsyncRx<List<Ctl>>,
    out: &MTx<List<Message>>,
    state: &Rc<RefCell<State>>,
) -> Result<(), Error> {
    use futures_util::FutureExt;
    // re-subscribe everything wanted
    let resubscribe = {
        let st = state.borrow();
        (!st.wanted.is_empty()).then(|| {
            let mut args: Vec<&[u8]> = vec![b"SUBSCRIBE"];
            args.extend(st.wanted.iter().map(Vec::as_slice));
            let mut cmd = Vec::new();
            encode(&args, &mut cmd);
            cmd
        })
    };
    if let Some(cmd) = resubscribe {
        let mut s = stream;
        s.write_all(cmd).await.0.map_err(|e| Error::Connection(e.to_string()))?;
    }
    let reader = compio::runtime::spawn(read_loop(stream.clone(), inbuf, out.clone(), state.clone())).fuse();
    futures_util::pin_mut!(reader);
    loop {
        let next = ctl.recv().fuse();
        futures_util::pin_mut!(next);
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
                    let mut s = stream;
                    if let Err(e) = s.write_all(buf).await.0 {
                        return Err(Error::Connection(e.to_string()));
                    }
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
            let _ = out.send(Message { channel, payload });
        }
        b"subscribe" if items.len() >= 2 => {
            if let Value::Bytes(ch) = &items[1]
                && let Some(acks) = state.borrow_mut().acks.remove(ch) {
                    for a in acks {
                        a.send(());
                    }
                }
        }
        _ => {}
    }
}
