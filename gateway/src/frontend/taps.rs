//! Tap hooks at the edges of the utterance lifecycle (decision 0064, step 2b).
//!
//! A tap watches. The flow reaches an edge, builds an [`Edge`] that borrows what it already has, and calls [`emit`]; every registered [`Tap`] gets a read-only look. A tap returns nothing, cannot change the
//! utterance, and a panic in it is caught and logged by name only, so a tap can never fail or slow the main flow beyond its own work. Anything a tap needs that is costly to build is a lazy closure in the edge,
//! so with nothing subscribed (export off) nothing is built.
//!
//! Pinyin joins the same edges (decision 0071): `PinyinChosen`, `PinyinSettled` and `PinyinUndone`. The decision log's pinyin snapshot and its Backspace correction used to be called by hand from `pinyin.rs` and `pinyin_multi.rs`.
//!
//! Registered today: the decision log (decisions 0049, 0053, 0054), which used to be called by hand from nine places in `speech.rs` and `speech_multi.rs`. Audio retention and the evaluation corpus join in the
//! next part of step 2. What each tap records is unchanged; the exported events are byte for byte what they were.
//!
//! Nothing here writes text to a log.

use std::cell::Cell;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use pinshuo_proto::ingest::{EngineMissReason, SpeechMissKind, SpeechSelection};

use crate::audio::SegmentAudio;

use super::decision_log::{self, SpeechTiming};
use super::session::Core;

/// An engine id and the text it gave (or the reason it gave none).
pub(super) type Lanes<'a> = &'a dyn Fn() -> Vec<(String, String)>;
pub(super) type Misses<'a> = &'a dyn Fn() -> Vec<(String, EngineMissReason)>;

/// What happened at an edge, borrowed from the flow. Read-only.
pub(super) enum Edge<'a> {
    /// The key is up and the capture has finished (`drained` is false when it did not finish in time): leaving `Captured`. Only voice that the Gateway captured itself has audio.
    Captured { audio: &'a SegmentAudio, drained: bool },
    /// The text of an utterance was chosen: leaving `Selecting` (or, for a single engine or an agreement, the moment the text was settled). `lanes` is each engine's own result.
    Selected {
        selection: SpeechSelection,
        text: &'a str,
        engines: &'a [String],
        shown_for: Option<Duration>,
        timing: &'a SpeechTiming,
        lanes: Lanes<'a>,
        /// Where a tap that recorded this choice leaves its number (the decision log: the `seq` of the decision), so it can travel with `SpeechFinal` (step 9). Read through [`emit_selected`].
        decided: &'a Cell<Option<u64>>,
    },
    /// An utterance produced no text, or some engines gave none (decision 0053). `engines` are those without text and why.
    Missed { kind: SpeechMissKind, timing: &'a SpeechTiming, engines: Misses<'a> },
    /// A reopened choice card was confirmed with an item: a correction that points back at the original decision (decision 0049). `target` is that decision, when it was recorded.
    Rechosen { target: Option<u64>, text: &'a str, engines: &'a [String] },
    /// The frontend reports that the text it inserted stayed (the undo window passed, or something else ended it): `Committed` to `Settled` (step 8). It carries nothing: no text, no id.
    Settled,
    /// The frontend reports that the first key after the commit was Backspace: `Committed` to `Undone` (step 8). `target` is the number of the decision the text was recorded under, when the frontend has it (step 9):
    /// it is what the decision log needs to say which decision was undone. A number only; no text.
    Undone { target: Option<u64> },
    /// A pinyin candidate was committed (decision 0071): leaving `Composing`. `snapshot` is what the composition looked like before the choice (letters, candidates, sources), built only when export is on and the
    /// field is not sensitive. `decided` is where a tap that recorded it leaves the decision's number, so the session can keep it for a Backspace right after.
    PinyinChosen { snapshot: &'a decision_log::PinyinSnapshot, result: &'a pinshuo_proto::client::PinyinResult, decided: &'a Cell<Option<u64>> },
    /// The frontend reports that a pinyin commit stayed: `Committed` to `Settled`. Nothing but the fact.
    PinyinSettled,
    /// The first key after a pinyin commit was Backspace: `Committed` to `Undone`. It reaches the Gateway as the `retract` flag of `PinyinReset`. `target` is the decision recorded for that commit, when there is one.
    PinyinUndone { target: Option<u64> },
}

/// A watcher. It gets every edge and ignores the ones it does not care about. It returns nothing.
/// `C` is what a tap works with, the `Core` in production; the dispatch tests use `()`.
pub(super) trait Tap<C = Core>: Sync {
    fn name(&self) -> &'static str;
    fn on_edge(&self, ctx: &C, edge: &Edge<'_>);
}

/// The decision log as a tap: the same three functions that were called by hand, now behind one edge.
struct DecisionLogTap;

impl Tap<Core> for DecisionLogTap {
    fn name(&self) -> &'static str {
        "decision-log"
    }

    fn on_edge(&self, core: &Core, edge: &Edge<'_>) {
        if !core
            .gateway
            .config()
            .gateway
            .tap_enabled(crate::config::TAP_DECISION_LOG_FILE, core.export.is_some())
        {
            return;
        }
        match edge {
            Edge::Captured { .. } | Edge::Settled | Edge::PinyinSettled => {}
            Edge::PinyinChosen { snapshot, result, decided } => decided.set(snapshot.record(core, result)),
            Edge::PinyinUndone { target } => decision_log::undone_by_backspace(core, *target),
            Edge::Selected { selection, text, engines, shown_for, timing, lanes, decided } => {
                decided.set(decision_log::speech(core, *selection, text, engines, *shown_for, timing, lanes));
            }
            Edge::Undone { target } => decision_log::undone_voice(core, *target),
            Edge::Missed { kind, timing, engines } => decision_log::speech_miss(core, *kind, timing, engines),
            Edge::Rechosen { target, text, engines } => decision_log::rechosen(core, *target, text, engines),
        }
    }
}

/// Whether audio retention is on now: configured, and not switched off on the settings page.
pub(super) fn retention_enabled(core: &Core) -> bool {
    let gateway = &core.gateway.config().gateway;
    let configured = gateway.speech_audio_retain_dir.as_deref().is_some_and(|d| !d.trim().is_empty());
    gateway.tap_enabled(crate::config::TAP_AUDIO_RETENTION_FILE, configured)
}

/// Audio retention as a tap (decision 0056): on leaving `Captured`, hand the audio to the background encoder, once. Off unless `speech_audio_retain_dir` is set, in which case `retain_once` does nothing.
struct RetentionTap;

impl Tap<Core> for RetentionTap {
    fn name(&self) -> &'static str {
        "audio-retention"
    }

    fn on_edge(&self, core: &Core, edge: &Edge<'_>) {
        if !retention_enabled(core) {
            return;
        }
        if let Edge::Captured { audio, drained: true } = edge {
            audio.retain_once();
        }
    }
}

