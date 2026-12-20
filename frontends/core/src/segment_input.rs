//! Keyboard path and screen for segmented streaming input (decision 0021 / ADR 0021): connects [`SegmentedComposition`](crate::segments::SegmentedComposition)
//! to the adapter layer (`PinyinHost`). Prototype: does not connect to the Gateway; resolve requests are handed to [`SegmentResolver`], and results come back later through
//! [`SegmentedInput::resolved`]. The real resolver (asking the Gateway for a segment's candidates) is to be written after the protocol changes.
//!
//! It exists in parallel with the current `PinyinController` and does not affect it: the current synchronous round-trip path is not changed at all.
//!
//! Keys (during a composition):
//!
//! | Key | Action |
//! | --- | --- |
//! | Letters | Inserted at the cursor, echoed locally, and resolve this segment |
//! | Space | See [`SegmentedComposition::space`](crate::segments::SegmentedComposition::space): closes, splits or confirms; **does not commit**. When automatic block splitting (panel input) is on, it becomes "confirm all": like Enter, the whole text is committed; if segments are still waiting for results, it waits for all of them before committing |
//! | 1 to 5 | Picks the nth item on the current page of the segment under the cursor, confirms it and jumps to the end; swallowed if there is no nth item |
//! | Enter | Commits the whole composition. When automatic block splitting (panel input) is on, the typed raw letters are committed as they are, as English, instead |
//! | Esc | Discards the whole composition |
//! | Backspace, Delete | Deletes letters; backspace at the start of a segment merges it into the previous one |
//! | ← → | Moves letter by letter, crossing segment boundaries |
//! | Ctrl+← Ctrl+→ | Jumps by segment (the adapter must pass direction keys with Ctrl here; see [`SegmentedInput::key`]) |
//! | Home, End | To the start and end |
//! | ↑ ↓, PageUp PageDown | Candidate highlight and paging for the segment under the cursor |
//! | Punctuation and symbols | Commits the whole composition first, then passes this key back to the application (returns `false`); the controller then converts it per the full/half-width and Chinese/English punctuation settings (`pinyin.rs`) |
//!
//! Threading: everything is called on the framework's main thread, the same as `PinyinController`.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::keys::KeyScheme;
use crate::pinyin::PinyinHost;
use crate::segments::{
    CommitPolicy, Effect, Resolution, SegmentId, SegmentReport, SegmentState, SegmentedComposition, SegmentedView,
    PAGE_SIZE,
};
use crate::types::{CandidatePageView, PinyinView, SegmentChip};

// X11 keysym (same values as fcitx5's FcitxKey_* and IBus's IBUS_KEY_*).
const KEY_BACKSPACE: u32 = 0xff08;
const KEY_RETURN: u32 = 0xff0d;
const KEY_ESCAPE: u32 = 0xff1b;
const KEY_HOME: u32 = 0xff50;
const KEY_LEFT: u32 = 0xff51;
const KEY_UP: u32 = 0xff52;
const KEY_RIGHT: u32 = 0xff53;
const KEY_DOWN: u32 = 0xff54;
const KEY_PAGE_UP: u32 = 0xff55;
const KEY_PAGE_DOWN: u32 = 0xff56;
const KEY_END: u32 = 0xff57;
const KEY_KP_ENTER: u32 = 0xff8d;
const KEY_DELETE: u32 = 0xffff;
const KEY_SPACE: u32 = 0x20;

/// Resolves one segment of letters (asks the Gateway for candidates). The implementation must not block key presses (decision 0021, item 1); the result comes back later
/// through [`SegmentedInput::resolved`] on the main thread.
pub trait SegmentResolver {
    /// `supersedes`: the revision number of an old request for this segment that has not come back yet; the implementation may cancel it.
    fn resolve(&self, id: SegmentId, revision: u64, letters: &str, supersedes: Option<u64>);
    /// The segment is gone; its request that has not come back does not need to be waited for.
    fn cancel(&self, id: SegmentId, revision: u64);
    /// The segments committed just now, picked or left at the default (decision 0054). Fire and forget: it must not block, and a failure changes nothing. The default does nothing.
    fn report(&self, _segments: Vec<SegmentReport>) {}
}

