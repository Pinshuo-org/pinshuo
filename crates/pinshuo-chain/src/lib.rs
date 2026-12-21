//! The inline hook chain (decision 0064, step 3). The utterance lifecycle both sides share lives next to it in [`lifecycle`], and the pinyin one (decision 0071) in [`pinyin`].
//!
//! A chain is an ordered list of [`Hook`]s. Each gets the current text and what is known about the input ([`Ctx`]) and answers with an [`Intent`], not a string: replace the text, append to it,
//! annotate it (shown only in our own interface), skip, or stop the chain. The runner ([`Chain::run`]) enforces the contract so a hook cannot fail the flow:
//!
//! - **Fail open.** A hook that panics, runs over its own deadline, or answers with an intent it did not declare is ignored: the text of the step before goes on.
//! - **Deadline.** Hooks here are synchronous and cannot be pre-empted, so the deadline is checked after the call and the answer of a late hook is dropped. A hook that talks to a model has to bound itself (decision 0060 item 5).
//! - **Sensitive fields.** The whole chain is skipped when the field is sensitive.
//! - **Order.** Hooks run in the order written. A hook that declares [`Hook::last`] (the voice suffix) must be the final one, so earlier rules never see it as text. [`Chain::new`] refuses any other order.
//! - **Settling.** [`Chain::settling`] repeats the whole list until the text stops changing, for rules that feed each other (decision 0060); a text that does not settle within the limit comes back as it was.
//! - **No text in reports.** [`Report`] holds the final text, the annotations and, per step, a name, a status and microseconds. Callers log the steps and never the text.
//!
//! Pure: no I/O, no clock other than `Instant`, no dependency.

pub mod lifecycle;
pub mod llm;
pub mod pinyin;

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::time::{Duration, Instant};

/// What a hook is told. Borrowed; a hook cannot keep it.
#[derive(Debug, Clone, Copy)]
pub struct Ctx<'a> {
    /// The text as it is now, after the hooks before this one.
    pub text: &'a str,
    /// The text before the chain ran (what the choice card, the decision log and the evaluation corpus keep, decision 0060).
    pub raw: &'a str,
    /// The utterance's id (decision 0056); empty when none exists.
    pub utterance_id: &'a str,
    /// The program that owns the input field, where the process knows it (frontend only).
    pub program: Option<&'a str>,
    /// How many earlier hooks in this run changed the text.
    pub edits: usize,
}

/// What a hook wants done. The kinds a hook may use are declared with the hook ([`Hook::intents`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Intent {
    /// The text becomes this.
    Replace(String),
    /// This is added after the text.
    Append(String),
    /// Shown only in our own interface, never inserted into the application.
    Annotate(String),
    /// The hook does not apply here. Nothing changes.
    Skip,
    /// Nothing changes and no later hook runs.
    Stop,
}

/// The kind of an [`Intent`], for declarations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Replace,
    Append,
    Annotate,
    Skip,
    Stop,
}

impl Intent {
    pub fn kind(&self) -> Kind {
        match self {
            Intent::Replace(_) => Kind::Replace,
            Intent::Append(_) => Kind::Append,
            Intent::Annotate(_) => Kind::Annotate,
            Intent::Skip => Kind::Skip,
            Intent::Stop => Kind::Stop,
        }
    }
}

/// One link of the chain.
pub trait Hook: Sync {
    /// A short fixed name for logs. Never text.
    fn name(&self) -> &'static str;
    /// The longest this hook may take. A late answer is dropped.
    fn deadline(&self) -> Duration;
    /// The intents this hook may answer with. `Skip` and `Stop` are always allowed.
    fn intents(&self) -> &'static [Kind];
    /// Whether this hook must be the last one (the voice suffix).
    fn last(&self) -> bool {
        false
    }
    fn run(&self, ctx: &Ctx<'_>) -> Intent;
}

/// How one step ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// The hook ran and changed the text.
    Changed,
    /// The hook ran and changed nothing (or answered `Skip`).
    Unchanged,
    /// The hook annotated only.
    Annotated,
    /// The hook ended the chain.
    Stopped,
    /// The hook panicked; its answer was ignored.
    Panicked,
    /// The hook was over its deadline; its answer was ignored.
    TimedOut,
    /// The hook answered with an intent it did not declare; ignored.
    Refused,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Changed => "changed",
            Status::Unchanged => "unchanged",
            Status::Annotated => "annotated",
            Status::Stopped => "stopped",
            Status::Panicked => "panicked",
            Status::TimedOut => "timed-out",
            Status::Refused => "refused",
        }
    }

    /// A step the chain survived by ignoring the hook.
    pub fn failed_open(self) -> bool {
        matches!(self, Status::Panicked | Status::TimedOut | Status::Refused)
    }
}