/// The evaluation corpus as a tap (decision 0032), off by default: a choice a person confirmed is appended with each engine's own result, on a blocking thread, and nobody waits for it.
/// The only text-keeping tap, and its exception to "no recognized text on disk" is the one ADR 0032 states.
struct CorpusTap;

impl Tap<Core> for CorpusTap {
    fn name(&self) -> &'static str {
        "eval-corpus"
    }

    fn on_edge(&self, core: &Core, edge: &Edge<'_>) {
        let Edge::Selected { selection: SpeechSelection::HumanConfirm, text, engines, lanes, .. } = edge else {
            return;
        };
        if !core
            .gateway
            .config()
            .gateway
            .tap_enabled(crate::config::TAP_EVAL_CORPUS_FILE, core.corpus.enabled())
        {
            return;
        }
        let lanes = lanes();
        let corpus = core.corpus.clone();
        let (chosen, shown) = (engines.to_vec(), text.to_string());
        std::mem::drop(tokio::task::spawn_blocking(move || corpus.append(&lanes, &chosen, &shown)));
    }
}

/// How many voice inputs the frontend reported as settled or undone since the Gateway started (step 8). Two counters in memory, no text, no id, nothing written anywhere; they are shown in the settings page
/// through the status overview. Not per session: it is a statistic of the whole Gateway.
#[derive(Default)]
pub(super) struct OutcomeCounters {
    settled: AtomicU64,
    undone: AtomicU64,
    pinyin_settled: AtomicU64,
    pinyin_undone: AtomicU64,
}

impl OutcomeCounters {
    /// `(voice settled, voice undone, pinyin settled, pinyin undone)`.
    pub(super) fn totals(&self) -> (u64, u64, u64, u64) {
        (
            self.settled.load(Ordering::Relaxed),
            self.undone.load(Ordering::Relaxed),
            self.pinyin_settled.load(Ordering::Relaxed),
            self.pinyin_undone.load(Ordering::Relaxed),
        )
    }
}

/// Outcome statistics as a tap (step 8): counts the two outcomes only the frontend can see. On unless the person turns it off, because it holds two numbers and keeps nothing; it never leaves the machine on its own.
struct OutcomeStatsTap;

