//! Model tests for the engine layer of the Wanxiang backend (the IME is `MockIme`, does not depend on librime, and runs directly on the host):
//! Random key sequences are compared against a reference model with a single state, "remaining pinyin"; it also verifies "rollback" and long input.
//!
//! Protocol commitments of the backend (`protocol/engine/README.md`, the B series in `docs/testing/pinyin-input-requirements.md`):
//!
//! - B1 The pinyin in the preedit (separators removed) always equals the letters not yet selected or deleted.
//! - B2 Backspace deletes the last letter; deleting the last one gives `CANCELLED`; with no composition it returns to the frontend (`UNHANDLED`); Esc likewise; Enter commits the raw pinyin.
//! - B3 Partial selection commits the chosen text on the spot, the remaining pinyin stays in the preedit, and candidates are regenerated from the remaining pinyin; the last segment commits and ends the composition.
//! - B4 Letter conservation: letters typed = deleted by backspace + discarded by Esc or reset + committed by Enter + consumed by selection + still in the preedit.
//! - B5 Every result that returns candidates gets a larger snapshot number; selecting with a stale snapshot always gives `STALE_SNAPSHOT` and does not change state; an out-of-range index gives `INVALID_CANDIDATE`.
//! - B6 Rollback: backspace k times, then retype those k letters; the preedit and candidates match exactly what they were before the backspaces. Reset plus replay matches a brand-new session exactly.
//! - B7 Two sessions do not affect each other.
//! - B8 Very long input (thousands of letters) does not crash, lose letters, and backspacing one by one returns to empty.

use std::sync::Arc;
use std::time::{Duration, Instant};

use pinshuo_backend_wanxiang::engine::{Engine, EngineConfig};
use pinshuo_backend_wanxiang::mock::MockIme;
use pinshuo_proto::engine::{ErrorCode, KeyEvent, PinyinCode, PinyinResult, SelectKey};

const VK_BACKSPACE: u32 = 0x08;
const VK_RETURN: u32 = 0x0D;
const VK_ESCAPE: u32 = 0x1B;
const VK_SPACE: u32 = 0x20;

fn engine() -> Engine {
    let engine = Engine::new(EngineConfig::default());
    engine.attach(Arc::new(MockIme::new()));
    engine
}

fn key(e: &Engine, session: &str, vk: u32) -> PinyinResult {
    e.pinyin_key(session, Some(&KeyEvent { virtual_key: vk, modifiers: None }), 0)
        .expect("key should not be rejected")
}

fn letter(e: &Engine, session: &str, c: char) -> PinyinResult {
    key(e, session, c.to_ascii_uppercase() as u32)
}

fn type_text(e: &Engine, session: &str, text: &str) -> PinyinResult {
    let mut last = None;
    for c in text.chars() {
        last = Some(letter(e, session, c));
    }
    last.expect("at least one letter")
}

fn code(r: &PinyinResult) -> PinyinCode {
    PinyinCode::try_from(r.code).expect("known result code")
}

fn bare(preedit: &str) -> String {
    preedit.replace(['\'', ' '], "")
}

fn texts(r: &PinyinResult) -> Vec<String> {
    r.candidates.as_ref().map(|c| c.texts.clone()).unwrap_or_default()
}

fn snapshot(r: &PinyinResult) -> u64 {
    r.candidates.as_ref().map_or(0, |c| c.snapshot)
}

// ---------------------------------------------------------------------------
// Reference model: one session = remaining pinyin + letter ledger
// ---------------------------------------------------------------------------

/// Consistent with the small lexicon of `MockIme` (whole-string matches first, then the longest real prefix). The lexicon is test data and is copied here.
const ENTRIES: &[(&str, &[&str])] = &[
    ("ni", &["你", "尼", "泥", "呢", "拟", "逆", "倪"]),
    ("hao", &["好", "号", "豪", "毫"]),
    ("nihao", &["你好", "拟好"]),
    ("ma", &["吗", "马", "码", "妈"]),
    ("haoma", &["号码", "好吗"]),
    ("nihaoma", &["你好吗", "你号码"]),
    ("shi", &["是", "十", "时", "事", "市", "实", "室"]),
];

fn expected_candidates(rest: &str) -> Vec<(String, usize)> {
    let mut out = Vec::new();
    if let Some((_, texts)) = ENTRIES.iter().find(|(k, _)| *k == rest) {
        out.extend(texts.iter().map(|t| (t.to_string(), rest.len())));
    }
    for end in (1..rest.len()).rev() {
        if let Some((_, texts)) = ENTRIES.iter().find(|(k, _)| *k == &rest[..end]) {
            out.extend(texts.iter().map(|t| (t.to_string(), end)));
            break;
        }
    }
    out
}