pub struct SegmentedInput {
    host: Rc<dyn PinyinHost>,
    resolver: Rc<dyn SegmentResolver>,
    composition: RefCell<SegmentedComposition>,
    policy: Cell<CommitPolicy>,
    /// The candidate page last drawn: while the segment under the cursor waits for a new result, this page keeps being drawn (see `hold_page`).
    held_page: RefCell<Option<CandidatePageView>>,
    /// Space was pressed in panel input, but segments are still waiting for resolve results: once the last one arrives, the whole text is committed (see `space_commits_all`).
    /// Typing, editing, moving, Esc and reset all cancel it.
    commit_when_ready: Cell<bool>,
}

impl SegmentedInput {
    pub fn new(host: Rc<dyn PinyinHost>, resolver: Rc<dyn SegmentResolver>) -> Self {
        Self::with_keys(host, resolver, KeyScheme::Full)
    }

    /// Panel input whose letters are typed with `keys` (ADR 0063). [`KeyScheme::Full`] is [`new`](Self::new).
    pub fn with_keys(
        host: Rc<dyn PinyinHost>,
        resolver: Rc<dyn SegmentResolver>,
        keys: KeyScheme,
    ) -> Self {
        Self {
            host,
            resolver,
            composition: RefCell::new(SegmentedComposition::with_keys(keys)),
            policy: Cell::new(CommitPolicy::Manual),
            held_page: RefCell::new(None),
            commit_when_ready: Cell::new(false),
        }
    }

    pub fn set_commit_policy(&self, policy: CommitPolicy) {
        self.policy.set(policy);
    }

    /// Automatic block splitting (decision 0046 / ADR 0046): resolved segments are split into per-character blocks, and clicking one character isolates it for editing. Off by default; switching during a composition redraws at once.
    pub fn set_auto_chunk(&self, on: bool) {
        self.composition.borrow_mut().set_auto_chunk(on);
        if self.composing() {
            self.render();
        }
    }

    pub fn composing(&self) -> bool {
        !self.composition.borrow().is_empty()
    }

    /// A copy of the current screen.
    pub fn view(&self) -> SegmentedView {
        self.composition.borrow().view()
    }

