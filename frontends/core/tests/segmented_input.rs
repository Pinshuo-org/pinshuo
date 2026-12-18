//! Keyboard path of segmented streaming input (decision 0021): wired onto the test adapter layer, with a fake parser that only records requests,
//! and the test decides the order of replies itself, to simulate late and out-of-order arrivals.

mod common;

use std::cell::RefCell;
use std::rc::Rc;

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
        self.requests
            .borrow_mut()
            .push((id, revision, letters.to_string()));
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
        Self {
            host,
            resolver,
            input,
            answered: RefCell::new(0),
            snapshot: RefCell::new(0),
        }
    }

    fn press(&self, name: &str) -> bool {
        self.input.key(keysym(name), false)
    }

    fn type_text(&self, text: &str) {
        for c in text.chars() {
            let name = if c == ' ' {
                "space".to_string()
            } else {
                c.to_string()
            };
            assert!(self.press(&name), "key {name} should be consumed");
        }
    }

    /// Replies to all requests not yet replied to (in arrival order).
    fn answer_pending(&self) {
        let todo: Vec<_> = {
            let all = self.resolver.requests.borrow();
            all[*self.answered.borrow()..].to_vec()
        };
        *self.answered.borrow_mut() += todo.len();
        for (id, revision, letters) in todo {
            *self.snapshot.borrow_mut() += 1;
            self.input.resolved(
                id,
                revision,
                Resolution {
                    snapshot: *self.snapshot.borrow(),
                    texts: candidates(&letters),
                    ..Default::default()
                },
            );
        }
    }

    fn preedit(&self) -> String {
        self.host.last_view().map(|v| v.preedit).unwrap_or_default()
    }

    fn page(&self) -> Vec<String> {
        self.host
            .last_view()
            .map(|v| v.page.texts)
            .unwrap_or_default()
    }
}

#[test]
fn typing_does_not_wait_for_answers_and_shows_letters_at_once() {
    let rig = Rig::new();
    rig.type_text("ni hao");
    assert_eq!(rig.preedit(), "ni hao", "letters are shown immediately even with no reply");
    assert!(rig.host.commits.borrow().is_empty(), "a space does not commit");
    assert_eq!(
        rig.resolver.requests.borrow().len(),
        5,
        "one resolve request per letter"
    );
    assert!(rig.page().is_empty(), "no candidates yet");

    rig.answer_pending();
    assert_eq!(
        rig.preedit(),
        "你 hao",
        "resolved segments show the chosen text, the segment under the cursor shows pinyin"
    );
    assert_eq!(rig.page(), vec!["好", "号", "浩"]);
    assert!(rig.host.commits.borrow().is_empty());
}

#[test]
fn going_back_to_an_earlier_segment_and_choosing_without_backspacing() {
    let rig = Rig::new();
    rig.type_text("ni hao");
    rig.answer_pending();
    let requests_before = rig.resolver.requests.borrow().len();

    // Ctrl+←: back to the first segment; the candidate page becomes its page.
    assert!(rig.input.key(keysym("Left"), true));
    assert_eq!(rig.preedit(), "ni 好");
    assert_eq!(rig.page(), vec!["你", "尼", "泥"]);

    // Digit key 2 selects "尼". Selection confirms at once; the cursor jumps to the end.
    assert!(rig.press("2"));
    assert_eq!(rig.preedit(), "尼 hao");
    assert_eq!(
        rig.resolver.requests.borrow().len(),
        requests_before,
        "selecting does not re-resolve any segment"
    );

    // Enter commits the whole composition.
    assert!(rig.press("Return"));
    assert_eq!(*rig.host.commits.borrow(), vec!["尼好".to_string()]);
    assert!(!rig.input.composing());
    assert!(!rig.host.last_view().expect("rendered").composing);
}

#[test]
fn editing_inside_one_segment_resolves_only_that_segment() {
    let rig = Rig::new();
    rig.type_text("ni hao ma");
    rig.answer_pending();
    let before = rig.resolver.requests.borrow().len();

    // Back to the first segment, insert a letter before the i in "ni": only this segment is re-resolved.
    assert!(rig.input.key(keysym("Left"), true));
    assert!(rig.input.key(keysym("Left"), true));
    assert!(rig.press("Left"));
    assert!(rig.press("x"));
    let requests = rig.resolver.requests.borrow();
    assert_eq!(requests.len(), before + 1);
    assert_eq!(requests.last().expect("a request exists").2, "nxi");
    drop(requests);
    assert_eq!(rig.preedit(), "nxi 好 吗", "results of the other segments are kept");
}

#[test]
fn space_in_the_middle_of_a_segment_splits_it() {
    let rig = Rig::new();
    rig.type_text("nihao");
    rig.answer_pending();
    assert_eq!(rig.preedit(), "nihao");
    assert!(rig.press("Home"));
    assert!(rig.press("Right"));
    assert!(rig.press("Right"));
    assert!(rig.press("space"));
    assert_eq!(rig.preedit(), "ni hao", "split into two segments");
    let letters: Vec<String> = rig
        .resolver
        .requests
        .borrow()
        .iter()
        .rev()
        .take(2)
        .map(|r| r.2.clone())
        .collect();
    assert_eq!(
        letters,
        vec!["hao".to_string(), "ni".to_string()],
        "both segments are re-resolved"
    );
}

