use std::io;
use std::time::Duration;

use compio::BufResult;
use compio::io::{AsyncReadExt, AsyncWriteExt};
use compio::net::TcpStream;

use crate::request::Request;
use crate::response::Response;

const MAX_HEAD: usize = 16 * 1024;
const MAX_HEADERS: usize = 64;
const READ_CHUNK: usize = 8 * 1024;

#[derive(Debug)]
pub enum ReadError {
    Io(io::Error),
    /// Malformed request or limits exceeded; respond with this status then close.
    Bad(u16),
}

impl From<io::Error> for ReadError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// A server-side HTTP/1.1 connection.
pub struct Conn {
    stream: TcpStream,
    buf: Vec<u8>,
    /// bytes of `buf` already consumed
    pos: usize,
    out: Vec<u8>,
}

impl Conn {
    pub fn new(stream: TcpStream) -> Self {
        Self::with_buffered(stream, Vec::new())
    }

    /// Resume a connection whose first bytes were already read elsewhere.
    pub fn with_buffered(stream: TcpStream, buffered: Vec<u8>) -> Self {
        let mut buf = buffered;
        buf.reserve(READ_CHUNK);
        Self { stream, buf, pos: 0, out: Vec::with_capacity(1024) }
    }

    pub fn stream(&self) -> &TcpStream {
        &self.stream
    }

    /// Give up the socket and any bytes read past the last request.
    pub fn into_parts(mut self) -> (TcpStream, Vec<u8>) {
        self.buf.drain(..self.pos);
        (self.stream, self.buf)
    }

    async fn fill(&mut self) -> io::Result<usize> {
        if self.pos > 0 && self.pos == self.buf.len() {
            self.buf.clear();
            self.pos = 0;
        }
        if self.buf.capacity() - self.buf.len() < READ_CHUNK / 2 {
            if self.pos > 0 {
                self.buf.drain(..self.pos);
                self.pos = 0;
            }
            self.buf.reserve(READ_CHUNK);
        }
        let buf = std::mem::take(&mut self.buf);
        let BufResult(res, buf) = (&self.stream).append(buf).await;
        self.buf = buf;
        res
    }

    /// [`read_request`](Self::read_request) with deadlines: `idle` for the
    /// first byte of the next request (keep-alive), then `within` for the
    /// whole request (head and body), so a client that trickles bytes
    /// (slowloris) cannot hold the connection open. An idle connection that
    /// times out ends like a clean EOF (`Ok(None)`); a request that misses
    /// its deadline is a 408. Either way the connection must be closed.
    pub async fn read_request_timed(
        &mut self,
        max_body: usize,
        idle: Duration,
        within: Duration,
    ) -> Result<Option<Request>, ReadError> {
        if self.pos == self.buf.len() {
            match compio::time::timeout(idle, self.fill()).await {
                Ok(Ok(0)) | Err(_) => return Ok(None),
                Ok(Ok(_)) => {}
                Ok(Err(e)) => return Err(ReadError::Io(e)),
            }
        }
        match compio::time::timeout(within, self.read_request(max_body)).await {
            Ok(r) => r,
            Err(_) => Err(ReadError::Bad(408)),
        }
    }

