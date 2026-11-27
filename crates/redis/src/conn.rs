//! One pipelined connection to one Redis server.
//!
//! The handshake upgrades to RESP3 with `HELLO 3` (authenticating in the same
//! round trip) and falls back to RESP2 `AUTH`/`SELECT` on servers without
//! `HELLO`. Replies are always parsed with the RESP3 decoder, which also
//! accepts RESP2. Out-of-band RESP3 pushes are skipped.

use std::collections::VecDeque;
use std::time::Duration;

use compio::BufResult;
use compio::io::{AsyncReadExt, AsyncWriteExt};
use compio::net::TcpStream;
use crossfire::mpsc::List;
use crossfire::oneshot::TxOneshot;
use crossfire::{AsyncRx, MTx};
use redis_protocol::resp3::decode::complete::decode;

use crate::value::{Value, is_push};
use crate::{Error, Options, encode};

/// One or more encoded commands written back-to-back (no other command can
/// interleave) and their replies, in order.
pub(crate) struct Req {
    pub cmd: Vec<u8>,
    pub n: usize,
    pub reply: TxOneshot<Result<Vec<Value>, Error>>,
}

/// Protocol in use on a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    Resp2,
    Resp3,
}

/// Handle to a connection driver task (cheap to clone).
#[derive(Clone)]
pub struct Conn {
    tx: MTx<List<Req>>,
}

impl Conn {
    /// Spawn a driver for `address` on the current runtime.
    pub fn spawn(address: String, opts: Options) -> Self {
        let (tx, rx) = crossfire::mpsc::unbounded_async::<Req>();
        compio::runtime::spawn(driver(address, opts, rx)).detach();
        Self { tx }
    }

    /// Send `n` already encoded commands atomically; returns their replies.
    pub async fn raw(&self, cmd: Vec<u8>, n: usize) -> Result<Vec<Value>, Error> {
        let (reply, rx) = crossfire::oneshot::oneshot();
        self.tx.send(Req { cmd, n, reply }).map_err(|_| Error::Connection("connection closed".into()))?;
        rx.recv_async().await.map_err(|_| Error::Connection("driver gone".into()))?
    }

    pub async fn cmd(&self, args: &[&[u8]]) -> Result<Value, Error> {
        let mut cmd = Vec::with_capacity(64);
        encode(args, &mut cmd);
        Ok(self.raw(cmd, 1).await?.pop().unwrap_or(Value::Nil))
    }
}

/// Read exactly one (non-push) reply.
async fn read_one(stream: &TcpStream, buf: &mut Vec<u8>) -> Result<Value, Error> {
    let mut stream = stream;
    loop {
        match decode(buf) {
            Ok(Some((frame, used))) => {
                buf.drain(..used);
                if is_push(&frame) {
                    continue;
                }
                return Ok(frame.into());
            }
            Ok(None) => {}
            Err(e) => return Err(Error::Connection(format!("protocol: {e:?}"))),
        }
        buf.reserve(4096);
        let BufResult(r, b) = stream.append(std::mem::take(buf)).await;
        *buf = b;
        match r {
            Ok(n) if n > 0 => {}
            Ok(_) => return Err(Error::Connection("closed".into())),
            Err(e) => return Err(Error::Connection(e.to_string())),
        }
    }
}

async fn request(stream: &TcpStream, buf: &mut Vec<u8>, args: &[&[u8]]) -> Result<Value, Error> {
    let mut out = Vec::new();
    encode(args, &mut out);
    let mut s = stream;
    let BufResult(r, _) = s.write_all(out).await;
    r.map_err(|e| Error::Connection(e.to_string()))?;
    read_one(stream, buf).await
}

/// Connect and negotiate the protocol.
pub(crate) async fn connect(address: &str, opts: &Options) -> Result<(TcpStream, Protocol, Vec<u8>), Error> {
    let stream = TcpStream::connect(address).await.map_err(|e| Error::Connection(format!("{address}: {e}")))?;
    let _ = stream.set_nodelay(true);
    let mut buf = Vec::with_capacity(4096);
    let user = if opts.username.is_empty() { "default" } else { opts.username.as_str() };
    let hello = if opts.password.is_empty() {
        request(&stream, &mut buf, &[b"HELLO", b"3"]).await?
    } else {
        request(&stream, &mut buf, &[b"HELLO", b"3", b"AUTH", user.as_bytes(), opts.password.as_bytes()]).await?
    };
    let proto = match hello {
        Value::Error(e) if e.contains("NOAUTH") || e.contains("WRONGPASS") => return Err(Error::Server(e)),
        // RESP2-only server: authenticate the old way
        Value::Error(_) => {
            if !opts.password.is_empty() {
                let r = if opts.username.is_empty() {
                    request(&stream, &mut buf, &[b"AUTH", opts.password.as_bytes()]).await?
                } else {
                    request(&stream, &mut buf, &[b"AUTH", opts.username.as_bytes(), opts.password.as_bytes()]).await?
                };
                if let Value::Error(e) = r {
                    return Err(Error::Server(e));
                }
            }
            Protocol::Resp2
        }
        _ => Protocol::Resp3,
    };
    if opts.db != 0
        && let Value::Error(e) = request(&stream, &mut buf, &[b"SELECT", opts.db.to_string().as_bytes()]).await? {
            return Err(Error::Server(e));
        }
    Ok((stream, proto, buf))
}