/// One step of a run, for logs: no text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub name: &'static str,
    pub status: Status,
    pub elapsed: Duration,
}

/// The result of a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    /// What goes on to the next stage.
    pub text: String,
    /// Shown only in our own interface.
    pub annotations: Vec<String>,
    pub steps: Vec<Step>,
    /// The chain did not run at all (a sensitive field).
    pub skipped: bool,
    /// A settling chain gave up: the text is the input, unchanged.
    pub unsettled: bool,
}

impl Report {
    /// The steps as a log fragment, for example `spacing=changed,numbers=unchanged`. Names and statuses only.
    pub fn steps_text(&self) -> String {
        if self.skipped {
            return "skipped".to_string();
        }
        if self.steps.is_empty() {
            return "none".to_string();
        }
        self.steps.iter().map(|s| format!("{}={}", s.name, s.status.as_str())).collect::<Vec<_>>().join(",")
    }

    pub fn total(&self) -> Duration {
        self.steps.iter().map(|s| s.elapsed).sum()
    }

    pub fn changed(&self, input: &str) -> bool {
        self.text != input
    }
}

/// The chain is not valid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChainError {
    /// A hook that must be last is not the final one, or two hooks claim it.
    LastHookNotLast { name: &'static str },
}

/// An ordered list of hooks. Built once; [`Chain::run`] takes `&self`.
pub struct Chain<'a> {
    hooks: Vec<&'a dyn Hook>,
    passes: usize,
}

impl<'a> Chain<'a> {
    /// A chain that runs the list once. Refuses an order in which a hook that must be last is not.
    pub fn new(hooks: Vec<&'a dyn Hook>) -> Result<Self, ChainError> {
        Self::settling(hooks, 1)
    }

    /// A chain that repeats the list until the text stops changing, at most `passes` times (at least once).
    pub fn settling(hooks: Vec<&'a dyn Hook>, passes: usize) -> Result<Self, ChainError> {
        let count = hooks.len();
        for (index, hook) in hooks.iter().enumerate() {
            if hook.last() && index + 1 != count {
                return Err(ChainError::LastHookNotLast { name: hook.name() });
            }
        }
        Ok(Self { hooks, passes: passes.max(1) })
    }

    pub fn is_empty(&self) -> bool {
        self.hooks.is_empty()
    }

    /// Runs the chain on `text`. `sensitive` skips it entirely.
    pub fn run(&self, text: &str, utterance_id: &str, program: Option<&str>, sensitive: bool) -> Report {
        let mut report = Report { text: text.to_string(), annotations: Vec::new(), steps: Vec::new(), skipped: false, unsettled: false };
        if sensitive {
            report.skipped = true;
            return report;
        }
        for pass in 0..self.passes {
            let before = report.text.clone();
            // With more than one pass, the steps of every pass are kept, but annotations only once, so a settling chain does not repeat them.
            let annotations_before = report.annotations.len();
            if self.pass(&mut report, text, utterance_id, program) {
                break;
            }
            if self.passes > 1 {
                if report.text == before {
                    report.annotations.truncate(annotations_before);
                    return report;
                }
                if pass + 1 == self.passes {
                    // It never settled: the input comes back unchanged.
                    report.text = text.to_string();
                    report.annotations.clear();
                    report.unsettled = true;
                }
            }
        }
        report
    }

