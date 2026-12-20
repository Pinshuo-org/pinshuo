//! The translation step of a final voice text (decision 0066, plan step 3).
//!
//! [`Translator`] is the [`VoiceFinalizer`] the Gateway binary wires when `[gateway] voice_translate` is on. For one utterance it builds the prompt flow of `pinshuo-chain` from the direction the person chose
//! (`Flow::translate`, the target language by name), runs it as a one-hook chain with a completer that calls the model container's `Complete` (`protocol/postprocess/`), and turns how it ended into a
//! [`TranslationStatus`]. The rules of ADR 0060 have already run (they run before every finalizer, see `speech::defer_final`), so the translation is the last step before the commit.
//!
//! What is fixed here, from ADR 0066 item 6:
//!
//! - **Deadline.** 1.0 s plus 40 ms per source character, at most 8 s, never more than the budget the Gateway gives (the final-result timeout). A budget too small to be worth a call is a skipped translation.
//! - **Window.** 2 to 175 source characters. Text outside it is not sent: nothing is gained from one character, and the formula reaches its cap at 175.
//! - **Growth limit.** A `zh-en` answer is routinely much longer than its source (ratios up to 5.9 were measured), so the limit that discards a runaway answer is 8 times the input for a Chinese source and the
//!   flow's default (4) otherwise.
//! - **Fails open.** An error, a refusal, a timeout, an empty or runaway answer: the source text goes on, and the status says which of them it was. `LlmHook` keeps no reason, so the completer records it in a cell
//!   that is read after the chain.
//!
//! The completer is synchronous (the contract of `pinshuo_chain::llm`): it blocks the thread it is called on, which is a blocking thread of the runtime, never a worker and never under a lock.
//! The text and the answer are never logged: a log line has the direction, a character count, the status and the time.

use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use hyper_util::rt::TokioIo;
use pinshuo_chain::llm::{CompleteError, Completer, Flow, LlmHook, Request};
use pinshuo_chain::{Chain, Status};
use pinshuo_config::translate::{parse_direction, Direction};
use pinshuo_proto::client::TranslationStatus;
use pinshuo_proto::postprocess::postprocess_service_client::PostprocessServiceClient;
use pinshuo_proto::postprocess::{CompleteRequest, CompleteStatus};
use tokio::net::{TcpStream, UnixStream};
use tokio::runtime::Handle;
use tonic::transport::{Channel, Endpoint, Uri};
use tower::service_fn;

use crate::config::BackendAddress;
use crate::frontend::{FinalizeRequest, Finalized, VoiceFinalizer};

/// The fixed name of the flow, for logs.
const NAME: &str = "voice-translate";
/// The deadline of a call: this plus [`PER_CHAR`] for each source character, at most [`CAP`].
const BASE: Duration = Duration::from_millis(1000);
const PER_CHAR: Duration = Duration::from_millis(40);
const CAP: Duration = Duration::from_secs(8);
/// A deadline shorter than this is not worth a call: the translation is skipped.
const FLOOR: Duration = Duration::from_millis(250);
/// The window of source characters that are sent.
pub(crate) const MIN_CHARS: usize = 2;
pub(crate) const MAX_CHARS: usize = 175;
/// The growth limit for a Chinese source (see the module notes).
const GROWTH_FROM_CHINESE: usize = 8;

/// The deadline for a text of `chars` characters when the caller allows `budget` at most. Not more than [`CAP`] and not more than the budget.
pub(crate) fn deadline_for(chars: usize, budget: Duration) -> Duration {
    (BASE + PER_CHAR * chars as u32).min(CAP).min(budget)
}

/// Translates with a model container behind `Complete`.
pub struct Translator {
    client: PostprocessServiceClient<Channel>,
    handle: Handle,
}

impl Translator {
    /// The finalizer for a Gateway configuration: `None` when `voice_translate` is off. The one place that decides how the configuration becomes a translator, used by the binary and the tests.
    /// Must be called inside the tokio runtime (see [`Translator::new`]).
    pub fn from_config(config: &crate::GatewayConfig) -> Result<Option<std::sync::Arc<dyn VoiceFinalizer>>, String> {
        match (config.gateway.voice_translate, &config.gateway.voice_translate_service) {
            (true, Some(address)) => Ok(Some(std::sync::Arc::new(Self::new(address)?))),
            _ => Ok(None),
        }
    }

