//! Key matrix and long-input matrix for segmented input (`SegmentedInput::key`, the entry point the adapter layer actually calls).
//!
//! - Key matrix: several states of a composition × each key used → whether it is consumed, the preedit, the committed text, the candidate page, the requests and cancels.
//!   Each row is a requirement stated as one plain sentence (the K series in `docs/testing/pinyin-input-requirements.md`).
//! - Long-input matrix: 1, 63, 64, 65, 200 and 1000 letters, typed in a row within one segment, and typed as many short segments;
//!   Enter, backspace down to empty, Esc and the window policy are each verified: letters are conserved, no request is left over when back to empty, and no O(n²) stalls.

mod common;

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use common::host::{keysym, TestHost};
use pinshuo_frontend_core::segment_input::{SegmentResolver, SegmentedInput};
use pinshuo_frontend_core::segments::{CommitPolicy, Resolution, SegmentId};

#[derive(Default)]
struct FakeResolver {
    requests: RefCell<Vec<(SegmentId, u64, String)>>,
    cancelled: RefCell<Vec<(SegmentId, u64)>>,
}

impl SegmentResolver for FakeResolver {
    fn resolve(&self, id: SegmentId, revision: u64, letters: &str, _supersedes: Option<u64>) {
        self.requests.borrow_mut().push((id, revision, letters.to_string()));
    }
    fn cancel(&self, id: SegmentId, revision: u64) {
        self.cancelled.borrow_mut().push((id, revision));
    }
}

fn candidates(letters: &str) -> Vec<String> {
    let table: &[(&str, &[&str])] = &[
        ("ni", &["你", "尼", "泥"]),
        ("hao", &["好", "号", "浩"]),
        ("ma", &["吗", "妈", "马", "骂", "麻", "码", "蚂"]),
        // A whole sentence, plus two candidates that match only a prefix (the backend does not report how many letters were consumed; the frontend infers it from the character and syllable counts, decision 0047).
        ("nihaoshijie", &["你好世界", "你好", "你"]),
        ("nihaoyanizhidaoma", &["你好呀你知道吗", "你好呀", "你好"]),
        ("nizhidaoma", &["你知道吗", "你知道"]),
    ];
    table
        .iter()
        .find(|(k, _)| *k == letters)
        .map(|(_, v)| v.iter().map(|s| s.to_string()).collect())
        .unwrap_or_else(|| vec![letters.to_uppercase()])
}

struct Rig {
    host: Rc<TestHost>,
    resolver: Rc<FakeResolver>,
    input: SegmentedInput,
    answered: RefCell<usize>,
    snapshot: RefCell<u64>,
}

impl Rig {
    fn new() -> Self {
        let host = TestHost::new();
        let resolver = Rc::new(FakeResolver::default());
        let input = SegmentedInput::new(host.clone(), resolver.clone());
        Self { host, resolver, input, answered: RefCell::new(0), snapshot: RefCell::new(0) }
    }

    fn press(&self, name: &str) -> bool {
        self.input.key(keysym(name), false)
    }

    fn type_text(&self, text: &str) {
        for c in text.chars() {
            let name = if c == ' ' { "space".to_string() } else { c.to_string() };
            assert!(self.press(&name), "key {name} should be consumed");
        }
    }

    /// All requests not yet replied to (in arrival order).
    fn answer_pending(&self) {
        let todo: Vec<_> = {
            let all = self.resolver.requests.borrow();
            all[*self.answered.borrow()..].to_vec()
        };
        *self.answered.borrow_mut() += todo.len();
        for (id, revision, letters) in todo {
            *self.snapshot.borrow_mut() += 1;
            self.input.resolved(id, revision, Resolution { snapshot: *self.snapshot.borrow(), texts: candidates(&letters), ..Default::default() });
        }
    }

    fn preedit(&self) -> String {
        self.host.last_view().map(|v| v.preedit).unwrap_or_default()
    }

    fn page(&self) -> Vec<String> {
        self.host.last_view().map(|v| v.page.texts).unwrap_or_default()
    }

    fn commits(&self) -> Vec<String> {
        self.host.commits.borrow().clone()
    }
}

// ---------------------------------------------------------------------------
// Key matrix
// ---------------------------------------------------------------------------

/// Several starting states of a composition. Each is built by "typing plus replying", without touching internal state.
#[derive(Clone, Copy, Debug)]
enum State {
    /// No composition.
    Empty,
    /// One segment "ni", no reply yet.
    PendingNi,
    /// One segment "ni", with candidates 你 尼 泥 already.
    ResolvedNi,
    /// One segment "ma", with 7 candidates already (two pages).
    ResolvedMa,
    /// Two segments "ni hao", both replied, cursor on hao.
    TwoResolved,
    /// After "ni hao", another space: cursor in the trailing empty slot.
    TrailingSpace,
    /// "ni hao", both replied, cursor back at the end of the ni segment.
    CursorInFirst,
}

