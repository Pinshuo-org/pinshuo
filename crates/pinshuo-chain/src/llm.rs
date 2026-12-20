//! Prompt flows: one general inline hook that hands the text to a language model with an instruction and uses the answer (decision 0064, after step 4).
//!
//! A flow is configuration, not code. Translation, "turn this into numbered points" or "rewrite in a formal tone" are the same [`LlmHook`] with a different [`Flow`] (an instruction, how the answer is used,
//! a deadline, a length window). A person can have several flows; each is one hook in the chain, in the order written.
//!
//! The model itself is behind [`Completer`]. This crate does no I/O: whoever wires a flow supplies a completer (a model container behind the contract of decision 0060 item 5, or a cloud service the
//! person switched on, decision 0064 owner item 4). Voice translation does not use it: it calls an online translation service directly (decision 0068). Contract of a completer:
//!
//! - It is synchronous and **bounds itself** by [`Request::deadline`]. The chain only checks the clock after the call (see the crate docs), so a completer that waits longer wastes the time and its answer is dropped.
//! - It returns an error that carries no text ([`CompleteError`]), never writes the text to a log, and never gets audio.
//!
//! What a flow guarantees on top of the chain's own rules (deadline, panic guard, undeclared intents, sensitive fields):
//!
//! - **Fails open.** An error, an empty answer or an answer far longer than the input is `Skip`: the text goes on as it was.
//! - **Does not call the model when it cannot help.** Text outside the length window of the flow is skipped before the call, so a one-word input or a very long one never costs a round trip.
//! - **No text in names or reports.** The hook's name is fixed and chosen by whoever builds the flow.

use std::time::Duration;

use crate::{Ctx, Hook, Intent, Kind};

/// What a completer is asked. Borrowed; it cannot keep it.
#[derive(Debug, Clone, Copy)]
pub struct Request<'a> {
    /// What to do with the text (the flow's instruction).
    pub instruction: &'a str,
    /// The text to work on.
    pub text: &'a str,
    /// The longest the completer may take; it must stop by then.
    pub deadline: Duration,
}

/// Why a completer gave no answer. No text, so it is safe to log by name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompleteError {
    /// No model reachable or not configured.
    Unavailable,
    /// The completer ran out of its deadline.
    TimedOut,
    /// The model or service refused or gave nothing usable.
    Refused,
}

/// A language model behind a function: instruction and text in, text out.
pub trait Completer: Sync {
    fn complete(&self, request: &Request<'_>) -> Result<String, CompleteError>;
}

/// How the model's answer is used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Output {
    /// The answer becomes the text (translation, numbered points).
    Replace,
    /// The answer is added after the text (a translation next to the original).
    Append,
    /// The answer is shown only in our own interface, never inserted.
    Annotate,
}

impl Output {
    fn kinds(self) -> &'static [Kind] {
        match self {
            Output::Replace => &[Kind::Replace],
            Output::Append => &[Kind::Append],
            Output::Annotate => &[Kind::Annotate],
        }
    }
}

/// One configured flow.
#[derive(Debug, Clone)]
pub struct Flow {
    /// Fixed name for logs. Chosen by the builder, never derived from text.
    pub name: &'static str,
    /// The instruction given to the model with the text.
    pub instruction: String,
    pub output: Output,
    /// The longest the whole call may take; also handed to the completer.
    pub deadline: Duration,
    /// Text shorter than this (in characters) is not sent.
    pub min_chars: usize,
    /// Text longer than this (in characters) is not sent.
    pub max_chars: usize,
    /// An answer longer than `input * max_growth + 32` characters is discarded as a runaway.
    pub max_growth: usize,
}

impl Flow {
    /// A flow that replaces the text with the model's answer, with a two second deadline and a window of 2 to 2000 characters.
    pub fn new(name: &'static str, instruction: impl Into<String>) -> Self {
        Self { name, instruction: instruction.into(), output: Output::Replace, deadline: Duration::from_secs(2), min_chars: 2, max_chars: 2000, max_growth: 4 }
    }