    /// A translator for the service at `address`. The connection is made when it is first needed and again after it drops, so a service that is not running yet (or any more) is a failed call and never
    /// a failed start. Must be called inside the tokio runtime that will run the finalizer's blocking threads.
    pub fn new(address: &BackendAddress) -> Result<Self, String> {
        let channel = match address {
            BackendAddress::Unix(path) => {
                let path = path.clone();
                Endpoint::from_static("http://pinshuo.postprocess").connect_with_connector_lazy(service_fn(move |_: Uri| {
                    let path = path.clone();
                    async move { Ok::<_, std::io::Error>(TokioIo::new(UnixStream::connect(path).await?)) }
                }))
            }
            BackendAddress::Tcp { host, port } => {
                let host = if host.contains(':') { format!("[{host}]") } else { host.clone() };
                let target = format!("{host}:{port}");
                let endpoint = Endpoint::from_shared(format!("http://{target}")).map_err(|e| e.to_string())?;
                endpoint.connect_with_connector_lazy(service_fn(move |_: Uri| {
                    let target = target.clone();
                    async move {
                        let stream = TcpStream::connect(target).await?;
                        stream.set_nodelay(true)?;
                        Ok::<_, std::io::Error>(TokioIo::new(stream))
                    }
                }))
            }
        };
        Ok(Self { client: PostprocessServiceClient::new(channel), handle: Handle::current() })
    }
}

impl VoiceFinalizer for Translator {
    fn wants(&self, translate: &str) -> bool {
        parse_direction(translate).is_some()
    }

    fn finalize(&self, request: FinalizeRequest) -> Finalized {
        let Some(direction) = parse_direction(&request.translate) else {
            return Finalized::unchanged(request.text);
        };
        let started = Instant::now();
        let chars = request.text.chars().count();
        let done = self.translate(direction, request.text, chars, request.budget);
        // Direction, a count, the status and the time; never the text.
        eprintln!("voice translation: {}, {}, {} chars, {} ms", status_name(done.translation), direction.code(), chars, started.elapsed().as_millis());
        done
    }
}

impl Translator {
    fn translate(&self, direction: Direction, text: String, chars: usize, budget: Duration) -> Finalized {
        let deadline = deadline_for(chars, budget);
        if !(MIN_CHARS..=MAX_CHARS).contains(&chars) || text.trim().is_empty() || deadline < FLOOR {
            return Finalized { text, translation: TranslationStatus::Skipped };
        }
        let mut flow = Flow::translate(NAME, direction.target.name).window(MIN_CHARS, MAX_CHARS).deadline(deadline);
        if direction.source.code == "zh" {
            flow.max_growth = GROWTH_FROM_CHINESE;
        }
        let max_growth = flow.max_growth;
        let completer = ServiceCompleter { client: &self.client, handle: &self.handle, seen: Seen::default() };
        let hook = LlmHook::new(flow, &completer);
        let report = Chain::new(vec![&hook]).expect("one hook is a valid chain").run(&text, "", None, false);
        let status = match report.steps.first().map(|step| step.status) {
            Some(Status::Changed) => TranslationStatus::Applied,
            Some(Status::TimedOut) => TranslationStatus::TimedOut,
            Some(Status::Panicked | Status::Refused) => TranslationStatus::Failed,
            // The hook answered `Skip`: the call did not happen, failed, or its answer was thrown away. The cell says which.
            _ => completer.seen.status(chars, max_growth),
        };
        let text = if status == TranslationStatus::Applied { report.text } else { text };
        Finalized { text, translation: status }
    }
}

fn status_name(status: TranslationStatus) -> &'static str {
    match status {
        TranslationStatus::Unspecified => "not asked",
        TranslationStatus::Applied => "applied",
        TranslationStatus::Skipped => "skipped",
        TranslationStatus::TimedOut => "timed out",
        TranslationStatus::Failed => "failed",
    }
}

/// What the completer saw during one call, for the reason `LlmHook` does not keep. Numbers only.
#[derive(Default)]
struct Seen {
    /// 0 no call was made, otherwise one of the `CALL_*` values.
    call: AtomicU8,
    /// Characters of the trimmed answer, when there was one.
    answer_chars: AtomicUsize,
}

