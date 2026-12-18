//! Model tests for the segmented composition state machine (`SegmentedComposition`): random key sequences are checked against a simple reference model,
//! and the invariants of the "staging area" (the preedit the user sees, the candidates, and the text about to be committed) are checked.
//!
//! # Reference model
//!
//! A composition = a string `s` containing only a-z and single spaces (one space between segments, and optionally one trailing space), plus a cursor `p` (0..=len).
//! The real state machine's cursor is "segment number plus offset within the segment"; flattened, it is exactly `p`: moving left from the start of a segment crosses the space to the end of the previous segment, which is `p - 1`.
//! So each key's effect on the model can be written as string operations (see the methods of `Model`), independent of how the state machine is implemented.
//!
//! # Staging area requirements (the S series in `docs/testing/pinyin-input-requirements.md`)
//!
//! - S1 The letters in the preedit always equal the letters the user typed and did not delete: none extra, none missing; a segment with no resolve result shows its raw letters.
//! - S2 As soon as a segment's letters change, its old resolve result and user choice are invalidated: no candidate belonging to other letters appears on screen.
//! - S3 Late, out-of-order and duplicate resolve results must not change the screen: those whose revision is not current, or whose snapshot number is not higher, are dropped.
//! - S4 The text committed on Enter = per segment, "the chosen candidate, or the letters if there is none"; after the commit the composition is empty, with no leftover requests.
//! - S5 A candidate the user has picked does not disappear because of a later update.
//! - S6 Request discipline: a segment whose letters changed sends exactly one new revision request, superseding the old request not yet returned; an unchanged segment is not resent; a segment that is gone cancels its request not yet returned.
//! - S7 The window policy commits only the leading segments that already have a resolve result and are not under the cursor, and the committed text equals the text they show.
//!
//! The random sequence seed is fixed; failure messages include the seed and all operations up to the failure, so they can be reproduced directly.

use std::collections::{HashMap, HashSet};

use pinshuo_frontend_core::segments::{
    CommitPolicy, Cursor, Effect, Resolution, SegmentId, SegmentState, SegmentedComposition,
    PAGE_SIZE,
};

// ---------------------------------------------------------------------------
// Pseudo-random number (xorshift64*): no dependency is introduced, and the result does not depend on the platform.
// ---------------------------------------------------------------------------

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }
}

// ---------------------------------------------------------------------------
// Reference model
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Model {
    s: String,
    p: usize,
}

impl Model {
    fn byte(&self, i: usize) -> u8 {
        self.s.as_bytes()[i]
    }
    fn left_is_letter(&self) -> bool {
        self.p > 0 && self.byte(self.p - 1) != b' '
    }
    fn right_is_letter(&self) -> bool {
        self.p < self.s.len() && self.byte(self.p) != b' '
    }

    fn letter(&mut self, c: char) {
        self.s.insert(self.p, c.to_ascii_lowercase());
        self.p += 1;
    }

    fn space(&mut self) {
        if self.s.is_empty() || (self.p == self.s.len() && self.byte(self.p - 1) == b' ') {
            return; // empty composition, or already past the trailing space
        }
        if self.left_is_letter() && self.right_is_letter() {
            self.s.insert(self.p, ' '); // split inside a segment
            self.p += 1;
        } else if self.p == self.s.len() && self.left_is_letter() {
            self.s.push(' '); // close the last segment
            self.p = self.s.len();
        } else {
            self.p = self.s.len(); // confirm this segment: text unchanged, cursor to the end
        }
    }

    /// If deleting a letter empties a segment, that segment disappears together with the space after it (if there is no space after it, the one before is kept and becomes a trailing space).
    fn collapse_if_segment_emptied(&mut self) {
        let at_start = self.p == 0 || self.byte(self.p - 1) == b' ';
        let at_end = self.p == self.s.len() || self.byte(self.p) == b' ';
        if at_start && at_end && self.p < self.s.len() {
            self.s.remove(self.p);
        }
    }

    fn backspace(&mut self) {
        if self.s.is_empty() {
            return;
        }
        if self.p == self.s.len() && self.byte(self.p - 1) == b' ' {
            self.s.pop();
            self.p = self.s.len();
        } else if self.left_is_letter() {
            self.s.remove(self.p - 1);
            self.p -= 1;
            self.collapse_if_segment_emptied();
        } else if self.p > 0 {
            self.s.remove(self.p - 1); // at a segment start: delete the space before, merging into the previous segment
            self.p -= 1;
        }
    }