    pub fn output(mut self, output: Output) -> Self {
        self.output = output;
        self
    }

    pub fn deadline(mut self, deadline: Duration) -> Self {
        self.deadline = deadline;
        self
    }

    pub fn window(mut self, min_chars: usize, max_chars: usize) -> Self {
        self.min_chars = min_chars;
        self.max_chars = max_chars.max(min_chars);
        self
    }

    /// Translate into `language` (for example `"English"`). The answer is only the translation.
    pub fn translate(name: &'static str, language: &str) -> Self {
        Self::new(name, format!("Translate the text into {language}. Keep the meaning, names and numbers. Answer with the translation only, no explanation."))
    }

    /// Reorder the text into short numbered points (1. 2. 3. ...), in the language of the text.
    pub fn numbered_points(name: &'static str) -> Self {
        Self::new(name, "把文字整理成条理清楚的编号要点(1. 2. 3. ……),保持原文的语言和意思,不增加原文没有的内容。只回答整理后的要点,不要解释。")
            .window(20, 2000)
    }
}

/// The hook for a [`Flow`], with the model behind `C`.
pub struct LlmHook<C: Completer> {
    flow: Flow,
    completer: C,
}

impl<C: Completer> LlmHook<C> {
    pub fn new(flow: Flow, completer: C) -> Self {
        Self { flow, completer }
    }

    pub fn flow(&self) -> &Flow {
        &self.flow
    }
}