impl Tap<Core> for OutcomeStatsTap {
    fn name(&self) -> &'static str {
        "outcome-stats"
    }

    fn on_edge(&self, core: &Core, edge: &Edge<'_>) {
        let counter = match edge {
            Edge::Settled => &core.outcomes.settled,
            Edge::Undone { .. } => &core.outcomes.undone,
            Edge::PinyinSettled => &core.outcomes.pinyin_settled,
            Edge::PinyinUndone { .. } => &core.outcomes.pinyin_undone,
            _ => return,
        };
        if core.gateway.config().gateway.tap_enabled(crate::config::TAP_OUTCOME_STATS_FILE, true) {
            counter.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// The voiceprint service learns from what a person confirms (decision 0092): it is told the words, and remembers how they sounded.
struct VoiceprintTap;

impl Tap<Core> for VoiceprintTap {
    fn name(&self) -> &'static str {
        "voiceprint"
    }

    fn on_edge(&self, core: &Core, edge: &Edge<'_>) {
        let Edge::Selected { selection: SpeechSelection::HumanConfirm, text, timing, lanes, .. } = edge else {
            return;
        };
        let Some(socket) = core.gateway.config().gateway.speech_voiceprint_socket.clone().filter(|_| !timing.voiceprint.key.is_empty()) else {
            return;
        };
        let (key, lanes, text) = (timing.voiceprint.key.clone(), lanes(), text.to_string());
        std::mem::drop(tokio::spawn(async move { crate::voiceprint::learn(&socket, &key, &lanes, &text).await }));
    }
}

/// The registered taps, in the order they run. A new tap is one line here.
static TAPS: &[&dyn Tap<Core>] = &[&DecisionLogTap, &RetentionTap, &CorpusTap, &VoiceprintTap, &OutcomeStatsTap];

/// Hands an edge to every registered tap.
pub(super) fn emit(core: &Core, edge: &Edge<'_>) {
    emit_to(TAPS, core, edge);
}

/// Emits the `Selected` edge of an utterance and returns the number the decision log gave the decision, if it recorded one (export on, the tap on). That number goes out with `SpeechFinal` (step 9).
/// It is returned here, and not kept on the `Core`, so two sessions finishing at once cannot take each other's.
pub(super) fn emit_selected(
    core: &Core,
    selection: SpeechSelection,
    text: &str,
    engines: &[String],
    shown_for: Option<Duration>,
    timing: &SpeechTiming,
    lanes: Lanes<'_>,
) -> Option<u64> {
    let decided = Cell::new(None);
    emit(core, &Edge::Selected { selection, text, engines, shown_for, timing, lanes, decided: &decided });
    decided.get()
}

/// Emits the `PinyinChosen` edge of a commit and returns the number the decision log gave the decision, if it recorded one (decision 0071). The caller keeps it in the session for a Backspace right after.
pub(super) fn emit_pinyin_chosen(core: &Core, snapshot: &decision_log::PinyinSnapshot, result: &pinshuo_proto::client::PinyinResult) -> Option<u64> {
    let decided = Cell::new(None);
    emit(core, &Edge::PinyinChosen { snapshot, result, decided: &decided });
    decided.get()
}

fn emit_to<C>(taps: &[&dyn Tap<C>], ctx: &C, edge: &Edge<'_>) {
    for tap in taps {
        // A tap that panics must not take the utterance with it. The log line has the tap's name only.
        if catch_unwind(AssertUnwindSafe(|| tap.on_edge(ctx, edge))).is_err() {
            eprintln!("utterance tap {} panicked; the utterance goes on", tap.name());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    struct Counting(AtomicUsize);
    impl Tap<()> for Counting {
        fn name(&self) -> &'static str {
            "counting"
        }
        fn on_edge(&self, _: &(), _: &Edge<'_>) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    struct Panicking;
    impl Tap<()> for Panicking {
        fn name(&self) -> &'static str {
            "panicking"
        }
        fn on_edge(&self, _: &(), _: &Edge<'_>) {
            panic!("a tap that fails");
        }
    }

    #[test]
    fn every_tap_sees_the_edge_and_a_panic_does_not_stop_the_others() {
        let (first, last) = (Counting(AtomicUsize::new(0)), Counting(AtomicUsize::new(0)));
        let taps: [&dyn Tap<()>; 3] = [&first, &Panicking, &last];
        let timing = SpeechTiming::default();
        let engines = ["e".to_string()];
        let built = AtomicUsize::new(0);
        let lanes = || {
            built.fetch_add(1, Ordering::SeqCst);
            Vec::new()
        };
        let edge = Edge::Selected {
            selection: SpeechSelection::SingleEngine,
            text: "x",
            engines: &engines,
            shown_for: None,
            timing: &timing,
            lanes: &lanes,
            decided: &Cell::new(None),
        };
        emit_to(&taps, &(), &edge);
        assert_eq!(first.0.load(Ordering::SeqCst), 1);
        assert_eq!(last.0.load(Ordering::SeqCst), 1, "the tap after the panicking one still ran");
        // Nothing asked for the lanes, so they were never built.
        assert_eq!(built.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn with_no_taps_nothing_happens_and_nothing_is_built() {
        let timing = SpeechTiming::default();
        let built = AtomicUsize::new(0);
        let engines = || {
            built.fetch_add(1, Ordering::SeqCst);
            Vec::new()
        };
        emit_to::<()>(&[], &(), &Edge::Missed { kind: SpeechMissKind::NoSpeech, timing: &timing, engines: &engines });
        assert_eq!(built.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn the_registered_taps_are_named_once() {
        let names: Vec<_> = TAPS.iter().map(|tap| tap.name()).collect();
        assert_eq!(names, ["decision-log", "audio-retention", "eval-corpus", "voiceprint", "outcome-stats"]);
    }
}