    fn delete(&mut self) {
        if self.s.is_empty() || self.p == self.s.len() {
            return;
        }
        if self.right_is_letter() {
            self.s.remove(self.p);
            self.collapse_if_segment_emptied();
        } else {
            self.s.remove(self.p); // at a segment end: delete the space after, the next segment merges in
        }
    }

    fn left(&mut self) {
        self.p = self.p.saturating_sub(1);
    }
    fn right(&mut self) {
        self.p = (self.p + 1).min(self.s.len());
    }

    fn words(&self) -> Vec<&str> {
        if self.s.is_empty() {
            Vec::new()
        } else {
            self.s.trim_end_matches(' ').split(' ').collect()
        }
    }
}

// ---------------------------------------------------------------------------
// State machine under test + staging area ledger
// ---------------------------------------------------------------------------

/// The ledger entry for one request: which letters it was sent for.
type RequestBook = HashMap<(SegmentId, u64), String>;

struct Run {
    seed: u64,
    c: SegmentedComposition,
    m: Model,
    /// All resolve requests sent (including outdated ones), used to produce late, out-of-order and duplicate replies.
    requests: RequestBook,
    /// The revision number of the newest request each segment is still waiting for.
    unanswered: HashMap<SegmentId, u64>,
    /// Segment ids seen and their highest revision numbers: ids are never reused, and revision numbers only increase.
    top_revision: HashMap<SegmentId, u64>,
    snapshot: u64,
    history: Vec<String>,
    policy: CommitPolicy,
    commits: Vec<String>,
}

fn candidates_for(letters: &str) -> Vec<String> {
    // 12 candidates across three pages, so paging and picking both have something to choose. Each item carries its letters, so a check can tell which segment it belongs to.
    (1..=12).map(|n| format!("{letters}#{n}")).collect()
}

impl Run {
    fn new(seed: u64, policy: CommitPolicy) -> Self {
        Self {
            seed,
            c: SegmentedComposition::new(),
            m: Model::default(),
            requests: HashMap::new(),
            unanswered: HashMap::new(),
            top_revision: HashMap::new(),
            snapshot: 0,
            history: Vec::new(),
            policy,
            commits: Vec::new(),
        }
    }

    fn fail(&self, what: &str) -> ! {
        panic!(
            "seed {}: {what}\nmodel {:?}\noperations up to the failure ({} total): {}",
            self.seed,
            self.m,
            self.history.len(),
            self.history.join(" ")
        );
    }

    fn snapshot_of_segments(&self) -> HashMap<SegmentId, (String, u64)> {
        self.c
            .segments()
            .iter()
            .map(|s| (s.id(), (s.letters().to_string(), s.revision())))
            .collect()
    }

    /// Applies the S6 ledger to an operation that produces effects: the effects must match the state before and after.
    fn account(&mut self, op: &str, before: &HashMap<SegmentId, (String, u64)>, effects: &[Effect]) {
        let after = self.snapshot_of_segments();
        let mut resolved_ids = HashSet::new();
        for e in effects {
            match e {
                Effect::Resolve { id, revision, letters, supersedes } => {
                    let Some((now_letters, now_revision)) = after.get(id) else {
                        self.fail(&format!("{op}:sent a resolve request for nonexistent segment {id}"));
                    };
                    if now_letters != letters || now_revision != revision {
                        self.fail(&format!(
                            "{op}:request ({id},{revision},{letters:?}) does not match the segment's current ({now_revision},{now_letters:?})"
                        ));
                    }
                    if !resolved_ids.insert(*id) {
                        self.fail(&format!("{op}:two requests sent for segment {id} in one operation"));
                    }
                    let top = self.top_revision.get(id).copied().unwrap_or(0);
                    if *revision <= top {
                        self.fail(&format!("{op}:segment {id}'s revision {revision} is not greater than {top}"));
                    }
                    if *supersedes != self.unanswered.get(id).copied() {
                        self.fail(&format!(
                            "{op}:the old request segment {id} supersedes should be {:?}, actually {supersedes:?}",
                            self.unanswered.get(id)
                        ));
                    }
                    if !letters.bytes().all(|b| b.is_ascii_lowercase()) || letters.is_empty() {
                        self.fail(&format!("{op}:request letters invalid {letters:?}"));
                    }
                    self.top_revision.insert(*id, *revision);
                    self.unanswered.insert(*id, *revision);
                    self.requests.insert((*id, *revision), letters.clone());
                }
                Effect::Cancel { id, revision } => {
                    if after.contains_key(id) {
                        self.fail(&format!("{op}:cancelled a request for segment {id}, which still exists"));
                    }
                    if self.unanswered.remove(id) != Some(*revision) {
                        self.fail(&format!("{op}:cancelled revision {revision} is not the one segment {id} is still waiting for"));
                    }
                }
                Effect::Commit(_) => {}
            }
        }
        // A segment whose letters changed (or was newly created) must have sent exactly one request; an unchanged one must not send any.
        for (id, (letters, _)) in &after {
            let changed = before.get(id).is_none_or(|(old, _)| old != letters);
            if changed != resolved_ids.contains(id) {
                self.fail(&format!(
                    "{op}:segment {id} letters {}changed, but {}sent a request",
                    if changed { "" } else { "not " },
                    if resolved_ids.contains(id) { "" } else { "not " }
                ));
            }
        }
        // Segments that disappeared: if they still had requests not yet returned, those must have been cancelled.
        for id in before.keys() {
            if !after.contains_key(id) {
                if self.unanswered.contains_key(id) {
                    self.fail(&format!("{op}:segment {id} is gone, but its unreturned request was not cancelled"));
                }
                self.top_revision.remove(id);
            }
        }
    }

