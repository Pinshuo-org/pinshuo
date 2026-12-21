//! The translation step of a final voice text (decision 0066, plan step 3; online services since decision 0068).
//!
//! [`Translator`] is the [`VoiceFinalizer`] the Gateway binary wires when `[gateway] voice_translate` is on or a settings directory is there for the settings page to switch it on (decision 0069); whether it translates, and
//! with which service, is decided for each utterance from the settings in force then. For one utterance it takes the direction the person
//! chose, asks the online service ([`crate::translate_online`]: Azure AI Translator or the free Google endpoint) for the translation, and turns how it ended into a [`TranslationStatus`]. The rules of ADR 0060
//! have already run (they run before every finalizer, see `speech::defer_final`), so the translation is the last step before the commit.
//!
//! What is fixed here, from ADR 0066 item 6 (unchanged by ADR 0068):
//!
//! - **Deadline.** 1.0 s plus 40 ms per source character, at most 8 s, never more than the budget the Gateway gives (the final-result timeout). A budget too small to be worth a call is a skipped translation.
//!   An online service answers in a fraction of that; the numbers are the limit of how long a stalled call may hold an utterance.
//! - **Window.** 2 to 175 source characters. Text outside it is not sent: nothing is gained from one character, a long text is a long wait and a larger bill.
//! - **Growth limit.** An answer longer than a few times its source is not a translation. 8 times the source plus 32 characters for a Chinese source (a short Chinese sentence is routinely much longer in
//!   English), 4 times plus 32 otherwise.
//! - **Fails open.** An error, a refusal, a timeout, an empty or runaway answer: the source text goes on, and the status says which of them it was.
//!
//! The call is blocking: it runs on a blocking thread of the runtime, never a worker and never under a lock.
//! **The source text leaves the machine** (ADR 0068). It is never logged, and neither is the answer: a log line has the direction, a character count, the status, the time, the service and a reason without text.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pinshuo_config::translate::{parse_direction, Direction};
use pinshuo_proto::client::TranslationStatus;

use crate::frontend::{FinalizeRequest, Finalized, VoiceFinalizer};
use crate::config::GatewaySection;
use crate::translate_online::{provider_now, CallError, Provider};

/// The deadline of a call: this plus [`PER_CHAR`] for each source character, at most [`CAP`].
const BASE: Duration = Duration::from_millis(1000);
const PER_CHAR: Duration = Duration::from_millis(40);
const CAP: Duration = Duration::from_secs(8);
/// A deadline shorter than this is not worth a call: the translation is skipped.
const FLOOR: Duration = Duration::from_millis(250);
/// The window of source characters that are sent.
pub(crate) const MIN_CHARS: usize = 2;
pub(crate) const MAX_CHARS: usize = 175;
/// The growth limit for a Chinese source (see the module notes) and for the others.
const GROWTH_FROM_CHINESE: usize = 8;
const GROWTH_DEFAULT: usize = 4;
const GROWTH_MARGIN: usize = 32;

/// The deadline for a text of `chars` characters when the caller allows `budget` at most. Not more than [`CAP`] and not more than the budget.
pub(crate) fn deadline_for(chars: usize, budget: Duration) -> Duration {
    (BASE + PER_CHAR * chars as u32).min(CAP).min(budget)
}

/// Translates with an online service. The service, its address and key are read from the settings in force on every utterance (decision 0069), so the settings page decides and no restart is needed.
pub struct Translator {
    section: GatewaySection,
    /// The service the text was last sent to, to say so in the log when it changes.
    announced: Mutex<Option<&'static str>>,
}

impl Translator {
    /// The finalizer for a Gateway configuration: `None` when translation cannot be switched on at all, which is when `[gateway] voice_translate` is off and there is no settings directory for the page to write into.
    /// The one place that decides how the configuration becomes a translator, used by the binary and the tests.
    /// Nothing is contacted here: a service that cannot be reached, or a key that is not in place yet, is a skipped translation at the time of the call and never a failed start.
    pub fn from_config(config: &crate::GatewayConfig) -> Result<Option<Arc<dyn VoiceFinalizer>>, String> {
        let section = &config.gateway;
        if !section.voice_translate && section.settings_dir_path().is_none() {
            return Ok(None);
        }
        Ok(Some(Arc::new(Self { section: section.clone(), announced: Mutex::new(None) }) as Arc<dyn VoiceFinalizer>))
    }

    /// The name of the service in use now, for the start-up line (`azure`, `google`); `None` when translation is off.
    pub fn provider_name(config: &crate::GatewayConfig) -> Option<&'static str> {
        config.gateway.translate_now().map(|now| now.provider.name())
    }

    /// Says in the log, once for each change, which service the text goes to: the consent of decision 0068 is visible where it matters.
    fn announce(&self, provider: &'static str) {
        let mut last = self.announced.lock().unwrap_or_else(|e| e.into_inner());
        if *last != Some(provider) {
            *last = Some(provider);
            eprintln!("voice translation: the text of a translated utterance is sent to the online service {provider}");
        }
    }
}