impl State {
    fn build(self) -> Rig {
        let rig = Rig::new();
        match self {
            State::Empty => {}
            State::PendingNi => rig.type_text("ni"),
            State::ResolvedNi => {
                rig.type_text("ni");
                rig.answer_pending();
            }
            State::ResolvedMa => {
                rig.type_text("ma");
                rig.answer_pending();
            }
            State::TwoResolved => {
                rig.type_text("ni hao");
                rig.answer_pending();
            }
            State::TrailingSpace => {
                rig.type_text("ni hao ");
                rig.answer_pending();
            }
            State::CursorInFirst => {
                rig.type_text("ni hao");
                rig.answer_pending();
                assert!(rig.input.key(keysym("Left"), true));
            }
        }
        rig
    }
}

struct Row {
    state: State,
    keys: &'static [&'static str],
    /// Whether the last key was consumed (if false it is passed back to the application).
    consumed: bool,
    /// The preedit on screen afterwards (empty when there is no composition).
    preedit: &'static str,
    /// All text committed throughout, in order.
    commits: &'static [&'static str],
    /// Whether still composing afterwards.
    composing: bool,
    /// The candidate page text afterwards.
    page: &'static [&'static str],
}

use State::*;

#[rustfmt::skip]
const MATRIX: &[Row] = &[
    // ---- No composition: only letters start a composition; all other keys are passed back to the application, nothing committed or drawn ----
    Row { state: Empty, keys: &["BackSpace"], consumed: false, preedit: "", commits: &[], composing: false, page: &[] },
    Row { state: Empty, keys: &["Delete"],    consumed: false, preedit: "", commits: &[], composing: false, page: &[] },
    Row { state: Empty, keys: &["Return"],    consumed: false, preedit: "", commits: &[], composing: false, page: &[] },
    Row { state: Empty, keys: &["KP_Enter"],  consumed: false, preedit: "", commits: &[], composing: false, page: &[] },
    Row { state: Empty, keys: &["Escape"],    consumed: false, preedit: "", commits: &[], composing: false, page: &[] },
    Row { state: Empty, keys: &["space"],     consumed: false, preedit: "", commits: &[], composing: false, page: &[] },
    Row { state: Empty, keys: &["Left"],      consumed: false, preedit: "", commits: &[], composing: false, page: &[] },
    Row { state: Empty, keys: &["Home"],      consumed: false, preedit: "", commits: &[], composing: false, page: &[] },
    Row { state: Empty, keys: &["1"],         consumed: false, preedit: "", commits: &[], composing: false, page: &[] },
    Row { state: Empty, keys: &["comma"],     consumed: false, preedit: "", commits: &[], composing: false, page: &[] },
    Row { state: Empty, keys: &["Tab"],       consumed: false, preedit: "", commits: &[], composing: false, page: &[] },
    Row { state: Empty, keys: &["a"],         consumed: true,  preedit: "a", commits: &[], composing: true,  page: &[] },
    Row { state: Empty, keys: &["A"],         consumed: true,  preedit: "a", commits: &[], composing: true,  page: &[] },

    // ---- One segment of letters, no reply: Enter commits the raw letters; backspace deletes one at a time; a digit with no candidate is swallowed ----
    Row { state: PendingNi, keys: &["Return"],    consumed: true,  preedit: "",   commits: &["ni"], composing: false, page: &[] },
    Row { state: PendingNi, keys: &["KP_Enter"],  consumed: true,  preedit: "",   commits: &["ni"], composing: false, page: &[] },
    Row { state: PendingNi, keys: &["Escape"],    consumed: true,  preedit: "",   commits: &[],     composing: false, page: &[] },
    Row { state: PendingNi, keys: &["BackSpace"], consumed: true,  preedit: "n",  commits: &[],     composing: true,  page: &[] },
    Row { state: PendingNi, keys: &["BackSpace", "BackSpace"], consumed: true, preedit: "", commits: &[], composing: false, page: &[] },
    Row { state: PendingNi, keys: &["BackSpace", "BackSpace", "BackSpace"], consumed: false, preedit: "", commits: &[], composing: false, page: &[] },
    Row { state: PendingNi, keys: &["Delete"],    consumed: true,  preedit: "ni", commits: &[],     composing: true,  page: &[] },
    Row { state: PendingNi, keys: &["Home", "Delete"], consumed: true, preedit: "i", commits: &[],   composing: true,  page: &[] },
    Row { state: PendingNi, keys: &["Tab"],       consumed: false, preedit: "ni", commits: &[],     composing: true,  page: &[] },
    Row { state: PendingNi, keys: &["1"],         consumed: true,  preedit: "ni", commits: &[],     composing: true,  page: &[] },
    Row { state: PendingNi, keys: &["0"],         consumed: true,  preedit: "ni", commits: &[],     composing: true,  page: &[] },
    Row { state: PendingNi, keys: &["9"],         consumed: true,  preedit: "ni", commits: &[],     composing: true,  page: &[] },
    Row { state: PendingNi, keys: &["space"],     consumed: true,  preedit: "ni ", commits: &[],    composing: true,  page: &[] },
    Row { state: PendingNi, keys: &["comma"],     consumed: false, preedit: "",   commits: &["ni"], composing: false, page: &[] },
    Row { state: PendingNi, keys: &["Up"],        consumed: true,  preedit: "ni", commits: &[],     composing: true,  page: &[] },
    Row { state: PendingNi, keys: &["Page_Down"], consumed: true,  preedit: "ni", commits: &[],     composing: true,  page: &[] },

    // ---- One segment of letters, with candidates: digits pick, ↑↓ highlight, Enter commits the chosen candidate, not the raw letters ----
    Row { state: ResolvedNi, keys: &["Return"],               consumed: true, preedit: "",   commits: &["你"], composing: false, page: &[] },
    Row { state: ResolvedNi, keys: &["2", "Return"],          consumed: true, preedit: "",   commits: &["尼"], composing: false, page: &[] },
    Row { state: ResolvedNi, keys: &["3", "Return"],          consumed: true, preedit: "",   commits: &["泥"], composing: false, page: &[] },
    Row { state: ResolvedNi, keys: &["4"],                    consumed: true, preedit: "ni", commits: &[],     composing: true,  page: &["你", "尼", "泥"] },
    Row { state: ResolvedNi, keys: &["6"],                    consumed: true, preedit: "ni", commits: &[],     composing: true,  page: &["你", "尼", "泥"] },
    Row { state: ResolvedNi, keys: &["Down", "Return"],       consumed: true, preedit: "",   commits: &["尼"], composing: false, page: &[] },
    Row { state: ResolvedNi, keys: &["Down", "Down", "Down", "Return"], consumed: true, preedit: "", commits: &["泥"], composing: false, page: &[] },
    Row { state: ResolvedNi, keys: &["Down", "Up", "Return"], consumed: true, preedit: "",   commits: &["你"], composing: false, page: &[] },
    Row { state: ResolvedNi, keys: &["Page_Down"],            consumed: true, preedit: "ni", commits: &[],     composing: true,  page: &["你", "尼", "泥"] },
    // Backspace changed the letters, so the old candidates must vanish at once (S2), not linger as a "你" belonging to "n".
    Row { state: ResolvedNi, keys: &["BackSpace"],            consumed: true, preedit: "n",  commits: &[],     composing: true,  page: &["你", "尼", "泥"] }, // 光标那一段在等结果:继续画上一页,版面不缩
    Row { state: ResolvedNi, keys: &["BackSpace", "Return"],  consumed: true, preedit: "",   commits: &["n"],  composing: false, page: &[] },
    Row { state: ResolvedNi, keys: &["x"],                    consumed: true, preedit: "nix", commits: &[],    composing: true,  page: &["你", "尼", "泥"] },
    // Space closes this segment first; afterwards Enter commits the chosen text; the trailing space is only a separator and is not committed.
    Row { state: ResolvedNi, keys: &["space"],                consumed: true, preedit: "你 ", commits: &[],    composing: true,  page: &[] },
    Row { state: ResolvedNi, keys: &["space", "Return"],      consumed: true, preedit: "",   commits: &["你"], composing: false, page: &[] },
    Row { state: ResolvedNi, keys: &["space", "space", "Return"], consumed: true, preedit: "", commits: &["你"], composing: false, page: &[] },
    Row { state: ResolvedNi, keys: &["space", "BackSpace"],   consumed: true, preedit: "ni", commits: &[],     composing: true,  page: &["你", "尼", "泥"] },
    Row { state: ResolvedNi, keys: &["comma"],                consumed: false, preedit: "",  commits: &["你"], composing: false, page: &[] },
    Row { state: ResolvedNi, keys: &["Escape"],               consumed: true, preedit: "",   commits: &[],     composing: false, page: &[] },

    // ---- Two pages of candidates: paging, digits across pages, ↑↓ across pages ----
    Row { state: ResolvedMa, keys: &[],                       consumed: true, preedit: "ma", commits: &[], composing: true, page: &["吗", "妈", "马", "骂", "麻"] },
    Row { state: ResolvedMa, keys: &["Page_Down"],            consumed: true, preedit: "ma", commits: &[], composing: true, page: &["码", "蚂"] },
    Row { state: ResolvedMa, keys: &["Page_Down", "Page_Down"], consumed: true, preedit: "ma", commits: &[], composing: true, page: &["码", "蚂"] },
    Row { state: ResolvedMa, keys: &["Page_Down", "Page_Up"], consumed: true, preedit: "ma", commits: &[], composing: true, page: &["吗", "妈", "马", "骂", "麻"] },
    Row { state: ResolvedMa, keys: &["Page_Up"],              consumed: true, preedit: "ma", commits: &[], composing: true, page: &["吗", "妈", "马", "骂", "麻"] },
    Row { state: ResolvedMa, keys: &["Page_Down", "2", "Return"], consumed: true, preedit: "", commits: &["蚂"], composing: false, page: &[] },
    Row { state: ResolvedMa, keys: &["Page_Down", "3"],       consumed: true, preedit: "ma", commits: &[], composing: true, page: &["码", "蚂"] },
    Row { state: ResolvedMa, keys: &["Down", "Down", "Down", "Down", "Down"], consumed: true, preedit: "ma", commits: &[], composing: true, page: &["码", "蚂"] },
    Row { state: ResolvedMa, keys: &["Down", "Down", "Down", "Down", "Down", "Down", "Down", "Down", "Return"], consumed: true, preedit: "", commits: &["蚂"], composing: false, page: &[] },
    Row { state: ResolvedMa, keys: &["5", "Return"],          consumed: true, preedit: "", commits: &["麻"], composing: false, page: &[] },

    // ---- Two segments both replied: Enter commits all at once; edits only affect the segment under the cursor ----
    Row { state: TwoResolved, keys: &[],                      consumed: true, preedit: "你 hao", commits: &[], composing: true, page: &["好", "号", "浩"] },
    Row { state: TwoResolved, keys: &["Return"],              consumed: true, preedit: "", commits: &["你好"], composing: false, page: &[] },
    Row { state: TwoResolved, keys: &["Escape"],              consumed: true, preedit: "", commits: &[],       composing: false, page: &[] },
    Row { state: TwoResolved, keys: &["BackSpace"],           consumed: true, preedit: "你 ha", commits: &[], composing: true, page: &["好", "号", "浩"] },
    Row { state: TwoResolved, keys: &["BackSpace", "Return"], consumed: true, preedit: "", commits: &["你ha"], composing: false, page: &[] },
    Row { state: TwoResolved, keys: &["2", "Return"],         consumed: true, preedit: "", commits: &["你号"], composing: false, page: &[] },
    Row { state: TwoResolved, keys: &["Home", "BackSpace"],   consumed: true, preedit: "ni 好", commits: &[], composing: true, page: &["你", "尼", "泥"] },
    Row { state: TwoResolved, keys: &["Home", "Delete"],      consumed: true, preedit: "i 好", commits: &[], composing: true, page: &["你", "尼", "泥"] },
    // Backspace at the start of hao: merges into the previous segment, becoming nihao; both segments' old candidates are invalidated.
    Row { state: TwoResolved, keys: &["Left", "Left", "Left", "BackSpace"], consumed: true, preedit: "nihao", commits: &[], composing: true, page: &["好", "号", "浩"] },
    Row { state: TwoResolved, keys: &["Left", "Left", "Left", "BackSpace", "Return"], consumed: true, preedit: "", commits: &["nihao"], composing: false, page: &[] },
    // Delete at the end of ni: likewise merges into the following segment.
    Row { state: CursorInFirst, keys: &["Delete"],            consumed: true, preedit: "nihao", commits: &[], composing: true, page: &["你", "尼", "泥"] },
    Row { state: CursorInFirst, keys: &[],                    consumed: true, preedit: "ni 好", commits: &[], composing: true, page: &["你", "尼", "泥"] },
    Row { state: CursorInFirst, keys: &["2"],                 consumed: true, preedit: "尼 hao", commits: &[], composing: true, page: &["好", "号", "浩"] },
    Row { state: CursorInFirst, keys: &["2", "Return"],       consumed: true, preedit: "", commits: &["尼好"], composing: false, page: &[] },
    Row { state: CursorInFirst, keys: &["End"],               consumed: true, preedit: "你 hao", commits: &[], composing: true, page: &["好", "号", "浩"] },
    Row { state: CursorInFirst, keys: &["Right"],             consumed: true, preedit: "你 hao", commits: &[], composing: true, page: &["好", "号", "浩"] },
    Row { state: CursorInFirst, keys: &["x", "Return"],       consumed: true, preedit: "", commits: &["nix好"], composing: false, page: &[] },

    // ---- Trailing space: the space separates segments, not text ----
    Row { state: TrailingSpace, keys: &[],                    consumed: true, preedit: "你 好 ", commits: &[], composing: true, page: &[] },
    Row { state: TrailingSpace, keys: &["BackSpace"],         consumed: true, preedit: "你 hao", commits: &[], composing: true, page: &["好", "号", "浩"] },
    Row { state: TrailingSpace, keys: &["Return"],            consumed: true, preedit: "", commits: &["你好"], composing: false, page: &[] },
    Row { state: TrailingSpace, keys: &["space"],             consumed: true, preedit: "你 好 ", commits: &[], composing: true, page: &[] },
    Row { state: TrailingSpace, keys: &["Delete"],            consumed: true, preedit: "你 好 ", commits: &[], composing: true, page: &[] },
    Row { state: TrailingSpace, keys: &["a"],                 consumed: true, preedit: "你 好 a", commits: &[], composing: true, page: &[] },
    Row { state: TrailingSpace, keys: &["a", "Return"],       consumed: true, preedit: "", commits: &["你好a"], composing: false, page: &[] },
];