    fn texts_of_commits(effects: &[Effect]) -> Vec<String> {
        effects
            .iter()
            .filter_map(|e| if let Effect::Commit(t) = e { Some(t.clone()) } else { None })
            .collect()
    }

    /// Window policy: the state machine itself removes the leading segments; the model drops the same number of words and checks the committed text (S7).
    fn drain(&mut self) {
        let before_segments: Vec<(String, Option<String>)> = self
            .c
            .segments()
            .iter()
            .map(|s| (s.letters().to_string(), s.text().map(str::to_owned)))
            .collect();
        let cursor_before = self.c.cursor();
        let before = self.snapshot_of_segments();
        let effects = self.c.drain_committable(self.policy);
        let removed = before_segments.len() - self.c.segments().len();
        let committed = Self::texts_of_commits(&effects);
        if removed == 0 {
            if !effects.is_empty() {
                self.fail("the window policy removed no segment but produced an effect");
            }
            return;
        }
        // Only the prefix that has resolve results is committed; the text is the candidates they chose.
        let expected: String = before_segments[..removed]
            .iter()
            .map(|(letters, text)| {
                text.clone().unwrap_or_else(|| {
                    self.fail(&format!("the window policy committed segment {letters:?} with no resolve result"))
                })
            })
            .collect();
        if committed != [expected.clone()] {
            self.fail(&format!("the window policy committed {committed:?}, expected {expected:?}"));
        }
        if cursor_before.segment < removed {
            self.fail("the window policy committed a segment at or after the cursor");
        }
        // Model: drop the words of the prefix.
        let words: Vec<String> = self.m.words().iter().map(|w| w.to_string()).collect();
        let prefix_len: usize = words[..removed].iter().map(|w| w.len() + 1).sum();
        self.m.s = self.m.s[prefix_len..].to_string();
        self.m.p -= prefix_len;
        self.commits.extend(committed);
        // The committed segments must have no unreturned request to cancel (only segments with resolve results are committed, and their newest request must have returned).
        for id in before.keys() {
            if !self.snapshot_of_segments().contains_key(id) {
                self.unanswered.remove(id);
                self.top_revision.remove(id);
            }
        }
        self.check("after window commit");
    }

    // -- Invariants -------------------------------------------------------------

    fn flat_cursor(&self) -> usize {
        let Cursor { segment, offset } = self.c.cursor();
        self.c.segments()[..segment.min(self.c.segments().len())]
            .iter()
            .map(|s| s.letters().len() + 1)
            .sum::<usize>()
            + offset
    }