    /// A key pressed. When `ctrl` is true, only Ctrl+←, Ctrl+→ (jump by segment) are recognized; other keys with Ctrl are not handled and are passed back to the application.
    /// Shift, Alt and Super are filtered by the adapter first (same as `PinyinController::key`). Returns whether it was consumed; if false, the key is passed back to the application.
    pub fn key(&self, keysym: u32, ctrl: bool) -> bool {
        let composing = self.composing();
        if self.commit_when_ready.get() && !(keysym == KEY_SPACE && !ctrl) {
            self.commit_when_ready.set(false); // something else happened while waiting: the space "confirm all" is cancelled
        }
        if ctrl {
            if !composing || !matches!(keysym, KEY_LEFT | KEY_RIGHT) {
                return false;
            }
            let changed = {
                let mut c = self.composition.borrow_mut();
                if keysym == KEY_LEFT {
                    c.prev_segment()
                } else {
                    c.next_segment()
                }
            };
            if changed {
                self.finish(Vec::new());
            }
            return true;
        }

        let letter = match keysym {
            0x41..=0x5a | 0x61..=0x7a => char::from_u32(keysym),
            _ => None,
        };
        if let Some(c) = letter {
            let effects = self.composition.borrow_mut().type_letter(c);
            self.finish(effects);
            return true;
        }
        if !composing {
            return false; // without a composition, only letters start one
        }

        // Cursor movement, highlighting, paging and selection produce nothing to execute; only a redraw is needed.
        let effects = {
            let mut c = self.composition.borrow_mut();
            match keysym {
                KEY_SPACE if c.auto_chunk() => {
                    // Panel input: space = confirm all and commit. If segments are still waiting for results, note it first and commit once they have all arrived.
                    if c.segments().iter().any(|s| s.state() == SegmentState::Pending) {
                        self.commit_when_ready.set(true);
                        Vec::new()
                    } else {
                        c.commit_all()
                    }
                }
                KEY_SPACE => c.space(),
                KEY_BACKSPACE => c.backspace(),
                KEY_DELETE => c.delete(),
                // Panel input: Enter = commit the typed letters as English as they are (space is what confirms Chinese characters); otherwise Enter commits what is currently displayed.
                KEY_RETURN | KEY_KP_ENTER if c.auto_chunk() => c.commit_raw(),
                KEY_RETURN | KEY_KP_ENTER => c.commit_all(),
                KEY_ESCAPE => c.clear(),
                KEY_LEFT => {
                    c.move_left();
                    Vec::new()
                }
                KEY_RIGHT => {
                    c.move_right();
                    Vec::new()
                }
                KEY_HOME => {
                    c.home();
                    Vec::new()
                }
                KEY_END => {
                    c.end();
                    Vec::new()
                }
                KEY_UP => {
                    c.highlight_prev();
                    Vec::new()
                }
                KEY_DOWN => {
                    c.highlight_next();
                    Vec::new()
                }
                KEY_PAGE_UP => {
                    c.page_up();
                    Vec::new()
                }
                KEY_PAGE_DOWN => {
                    c.page_down();
                    Vec::new()
                }
                0x31..=0x35 => {
                    // If there is no nth item it is swallowed; when the selected candidate consumes only a prefix, the remaining letters become a new segment to be resolved (decision 0047).
                    // In panel input, when the selected candidate consumes all the pinyin, it is committed directly without needing a space.
                    match c.select_in_page((keysym - 0x31) as usize) {
                        Some(mut effects) => {
                            effects.extend(c.commit_if_complete());
                            effects
                        }
                        None => Vec::new(),
                    }
                }
                0x30 | 0x36..=0x39 => Vec::new(), // 0 and 6 to 9 are not selection keys: swallowed, the composition is unchanged (consistent with the existing path)
                _ if is_punctuation(keysym) => {
                    // Punctuation: commits the whole composition first, then passes this key back to the application.
                    let effects = c.commit_all();
                    drop(c);
                    self.finish(effects);
                    return false;
                }
                _ => return false, // Tab and unhandled keys: passed back to the application, the composition unchanged
            }
        };
        self.finish(effects);
        true
    }

    /// Mouse click on row `row` of the candidate window (index within the page), same as pressing the digit key.
    pub fn pick_row(&self, row: usize) {
        let picked = {
            let mut c = self.composition.borrow_mut();
            c.select_in_page(row).map(|mut effects| {
                effects.extend(c.commit_if_complete());
                effects
            })
        };
        if let Some(effects) = picked {
            self.commit_when_ready.set(false);
            self.finish(effects);
        }
    }

    /// Mouse click on cell `index` of the segment bar (or keyboard jump to it by segment): focuses it, and the cursor lands at the end of the segment.
    /// With automatic block splitting on, a cell may be one character within a segment: clicking it isolates that character (see [`SegmentedComposition::isolate`]).
    pub fn pick_segment(&self, index: usize) {
        self.commit_when_ready.set(false);
        let (changed, effects) = self.composition.borrow_mut().pick_chip(index);
        if changed {
            self.finish(effects);
        }
    }