#[test]
fn backspace_at_a_segment_start_removes_the_space() {
    let rig = Rig::new();
    rig.type_text("ni hao");
    for _ in 0..3 {
        assert!(rig.press("Left"));
    }
    assert!(rig.press("BackSpace"));
    assert_eq!(rig.preedit(), "nihao");
}

#[test]
fn late_and_stale_answers_are_dropped() {
    let rig = Rig::new();
    rig.type_text("ni");
    let stale = rig.resolver.requests.borrow()[0].clone(); // the request for "n"
    rig.answer_pending();
    // Another late reply arrives, with an expired revision number.
    rig.input.resolved(
        stale.0,
        stale.1,
        Resolution {
            snapshot: 99,
            texts: vec!["错".into()],
            ..Default::default()
        },
    );
    assert_eq!(rig.page(), vec!["你", "尼", "泥"]);
}

#[test]
fn punctuation_commits_everything_and_goes_to_the_application() {
    let rig = Rig::new();
    rig.type_text("ni hao");
    rig.answer_pending();
    assert!(!rig.press("comma"), "punctuation is passed back to the application");
    assert_eq!(
        *rig.host.commits.borrow(),
        vec!["你好".to_string()],
        "the whole composition commits before the punctuation"
    );
    assert!(!rig.input.composing());
}

#[test]
fn escape_drops_the_composition_and_cancels_unanswered_requests() {
    let rig = Rig::new();
    rig.type_text("ni hao");
    assert!(rig.press("Escape"));
    assert!(!rig.input.composing());
    assert!(rig.host.commits.borrow().is_empty());
    assert_eq!(
        rig.resolver.cancelled.borrow().len(),
        2,
        "each of the two segments cancels one request that did not return"
    );
    assert!(!rig.host.last_view().expect("rendered").composing);
}

#[test]
fn keys_outside_a_composition_are_not_consumed_except_letters() {
    let rig = Rig::new();
    for name in [
        "space",
        "Return",
        "BackSpace",
        "Left",
        "1",
        "comma",
        "Escape",
    ] {
        assert!(!rig.press(name), "{name}");
    }
    assert!(
        !rig.input.key(keysym("Left"), true),
        "Ctrl+← with no composition is also passed back to the application"
    );
    assert!(rig.host.renders.borrow().is_empty());
    assert!(rig.press("a"));
}

#[test]
fn digits_without_a_candidate_are_swallowed_and_other_digits_do_nothing() {
    let rig = Rig::new();
    rig.type_text("ni");
    assert!(rig.press("3"), "no candidates yet: the digit is swallowed");
    assert!(rig.press("0"));
    assert!(rig.press("7"));
    assert_eq!(rig.preedit(), "ni");
    rig.answer_pending();
    assert!(rig.press("5"), "item 5 does not exist: swallowed, composition unchanged");
    assert_eq!(rig.preedit(), "ni");
    assert!(rig.host.commits.borrow().is_empty());
}

#[test]
fn control_with_other_keys_is_left_to_the_application() {
    let rig = Rig::new();
    rig.type_text("ni");
    assert!(!rig.input.key(keysym("a"), true), "Ctrl+A");
    assert!(!rig.input.key(keysym("Home"), true));
    assert_eq!(rig.preedit(), "ni");
}

#[test]
fn window_policy_commits_the_front_segments_as_answers_arrive() {
    let rig = Rig::new();
    rig.input.set_commit_policy(CommitPolicy::Window(1));
    rig.type_text("ni hao ma ");
    assert!(
        rig.host.commits.borrow().is_empty(),
        "no resolve result, nothing is committed"
    );
    rig.answer_pending();
    // The replies arrive one by one, and each one commits as it arrives: together they read "你好" in order.
    assert_eq!(
        rig.host.commits.borrow().concat(),
        "你好",
        "only the last segment remains; the earlier resolved ones are committed in order"
    );
    assert_eq!(rig.preedit(), "吗 ");
}

#[test]
fn window_policy_never_commits_under_the_cursor() {
    let rig = Rig::new();
    rig.input.set_commit_policy(CommitPolicy::Window(1));
    rig.type_text("ni hao ma ");
    assert!(rig.press("Home"));
    rig.answer_pending();
    assert!(
        rig.host.commits.borrow().is_empty(),
        "cursor in the first segment: nothing is committed"
    );
    assert!(rig.press("End"));
    assert!(rig.press("Down"), "highlight movement is consumed");
}

#[test]
fn reset_by_application_cancels_everything() {
    let rig = Rig::new();
    rig.type_text("ni");
    rig.input.reset();
    assert!(!rig.input.composing());
    assert_eq!(rig.resolver.cancelled.borrow().len(), 1);
    assert!(rig.host.commits.borrow().is_empty(), "reset does not commit");
}

#[test]
fn mouse_picks_a_segment_and_a_row() {
    let rig = Rig::new();
    rig.type_text("ni hao ma");
    rig.answer_pending();
    rig.input.pick_segment(0);
    assert_eq!(rig.page(), vec!["你", "尼", "泥"]);
    rig.input.pick_row(2);
    assert_eq!(rig.preedit(), "泥 好 ma");
    // Pick a segment or row that does not exist: nothing changes.
    rig.input.pick_segment(9);
    rig.input.pick_row(4);
    assert_eq!(rig.preedit(), "泥 好 ma");
}
