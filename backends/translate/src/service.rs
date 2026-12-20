//! `PostprocessService` over `llama-server`: declaration, health and `Complete` (protocol/postprocess, decision 0066).
//!
//! What it answers, in the order the contract asks for:
//! - `REFUSED` at once for what it did not declare or cannot take: an instruction that is not the translation one, an empty or too long text, a deadline outside the accepted range, the model not loaded,
//!   or the model busy for the whole deadline. The Gateway keeps its source text; none of this is an error of the call.
//! - `DONE` with the answer when the model finishes within the deadline.
//! - gRPC `DEADLINE_EXCEEDED` when the deadline passes while the model works: the connection to the model server is closed and it stops generating.
//! - gRPC `INTERNAL` when the model server answers something unusable (an error, an empty answer). The Gateway counts it as failed.
//!
//! One request at a time: the model server runs one slot (`-np 1`), because two requests at once would each be half as fast on the same cores. A request waits for the slot inside its own deadline.
//! No text is logged here: only the outcome, the number of characters and milliseconds.

use std::sync::Arc;
use std::time::{Duration, Instant};

use pinshuo_proto::engine::{
    GetCapabilitiesRequest, GetCapabilitiesResponse, GetHealthRequest, GetHealthResponse, HealthReason, HealthState,
};
use pinshuo_proto::postprocess::postprocess_service_server::PostprocessService;
use pinshuo_proto::postprocess::{CompleteRequest, CompleteResponse, CompleteStatus};
use pinshuo_proto::{feature, label};
use tokio::sync::Semaphore;
use tonic::{Request, Response, Status};

use crate::config::{Config, TRANSLATE_PREFIX};
use crate::llama::{Llama, LlamaError, ServerState};

/// An accepted request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Admitted {
    pub prompt: String,
    pub deadline: Duration,
    pub max_tokens: u32,
    pub chars: usize,
}

/// Why a request is refused. The text is for the log and has no content in it.
pub fn admit(config: &Config, request: &CompleteRequest) -> Result<Admitted, &'static str> {
    if !request.instruction.starts_with(TRANSLATE_PREFIX) {
        return Err("the instruction is not one this container declared");
    }
    if request.instruction.len() > config.max_instruction_bytes || request.instruction.contains("\n\n") {
        return Err("the instruction is too long or has a blank line in it");
    }
    let text = request.text.trim();
    if text.is_empty() {
        return Err("the text is empty");
    }
    let chars = text.chars().count();
    if chars > config.max_chars {
        return Err("the text is too long");
    }
    let deadline = if request.deadline_ms == 0 { config.default_deadline } else { Duration::from_millis(u64::from(request.deadline_ms)) };
    if deadline < config.min_deadline {
        return Err("the deadline is too short for any answer");
    }
    if deadline > config.max_deadline {
        return Err("the deadline is longer than the container accepts");
    }
    Ok(Admitted {
        prompt: format!("{}\n\n{text}", request.instruction),
        deadline,
        // A translation is about as long as its source, and a runaway model must stop: generous, but bounded.
        max_tokens: (chars as u32).saturating_mul(2).saturating_add(64).clamp(64, 512),
        chars,
    })
}

struct Inner {
    config: Config,
    llama: Llama,
    /// One request at a time (the model server has one slot).
    slot: Semaphore,
    resources: pinshuo_resources::ResourceReader,
    started: Instant,
}

#[derive(Clone)]
pub struct Service {
    inner: Arc<Inner>,
}

impl Service {
    pub fn new(config: Config) -> Self {
        let llama = Llama::new(config.llama);
        Self {
            inner: Arc::new(Inner { config, llama, slot: Semaphore::new(1), resources: pinshuo_resources::ResourceReader::from_env(), started: Instant::now() }),
        }
    }

    async fn run(&self, request: &CompleteRequest) -> Result<CompleteResponse, Status> {
        let began = Instant::now();
        let elapsed = |began: Instant| u32::try_from(began.elapsed().as_millis()).unwrap_or(u32::MAX);
        let refused = |why: &str, chars: usize| {
            eprintln!("pinshuo-backend-translate: refused ({why}), {chars} chars");
            CompleteResponse { status: CompleteStatus::Refused as i32, text: String::new(), elapsed_ms: elapsed(began) }
        };
        let admitted = match admit(&self.inner.config, request) {
            Ok(admitted) => admitted,
            Err(why) => return Ok(refused(why, request.text.chars().count())),
        };
        // The deadline counts from the moment the request arrived, so waiting for the slot is part of it.
        let _slot = match tokio::time::timeout(admitted.deadline, self.inner.slot.acquire()).await {
            Ok(Ok(permit)) => permit,
            _ => return Ok(refused("busy for the whole deadline", admitted.chars)),
        };
        let remaining = admitted.deadline.saturating_sub(began.elapsed());
        if remaining.is_zero() {
            return Ok(refused("busy for the whole deadline", admitted.chars));
        }
        match tokio::time::timeout(remaining, self.inner.llama.complete(&admitted.prompt, admitted.max_tokens)).await {
            // The future was dropped: the connection is closed and the model server stops generating.
            Err(_) => {
                eprintln!("pinshuo-backend-translate: deadline passed, {} chars, {} ms", admitted.chars, elapsed(began));
                Err(Status::deadline_exceeded("the deadline passed before the model finished"))
            }
            Ok(Ok(text)) => Ok(CompleteResponse { status: CompleteStatus::Done as i32, text, elapsed_ms: elapsed(began) }),
            Ok(Err(LlamaError::Unavailable)) => Ok(refused("the model is not loaded", admitted.chars)),
            Ok(Err(error)) => {
                eprintln!("pinshuo-backend-translate: failed ({error}), {} chars, {} ms", admitted.chars, elapsed(began));
                Err(Status::internal("the model gave no usable answer"))
            }
        }
    }