#[derive(Default, Clone)]
struct Account {
    typed: usize,
    backspaced: usize,
    discarded: usize,
    raw_committed: usize,
    consumed_by_select: usize,
}

#[derive(Default)]
struct Session {
    id: String,
    rest: String,
    account: Account,
    last_snapshot: u64,
    /// Snapshot number of the candidates in the latest result (0 when not composing).
    live_snapshot: u64,
    committed: Vec<String>,
    /// Latest "composing" result: (preedit without separators, candidate texts). Compared before and after rollback.
    last: Option<(String, Vec<String>)>,
}

impl Session {
    fn new(id: &str) -> Self {
        Self { id: id.to_string(), ..Self::default() }
    }

    /// Checks one result: preedit, candidates and snapshot all match the model (B1, B3, B5).
    fn check(&mut self, e: &Engine, r: &PinyinResult, what: &str) {
        if self.rest.is_empty() {
            assert!(r.candidates.is_none() || texts(r).is_empty(), "{what}:should have no candidates when not composing");
            self.live_snapshot = 0;
            return;
        }
        assert_eq!(bare(&r.preedit), self.rest, "{what}:preedit {:?} should correspond to remaining pinyin {:?}", r.preedit, self.rest);
        self.last = Some((bare(&r.preedit), texts(r)));
        assert!(!r.preedit.contains(' '), "{what}:syllable separators are apostrophes, not spaces");
        let want: Vec<String> = expected_candidates(&self.rest).into_iter().map(|(t, _)| t).collect();
        assert_eq!(texts(r), want, "{what}:candidates (remaining pinyin {:?})", self.rest);
        if !want.is_empty() {
            let s = snapshot(r);
            assert!(s > self.last_snapshot, "{what}:snapshot number {s} is not greater than {} (B5)", self.last_snapshot);
            self.last_snapshot = s;
            self.live_snapshot = s;
        }
        let _ = e;
    }

    fn assert_balanced(&self, what: &str) {
        let a = &self.account;
        let accounted = a.backspaced + a.discarded + a.raw_committed + a.consumed_by_select + self.rest.len();
        assert_eq!(a.typed, accounted, "{what}:letters not conserved: {} typed {}, ledger {} (B4)", self.id, a.typed, accounted);
    }

    fn type_letter(&mut self, e: &Engine, c: char) {
        let r = letter(e, &self.id, c);
        self.rest.push(c);
        self.account.typed += 1;
        assert_eq!(code(&r), PinyinCode::Composing, "letter {c}");
        self.check(e, &r, &format!("letter {c}"));
    }

    fn backspace(&mut self, e: &Engine) {
        let r = key(e, &self.id, VK_BACKSPACE);
        if self.rest.is_empty() {
            assert_eq!(code(&r), PinyinCode::Unhandled, "with no composition, backspace returns to the frontend");
            return;
        }
        self.rest.pop();
        self.account.backspaced += 1;
        if self.rest.is_empty() {
            assert_eq!(code(&r), PinyinCode::Cancelled, "the backspace that empties it is CANCELLED");
            assert!(r.commit_text.is_empty());
        } else {
            assert_eq!(code(&r), PinyinCode::Composing);
        }
        self.check(e, &r, "backspace");
    }

    fn escape(&mut self, e: &Engine) {
        let r = key(e, &self.id, VK_ESCAPE);
        if self.rest.is_empty() {
            assert_eq!(code(&r), PinyinCode::Unhandled, "with no composition, Esc returns to the frontend");
        } else {
            assert_eq!(code(&r), PinyinCode::Cancelled);
            assert!(r.commit_text.is_empty(), "Esc does not commit");
            self.account.discarded += self.rest.len();
            self.rest.clear();
        }
        self.check(e, &r, "Esc");
    }

    fn enter(&mut self, e: &Engine) {
        let r = key(e, &self.id, VK_RETURN);
        if self.rest.is_empty() {
            assert_eq!(code(&r), PinyinCode::Unhandled, "with no composition, Enter returns to the frontend");
        } else {
            assert_eq!(code(&r), PinyinCode::Committed);
            assert_eq!(r.commit_text, self.rest, "Enter commits the raw pinyin (B2)");
            self.account.raw_committed += self.rest.len();
            self.committed.push(r.commit_text.clone());
            self.rest.clear();
        }
        self.check(e, &r, "Enter");
    }