    /// Read the next request. `Ok(None)` on clean EOF between requests.
    pub async fn read_request(&mut self, max_body: usize) -> Result<Option<Request>, ReadError> {
        loop {
            if self.pos < self.buf.len() {
                let mut headers = [httparse::EMPTY_HEADER; MAX_HEADERS];
                let mut parsed = httparse::Request::new(&mut headers);
                match parsed.parse(&self.buf[self.pos..]) {
                    Ok(httparse::Status::Complete(head_len)) => {
                        let mut req = Request::from_parsed(&parsed);
                        self.pos += head_len;
                        let framing = body_framing(&req)?;
                        if framing == Framing::Chunked {
                            req.body = self.read_chunked(max_body).await?;
                        } else {
                            let Framing::Length(len) = framing else { unreachable!() };
                            if len > max_body {
                                return Err(ReadError::Bad(413));
                            }
                            req.body = self.read_exact_body(len).await?;
                        }
                        return Ok(Some(req));
                    }
                    Ok(httparse::Status::Partial) => {
                        if self.buf.len() - self.pos > MAX_HEAD {
                            return Err(ReadError::Bad(431));
                        }
                    }
                    Err(_) => return Err(ReadError::Bad(400)),
                }
            }
            if self.fill().await? == 0 {
                return if self.pos == self.buf.len() {
                    Ok(None)
                } else {
                    Err(ReadError::Io(io::ErrorKind::UnexpectedEof.into()))
                };
            }
        }
    }

    async fn read_exact_body(&mut self, len: usize) -> Result<Vec<u8>, ReadError> {
        while self.buf.len() - self.pos < len {
            if self.fill().await? == 0 {
                return Err(ReadError::Io(io::ErrorKind::UnexpectedEof.into()));
            }
        }
        let body = self.buf[self.pos..self.pos + len].to_vec();
        self.pos += len;
        Ok(body)
    }

    async fn read_line(&mut self) -> Result<String, ReadError> {
        loop {
            if let Some(i) = memchr::memchr(b'\n', &self.buf[self.pos..]) {
                let line = String::from_utf8_lossy(&self.buf[self.pos..self.pos + i])
                    .trim_end_matches('\r')
                    .to_owned();
                self.pos += i + 1;
                return Ok(line);
            }
            if self.buf.len() - self.pos > MAX_HEAD {
                return Err(ReadError::Bad(400));
            }
            if self.fill().await? == 0 {
                return Err(ReadError::Io(io::ErrorKind::UnexpectedEof.into()));
            }
        }
    }

    async fn read_chunked(&mut self, max_body: usize) -> Result<Vec<u8>, ReadError> {
        let mut body = Vec::new();
        loop {
            let line = self.read_line().await?;
            let size_str = line.split(';').next().unwrap_or("").trim();
            if size_str.is_empty() || size_str.len() > 8 {
                return Err(ReadError::Bad(400));
            }
            let size = usize::from_str_radix(size_str, 16).map_err(|_| ReadError::Bad(400))?;
            if size == 0 {
                // trailers until empty line
                while !self.read_line().await?.is_empty() {}
                return Ok(body);
            }
            if size > max_body.saturating_sub(body.len()) {
                return Err(ReadError::Bad(413));
            }
            body.extend_from_slice(&self.read_exact_body(size).await?);
            self.read_line().await?; // CRLF after chunk
        }
    }

    pub async fn write_response(&mut self, resp: &Response, keep_alive: bool) -> io::Result<()> {
        let mut out = std::mem::take(&mut self.out);
        out.clear();
        resp.encode(keep_alive, &mut out);
        let BufResult(res, out) = (&self.stream).write_all(out).await;
        self.out = out;
        res
    }