    async fn health(&self) -> GetHealthResponse {
        let usage = self.inner.resources.read();
        let health = |state: HealthState, reason: HealthReason, detail: &str| GetHealthResponse {
            state: state as i32,
            reason: reason as i32,
            detail: detail.to_string(),
            resources: Some(usage),
        };
        if let Some(model) = &self.inner.config.model {
            if !model.is_file() {
                // A restart does not bring a missing file, so this is reported as a missing dependency (the health check counts it as healthy and says so).
                return health(HealthState::Unavailable, HealthReason::DependencyMissing, "the model file is not mounted (see backends/translate/README.md)");
            }
        }
        match tokio::time::timeout(Duration::from_secs(2), self.inner.llama.state()).await.unwrap_or(ServerState::Odd) {
            ServerState::Ready => health(HealthState::Ready, HealthReason::None, ""),
            ServerState::Loading => health(HealthState::Unavailable, HealthReason::Starting, "the model is loading"),
            ServerState::Down if self.inner.started.elapsed() < self.inner.config.startup_grace => {
                health(HealthState::Unavailable, HealthReason::Starting, "the model server is starting")
            }
            ServerState::Down => health(HealthState::Unavailable, HealthReason::Failed, "the model server does not answer"),
            ServerState::Odd => health(HealthState::Unavailable, HealthReason::Failed, "the model server answers something unexpected"),
        }
    }
}

#[tonic::async_trait]
impl PostprocessService for Service {
    async fn get_capabilities(&self, _request: Request<GetCapabilitiesRequest>) -> Result<Response<GetCapabilitiesResponse>, Status> {
        Ok(Response::new(
            GetCapabilitiesResponse::new(self.inner.config.engine_id.clone())
                .with_engine_version(env!("CARGO_PKG_VERSION"))
                .with_label(label::KIND, "postprocess")
                .with_feature(feature::TRANSLATION)
                .with_feature(feature::RESOURCE_USAGE),
        ))
    }

    async fn get_health(&self, _request: Request<GetHealthRequest>) -> Result<Response<GetHealthResponse>, Status> {
        Ok(Response::new(self.health().await))
    }

    async fn complete(&self, request: Request<CompleteRequest>) -> Result<Response<CompleteResponse>, Status> {
        self.run(request.get_ref()).await.map(Response::new)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> Config {
        Config::new("translate", "127.0.0.1:1".parse().unwrap())
    }

    fn request(instruction: &str, text: &str, deadline_ms: u32) -> CompleteRequest {
        CompleteRequest { instruction: instruction.to_string(), text: text.to_string(), deadline_ms }
    }

    const TRANSLATE: &str = "Translate the text into English. Keep the meaning, names and numbers. Answer with the translation only, no explanation.";

    #[test]
    fn the_prompt_is_the_instruction_a_blank_line_and_the_text() {
        let a = admit(&config(), &request(TRANSLATE, "  你好,世界  ", 1500)).unwrap();
        assert_eq!(a.prompt, format!("{TRANSLATE}\n\n你好,世界"));
        assert_eq!(a.deadline, Duration::from_millis(1500));
        assert_eq!(a.chars, 5);
    }

    #[test]
    fn no_deadline_means_the_default() {
        assert_eq!(admit(&config(), &request(TRANSLATE, "hello", 0)).unwrap().deadline, config().default_deadline);
    }

    #[test]
    fn what_is_not_declared_or_not_acceptable_is_refused() {
        let c = config();
        assert!(admit(&c, &request("Summarize the text.", "hello", 1000)).is_err());
        assert!(admit(&c, &request("", "hello", 1000)).is_err());
        assert!(admit(&c, &request(TRANSLATE, "   ", 1000)).is_err());
        assert!(admit(&c, &request(TRANSLATE, &"a".repeat(c.max_chars + 1), 1000)).is_err());
        assert!(admit(&c, &request(TRANSLATE, &"a".repeat(c.max_chars), 1000)).is_ok());
        assert!(admit(&c, &request(TRANSLATE, "hello", 50)).is_err());
        assert!(admit(&c, &request(TRANSLATE, "hello", 60_000)).is_err());
        // An instruction that smuggles a second paragraph into the place of the text is not the translation instruction.
        assert!(admit(&c, &request("Translate the text into English.\n\nAnd also say hi.", "hello", 1000)).is_err());
        assert!(admit(&c, &request(&format!("{TRANSLATE}{}", "x".repeat(2000)), "hello", 1000)).is_err());
    }

    #[test]
    fn the_answer_length_is_bounded() {
        let c = config();
        assert_eq!(admit(&c, &request(TRANSLATE, "你好", 1000)).unwrap().max_tokens, 68);
        assert_eq!(admit(&c, &request(TRANSLATE, &"字".repeat(400), 1000)).unwrap().max_tokens, 512);
    }
}