const CALL_UNAVAILABLE: u8 = 1;
const CALL_TIMED_OUT: u8 = 2;
const CALL_REFUSED: u8 = 3;
const CALL_ANSWERED: u8 = 4;
const CALL_FAILED: u8 = 5;

impl Seen {
    fn note(&self, call: u8) {
        self.call.store(call, Ordering::SeqCst);
    }

    /// The status of a call that changed nothing. `Skipped` is "not tried or declined" (the service is not there, it refused, the answer was the source text itself); `Failed` is "the service went wrong, or an
    /// answer came and was thrown away" (empty, or longer than the growth limit allows).
    fn status(&self, chars: usize, max_growth: usize) -> TranslationStatus {
        match self.call.load(Ordering::SeqCst) {
            CALL_TIMED_OUT => TranslationStatus::TimedOut,
            CALL_FAILED => TranslationStatus::Failed,
            CALL_ANSWERED => {
                let answer = self.answer_chars.load(Ordering::SeqCst);
                if answer == 0 || answer > chars * max_growth + 32 {
                    TranslationStatus::Failed
                } else {
                    TranslationStatus::Skipped
                }
            }
            // No call, unavailable or refused.
            _ => TranslationStatus::Skipped,
        }
    }
}

/// The model container as a [`Completer`]: one `Complete` call, bounded by the request's deadline. Blocking.
struct ServiceCompleter<'a> {
    client: &'a PostprocessServiceClient<Channel>,
    handle: &'a Handle,
    seen: Seen,
}

impl Completer for &ServiceCompleter<'_> {
    fn complete(&self, request: &Request<'_>) -> Result<String, CompleteError> {
        let mut client = self.client.clone();
        let call = client.complete(tonic::Request::new(CompleteRequest {
            instruction: request.instruction.to_string(),
            text: request.text.to_string(),
            deadline_ms: request.deadline.as_millis().min(u128::from(u32::MAX)) as u32,
        }));
        // The thread is a blocking one (see the module notes), so `block_on` is allowed here. The timeout is the backstop for a service that does not keep to the deadline it was given.
        let outcome = self.handle.block_on(tokio::time::timeout(request.deadline, call));
        let reply = match outcome {
            Err(_) => {
                self.seen.note(CALL_TIMED_OUT);
                return Err(CompleteError::TimedOut);
            }
            Ok(Err(status)) if status.code() == tonic::Code::DeadlineExceeded => {
                self.seen.note(CALL_TIMED_OUT);
                return Err(CompleteError::TimedOut);
            }
            // No service on the other end (not started, not installed, the connection dropped): nothing was tried.
            Ok(Err(status)) if status.code() == tonic::Code::Unavailable => {
                self.seen.note(CALL_UNAVAILABLE);
                return Err(CompleteError::Unavailable);
            }
            // The service was there and the call went wrong (an internal error, a protocol mismatch).
            Ok(Err(_)) => {
                self.seen.note(CALL_FAILED);
                return Err(CompleteError::Refused);
            }
            Ok(Ok(reply)) => reply.into_inner(),
        };
        if CompleteStatus::try_from(reply.status) != Ok(CompleteStatus::Done) {
            self.seen.note(CALL_REFUSED);
            return Err(CompleteError::Refused);
        }
        self.seen.answer_chars.store(reply.text.trim().chars().count(), Ordering::SeqCst);
        self.seen.note(CALL_ANSWERED);
        Ok(reply.text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_deadline_grows_with_the_text_and_is_capped() {
        let wide = Duration::from_secs(60);
        assert_eq!(deadline_for(15, wide), Duration::from_millis(1600));
        assert_eq!(deadline_for(110, wide), Duration::from_millis(5400));
        assert_eq!(deadline_for(175, wide), CAP, "the formula reaches the cap at the top of the window");
        assert_eq!(deadline_for(100_000, wide), CAP);
    }

    #[test]
    fn the_deadline_is_never_more_than_the_budget() {
        assert_eq!(deadline_for(110, Duration::from_millis(1500)), Duration::from_millis(1500));
        assert_eq!(deadline_for(2, Duration::ZERO), Duration::ZERO);
    }
}