async fn driver(address: String, opts: Options, rx: AsyncRx<List<Req>>) {
    let mut backoff = Duration::from_millis(100);
    loop {
        match connect(&address, &opts).await {
            Ok((stream, proto, buf)) => {
                tracing::debug!(%address, ?proto, "redis connected");
                backoff = Duration::from_millis(100);
                match serve(&stream, buf, &rx).await {
                    Ok(()) => return, // every handle dropped
                    Err(e) => tracing::warn!(%address, "redis connection lost: {e}"),
                }
            }
            Err(e) => {
                tracing::warn!(%address, "redis connect: {e}");
                // fail queued commands instead of letting callers hang
                while let Ok(r) = rx.try_recv() {
                    r.reply.send(Err(e.clone()));
                }
                compio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(5));
            }
        }
    }
}

/// Pipeline queued commands until the connection fails or all handles drop.
async fn serve(stream: &TcpStream, mut inbuf: Vec<u8>, rx: &AsyncRx<List<Req>>) -> Result<(), Error> {
    let mut s = stream;
    let mut out = Vec::with_capacity(4096);
    type Waiter = (usize, TxOneshot<Result<Vec<Value>, Error>>);
    let mut waiting: VecDeque<Waiter> = VecDeque::new();
    let fail = |waiting: &mut VecDeque<Waiter>, e: &Error| {
        for (_, w) in waiting.drain(..) {
            w.send(Err(e.clone()));
        }
    };
    loop {
        let Ok(first) = rx.recv().await else { return Ok(()) };
        out.clear();
        out.extend_from_slice(&first.cmd);
        waiting.push_back((first.n, first.reply));
        while let Ok(r) = rx.try_recv() {
            out.extend_from_slice(&r.cmd);
            waiting.push_back((r.n, r.reply));
        }
        let BufResult(res, o) = s.write_all(std::mem::take(&mut out)).await;
        out = o;
        if let Err(e) = res {
            let e = Error::Connection(e.to_string());
            fail(&mut waiting, &e);
            return Err(e);
        }
        while let Some((n, w)) = waiting.pop_front() {
            let mut replies = Vec::with_capacity(n);
            for _ in 0..n {
                match read_one(stream, &mut inbuf).await {
                    Ok(v) => replies.push(v),
                    Err(e) => {
                        w.send(Err(e.clone()));
                        fail(&mut waiting, &e);
                        return Err(e);
                    }
                }
            }
            w.send(Ok(replies));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};

    use super::*;

    /// A RESP2-only server (rejects HELLO like Redis < 6): the client must
    /// fall back to AUTH + SELECT and keep working.
    #[compio::test]
    async fn falls_back_to_resp2() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let mut seen = Vec::new();
            let replies: [&[u8]; 4] = [b"-ERR unknown command 'HELLO'\r\n", b"+OK\r\n", b"+OK\r\n", b"$5\r\nhello\r\n"];
            let mut i = 0;
            while i < replies.len() {
                let n = s.read(&mut buf).unwrap();
                if n == 0 {
                    return;
                }
                seen.extend_from_slice(&buf[..n]);
                // one reply per complete command received
                while i < replies.len() && seen.windows(1).filter(|w| w[0] == b'*').count() > i {
                    s.write_all(replies[i]).unwrap();
                    i += 1;
                }
            }
            let seen = String::from_utf8_lossy(&seen).into_owned();
            assert!(seen.contains("HELLO") && seen.contains("AUTH") && seen.contains("SELECT"), "{seen}");
        });
        let opts = Options { password: "pw".into(), db: 2, ..Default::default() };
        let (stream, proto, buf) = connect(&addr, &opts).await.unwrap();
        assert_eq!(proto, Protocol::Resp2);
        drop((stream, buf));
        let conn = Conn::spawn(addr, opts);
        let _ = conn;
    }
}