impl VoiceFinalizer for Translator {
    fn wants(&self, translate: &str) -> bool {
        parse_direction(translate).is_some() && self.section.translate_now().is_some()
    }

    fn finalize(&self, request: FinalizeRequest) -> Finalized {
        let Some(direction) = parse_direction(&request.translate) else {
            return Finalized::unchanged(request.text);
        };
        // The settings are read again for every utterance; switched off (or no service named) since `wants` was asked, the text goes on as it is.
        let Some(provider) = provider_now(&self.section) else {
            return Finalized::unchanged(request.text);
        };
        self.announce(provider.name());
        let started = Instant::now();
        let chars = request.text.chars().count();
        let (done, why) = self.translate(provider.as_ref(), direction, request.text, chars, request.budget);
        // Direction, a count, the status, the time, the service and a reason; never the text.
        let why = why.map(|why| format!(", {why}")).unwrap_or_default();
        eprintln!(
            "voice translation: {}, {}, {} chars, {} ms, via {}{}",
            status_name(done.translation),
            direction.code(),
            chars,
            started.elapsed().as_millis(),
            provider.name(),
            why
        );
        done
    }
}

impl Translator {
    fn translate(&self, provider: &dyn Provider, direction: Direction, text: String, chars: usize, budget: Duration) -> (Finalized, Option<String>) {
        let deadline = deadline_for(chars, budget);
        if !(MIN_CHARS..=MAX_CHARS).contains(&chars) || text.trim().is_empty() || deadline < FLOOR {
            return (Finalized { text, translation: TranslationStatus::Skipped }, Some("outside the window or no time left".into()));
        }
        let growth = if direction.source.code == "zh" { GROWTH_FROM_CHINESE } else { GROWTH_DEFAULT };
        let (status, answer, why) = match provider.translate(direction.source, direction.target, &text, deadline) {
            Ok(answer) => judge(&text, chars, answer.trim(), growth),
            Err(CallError::Unavailable(why)) => (TranslationStatus::Skipped, None, Some(why)),
            Err(CallError::TimedOut) => (TranslationStatus::TimedOut, None, None),
            Err(CallError::Failed(why)) => (TranslationStatus::Failed, None, Some(why)),
        };
        let text = match (status, answer) {
            (TranslationStatus::Applied, Some(answer)) => answer,
            _ => text,
        };
        (Finalized { text, translation: status }, why)
    }
}

/// What to make of an answer: an empty or runaway one failed; one that is the source itself had nothing to translate; anything else is the translation.
fn judge(source: &str, chars: usize, answer: &str, growth: usize) -> (TranslationStatus, Option<String>, Option<String>) {
    let answer_chars = answer.chars().count();
    if answer_chars == 0 {
        (TranslationStatus::Failed, None, Some("empty answer".into()))
    } else if answer_chars > chars * growth + GROWTH_MARGIN {
        (TranslationStatus::Failed, None, Some("the answer is far longer than the text".into()))
    } else if answer == source.trim() {
        (TranslationStatus::Skipped, None, Some("the answer is the text itself".into()))
    } else {
        (TranslationStatus::Applied, Some(answer.to_string()), None)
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

    #[test]
    fn an_answer_is_judged_by_its_length_and_by_whether_it_is_the_source() {
        let applied = judge("你好世界", 4, "Hello, world", GROWTH_FROM_CHINESE);
        assert_eq!((applied.0, applied.1.as_deref()), (TranslationStatus::Applied, Some("Hello, world")));
        assert_eq!(judge("你好世界", 4, "", GROWTH_FROM_CHINESE).0, TranslationStatus::Failed);
        assert_eq!(judge("你好世界", 4, "你好世界", GROWTH_FROM_CHINESE).0, TranslationStatus::Skipped);
        // 3 source characters: 8 * 3 + 32 = 56 is the longest kept for a Chinese source, 4 * 3 + 32 = 44 for the others.
        assert_eq!(judge("你好吗", 3, &"a".repeat(56), GROWTH_FROM_CHINESE).0, TranslationStatus::Applied);
        assert_eq!(judge("你好吗", 3, &"a".repeat(57), GROWTH_FROM_CHINESE).0, TranslationStatus::Failed);
        assert_eq!(judge("abc", 3, &"你".repeat(44), GROWTH_DEFAULT).0, TranslationStatus::Applied);
        assert_eq!(judge("abc", 3, &"你".repeat(45), GROWTH_DEFAULT).0, TranslationStatus::Failed);
    }
}