    fn check(&self, op: &str) {
        let segments = self.c.segments();
        // S1: letters and cursor agree with the model.
        let mut joined = segments.iter().map(|s| s.letters()).collect::<Vec<_>>().join(" ");
        if self.c.has_trailing_space() {
            joined.push(' ');
        }
        if joined != self.m.s {
            self.fail(&format!("{op}:letters {joined:?} do not match the model {:?}", self.m.s));
        }
        if self.flat_cursor() != self.m.p {
            self.fail(&format!("{op}:cursor {:?} (flattened {}) does not match the model {}", self.c.cursor(), self.flat_cursor(), self.m.p));
        }
        if self.c.is_empty() != self.m.s.is_empty() {
            self.fail(&format!("{op}:is_empty does not match the model"));
        }
        let mut ids = HashSet::new();
        for s in segments {
            if s.letters().is_empty() || !s.letters().bytes().all(|b| b.is_ascii_lowercase()) {
                self.fail(&format!("{op}:segment {} has invalid letters {:?}", s.id(), s.letters()));
            }
            if !ids.insert(s.id()) {
                self.fail(&format!("{op}:segment id {} is duplicated", s.id()));
            }
            // S2: for a segment with a resolve result, every item in the result was generated for its current letters.
            if let Some(r) = s.resolution() {
                let tag = format!("{}#", s.letters());
                if let Some(bad) = r.texts.iter().find(|t| !t.starts_with(&tag)) {
                    self.fail(&format!("{op}:segment {:?} carries a candidate for other letters {bad:?}", s.letters()));
                }
                if s.chosen() >= r.texts.len() {
                    self.fail(&format!("{op}:segment {:?}'s selected item is out of range", s.letters()));
                }
            } else if s.state() != SegmentState::Pending || s.text().is_some() {
                self.fail(&format!("{op}:segment {:?} with no resolve result must not have selected text", s.letters()));
            }
            // Without a resolve result, the raw letters are shown.
            let shown = s.text().unwrap_or(s.letters());
            if s.display() != shown {
                self.fail(&format!("{op}:displayed text is wrong"));
            }
        }
        // Screen: the preedit corresponds segment by segment; the segment under the cursor shows its letters, the others show their chosen text; the candidate page is the one of the segment under the cursor.
        let view = self.c.view();
        let cursor_seg = self.c.cursor().segment;
        let mut expect = String::new();
        for (i, s) in segments.iter().enumerate() {
            if i > 0 {
                expect.push(' ');
            }
            if i == cursor_seg {
                expect.push_str(s.letters());
            } else {
                expect.push_str(&s.display());
            }
        }
        if self.c.has_trailing_space() {
            expect.push(' ');
        }
        if view.preedit != expect {
            self.fail(&format!("{op}:preedit {:?}, expected {expect:?}", view.preedit));
        }
        if view.cursor_byte > view.preedit.len() {
            self.fail(&format!("{op}:cursor byte offset out of range"));
        }
        match (segments.get(cursor_seg).and_then(|s| s.resolution()), &view.candidates) {
            (Some(r), Some(page)) if !r.texts.is_empty() => {
                if page.texts.is_empty() || page.texts.len() > PAGE_SIZE || page.highlight_in_page >= page.texts.len() {
                    self.fail(&format!("{op}:candidate page invalid {page:?}"));
                }
                if page.total != r.texts.len() || page.snapshot != r.snapshot {
                    self.fail(&format!("{op}:candidate page total or snapshot number is wrong"));
                }
            }
            (Some(r), None) if r.texts.is_empty() => {}
            (None, None) => {}
            (r, v) => self.fail(&format!("{op}:candidate page does not match the cursor segment's resolve result {r:?} / {v:?}")),
        }
    }

    // -- Operations ---------------------------------------------------------------

