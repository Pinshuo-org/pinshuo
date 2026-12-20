//! A very small HTTP/1.1 client for the one conversation this adapter has: a request to `llama-server` on the loopback address of the same container.
//!
//! Why not a library: the traffic is `POST` or `GET` with a JSON body to `127.0.0.1`, one request per connection (`Connection: close`), no TLS, no redirects, no keep-alive. A client library would bring
//! a TLS stack that the image must not contain (`libssl`, decision 0066). Closing the connection is also how a request is cancelled: `llama-server` stops generating when the client has gone, so
//! dropping the future that waits for the answer is the whole cancellation.
//!
//! No request or response body is ever put in an error message: the body holds the person's text.

use std::net::SocketAddr;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// The largest answer that is read. A translation of at most a few hundred characters is far below this; a server that sends more is not the one we expect.
pub const MAX_RESPONSE: usize = 1 << 20;

/// What went wrong, without any content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpError {
    /// The connection could not be made or broke: nothing is listening, or the server went away.
    Connect(String),
    /// The server answered something that is not HTTP, or more than [`MAX_RESPONSE`].
    Protocol(&'static str),
}

impl std::fmt::Display for HttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HttpError::Connect(detail) => write!(f, "connection failed: {detail}"),
            HttpError::Protocol(detail) => write!(f, "bad response: {detail}"),
        }
    }
}

impl std::error::Error for HttpError {}

/// One response: the status code and the body (chunked bodies are already joined).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

/// Sends one request and reads the whole answer. `body` is sent as `application/json` when it is not empty. There is no timeout in here; the caller wraps the future in one.
pub async fn request(addr: SocketAddr, method: &str, path: &str, body: &[u8]) -> Result<Response, HttpError> {
    let mut stream = TcpStream::connect(addr).await.map_err(|e| HttpError::Connect(e.kind().to_string()))?;
    stream.set_nodelay(true).ok();
    let mut head = format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nAccept: application/json\r\n");
    if !body.is_empty() {
        head.push_str(&format!("Content-Type: application/json\r\nContent-Length: {}\r\n", body.len()));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).await.map_err(|e| HttpError::Connect(e.kind().to_string()))?;
    stream.write_all(body).await.map_err(|e| HttpError::Connect(e.kind().to_string()))?;
    let mut raw = Vec::new();
    let mut limited = (&mut stream).take(MAX_RESPONSE as u64 + 1);
    limited.read_to_end(&mut raw).await.map_err(|e| HttpError::Connect(e.kind().to_string()))?;
    if raw.len() > MAX_RESPONSE {
        return Err(HttpError::Protocol("response too large"));
    }
    parse(&raw)
}

/// Parses a complete response (the connection was closed, so everything is here).
pub fn parse(raw: &[u8]) -> Result<Response, HttpError> {
    let split = find(raw, b"\r\n\r\n").ok_or(HttpError::Protocol("no end of headers"))?;
    let head = std::str::from_utf8(&raw[..split]).map_err(|_| HttpError::Protocol("headers are not text"))?;
    let rest = &raw[split + 4..];
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let mut parts = status_line.split_whitespace();
    if !parts.next().is_some_and(|v| v.starts_with("HTTP/1.")) {
        return Err(HttpError::Protocol("not an HTTP/1 status line"));
    }
    let status: u16 = parts.next().and_then(|s| s.parse().ok()).ok_or(HttpError::Protocol("no status code"))?;
    let mut chunked = false;
    let mut length = None;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim().to_ascii_lowercase();
            let value = value.trim();
            if name == "transfer-encoding" && value.to_ascii_lowercase().contains("chunked") {
                chunked = true;
            } else if name == "content-length" {
                length = value.parse::<usize>().ok();
            }
        }
    }
    let body = if chunked {
        dechunk(rest)?
    } else if let Some(length) = length {
        if rest.len() < length {
            return Err(HttpError::Protocol("body shorter than its length"));
        }
        rest[..length].to_vec()
    } else {
        rest.to_vec()
    };
    Ok(Response { status, body })
}

fn dechunk(mut data: &[u8]) -> Result<Vec<u8>, HttpError> {
    let mut out = Vec::new();
    loop {
        let end = find(data, b"\r\n").ok_or(HttpError::Protocol("bad chunk"))?;
        let size_text = std::str::from_utf8(&data[..end]).map_err(|_| HttpError::Protocol("bad chunk"))?;
        let size_text = size_text.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_text, 16).map_err(|_| HttpError::Protocol("bad chunk"))?;
        data = &data[end + 2..];
        if size == 0 {
            return Ok(out);
        }
        if data.len() < size + 2 {
            return Err(HttpError::Protocol("bad chunk"));
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size + 2..];
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_length_response() {
        let r = parse(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nContent-Type: application/json\r\n\r\nhello").unwrap();
        assert_eq!((r.status, r.body.as_slice()), (200, &b"hello"[..]));
    }

    #[test]
    fn a_chunked_response() {
        let r = parse(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n").unwrap();
        assert_eq!(r.body, b"hello world");
    }

    #[test]
    fn a_response_without_length_runs_to_the_end() {
        let r = parse(b"HTTP/1.0 503 Service Unavailable\r\n\r\n{}").unwrap();
        assert_eq!((r.status, r.body.as_slice()), (503, &b"{}"[..]));
    }

    #[test]
    fn garbage_is_a_protocol_error() {
        for raw in [&b""[..], b"hello", b"HTTP/1.1 abc\r\n\r\n", b"SMTP/1.1 200 OK\r\n\r\n", b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nshort", b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\n"] {
            assert!(matches!(parse(raw), Err(HttpError::Protocol(_))), "{:?}", String::from_utf8_lossy(raw));
        }
    }
}