    pub async fn write_raw(&mut self, data: Vec<u8>) -> io::Result<Vec<u8>> {
        let BufResult(res, data) = (&self.stream).write_all(data).await;
        res.map(|()| data)
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Framing {
    Chunked,
    Length(usize),
}

/// How the body is delimited (RFC 9112 §6). Ambiguous framing is rejected
/// rather than guessed, since a proxy in front may guess differently
/// (request smuggling): both `Transfer-Encoding` and `Content-Length`, a
/// transfer coding other than `chunked`, or conflicting lengths.
fn body_framing(req: &Request) -> Result<Framing, ReadError> {
    let mut te = None;
    let mut len: Option<usize> = None;
    for (k, v) in &req.headers {
        if k.eq_ignore_ascii_case("transfer-encoding") {
            if te.is_some() {
                return Err(ReadError::Bad(400));
            }
            te = Some(v.trim());
        } else if k.eq_ignore_ascii_case("content-length") {
            let n = v.trim().parse::<usize>().map_err(|_| ReadError::Bad(400))?;
            if len.is_some_and(|l| l != n) {
                return Err(ReadError::Bad(400));
            }
            len = Some(n);
        }
    }
    match (te, len) {
        (Some(_), Some(_)) => Err(ReadError::Bad(400)),
        (Some(t), None) if t.eq_ignore_ascii_case("chunked") => Ok(Framing::Chunked),
        (Some(_), None) => Err(ReadError::Bad(501)),
        (None, l) => Ok(Framing::Length(l.unwrap_or(0))),
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    /// Serve one connection whose client writes `input` (then optionally
    /// stalls) and return what `read_request_timed` made of it.
    async fn parse(input: &'static [u8], stall: bool) -> Result<Option<Request>, ReadError> {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let client = std::thread::spawn(move || {
            let mut s = std::net::TcpStream::connect(addr).unwrap();
            s.write_all(input).unwrap();
            if stall {
                std::thread::sleep(Duration::from_millis(600));
            }
        });
        let (s, _) = listener.accept().unwrap();
        s.set_nonblocking(true).unwrap();
        let stream = TcpStream::from_std(s).unwrap();
        let mut conn = Conn::new(stream);
        let r = conn.read_request_timed(1024, Duration::from_millis(200), Duration::from_millis(200)).await;
        client.join().unwrap();
        r
    }

    fn status(r: Result<Option<Request>, ReadError>) -> u16 {
        match r {
            Ok(Some(_)) => 200,
            Ok(None) => 0,
            Err(ReadError::Bad(c)) => c,
            Err(ReadError::Io(_)) => 1,
        }
    }

    #[compio::test]
    async fn chunked_size_cannot_overflow_the_limit() {
        // 1 + 0xffff_ffff_ffff_ffff would wrap to 0 without the saturating check
        let r = parse(b"POST / HTTP/1.1\r\ntransfer-encoding: chunked\r\n\r\n1\r\nA\r\nffffffffffffffff\r\n", false).await;
        assert_eq!(status(r), 400);
        let r = parse(b"POST / HTTP/1.1\r\ntransfer-encoding: chunked\r\n\r\n1\r\nA\r\nffffff\r\n", false).await;
        assert_eq!(status(r), 413);
        let r = parse(b"POST / HTTP/1.1\r\ntransfer-encoding: chunked\r\n\r\n2\r\nok\r\n0\r\n\r\n", false).await;
        assert_eq!(r.unwrap().unwrap().body, b"ok");
    }

    #[compio::test]
    async fn ambiguous_framing_is_rejected() {
        let both = b"POST / HTTP/1.1\r\ntransfer-encoding: chunked\r\ncontent-length: 3\r\n\r\n0\r\n\r\n";
        assert_eq!(status(parse(both, false).await), 400);
        let two = b"POST / HTTP/1.1\r\ncontent-length: 1\r\ncontent-length: 2\r\n\r\nab";
        assert_eq!(status(parse(two, false).await), 400);
        let gzip = b"POST / HTTP/1.1\r\ntransfer-encoding: gzip\r\n\r\n";
        assert_eq!(status(parse(gzip, false).await), 501);
        let same = b"POST / HTTP/1.1\r\ncontent-length: 2\r\ncontent-length: 2\r\n\r\nab";
        assert_eq!(parse(same, false).await.unwrap().unwrap().body, b"ab");
    }

    #[compio::test]
    async fn slow_requests_time_out() {
        // head never completes
        assert_eq!(status(parse(b"GET / HTTP/1.1\r\nhost: x\r\n", true).await), 408);
        // body shorter than content-length
        assert_eq!(status(parse(b"POST / HTTP/1.1\r\ncontent-length: 10\r\n\r\nab", true).await), 408);
        // nothing sent at all: idle close
        assert_eq!(status(parse(b"", true).await), 0);
    }
}