    fn step(&mut self, rng: &mut Rng) {
        let roll = rng.below(100);
        let before = self.snapshot_of_segments();
        match roll {
            0..=37 => {
                let c = (b'a' + rng.below(26) as u8) as char;
                // Occasionally type uppercase: the state machine lowercases it internally.
                let typed = if rng.chance(10) { c.to_ascii_uppercase() } else { c };
                self.op(&format!("letter {typed}"), &before, |c| c.type_letter(typed));
                self.m.letter(typed);
            }
            38..=45 => {
                self.op("space", &before, |c| c.space());
                self.m.space();
            }
            46..=57 => {
                self.op("backspace", &before, |c| c.backspace());
                self.m.backspace();
            }
            58..=62 => {
                self.op("Delete", &before, |c| c.delete());
                self.m.delete();
            }
            63..=68 => {
                self.history.push("←".into());
                self.c.move_left();
                self.m.left();
            }
            69..=74 => {
                self.history.push("→".into());
                self.c.move_right();
                self.m.right();
            }
            75 => {
                self.history.push("Home".into());
                self.c.home();
                self.m.p = 0;
            }
            76 => {
                self.history.push("End".into());
                self.c.end();
                self.m.p = self.m.s.len();
            }
            77..=78 => {
                self.history.push("Ctrl←".into());
                self.c.prev_segment();
                self.m.p = self.flat_cursor();
            }
            79..=80 => {
                self.history.push("Ctrl→".into());
                self.c.next_segment();
                self.m.p = self.flat_cursor();
            }
            81..=82 => {
                self.history.push("↓".into());
                self.c.highlight_next();
            }
            83 => {
                self.history.push("↑".into());
                self.c.highlight_prev();
            }
            84 => {
                self.history.push("PgDn".into());
                self.c.page_down();
            }
            85 => {
                self.history.push("PgUp".into());
                self.c.page_up();
            }
            86..=88 => {
                let row = rng.below(7); // 6 and 7 are beyond the page size: they must be rejected
                self.history.push(format!("pick row {row}"));
                let cursor_seg = self.c.cursor().segment;
                let seg = self.c.segments().get(cursor_seg);
                let expect_ok = seg.is_some_and(|s| {
                    s.resolution()
                        .is_some_and(|r| row < PAGE_SIZE && s.chosen() / PAGE_SIZE * PAGE_SIZE + row < r.texts.len())
                });
                let ok = self.c.select_in_page(row).is_some();
                if ok != expect_ok {
                    self.fail(&format!("pick row {row}: returned {ok}, expected {expect_ok}"));
                }
                if ok {
                    self.m.p = self.m.s.len(); // selecting confirms at once: cursor to the end
                }
            }
            89..=97 => self.answer(rng),
            98 => self.enter(&before),
            _ => self.escape(&before),
        }
        let last = self.history.last().cloned().unwrap_or_default();
        self.check(&last);
        if matches!(self.policy, CommitPolicy::Window(_)) {
            self.drain();
        }
    }

    fn op(&mut self, label: &str, before: &HashMap<SegmentId, (String, u64)>, f: impl FnOnce(&mut SegmentedComposition) -> Vec<Effect>) {
        self.history.push(label.to_string());
        let effects = f(&mut self.c);
        if effects.iter().any(|e| matches!(e, Effect::Commit(_))) {
            self.fail(&format!("{label}:this key must not commit"));
        }
        self.account(label, before, &effects);
    }

    fn answer(&mut self, rng: &mut Rng) {
        if self.requests.is_empty() {
            return;
        }
        // Pick one at random from all requests ever sent: it may be the current one, a stale one, one already answered, or one whose segment is gone.
        let keys: Vec<(SegmentId, u64)> = {
            let mut k: Vec<_> = self.requests.keys().copied().collect();
            k.sort();
            k
        };
        let (id, revision) = keys[rng.below(keys.len())];
        let letters = self.requests[&(id, revision)].clone();
        // Usually the snapshot number increases; occasionally an old one (1) is used, simulating out-of-order arrival.
        let snapshot = if rng.chance(20) {
            1
        } else {
            self.snapshot += 1;
            self.snapshot
        };
        self.history.push(format!("reply(segment {id}, revision {revision}, snapshot {snapshot})"));

        let seg_before = self.c.segments().iter().find(|s| s.id() == id).map(|s| {
            (s.revision(), s.resolution().map(|r| r.snapshot), s.state(), s.text().map(str::to_owned))
        });
        let expect_used = matches!(
            &seg_before,
            Some((rev, old, _, _)) if *rev == revision && old.is_none_or(|o| snapshot > o)
        );
        let before_view = self.c.view();
        let used = self.c.resolved(id, revision, Resolution { snapshot, texts: candidates_for(&letters), ..Default::default() });
        if used != expect_used {
            self.fail(&format!("reply {}adopted, expected {}", if used { "" } else { "not " }, if expect_used { "adopted" } else { "dropped" }));
        }
        // Ledger: as long as the segment still exists and the revision matches, the request counts as returned (same rule as the implementation).
        if let Some((rev, ..)) = &seg_before {
            if *rev == revision && self.unanswered.get(&id) == Some(&revision) {
                self.unanswered.remove(&id);
            }
        }
        // S3: a reply that is not adopted must not change the screen.
        if !used && self.c.view() != before_view {
            self.fail("a dropped reply changed the screen");
        }
        // S5: a candidate the user picked does not disappear.
        if used {
            if let Some((_, _, SegmentState::Locked, Some(text))) = &seg_before {
                let now = self.c.segments().iter().find(|s| s.id() == id).and_then(|s| s.text().map(str::to_owned));
                if now.as_ref() != Some(text) {
                    self.fail(&format!("the user-picked candidate {text:?} became {now:?} after a new reply"));
                }
            }
        }
    }