#[test]
fn key_matrix() {
    for (n, row) in MATRIX.iter().enumerate() {
        let rig = row.state.build();
        let before_commits = rig.commits().len();
        let mut consumed = true;
        for key in row.keys {
            consumed = rig.press(key);
        }
        let what = format!("row {n} {:?} + {:?}", row.state, row.keys);
        if !row.keys.is_empty() {
            assert_eq!(consumed, row.consumed, "{what}: consumed?");
        }
        assert_eq!(rig.commits()[before_commits..], *row.commits, "{what}: commits");
        assert_eq!(rig.input.composing(), row.composing, "{what}: still composing?");
        if row.composing {
            assert_eq!(rig.preedit(), row.preedit, "{what}: preedit");
            assert_eq!(rig.page(), row.page, "{what}: candidate page");
        } else {
            assert!(rig.preedit().is_empty(), "{what}: no composition means an empty screen, actually {:?}", rig.preedit());
            assert!(rig.page().is_empty(), "{what}: no composition means no candidate page");
        }
    }
}

/// With no composition: nothing is drawn, committed or requested; a run of non-letter keys produces nothing.
#[test]
fn keys_without_a_composition_leave_no_trace() {
    let rig = Rig::new();
    for key in ["BackSpace", "Delete", "Return", "KP_Enter", "Escape", "space", "Left", "Right", "Home", "End", "Up", "Down", "Page_Up", "Page_Down", "Tab", "1", "5", "0", "comma"] {
        assert!(!rig.press(key), "{key} must be passed back when there is no composition");
    }
    assert!(rig.commits().is_empty());
    assert!(rig.host.renders.borrow().is_empty(), "nothing should be drawn without a composition");
    assert!(rig.resolver.requests.borrow().is_empty());
    assert!(rig.resolver.cancelled.borrow().is_empty());
}