    /// One pass. Returns whether a hook asked the chain to stop.
    fn pass(&self, report: &mut Report, raw: &str, utterance_id: &str, program: Option<&str>) -> bool {
        let mut edits = 0usize;
        for hook in &self.hooks {
            let started = Instant::now();
            let ctx = Ctx { text: &report.text, raw, utterance_id, program, edits };
            let answer = catch_unwind(AssertUnwindSafe(|| hook.run(&ctx)));
            let elapsed = started.elapsed();
            let mut stop = false;
            let status = match answer {
                Err(_) => Status::Panicked,
                Ok(_) if elapsed > hook.deadline() => Status::TimedOut,
                Ok(intent) if !allowed(*hook, &intent) => Status::Refused,
                Ok(Intent::Skip) => Status::Unchanged,
                Ok(Intent::Stop) => {
                    stop = true;
                    Status::Stopped
                }
                Ok(Intent::Replace(next)) => {
                    if next == report.text {
                        Status::Unchanged
                    } else {
                        report.text = next;
                        edits += 1;
                        Status::Changed
                    }
                }
                Ok(Intent::Append(more)) => {
                    if more.is_empty() {
                        Status::Unchanged
                    } else {
                        report.text.push_str(&more);
                        edits += 1;
                        Status::Changed
                    }
                }
                Ok(Intent::Annotate(note)) => {
                    report.annotations.push(note);
                    Status::Annotated
                }
            };
            report.steps.push(Step { name: hook.name(), status, elapsed });
            if stop {
                return true;
            }
        }
        false
    }
}

fn allowed(hook: &dyn Hook, intent: &Intent) -> bool {
    matches!(intent.kind(), Kind::Skip | Kind::Stop) || hook.intents().contains(&intent.kind())
}

#[cfg(test)]
mod tests {
    use super::*;

    const LONG: Duration = Duration::from_secs(5);

    /// A hook made from a closure, for tests.
    struct F<G: Fn(&Ctx<'_>) -> Intent + Sync> {
        name: &'static str,
        deadline: Duration,
        intents: &'static [Kind],
        last: bool,
        run: G,
    }