impl<C: Completer> Hook for LlmHook<C> {
    fn name(&self) -> &'static str {
        self.flow.name
    }

    fn deadline(&self) -> Duration {
        self.flow.deadline
    }

    fn intents(&self) -> &'static [Kind] {
        self.flow.output.kinds()
    }

    fn run(&self, ctx: &Ctx<'_>) -> Intent {
        let chars = ctx.text.chars().count();
        if chars < self.flow.min_chars || chars > self.flow.max_chars || ctx.text.trim().is_empty() {
            return Intent::Skip;
        }
        let request = Request { instruction: &self.flow.instruction, text: ctx.text, deadline: self.flow.deadline };
        let Ok(answer) = self.completer.complete(&request) else {
            return Intent::Skip;
        };
        let answer = answer.trim();
        if answer.is_empty() || answer.chars().count() > chars * self.flow.max_growth + 32 {
            return Intent::Skip;
        }
        match self.flow.output {
            Output::Replace => Intent::Replace(answer.to_string()),
            Output::Append => Intent::Append(answer.to_string()),
            Output::Annotate => Intent::Annotate(answer.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Chain, Status};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    /// A completer from a closure that also counts its calls.
    struct Fake<G: Fn(&Request<'_>) -> Result<String, CompleteError> + Sync> {
        calls: AtomicUsize,
        answer: G,
    }

    impl<G: Fn(&Request<'_>) -> Result<String, CompleteError> + Sync> Completer for &Fake<G> {
        fn complete(&self, request: &Request<'_>) -> Result<String, CompleteError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            (self.answer)(request)
        }
    }

    fn fake<G: Fn(&Request<'_>) -> Result<String, CompleteError> + Sync>(answer: G) -> Fake<G> {
        Fake { calls: AtomicUsize::new(0), answer }
    }

    fn run(hooks: Vec<&dyn Hook>, text: &str) -> crate::Report {
        Chain::new(hooks).unwrap().run(text, "u1", None, false)
    }

    #[test]
    fn a_flow_replaces_the_text_with_the_answer() {
        let model = fake(|_| Ok("  Hello, world.\n".into()));
        let hook = LlmHook::new(Flow::translate("translate", "English"), &model);
        let report = run(vec![&hook], "你好,世界。");
        assert_eq!(report.text, "Hello, world.");
        assert_eq!(report.steps_text(), "translate=changed");
    }

    #[test]
    fn the_instruction_and_text_reach_the_model_with_the_deadline() {
        let seen = Mutex::new(None);
        let model = fake(|r| {
            *seen.lock().unwrap() = Some((r.instruction.to_string(), r.text.to_string(), r.deadline));
            Ok("ok".into())
        });
        let hook = LlmHook::new(Flow::translate("t", "Japanese").deadline(Duration::from_millis(750)), &model);
        run(vec![&hook], "早上好");
        let (instruction, text, deadline) = seen.lock().unwrap().clone().unwrap();
        assert!(instruction.contains("Japanese"));
        assert_eq!(text, "早上好");
        assert_eq!(deadline, Duration::from_millis(750));
    }

    #[test]
    fn append_keeps_the_original_and_annotate_never_changes_it() {
        let model = fake(|_| Ok("(hi)".into()));
        let append = LlmHook::new(Flow::new("append", "x").output(Output::Append), &model);
        assert_eq!(run(vec![&append], "你好").text, "你好(hi)");

        let annotate = LlmHook::new(Flow::new("note", "x").output(Output::Annotate), &model);
        let report = run(vec![&annotate], "你好");
        assert_eq!(report.text, "你好");
        assert_eq!(report.annotations, ["(hi)"]);
    }

    #[test]
    fn a_failing_model_leaves_the_text_alone() {
        for error in [CompleteError::Unavailable, CompleteError::TimedOut, CompleteError::Refused] {
            let model = fake(move |_| Err(error));
            let hook = LlmHook::new(Flow::new("f", "x"), &model);
            let report = run(vec![&hook], "你好吗");
            assert_eq!(report.text, "你好吗");
            assert_eq!(report.steps[0].status, Status::Unchanged);
        }
    }

    #[test]
    fn an_empty_or_runaway_answer_is_ignored() {
        let empty = fake(|_| Ok(" \n".into()));
        assert_eq!(run(vec![&LlmHook::new(Flow::new("f", "x"), &empty)], "你好吗").text, "你好吗");

        let runaway = fake(|_| Ok("长".repeat(500)));
        assert_eq!(run(vec![&LlmHook::new(Flow::new("f", "x"), &runaway)], "你好吗").text, "你好吗");
    }

    #[test]
    fn text_outside_the_window_never_reaches_the_model() {
        let model = fake(|_| Ok("x".into()));
        let hook = LlmHook::new(Flow::new("f", "x").window(3, 6), &model);
        for text in ["嗯", "你好", "一二三四五六七", "   "] {
            assert_eq!(run(vec![&hook], text).text, text);
        }
        assert_eq!(model.calls.load(Ordering::SeqCst), 0);
        assert_eq!(run(vec![&hook], "你好吗").text, "x");
        assert_eq!(model.calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_sensitive_field_never_reaches_the_model() {
        let model = fake(|_| Ok("x".into()));
        let hook = LlmHook::new(Flow::new("f", "x"), &model);
        let report = Chain::new(vec![&hook]).unwrap().run("密码是一二三", "u1", Some("app"), true);
        assert!(report.skipped);
        assert_eq!(model.calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_slow_model_is_dropped_by_the_chain() {
        let model = fake(|_| {
            std::thread::sleep(Duration::from_millis(40));
            Ok("late".into())
        });
        let hook = LlmHook::new(Flow::new("slow", "x").deadline(Duration::from_millis(5)), &model);
        let report = run(vec![&hook], "你好吗");
        assert_eq!(report.text, "你好吗");
        assert_eq!(report.steps[0].status, Status::TimedOut);
    }

    #[test]
    fn several_flows_are_the_same_hook_with_other_settings() {
        // The second flow sees the first one's answer: "translate, then number the points".
        let translate = fake(|r| Ok(format!("[{}]", r.text)));
        let points = fake(|r| Ok(format!("1. {}", r.text)));
        let first = LlmHook::new(Flow::translate("translate", "English"), &translate);
        let second = LlmHook::new(Flow::numbered_points("points").window(1, 100), &points);
        let report = run(vec![&first, &second], "你好吗");
        assert_eq!(report.text, "1. [你好吗]");
        assert_eq!(report.steps_text(), "translate=changed,points=changed");
    }
}