/// Ctrl combination keys: only Ctrl+← and Ctrl+→ are accepted during composition; the rest are passed back, and the composition and screen are unchanged.
#[test]
fn ctrl_combinations() {
    let rig = State::TwoResolved.build();
    let renders = rig.host.renders.borrow().len();
    for key in ["Return", "BackSpace", "Delete", "space", "a", "Home", "End", "Escape", "1"] {
        assert!(!rig.input.key(keysym(key), true), "Ctrl+{key} must be passed back to the application");
    }
    assert_eq!(rig.host.renders.borrow().len(), renders, "a passed-back Ctrl key must not redraw");
    assert_eq!(rig.preedit(), "你 hao");
    assert!(rig.commits().is_empty());

    assert!(rig.input.key(keysym("Left"), true));
    assert_eq!(rig.preedit(), "ni 好");
    assert!(rig.input.key(keysym("Left"), true), "already in the first segment: still consumed (composing), just does not move");
    assert_eq!(rig.preedit(), "ni 好");
    assert!(rig.input.key(keysym("Right"), true));
    assert_eq!(rig.preedit(), "你 hao");

    let empty = Rig::new();
    assert!(!empty.input.key(keysym("Left"), true), "Ctrl+← with no composition is passed back");
}

/// Holding backspace: auto-repeat sends hundreds or thousands of presses; after the one that empties the composition, every later one must be passed back to the application, not eat the application's backspaces.
#[test]
fn held_backspace_stops_consuming_exactly_when_the_composition_is_empty() {
    let rig = Rig::new();
    let letters = "abcdefghij".repeat(30); // 300 letters
    rig.type_text(&letters);
    for i in 0..letters.len() {
        assert!(rig.press("BackSpace"), "backspace number {} should delete one letter", i + 1);
    }
    assert!(!rig.input.composing());
    for _ in 0..50 {
        assert!(!rig.press("BackSpace"), "composition is empty, backspace is passed back");
    }
    assert!(rig.commits().is_empty(), "backspace does not commit");
    assert!(rig.preedit().is_empty());
}

