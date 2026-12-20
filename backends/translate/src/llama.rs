//! The conversation with `llama-server` (llama.cpp's HTTP server, listening on the loopback address of the same container).
//!
//! One chat request per translation: the instruction, a blank line and the text as one user message, greedy decoding (`temperature` 0, `top_k` 1), no prompt cache (each request is a different sentence,
//! and a cache would keep the person's text in the server longer than the call), a limit on the answer's length. The chat template is the one stored in the GGUF file.
//! Measured this way in `tools/translate-eval` (decision 0066): zh to en 810 / 1016 ms and en to zh 669 / 720 ms, median and 95th percentile.

use std::net::SocketAddr;

use serde_json::{json, Value};

use crate::http::{self, HttpError};

/// Health of the model server, as the adapter needs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerState {
    /// The model is loaded and a request would be served.
    Ready,
    /// The process is up and the model is still being loaded (`503` from `/health`).
    Loading,
    /// Nothing answers on the port.
    Down,
    /// Something answered, but not what `llama-server` answers.
    Odd,
}

/// Why a completion gave nothing. No variant carries the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LlamaError {
    /// Nothing is listening, or the model is still loading: the caller says `REFUSED`, the Gateway keeps the source text.
    Unavailable,
    /// The server answered, but not with a usable answer (an error status, JSON that is not a chat answer, no text).
    Broken(&'static str),
}

impl std::fmt::Display for LlamaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LlamaError::Unavailable => f.write_str("the model server is not available"),
            LlamaError::Broken(why) => write!(f, "the model server gave no usable answer: {why}"),
        }
    }
}

impl std::error::Error for LlamaError {}

/// A client of one `llama-server`.
#[derive(Debug, Clone)]
pub struct Llama {
    addr: SocketAddr,
}

impl Llama {
    pub fn new(addr: SocketAddr) -> Self {
        Self { addr }
    }

    /// The request body for one completion. Public for the tests; the text is in it.
    pub fn body(prompt: &str, max_tokens: u32) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "messages": [{ "role": "user", "content": prompt }],
            "temperature": 0,
            "top_k": 1,
            "max_tokens": max_tokens,
            "cache_prompt": false,
            "stream": false,
        }))
        .expect("a JSON value can be serialized")
    }

    /// Asks for one completion. The caller bounds it with a timeout; dropping the future closes the connection, and the server stops generating.
    pub async fn complete(&self, prompt: &str, max_tokens: u32) -> Result<String, LlamaError> {
        let body = Self::body(prompt, max_tokens);
        let response = http::request(self.addr, "POST", "/v1/chat/completions", &body).await.map_err(|e| match e {
            HttpError::Connect(_) => LlamaError::Unavailable,
            HttpError::Protocol(why) => LlamaError::Broken(why),
        })?;
        match response.status {
            200 => {}
            503 => return Err(LlamaError::Unavailable),
            _ => return Err(LlamaError::Broken("error status")),
        }
        let value: Value = serde_json::from_slice(&response.body).map_err(|_| LlamaError::Broken("the body is not JSON"))?;
        let text = value
            .pointer("/choices/0/message/content")
            .and_then(Value::as_str)
            .ok_or(LlamaError::Broken("no answer in the body"))?
            .trim();
        if text.is_empty() {
            return Err(LlamaError::Broken("the answer is empty"));
        }
        Ok(text.to_string())
    }

    /// `GET /health`: `200` when the model is loaded, `503` while it loads.
    pub async fn state(&self) -> ServerState {
        match http::request(self.addr, "GET", "/health", b"").await {
            Ok(r) if r.status == 200 => ServerState::Ready,
            Ok(r) if r.status == 503 => ServerState::Loading,
            Ok(_) => ServerState::Odd,
            Err(HttpError::Connect(_)) => ServerState::Down,
            Err(HttpError::Protocol(_)) => ServerState::Odd,
        }
    }
}