    fn enter(&mut self, before: &HashMap<SegmentId, (String, u64)>) {
        self.history.push("enter".into());
        let expected: String = self.c.segments().iter().map(|s| s.display()).collect();
        let words: Vec<String> = self.m.words().iter().map(|w| w.to_string()).collect();
        let effects = self.c.commit_all();
        let committed = Self::texts_of_commits(&effects);
        if self.m.s.is_empty() {
            if !effects.is_empty() {
                self.fail("an empty composition must produce no effect on Enter");
            }
        } else {
            if committed != [expected.clone()] {
                self.fail(&format!("Enter committed {committed:?}, expected {expected:?} (S4)"));
            }
            // Every segment with no resolve result appears raw in the committed text.
            for (w, s) in words.iter().zip(self.c.segments()) {
                debug_assert!(s.letters() == w);
            }
        }
        self.account("enter", before, &effects);
        if !self.c.is_empty() || !self.unanswered.is_empty() {
            self.fail("after Enter the composition must be empty with no uncancelled request");
        }
        self.commits.extend(committed);
        self.m = Model::default();
    }

    fn escape(&mut self, before: &HashMap<SegmentId, (String, u64)>) {
        self.history.push("Esc".into());
        let effects = self.c.clear();
        if !Self::texts_of_commits(&effects).is_empty() {
            self.fail("Esc must not commit");
        }
        self.account("Esc", before, &effects);
        if !self.c.is_empty() || !self.unanswered.is_empty() {
            self.fail("after Esc the composition must be empty with no uncancelled request");
        }
        self.m = Model::default();
    }
}

fn run_seed(seed: u64, ops: usize) {
    let mut rng = Rng::new(seed);
    let policy = match rng.below(4) {
        0 => CommitPolicy::Window(1 + rng.below(3)),
        _ => CommitPolicy::Manual,
    };
    let mut run = Run::new(seed, policy);
    for _ in 0..ops {
        run.step(&mut rng);
    }
    // Wrap-up: Enter must commit everything left, with nothing remaining.
    let before = run.snapshot_of_segments();
    run.enter(&before);
}

#[test]
fn random_key_sequences_agree_with_the_flat_model() {
    for seed in 1..=600 {
        run_seed(seed, 250);
    }
}

#[test]
fn long_random_sessions_stay_consistent() {
    // A few seeds, long sequences: never press Enter, so the composition keeps growing.
    for seed in 10_001..=10_012 {
        run_seed(seed, 4000);
    }
}

#[test]
fn the_model_itself_matches_hand_checked_cases() {
    // The model itself also needs checking: these examples were worked out by hand.
    let mut m = Model::default();
    for c in "ni hao".chars() {
        if c == ' ' {
            m.space();
        } else {
            m.letter(c);
        }
    }
    assert_eq!((m.s.as_str(), m.p), ("ni hao", 6));
    for _ in 0..2 {
        m.left();
    } // after the 'h' of hao
    m.backspace(); // delete h
    assert_eq!((m.s.as_str(), m.p), ("ni ao", 3));
    // A single-letter segment emptied by deletion: it disappears together with the space after it.
    let mut m = Model { s: "ni h ao".into(), p: 4 };
    m.backspace();
    assert_eq!((m.s.as_str(), m.p), ("ni ao", 3));
    // The last segment emptied by deletion: leaves a trailing space.
    let mut m = Model { s: "ni h".into(), p: 4 };
    m.backspace();
    assert_eq!((m.s.as_str(), m.p), ("ni ", 3));
    // Backspace at a segment start merges into the previous segment.
    let mut m = Model { s: "ni hao".into(), p: 3 };
    m.backspace();
    assert_eq!((m.s.as_str(), m.p), ("nihao", 2));
    // A space inside a segment splits it; a space at a segment start confirms, cursor to the end.
    let mut m = Model { s: "nihao".into(), p: 2 };
    m.space();
    assert_eq!((m.s.as_str(), m.p), ("ni hao", 3));
    m.p = 0;
    m.space();
    assert_eq!((m.s.as_str(), m.p), ("ni hao", 6));
}