/// The same key pressed repeatedly: Enter commits only once; after that it is passed back.
#[test]
fn a_repeated_enter_commits_once() {
    let rig = State::TwoResolved.build();
    assert!(rig.press("Return"));
    assert!(!rig.press("Return"), "the second Enter must go to the application (newline, send), not be eaten by the IME");
    assert!(!rig.press("Return"));
    assert_eq!(rig.commits(), ["你好"]);
}

// ---------------------------------------------------------------------------
// Long-input matrix
// ---------------------------------------------------------------------------

const LENGTHS: [usize; 7] = [1, 2, 63, 64, 65, 200, 1000];

fn pattern(n: usize) -> String {
    // Not the pinyin from the word list: when replying, candidates() gives uppercase letters, so they are distinguishable from the raw letters.
    "bcdfg".chars().cycle().take(n).collect()
}

#[test]
fn one_long_segment_commits_every_letter_and_leaves_nothing_behind() {
    for n in LENGTHS {
        let letters = pattern(n);

        // No replies: Enter commits the raw letters.
        let rig = Rig::new();
        rig.type_text(&letters);
        assert_eq!(rig.preedit(), letters, "{n}: echo");
        assert_eq!(rig.resolver.requests.borrow().len(), n, "{n}: one request per letter");
        assert!(rig.press("Return"));
        assert_eq!(rig.commits(), [letters.clone()], "{n}: with no replies, commits the raw letters");
        assert!(!rig.input.composing());
        let last = rig.resolver.requests.borrow().last().cloned().unwrap();
        assert_eq!(rig.resolver.cancelled.borrow().last().copied(), Some((last.0, last.1)), "{n}: after commit, cancels the newest request not yet returned");

        // All replies: Enter commits the chosen candidate (here the uppercase letters), with the length unchanged.
        let rig = Rig::new();
        rig.type_text(&letters);
        rig.answer_pending();
        assert!(rig.press("Return"));
        assert_eq!(rig.commits(), [letters.to_uppercase()], "{n}: after replies, commits the candidates");

        // Backspace down to empty: one per letter, the last one empties it, then a key is passed back; no leftover request.
        let rig = Rig::new();
        rig.type_text(&letters);
        for _ in 0..n {
            assert!(rig.press("BackSpace"));
        }
        assert!(!rig.input.composing(), "{n}: emptied");
        assert!(!rig.press("BackSpace"));
        assert!(rig.commits().is_empty());
        let requests = rig.resolver.requests.borrow().clone();
        let cancelled = rig.resolver.cancelled.borrow().clone();
        // The segment disappears when its last letter is deleted: only the request it still had outstanding (the newest revision) is cancelled.
        if n >= 1 {
            assert!(
                cancelled.iter().any(|(id, rev)| requests.iter().any(|r| r.0 == *id && r.1 == *rev)),
                "{n}: emptying did not cancel a request not yet returned"
            );
        }

        // Esc: discards, nothing committed.
        let rig = Rig::new();
        rig.type_text(&letters);
        assert!(rig.press("Escape"));
        assert!(rig.commits().is_empty() && !rig.input.composing());
    }
}

