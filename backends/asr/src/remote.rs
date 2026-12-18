//! One connection to the recognition service socket: one JSON line per request, one JSON line per reply.
//!
//! A reply looks like `{"ok":true,"result":{...}}` or `{"ok":false,"error":"reason"}`. Recognized text is passed only in the return value and is never logged.

use std::path::Path;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

/// Result of one call.
#[derive(Debug)]
pub enum Reply {
    Ok(Value),
    /// Service refusal: `error` is the short reason the service gives, e.g. `speech_busy` or `unknown_session`.
    Refused(String),
}

/// Transport failure: cannot connect, disconnected, timed out, or the reply is not the agreed JSON.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Broken {
    Connect,
    Closed,
    Timeout,
    Invalid,
}

pub struct Conn {
    reader: BufReader<UnixStream>,
    timeout: Duration,
}

impl Conn {
    pub async fn open(socket: &Path, timeout: Duration) -> Result<Self, Broken> {
        let stream = tokio::time::timeout(timeout, UnixStream::connect(socket))
            .await
            .map_err(|_| Broken::Timeout)?
            .map_err(|_| Broken::Connect)?;
        Ok(Self {
            reader: BufReader::new(stream),
            timeout,
        })
    }

    /// Send one request and read one line of reply.
    pub async fn call(&mut self, method: &str, session: Option<u64>) -> Result<Reply, Broken> {
        self.call_with(method, session, None).await
    }

    /// Same as [`Conn::call`], but also carries a `params` field (e.g. a vocabulary).
    pub async fn call_with(
        &mut self,
        method: &str,
        session: Option<u64>,
        params: Option<Value>,
    ) -> Result<Reply, Broken> {
        let mut request = json!({ "method": method });
        if let Some(session) = session {
            request["session"] = json!(session);
        }
        if let Some(params) = params {
            request["params"] = params;
        }
        let mut line = request.to_string();
        line.push('\n');
        let timeout = self.timeout;
        let round_trip = async {
            self.reader
                .get_mut()
                .write_all(line.as_bytes())
                .await
                .map_err(|_| Broken::Closed)?;
            let mut reply = String::new();
            let read = self
                .reader
                .read_line(&mut reply)
                .await
                .map_err(|_| Broken::Closed)?;
            if read == 0 {
                return Err(Broken::Closed);
            }
            Ok(reply)
        };
        let reply = tokio::time::timeout(timeout, round_trip)
            .await
            .map_err(|_| Broken::Timeout)??;
        parse_reply(&reply)
    }
}

pub fn parse_reply(line: &str) -> Result<Reply, Broken> {
    let value: Value = serde_json::from_str(line.trim()).map_err(|_| Broken::Invalid)?;
    match value.get("ok").and_then(Value::as_bool) {
        Some(true) => Ok(Reply::Ok(
            value.get("result").cloned().unwrap_or(Value::Null),
        )),
        Some(false) => Ok(Reply::Refused(
            value
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_string(),
        )),
        None => Err(Broken::Invalid),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ok_and_refused_replies_parse() {
        match parse_reply("{\"ok\":true,\"result\":{\"session\":3}}\n").unwrap() {
            Reply::Ok(v) => assert_eq!(v["session"], 3),
            other => panic!("{other:?}"),
        }
        match parse_reply("{\"ok\":false,\"error\":\"speech_busy\"}").unwrap() {
            Reply::Refused(e) => assert_eq!(e, "speech_busy"),
            other => panic!("{other:?}"),
        }
        assert_eq!(parse_reply("not json").unwrap_err(), Broken::Invalid);
        assert_eq!(parse_reply("{}").unwrap_err(), Broken::Invalid);
    }
}