    fn space(&mut self, e: &Engine) {
        // Space is not a key for the backend: during a composition the frontend sends PinyinSelect; with no composition the backend returns Space to the frontend.
        if self.rest.is_empty() {
            assert_eq!(code(&key(e, &self.id, VK_SPACE)), PinyinCode::Unhandled);
        }
    }

    fn select(&mut self, e: &Engine, index: usize) {
        let cands = expected_candidates(&self.rest);
        let select_key = if index == 0 { SelectKey::Space } else { SelectKey::Digit };
        let outcome = e.pinyin_select(&self.id, self.live_snapshot, index as u32, select_key as i32);
        if self.rest.is_empty() {
            let err = outcome.expect_err("selection must be rejected with no composition");
            assert_eq!(err.code, ErrorCode::StaleSnapshot);
            return;
        }
        if cands.is_empty() {
            // Composing but no candidates: nothing to select. A stale snapshot or an out-of-range index are both reasonable rejections; the requirement is that it is rejected.
            let err = outcome.expect_err("selection must be rejected with no candidates");
            assert!(matches!(err.code, ErrorCode::StaleSnapshot | ErrorCode::InvalidCandidate), "{:?}", err.code);
            return;
        }
        if index >= cands.len() {
            let err = outcome.expect_err("out-of-range index must be rejected (B5)");
            assert_eq!(err.code, ErrorCode::InvalidCandidate);
            return;
        }
        let (text, consumed) = cands[index].clone();
        let r = outcome.expect("valid selection");
        assert_eq!(code(&r), PinyinCode::Committed, "selection commits on the spot (B3)");
        assert_eq!(r.commit_text, text);
        self.committed.push(text);
        self.account.consumed_by_select += consumed;
        self.rest = self.rest[consumed..].to_string();
        self.check(e, &r, "selection");
    }

    fn stale_select_is_rejected_and_changes_nothing(&mut self, e: &Engine) {
        if self.live_snapshot == 0 {
            return;
        }
        let stale = self.live_snapshot - 1;
        let err = e
            .pinyin_select(&self.id, stale, 0, SelectKey::Space as i32)
            .expect_err("selection with a stale snapshot must be rejected (B5)");
        assert_eq!(err.code, ErrorCode::StaleSnapshot);
        // State unchanged: type one more letter and backspace back; the preedit still matches the model.
        let r = letter(e, &self.id, 'a');
        assert_eq!(bare(&r.preedit), format!("{}a", self.rest));
        let r = key(e, &self.id, VK_BACKSPACE);
        assert_eq!(bare(&r.preedit), self.rest);
        let want: Vec<String> = expected_candidates(&self.rest).into_iter().map(|(t, _)| t).collect();
        assert_eq!(texts(&r), want);
        // Typing a and backspacing also changed the snapshot: sync the ledger.
        self.last_snapshot = self.last_snapshot.max(snapshot(&r));
        self.live_snapshot = snapshot(&r);
    }

    fn reset(&mut self, e: &Engine) {
        e.pinyin_reset(&self.id).expect("reset");
        self.account.discarded += self.rest.len();
        self.rest.clear();
        if self.live_snapshot != 0 {
            let err = e
                .pinyin_select(&self.id, self.live_snapshot, 0, SelectKey::Space as i32)
                .expect_err("the old snapshot must be invalid after reset");
            assert_eq!(err.code, ErrorCode::StaleSnapshot);
        }
        self.live_snapshot = 0;
        assert_eq!(code(&key(e, &self.id, VK_BACKSPACE)), PinyinCode::Unhandled, "nothing to backspace after reset");
    }
}

// ---------------------------------------------------------------------------
// Pseudo-random
// ---------------------------------------------------------------------------

struct Rng(u64);
impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    fn below(&mut self, n: usize) -> usize {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        (x.wrapping_mul(0x2545_F491_4F6C_DD1D) % n as u64) as usize
    }
}

/// Input favors pinyin that appears in the lexicon, so selection and partial selection happen often; occasionally random letters are added.
fn next_letter(rng: &mut Rng, rest: &str) -> char {
    const WORDS: [&str; 5] = ["nihaoma", "shi", "haoma", "ni", "ma"];
    if rng.below(5) == 0 {
        return (b'a' + rng.below(26) as u8) as char;
    }
    let word = WORDS[rng.below(WORDS.len())];
    word.chars().nth(rest.len() % word.len()).unwrap()
}