    impl<G: Fn(&Ctx<'_>) -> Intent + Sync> Hook for F<G> {
        fn name(&self) -> &'static str {
            self.name
        }
        fn deadline(&self) -> Duration {
            self.deadline
        }
        fn intents(&self) -> &'static [Kind] {
            self.intents
        }
        fn last(&self) -> bool {
            self.last
        }
        fn run(&self, ctx: &Ctx<'_>) -> Intent {
            (self.run)(ctx)
        }
    }

    fn hook<G: Fn(&Ctx<'_>) -> Intent + Sync>(name: &'static str, intents: &'static [Kind], run: G) -> F<G> {
        F { name, deadline: LONG, intents, last: false, run }
    }

    fn run(chain: &Chain<'_>, text: &str) -> Report {
        chain.run(text, "u1", Some("app"), false)
    }

    #[test]
    fn hooks_run_in_order_and_each_sees_the_one_before() {
        let upper = hook("upper", &[Kind::Replace], |c| Intent::Replace(c.text.to_uppercase()));
        let bang = hook("bang", &[Kind::Append], |c| Intent::Append(format!("!{}", c.edits)));
        let chain = Chain::new(vec![&upper, &bang]).unwrap();
        let report = run(&chain, "ab");
        assert_eq!(report.text, "AB!1");
        assert_eq!(report.steps_text(), "upper=changed,bang=changed");
    }

    #[test]
    fn a_panic_is_ignored_and_the_text_goes_on() {
        let boom = hook("boom", &[Kind::Replace], |_| panic!("a hook that fails"));
        let upper = hook("upper", &[Kind::Replace], |c| Intent::Replace(c.text.to_uppercase()));
        let report = run(&Chain::new(vec![&boom, &upper]).unwrap(), "ab");
        assert_eq!(report.text, "AB");
        assert_eq!(report.steps[0].status, Status::Panicked);
        assert!(report.steps[0].status.failed_open());
    }

    #[test]
    fn a_late_answer_is_dropped() {
        let slow = F {
            name: "slow",
            deadline: Duration::from_millis(1),
            intents: &[Kind::Replace],
            last: false,
            run: |_: &Ctx<'_>| {
                std::thread::sleep(Duration::from_millis(30));
                Intent::Replace("late".into())
            },
        };
        let report = run(&Chain::new(vec![&slow]).unwrap(), "ab");
        assert_eq!(report.text, "ab");
        assert_eq!(report.steps[0].status, Status::TimedOut);
    }

    #[test]
    fn an_undeclared_intent_is_refused() {
        let sneaky = hook("sneaky", &[Kind::Append], |_| Intent::Replace("x".into()));
        let report = run(&Chain::new(vec![&sneaky]).unwrap(), "ab");
        assert_eq!(report.text, "ab");
        assert_eq!(report.steps[0].status, Status::Refused);
    }

    #[test]
    fn skip_changes_nothing_and_stop_ends_the_chain() {
        let skip = hook("skip", &[], |_| Intent::Skip);
        let stop = hook("stop", &[], |_| Intent::Stop);
        let never = hook("never", &[Kind::Replace], |_| Intent::Replace("x".into()));
        let report = run(&Chain::new(vec![&skip, &stop, &never]).unwrap(), "ab");
        assert_eq!(report.text, "ab");
        assert_eq!(report.steps_text(), "skip=unchanged,stop=stopped");
    }

    #[test]
    fn an_annotation_is_kept_apart_from_the_text() {
        let note = hook("note", &[Kind::Annotate], |_| Intent::Annotate("translated: hi".into()));
        let report = run(&Chain::new(vec![&note]).unwrap(), "你好");
        assert_eq!(report.text, "你好");
        assert_eq!(report.annotations, ["translated: hi"]);
        assert_eq!(report.steps[0].status, Status::Annotated);
    }

    #[test]
    fn a_sensitive_field_skips_the_whole_chain() {
        let upper = hook("upper", &[Kind::Replace], |c| Intent::Replace(c.text.to_uppercase()));
        let report = Chain::new(vec![&upper]).unwrap().run("ab", "", None, true);
        assert_eq!(report.text, "ab");
        assert!(report.skipped && report.steps.is_empty());
        assert_eq!(report.steps_text(), "skipped");
    }

    #[test]
    fn the_last_hook_must_be_last() {
        let suffix = F { name: "suffix", deadline: LONG, intents: &[Kind::Append], last: true, run: |_: &Ctx<'_>| Intent::Skip };
        let upper = hook("upper", &[Kind::Replace], |c| Intent::Replace(c.text.to_uppercase()));
        assert!(Chain::new(vec![&suffix, &upper]).is_err());
        assert_eq!(Chain::new(vec![&suffix, &suffix]).err(), Some(ChainError::LastHookNotLast { name: "suffix" }));
        assert!(Chain::new(vec![&upper, &suffix]).is_ok());
    }

    #[test]
    fn the_raw_text_and_context_reach_the_hook() {
        let probe = hook("probe", &[Kind::Replace], |c| Intent::Replace(format!("{}|{}|{}|{:?}", c.text, c.raw, c.utterance_id, c.program)));
        let upper = hook("upper", &[Kind::Replace], |c| Intent::Replace(c.text.to_uppercase()));
        let report = run(&Chain::new(vec![&upper, &probe]).unwrap(), "ab");
        assert_eq!(report.text, "AB|ab|u1|Some(\"app\")");
    }

    #[test]
    fn a_settling_chain_repeats_until_stable() {
        // Removes one leading "x" per pass: three passes to settle "xxxa", a fourth to see nothing change.
        let peel = hook("peel", &[Kind::Replace], |c| Intent::Replace(c.text.strip_prefix('x').unwrap_or(c.text).to_string()));
        let report = run(&Chain::settling(vec![&peel], 8).unwrap(), "xxxa");
        assert_eq!(report.text, "a");
        assert!(!report.unsettled);
    }

    #[test]
    fn a_text_that_never_settles_comes_back_unchanged() {
        let grow = hook("grow", &[Kind::Replace], |c| Intent::Replace(format!("{}a", c.text)));
        let report = run(&Chain::settling(vec![&grow], 3).unwrap(), "b");
        assert_eq!(report.text, "b");
        assert!(report.unsettled);
    }

    #[test]
    fn an_empty_chain_changes_nothing() {
        let chain = Chain::new(Vec::new()).unwrap();
        assert!(chain.is_empty());
        let report = run(&chain, "ab");
        assert_eq!((report.text.as_str(), report.steps_text().as_str()), ("ab", "none"));
    }
}