#[test]
fn long_input_in_the_middle_of_a_segment_edits_in_place() {
    let letters = pattern(200);
    let rig = Rig::new();
    rig.type_text(&letters);
    rig.answer_pending();
    // The cursor moves to the middle: insert one, delete one, the other letters do not move.
    for _ in 0..100 {
        assert!(rig.press("Left"));
    }
    let before = rig.page();
    assert!(rig.press("x"));
    assert!(rig.press("Delete"));
    assert!(rig.press("Delete"));
    let mut expected = letters.clone();
    expected.insert(100, 'x');
    expected.remove(101);
    expected.remove(101);
    assert_eq!(rig.preedit(), expected);
    // A segment that was edited: old results are invalid (it can no longer be picked); until new results arrive, keep drawing the previous page so the layout does not shrink.
    assert_eq!(rig.page(), before, "while waiting for results, the previous page is drawn");
    assert!(rig.press("Return"));
    assert_eq!(rig.commits(), [expected]);
}

#[test]
fn many_short_segments_commit_in_order() {
    for words in [2usize, 10, 50, 250] {
        let rig = Rig::new();
        let mut expected_raw = String::new();
        let mut expected_resolved = String::new();
        for i in 0..words {
            let w = pattern(3 + i % 3);
            rig.type_text(&w);
            rig.type_text(" ");
            expected_raw.push_str(&w);
            expected_resolved.push_str(&w.to_uppercase());
        }
        // No replies at all: the raw letters are joined in order.
        let raw = {
            let r = Rig::new();
            for i in 0..words {
                r.type_text(&pattern(3 + i % 3));
                r.type_text(" ");
            }
            assert!(r.press("Return"));
            r.commits()
        };
        assert_eq!(raw, [expected_raw.clone()], "{words} segments: with no replies, raw letters commit in order");
        rig.answer_pending();
        assert!(rig.press("Return"));
        assert_eq!(rig.commits(), [expected_resolved], "{words} segments: after replies, candidates commit in order");
    }
}