fn run(seed: u64, ops: usize) {
    let e = engine();
    let mut rng = Rng::new(seed);
    let mut sessions = [Session::new("A"), Session::new("B")];
    for step in 0..ops {
        let s = &mut sessions[rng.below(2)]; // B7: the two sessions interleave without affecting each other
        let roll = rng.below(100);
        match roll {
            0..=44 => {
                let c = next_letter(&mut rng, &s.rest);
                s.type_letter(&e, c);
            }
            45..=56 => s.backspace(&e),
            57..=62 => s.escape(&e),
            63..=67 => s.enter(&e),
            68..=70 => s.space(&e),
            71..=84 => {
                let n = expected_candidates(&s.rest).len();
                s.select(&e, rng.below(n + 2));
            }
            85..=90 => s.stale_select_is_rejected_and_changes_nothing(&e),
            91..=93 => s.reset(&e),
            _ => {
                // B6: rollback — backspace k times, then retype; the preedit and candidates match the earlier state.
                rollback_and_retype(&e, s, 1 + rng.below(4));
            }
        }
        for s in sessions.iter() {
            s.assert_balanced(&format!("seed {seed} step {step}"));
        }
    }
}

/// Rollback (B6): backspace k times, then retype those k letters; the preedit and candidates must match exactly what they were before the backspaces.
fn rollback_and_retype(e: &Engine, s: &mut Session, k: usize) {
    if s.rest.len() < 2 || s.last.is_none() {
        return;
    }
    let k = k.min(s.rest.len() - 1); // keep at least one letter: deleting to empty is a different case, tested elsewhere
    let before = s.rest.clone();
    let before_state = s.last.clone();
    let tail = before[before.len() - k..].to_string();
    for _ in 0..k {
        s.backspace(e);
    }
    assert_eq!(s.rest, before[..before.len() - k]);
    for c in tail.chars() {
        s.type_letter(e, c);
    }
    assert_eq!(s.rest, before);
    assert_eq!(s.last, before_state, "after rollback the preedit and candidates must match the originals (backspace {k} times, then retype)");
}

#[test]
fn random_sessions_agree_with_the_remaining_pinyin_model() {
    for seed in 1..=300 {
        run(seed, 400);
    }
}

// ---------------------------------------------------------------------------
// Rollback: reset plus replay, recovery after partial selection
// ---------------------------------------------------------------------------

#[test]
fn reset_and_replay_equals_a_fresh_session_for_any_dirty_state() {
    let e = engine();
    let targets = ["n", "ni", "nih", "nihao", "nihaom", "nihaoma", "shi", "xyz", "haoma", &"ni".repeat(40)];
    let dirt = ["", "zzzz", "nihxo", "mamamama", "nihaoma", "q"];
    for (t, target) in targets.iter().enumerate() {
        let fresh = type_text(&e, &format!("fresh-{t}"), target);
        for (d, junk) in dirt.iter().enumerate() {
            let id = format!("dirty-{t}-{d}");
            if !junk.is_empty() {
                let dirty = type_text(&e, &id, junk);
                let stale = snapshot(&dirty);
                // Backspace once more to make the state dirtier, then reset.
                key(&e, &id, VK_BACKSPACE);
                e.pinyin_reset(&id).expect("reset");
                if stale != 0 {
                    assert_eq!(
                        e.pinyin_select(&id, stale, 0, SelectKey::Space as i32).expect_err("stale snapshot is invalidated").code,
                        ErrorCode::StaleSnapshot
                    );
                }
            }
            let replayed = type_text(&e, &id, target);
            assert_eq!(bare(&replayed.preedit), bare(&fresh.preedit), "{target}:preedit (dirty state {junk:?})");
            assert_eq!(texts(&replayed), texts(&fresh), "{target}:candidates (dirty state {junk:?})");
        }
    }
}

#[test]
fn backspacing_back_to_empty_and_retyping_reproduces_every_intermediate_state() {
    let e = engine();
    let target = "nihaoma";
    // Record the state of each prefix.
    let mut states = Vec::new();
    for n in 1..=target.len() {
        let r = type_text(&e, &format!("ref-{n}"), &target[..n]);
        states.push((bare(&r.preedit), texts(&r)));
    }
    // Fill up, backspace all the way to empty, checking each step against the recorded prefix state; then type back, again checking.
    let id = "walk";
    type_text(&e, id, target);
    for n in (1..target.len()).rev() {
        let r = key(&e, id, VK_BACKSPACE);
        assert_eq!((bare(&r.preedit), texts(&r)), states[n - 1], "back to {n} letters");
    }
    assert_eq!(code(&key(&e, id, VK_BACKSPACE)), PinyinCode::Cancelled);
    for n in 1..=target.len() {
        let r = letter(&e, id, target.chars().nth(n - 1).unwrap());
        assert_eq!((bare(&r.preedit), texts(&r)), states[n - 1], "retype {n} letters");
    }
}

