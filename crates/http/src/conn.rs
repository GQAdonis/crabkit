use std::io;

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
                        if req.header("transfer-encoding").is_some_and(|v| v.contains("chunked")) {
                            req.body = self.read_chunked(max_body).await?;
                        } else {
                            let len = match req.header("content-length") {
                                Some(v) => v.trim().parse::<usize>().map_err(|_| ReadError::Bad(400))?,
                                None => 0,
                            };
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
            let size = usize::from_str_radix(size_str, 16).map_err(|_| ReadError::Bad(400))?;
            if size == 0 {
                // trailers until empty line
                while !self.read_line().await?.is_empty() {}
                return Ok(body);
            }
            if body.len() + size > max_body {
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