/// Window policy with typing on: what has been committed and what is still in composition together are exactly everything typed, none lost or duplicated.
#[test]
fn window_policy_conserves_everything_while_typing_a_very_long_text() {
    for window in [1usize, 2, 5] {
        let rig = Rig::new();
        rig.input.set_commit_policy(CommitPolicy::Window(window));
        let mut typed = String::new();
        for i in 0..400 {
            let w = pattern(2 + i % 4);
            rig.type_text(&w);
            rig.type_text(" ");
            typed.push_str(&w.to_uppercase());
            rig.answer_pending(); // replies come in while typing, so the window policy commits the leading segments
            let view = rig.input.view();
            assert!(view.segments.len() <= window + 1, "window {window}: at most {} segments kept in composition, actual {}", window + 1, view.segments.len());
        }
        assert!(rig.press("Return"));
        let all: String = rig.commits().concat();
        assert_eq!(all, typed, "window {window}: commit while typing plus the final Enter should together equal everything typed");
        assert!(rig.commits().len() > 1, "window {window}: earlier segments should have been committed along the way");
    }
}

/// Must not get slower as input grows: 5000 letters take on the order of a second, not a quadratic blowup.
#[test]
fn typing_five_thousand_letters_is_fast() {
    let rig = Rig::new();
    let letters = pattern(5000);
    let started = Instant::now();
    rig.type_text(&letters);
    assert!(rig.press("Return"));
    let took = started.elapsed();
    assert_eq!(rig.commits(), [letters]);
    assert!(took < Duration::from_secs(10), "5000 letters (including a redraw per key) took {took:?}");
}

// -- Panel input (auto block-splitting): space = confirm all ------------------------------------

fn panel_rig() -> Rig {
    let rig = Rig::new();
    rig.input.set_auto_chunk(true);
    rig
}

/// All results have arrived: space commits the whole sentence, the same as Enter, leaving no trailing space.
#[test]
fn panel_space_commits_everything_when_all_segments_are_resolved() {
    let rig = panel_rig();
    rig.type_text("ni");
    rig.answer_pending();
    assert!(rig.press("space"));
    assert_eq!(rig.commits().concat(), "你");
    assert!(!rig.input.composing(), "composition should end after commit");
}

/// A segment still waits for its result: space does not commit yet; when the last segment arrives, the whole sentence commits.
#[test]
fn panel_space_waits_for_pending_segments_then_commits() {
    let rig = panel_rig();
    rig.type_text("ni");
    assert!(rig.press("space"));
    assert!(rig.commits().is_empty(), "results not back, must not commit");
    assert!(rig.input.composing());
    rig.answer_pending();
    assert_eq!(rig.commits().concat(), "你");
    assert!(!rig.input.composing());
}

/// Typing, backspace or Esc while waiting: the space "confirm all" is void, and results arriving later do not auto-commit.
#[test]
fn panel_space_wait_is_cancelled_by_any_other_key() {
    for key in ["a", "BackSpace", "Left", "Down"] {
        let rig = panel_rig();
        rig.type_text("ni");
        assert!(rig.press("space"));
        assert!(rig.press(key), "{key}");
        rig.answer_pending();
        assert!(rig.commits().is_empty(), "after pressing {key}, results arriving must not auto-commit");
        assert!(rig.input.composing(), "{key}");
    }
    let rig = panel_rig();
    rig.type_text("ni");
    assert!(rig.press("space"));
    assert!(rig.press("Escape"));
    rig.answer_pending();
    assert!(rig.commits().is_empty());
    assert!(!rig.input.composing());
}

/// Not auto block-splitting (in-place input, plain streaming): the meaning of space is unchanged, and nothing is committed.
#[test]
fn space_keeps_its_old_meaning_without_auto_chunk() {
    let rig = Rig::new();
    rig.type_text("ni");
    rig.answer_pending();
    assert!(rig.press("space"));
    assert!(rig.commits().is_empty());
    assert!(rig.input.composing());
}

/// Panel input: Enter = English. Whether or not results have arrived, the committed text is the raw letters typed, lowercase as is.
#[test]
fn panel_return_commits_the_typed_letters_as_english() {
    for answered in [false, true] {
        let rig = panel_rig();
        rig.type_text("ni");
        if answered {
            rig.answer_pending();
        }
        assert!(rig.press("Return"));
        assert_eq!(rig.commits().concat(), "ni", "answered={answered}");
        assert!(!rig.input.composing());
    }
}

/// Panel input: pressing Enter while waiting for space to commit switches to English and commits at once.
#[test]
fn panel_return_while_waiting_for_space_commit_sends_english() {
    let rig = panel_rig();
    rig.type_text("ni");
    assert!(rig.press("space"));
    assert!(rig.press("Return"));
    rig.answer_pending();
    assert_eq!(rig.commits().concat(), "ni");
}

// -- Panel input: whole sentence typed, choose in batches (decision 0047) ---------------------------------------

