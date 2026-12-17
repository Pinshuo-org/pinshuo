//! 分段流式输入的键盘路径(决策 0021):接在测试适配层上,解析器是一个只记录请求的假解析器,
//! 测试自己决定答复的顺序,模拟迟到和乱序。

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
            assert!(self.press(&name), "按键 {name} 应被消费");
        }
    }

    /// 答复还没答复过的所有请求(按到达顺序)。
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
    assert_eq!(rig.preedit(), "ni hao", "没有任何应答也立刻显示字母");
    assert!(rig.host.commits.borrow().is_empty(), "空格不上屏");
    assert_eq!(
        rig.resolver.requests.borrow().len(),
        5,
        "每个字母一次解析请求"
    );
    assert!(rig.page().is_empty(), "还没有候选");

    rig.answer_pending();
    assert_eq!(
        rig.preedit(),
        "你 hao",
        "已解析的段显示选中的文字,光标所在的段显示拼音"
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

    // Ctrl+←:回到第一段,候选页换成它的。
    assert!(rig.input.key(keysym("Left"), true));
    assert_eq!(rig.preedit(), "ni 好");
    assert_eq!(rig.page(), vec!["你", "尼", "泥"]);

    // 数字键 2 选"尼"。选中即确认,光标跳到末尾。
    assert!(rig.press("2"));
    assert_eq!(rig.preedit(), "尼 hao");
    assert_eq!(
        rig.resolver.requests.borrow().len(),
        requests_before,
        "选词不重新解析任何段"
    );

    // 回车整个组合上屏。
    assert!(rig.press("Return"));
    assert_eq!(*rig.host.commits.borrow(), vec!["尼好".to_string()]);
    assert!(!rig.input.composing());
    assert!(!rig.host.last_view().expect("渲染过").composing);
}

#[test]
fn editing_inside_one_segment_resolves_only_that_segment() {
    let rig = Rig::new();
    rig.type_text("ni hao ma");
    rig.answer_pending();
    let before = rig.resolver.requests.borrow().len();

    // 回到第一段,在 "ni" 的 i 前面插入字母:只有这一段重新解析。
    assert!(rig.input.key(keysym("Left"), true));
    assert!(rig.input.key(keysym("Left"), true));
    assert!(rig.press("Left"));
    assert!(rig.press("x"));
    let requests = rig.resolver.requests.borrow();
    assert_eq!(requests.len(), before + 1);
    assert_eq!(requests.last().expect("有请求").2, "nxi");
    drop(requests);
    assert_eq!(rig.preedit(), "nxi 好 吗", "其余段的结果保留");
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
    assert_eq!(rig.preedit(), "ni hao", "拆成两段");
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
        "两段都重新解析"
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
    let stale = rig.resolver.requests.borrow()[0].clone(); // "n" 的请求
    rig.answer_pending();
    // 再来一次迟到的、修订号过期的答复。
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
    assert!(!rig.press("comma"), "标点交还应用");
    assert_eq!(
        *rig.host.commits.borrow(),
        vec!["你好".to_string()],
        "标点之前先上屏整个组合"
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
        "两段各取消一个没回来的请求"
    );
    assert!(!rig.host.last_view().expect("渲染过").composing);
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
        "没有组合时 Ctrl+← 也交还应用"
    );
    assert!(rig.host.renders.borrow().is_empty());
    assert!(rig.press("a"));
}

#[test]
fn digits_without_a_candidate_are_swallowed_and_other_digits_do_nothing() {
    let rig = Rig::new();
    rig.type_text("ni");
    assert!(rig.press("3"), "还没有候选:数字被吞掉");
    assert!(rig.press("0"));
    assert!(rig.press("7"));
    assert_eq!(rig.preedit(), "ni");
    rig.answer_pending();
    assert!(rig.press("5"), "第 5 项不存在:吞掉,组合不变");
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
        "没有解析结果,什么也不上屏"
    );
    rig.answer_pending();
    // 答复一个个到达,每到一个就上屏一次:拼起来是按序的"你好"。
    assert_eq!(
        rig.host.commits.borrow().concat(),
        "你好",
        "只留最后一段,前面解析好的按序上屏"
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
        "光标在第一段:什么也不上屏"
    );
    assert!(rig.press("End"));
    assert!(rig.press("Down"), "高亮移动被消费");
}

#[test]
fn reset_by_application_cancels_everything() {
    let rig = Rig::new();
    rig.type_text("ni");
    rig.input.reset();
    assert!(!rig.input.composing());
    assert_eq!(rig.resolver.cancelled.borrow().len(), 1);
    assert!(rig.host.commits.borrow().is_empty(), "重置不上屏");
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
    // 点不存在的段和行:什么也不变。
    rig.input.pick_segment(9);
    rig.input.pick_row(4);
    assert_eq!(rig.preedit(), "泥 好 ma");
}