    /// A segment's resolve result has arrived (late or out-of-order arrivals are fine; see [`SegmentedComposition::resolved`]).
    pub fn resolved(&self, id: SegmentId, revision: u64, resolution: Resolution) {
        let used = self
            .composition
            .borrow_mut()
            .resolved(id, revision, resolution);
        if !used {
            return;
        }
        if self.commit_when_ready.get() && !self.any_pending() {
            self.commit_when_ready.set(false);
            let effects = self.composition.borrow_mut().commit_all();
            self.finish(effects);
        } else {
            self.finish(Vec::new());
        }
    }

    fn any_pending(&self) -> bool {
        self.composition
            .borrow()
            .segments()
            .iter()
            .any(|s| s.state() == SegmentState::Pending)
    }

    /// The application reset the input field, lost focus, or switched the input method: discards the composition and cancels requests that have not come back.
    pub fn reset(&self) {
        self.commit_when_ready.set(false);
        let effects = self.composition.borrow_mut().clear();
        self.finish(effects);
    }

    /// Does what the state machine requires, commits according to the window policy, then redraws.
    fn finish(&self, effects: Vec<Effect>) {
        self.run(effects);
        let drained = self
            .composition
            .borrow_mut()
            .drain_committable(self.policy.get());
        self.run(drained);
        let picked = self.composition.borrow_mut().take_reports();
        if !picked.is_empty() {
            self.resolver.report(picked);
        }
        self.render();
    }

    fn run(&self, effects: Vec<Effect>) {
        for effect in effects {
            match effect {
                Effect::Resolve {
                    id,
                    revision,
                    letters,
                    supersedes,
                } => self.resolver.resolve(id, revision, &letters, supersedes),
                Effect::Cancel { id, revision } => self.resolver.cancel(id, revision),
                Effect::Commit(text) => self.host.commit(&text),
            }
        }
    }

    fn render(&self) {
        let view = self.composition.borrow().view();
        let mut pinyin = to_pinyin_view(&view);
        hold_page(&mut self.held_page.borrow_mut(), &view, &mut pinyin);
        self.host.render(&pinyin);
    }
}

/// Printable ASCII symbols (including `!`, `?`, `(`, which need Shift): pressing one during a composition commits the whole composition first.
fn is_punctuation(keysym: u32) -> bool {
    pinshuo_symbols::is_symbol_keysym(keysym)
}

/// While the segment under the cursor has just been edited and the new result has not come back yet, it has no candidates and the candidate page is empty: the system candidate window and the card would shrink to one line, and grow back once the result arrives,
/// so every key press makes them jump up and down (in panel input, the card sits at the system candidate window's position, and KWin flips the candidate window up and down at the caret; the card follows it).
/// So during this time the last candidate page drawn keeps being drawn. While the segment is waiting for a result, digit keys, paging and mouse clicks on candidates do nothing (`focused_resolved`);
/// the old page is drawn only to keep the layout still, and the card dims it. A segment that has already resolved but truly has no candidates is drawn as empty, honestly.
fn hold_page(held: &mut Option<CandidatePageView>, view: &SegmentedView, pinyin: &mut PinyinView) {
    if !pinyin.composing {
        *held = None;
        return;
    }
    if !pinyin.page.texts.is_empty() {
        *held = Some(pinyin.page.clone());
        return;
    }
    let waiting = view.segments.iter().any(|s| s.focused && s.state == SegmentState::Pending);
    if waiting {
        if let Some(page) = held.as_ref() {
            pinyin.page = page.clone();
        }
    } else {
        *held = None;
    }
}