/// Type a whole sentence at once, pick the first two characters with digit keys, then keep typing: picked ones are not judged again; only the letters after are re-resolved, and finally the whole sentence commits.
#[test]
fn panel_picking_a_prefix_candidate_then_typing_only_re_resolves_the_rest() {
    let rig = panel_rig();
    rig.type_text("nihaoshijie");
    rig.answer_pending();
    assert_eq!(rig.page(), ["你好世界", "你好", "你"]);

    assert!(rig.press("2")); // 你好 consumes only nihao
    let view = rig.host.last_view().unwrap();
    assert!(view.preedit.starts_with("你好 "), "the first two characters are settled: {}", view.preedit);
    rig.answer_pending();

    let before = rig.resolver.requests.borrow().len();
    rig.type_text("x");
    let asked: Vec<String> = rig.resolver.requests.borrow()[before..].iter().map(|r| r.2.clone()).collect();
    assert_eq!(asked, ["shijiex"], "only the letters after are judged, without nihao");
    rig.answer_pending();

    assert!(rig.press("space"));
    assert_eq!(rig.commits().concat(), "你好SHIJIEX", "the earlier selection commits as is; no later letter is lost");
}

/// Choose again: the rest can also be confirmed in batches; each batch leaves the already-settled ones untouched.
#[test]
fn panel_can_pick_batch_after_batch() {
    let rig = panel_rig();
    rig.type_text("nihaoshijie");
    rig.answer_pending();
    assert!(rig.press("2"));
    rig.answer_pending();
    // The cursor is on the remaining segment and its candidates are its own; whole-sentence refinement (rule 8 of 0046) uses the already-picked "你好" on the left to rank "世界" first.
    assert_eq!(rig.page(), ["世界", "SHIJIE"]);
    assert!(rig.press("1")); // the rest is picked too: commits at once, no space needed
    assert_eq!(rig.commits().concat(), "你好世界");
    assert!(!rig.input.composing());
}

/// The sentence the user reported: after picking "你好呀", the following nizhidaoma must not be lost.
#[test]
fn panel_picking_the_first_words_of_a_long_sentence_keeps_the_rest() {
    let rig = panel_rig();
    rig.type_text("nihaoyanizhidaoma");
    rig.answer_pending();
    assert_eq!(rig.page(), ["你好呀你知道吗", "你好呀", "你好"]);
    assert!(rig.press("2"));
    let preedit = rig.host.last_view().unwrap().preedit;
    assert_eq!(preedit, "你好呀 nizhidaoma", "{preedit}");
    rig.answer_pending();
    assert_eq!(rig.page()[0], "你知道吗");
    assert!(rig.press("space"));
    assert_eq!(rig.commits().concat(), "你好呀你知道吗");
}

// -- Panel input: when the chosen candidate uses up all the pinyin, it commits at once, without pressing space ---------------------

/// A digit picks a whole-segment candidate: it commits at once and the composition ends.
#[test]
fn panel_picking_a_candidate_that_uses_all_letters_commits_without_space() {
    let rig = panel_rig();
    rig.type_text("ni");
    rig.answer_pending();
    assert!(rig.press("2")); // picks 尼
    assert_eq!(rig.commits().concat(), "尼");
    assert!(!rig.input.composing(), "no space needed");
}

/// Clicking a candidate with the mouse is the same as a digit key.
#[test]
fn panel_clicking_a_candidate_that_uses_all_letters_commits_without_space() {
    let rig = panel_rig();
    rig.type_text("ni");
    rig.answer_pending();
    rig.input.pick_row(0);
    assert_eq!(rig.commits().concat(), "你");
    assert!(!rig.input.composing());
}

/// A candidate that uses only a prefix does not commit; once the remaining letters are also picked, the whole sentence commits.
#[test]
fn panel_commits_after_the_last_prefix_pick_uses_the_rest_of_the_letters() {
    let rig = panel_rig();
    rig.type_text("nihaoshijie");
    rig.answer_pending();
    assert!(rig.press("2")); // 你好 consumes only the first 5 letters
    assert!(rig.commits().is_empty(), "letters remain, must not commit");
    assert!(rig.input.composing());
    rig.answer_pending();
    assert!(rig.press("1")); // the remaining shijie as a whole (whole-sentence refinement ranks "世界" first)
    assert_eq!(rig.commits().concat(), "你好世界");
    assert!(!rig.input.composing());
}

/// Not auto block-splitting (classic streaming): picking a whole-segment candidate still only confirms that segment; committing needs space or Enter.
#[test]
fn without_panel_mode_picking_a_whole_candidate_still_waits_for_space() {
    let rig = Rig::new();
    rig.type_text("ni");
    rig.answer_pending();
    assert!(rig.press("2"));
    assert!(rig.commits().is_empty());
    assert!(rig.input.composing());
}

/// A digit key with no such item is swallowed and does not commit by mistake.
#[test]
fn panel_digit_without_such_candidate_does_not_commit() {
    let rig = panel_rig();
    rig.type_text("ni");
    rig.answer_pending();
    assert!(rig.press("5")); // only 3 items
    assert!(rig.commits().is_empty());
    assert!(rig.input.composing());
}