#[test]
fn after_a_partial_select_edits_only_touch_the_rest_and_a_reset_forgets_everything() {
    let e = engine();
    let r = type_text(&e, "s", "nihaoma");
    // Candidates for "nihaoma": the whole-string matches 你好吗 and 你号码 come first, and the longest real prefix nihao gives 你好 and 拟好 after them. Choosing 你好 consumes nihao and leaves ma.
    let index = texts(&r).iter().position(|t| t == "你好").expect("你好 should be a candidate") as u32;
    let partial = e.pinyin_select("s", snapshot(&r), index, SelectKey::Digit as i32).expect("选词");
    assert_eq!(code(&partial), PinyinCode::Committed);
    assert_eq!(partial.commit_text, "你好");
    let rest = bare(&partial.preedit);
    assert_eq!(rest, "ma");
    // Backspace only changes the remaining pinyin; what was already committed does not come back.
    let shorter = key(&e, "s", VK_BACKSPACE);
    assert_eq!(bare(&shorter.preedit), rest[..rest.len() - 1]);
    assert!(shorter.commit_text.is_empty());
    // Reset: keep nothing.
    e.pinyin_reset("s").expect("reset");
    assert_eq!(code(&key(&e, "s", VK_BACKSPACE)), PinyinCode::Unhandled);
    assert_eq!(bare(&type_text(&e, "s", "hao").preedit), "hao");
}

// ---------------------------------------------------------------------------
// Very long input
// ---------------------------------------------------------------------------

#[test]
fn very_long_input_is_kept_letter_for_letter_and_backspaces_down_to_empty() {
    for n in [1usize, 63, 64, 65, 200, 1000, 2000] {
        let e = engine();
        let letters: String = "nihaomashi".chars().cycle().take(n).collect();
        let started = Instant::now();
        let r = type_text(&e, "long", &letters);
        assert_eq!(code(&r), PinyinCode::Composing, "{n}");
        assert_eq!(bare(&r.preedit), letters, "{n}: no letter missing from the preedit");

        // Enter commits the raw pinyin: complete, not truncated.
        let enter = key(&e, "long", VK_RETURN);
        assert_eq!(code(&enter), PinyinCode::Committed);
        assert_eq!(enter.commit_text, letters, "{n}: the raw pinyin committed by Enter is complete");

        // Type again and backspace one by one: each step removes one letter; the last one is CANCELLED.
        type_text(&e, "long", &letters);
        for left in (1..n).rev() {
            let r = key(&e, "long", VK_BACKSPACE);
            assert_eq!(code(&r), PinyinCode::Composing);
            assert_eq!(bare(&r.preedit).len(), left, "{n}: backspaced down to {left}");
        }
        assert_eq!(code(&key(&e, "long", VK_BACKSPACE)), PinyinCode::Cancelled, "{n}");
        assert_eq!(code(&key(&e, "long", VK_BACKSPACE)), PinyinCode::Unhandled, "{n}");

        // Esc and reset: even long compositions can be discarded entirely.
        type_text(&e, "long", &letters);
        assert_eq!(code(&key(&e, "long", VK_ESCAPE)), PinyinCode::Cancelled);
        type_text(&e, "long", &letters);
        e.pinyin_reset("long").expect("reset");
        assert_eq!(code(&key(&e, "long", VK_ESCAPE)), PinyinCode::Unhandled);

        assert!(started.elapsed() < Duration::from_secs(20), "{n} letters took {:?}", started.elapsed());
    }
}

#[test]
fn a_long_composition_can_still_be_selected_from_and_finished() {
    let e = engine();
    // "nihaoma" repeated: only the start can match the lexicon; the selection consumes the start, and the remaining pinyin is very long.
    let letters = format!("nihao{}", "x".repeat(300));
    let r = type_text(&e, "s", &letters);
    let index = texts(&r).iter().position(|t| t == "你好").expect("你好 should be a candidate") as u32;
    let partial = e.pinyin_select("s", snapshot(&r), index, SelectKey::Digit as i32).expect("选词");
    assert_eq!(partial.commit_text, "你好");
    assert_eq!(bare(&partial.preedit), "x".repeat(300), "the remaining 300 letters stay in the preedit unchanged");
    let enter = key(&e, "s", VK_RETURN);
    assert_eq!(enter.commit_text, "x".repeat(300));
}