/// Segmented screen → the existing `PinyinView`: the adapter and candidate card can draw it without changes (in the preedit, the segment under the cursor shows its pinyin,
/// and the other segments show their selected text; the candidate page is the one of the segment under the cursor). The source information of multi-pinyin-backend setups (`sources`, `lanes`) is not carried by this layer.
pub fn to_pinyin_view(view: &SegmentedView) -> PinyinView {
    if view.segments.is_empty() {
        return PinyinView::default();
    }
    let page = view
        .candidates
        .as_ref()
        .map(|c| CandidatePageView {
            snapshot: c.snapshot,
            page_index: c.page_index as u32,
            page_count: c.page_count as u32,
            page_size: PAGE_SIZE as u32,
            total: c.total as u32,
            texts: c.texts.clone(),
            highlight_in_page: c.highlight_in_page as u32,
            ..CandidatePageView::default()
        })
        .unwrap_or_default();
    PinyinView {
        composing: true,
        preedit: view.preedit.clone(),
        cursor: view.cursor_byte as u32,
        page,
        system_ui: true,
        segments: view
            .chips
            .iter()
            .map(|c| SegmentChip {
                text: c.text.clone(),
                resolved: c.resolved,
                focused: c.focused,
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::segments::SegmentView;

    fn view(focused_state: SegmentState) -> SegmentedView {
        SegmentedView {
            segments: vec![SegmentView {
                id: 1,
                letters: "ni".into(),
                text: "ni".into(),
                state: focused_state,
                focused: true,
            }],
            chips: vec![],
            cursor: Default::default(),
            preedit: String::new(),
            cursor_byte: 0,
            candidates: None,
        }
    }

    fn empty_view() -> SegmentedView {
        SegmentedView { segments: vec![], chips: vec![], cursor: Default::default(), preedit: String::new(), cursor_byte: 0, candidates: None }
    }

    fn pinyin(texts: &[&str], snapshot: u64) -> PinyinView {
        PinyinView {
            composing: true,
            page: CandidatePageView {
                snapshot,
                texts: texts.iter().map(|t| t.to_string()).collect(),
                ..CandidatePageView::default()
            },
            ..PinyinView::default()
        }
    }

    #[test]
    fn a_waiting_segment_keeps_drawing_the_last_page() {
        let mut held = None;
        let mut first = pinyin(&["你", "尼"], 1);
        hold_page(&mut held, &view(SegmentState::Stable), &mut first);
        // Typed one more letter: the segment under the cursor is waiting for a result, and its candidate page is empty.
        let mut waiting = pinyin(&[], 2);
        hold_page(&mut held, &view(SegmentState::Pending), &mut waiting);
        assert_eq!(waiting.page.texts, ["你", "尼"], "while waiting for a result, the previous page is drawn so the layout does not shrink");
        assert_eq!(waiting.page.snapshot, 1);
        // The new result arrived: draw it, and remember it.
        let mut fresh = pinyin(&["拟"], 3);
        hold_page(&mut held, &view(SegmentState::Stable), &mut fresh);
        assert_eq!(fresh.page.texts, ["拟"]);
        let mut waiting_again = pinyin(&[], 4);
        hold_page(&mut held, &view(SegmentState::Pending), &mut waiting_again);
        assert_eq!(waiting_again.page.texts, ["拟"]);
    }

    #[test]
    fn a_resolved_segment_without_candidates_is_drawn_empty() {
        let mut held = None;
        let mut first = pinyin(&["你"], 1);
        hold_page(&mut held, &view(SegmentState::Stable), &mut first);
        let mut none = pinyin(&[], 2);
        hold_page(&mut held, &view(SegmentState::Stable), &mut none);
        assert!(none.page.texts.is_empty(), "already resolved but no candidates: drawn as empty, honestly");
        let mut later = pinyin(&[], 3);
        hold_page(&mut held, &view(SegmentState::Pending), &mut later);
        assert!(later.page.texts.is_empty(), "after an empty result, an earlier page is not restored");
    }

    #[test]
    fn nothing_is_held_across_compositions() {
        let mut held = None;
        let mut first = pinyin(&["你"], 1);
        hold_page(&mut held, &view(SegmentState::Stable), &mut first);
        let mut over = PinyinView::default();
        hold_page(&mut held, &empty_view(), &mut over);
        let mut next = pinyin(&[], 2);
        hold_page(&mut held, &view(SegmentState::Pending), &mut next);
        assert!(next.page.texts.is_empty(), "candidates of the previous composition must not carry over to the next one");
    }
}
