//! 分段输入的按键矩阵和长输入矩阵(`SegmentedInput::key`,即适配层真正调用的入口)。
//!
//! - 按键矩阵:组合的几种状态 × 每个会用到的键 → 是否消费、预编辑、上屏的文字、候选页、请求和取消。
//!   每一行都是人看得懂的一句话要求(`docs/testing/pinyin-input-requirements.md` 的 K 系列)。
//! - 长输入矩阵:1、63、64、65、200、1000 个字母,在一段里连续打,和分成很多短段打;
//!   回车、退格到空、Esc、窗口策略逐一验证:字母守恒、回到空时没有残留请求、没有 O(n²) 的卡顿。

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
        // 整句,加两个只对上前缀的候选(后端没报消耗字数:由前端按字数和音节数推断,决策 0047)。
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
// 按键矩阵
// ---------------------------------------------------------------------------

/// 组合的几种起始状态。每个都用"打字加答复"搭出来,不碰内部状态。
#[derive(Clone, Copy, Debug)]
enum State {
    /// 没有组合。
    Empty,
    /// 一段 "ni",还没有任何答复。
    PendingNi,
    /// 一段 "ni",已有候选 你 尼 泥。
    ResolvedNi,
    /// 一段 "ma",已有 7 个候选(两页)。
    ResolvedMa,
    /// 两段 "ni hao",都已答复,光标在 hao。
    TwoResolved,
    /// "ni hao" 之后再打一个空格:光标在尾部空位。
    TrailingSpace,
    /// "ni hao",都已答复,光标回到 ni 的段末。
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
    /// 最后一个键是否被消费(为假就交还应用)。
    consumed: bool,
    /// 之后画面上的预编辑(没有组合时为空)。
    preedit: &'static str,
    /// 全程上屏的文字,按顺序。
    commits: &'static [&'static str],
    /// 之后是否还在组合中。
    composing: bool,
    /// 之后候选页的文字。
    page: &'static [&'static str],
}

use State::*;

#[rustfmt::skip]
const MATRIX: &[Row] = &[
    // ---- 没有组合:只有字母开始组合,其余键全部交还应用,不上屏、不画 ----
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

    // ---- 一段字母,没有答复:回车上屏原始字母;退格逐个删;数字没有候选就吞掉 ----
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

    // ---- 一段字母,已有候选:数字选词、↑↓ 高亮、回车上屏选中的候选,不是原始字母 ----
    Row { state: ResolvedNi, keys: &["Return"],               consumed: true, preedit: "",   commits: &["你"], composing: false, page: &[] },
    Row { state: ResolvedNi, keys: &["2", "Return"],          consumed: true, preedit: "",   commits: &["尼"], composing: false, page: &[] },
    Row { state: ResolvedNi, keys: &["3", "Return"],          consumed: true, preedit: "",   commits: &["泥"], composing: false, page: &[] },
    Row { state: ResolvedNi, keys: &["4"],                    consumed: true, preedit: "ni", commits: &[],     composing: true,  page: &["你", "尼", "泥"] },
    Row { state: ResolvedNi, keys: &["6"],                    consumed: true, preedit: "ni", commits: &[],     composing: true,  page: &["你", "尼", "泥"] },
    Row { state: ResolvedNi, keys: &["Down", "Return"],       consumed: true, preedit: "",   commits: &["尼"], composing: false, page: &[] },
    Row { state: ResolvedNi, keys: &["Down", "Down", "Down", "Return"], consumed: true, preedit: "", commits: &["泥"], composing: false, page: &[] },
    Row { state: ResolvedNi, keys: &["Down", "Up", "Return"], consumed: true, preedit: "",   commits: &["你"], composing: false, page: &[] },
    Row { state: ResolvedNi, keys: &["Page_Down"],            consumed: true, preedit: "ni", commits: &[],     composing: true,  page: &["你", "尼", "泥"] },
    // 退格改了字母,旧候选必须立刻消失(S2),不能留着一个属于 "n" 的 你。
    Row { state: ResolvedNi, keys: &["BackSpace"],            consumed: true, preedit: "n",  commits: &[],     composing: true,  page: &["你", "尼", "泥"] }, // 光标那一段在等结果:继续画上一页,版面不缩
    Row { state: ResolvedNi, keys: &["BackSpace", "Return"],  consumed: true, preedit: "",   commits: &["n"],  composing: false, page: &[] },
    Row { state: ResolvedNi, keys: &["x"],                    consumed: true, preedit: "nix", commits: &[],    composing: true,  page: &["你", "尼", "泥"] },
    // 空格先关闭这一段;之后回车上屏选中的文字,尾部空格只是分隔,不上屏。
    Row { state: ResolvedNi, keys: &["space"],                consumed: true, preedit: "你 ", commits: &[],    composing: true,  page: &[] },
    Row { state: ResolvedNi, keys: &["space", "Return"],      consumed: true, preedit: "",   commits: &["你"], composing: false, page: &[] },
    Row { state: ResolvedNi, keys: &["space", "space", "Return"], consumed: true, preedit: "", commits: &["你"], composing: false, page: &[] },
    Row { state: ResolvedNi, keys: &["space", "BackSpace"],   consumed: true, preedit: "ni", commits: &[],     composing: true,  page: &["你", "尼", "泥"] },
    Row { state: ResolvedNi, keys: &["comma"],                consumed: false, preedit: "",  commits: &["你"], composing: false, page: &[] },
    Row { state: ResolvedNi, keys: &["Escape"],               consumed: true, preedit: "",   commits: &[],     composing: false, page: &[] },

    // ---- 两页候选:翻页、跨页数字、↑↓ 跨页 ----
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

    // ---- 两段都有答复:回车一次上屏全部;编辑只影响光标所在的段 ----
    Row { state: TwoResolved, keys: &[],                      consumed: true, preedit: "你 hao", commits: &[], composing: true, page: &["好", "号", "浩"] },
    Row { state: TwoResolved, keys: &["Return"],              consumed: true, preedit: "", commits: &["你好"], composing: false, page: &[] },
    Row { state: TwoResolved, keys: &["Escape"],              consumed: true, preedit: "", commits: &[],       composing: false, page: &[] },
    Row { state: TwoResolved, keys: &["BackSpace"],           consumed: true, preedit: "你 ha", commits: &[], composing: true, page: &["好", "号", "浩"] },
    Row { state: TwoResolved, keys: &["BackSpace", "Return"], consumed: true, preedit: "", commits: &["你ha"], composing: false, page: &[] },
    Row { state: TwoResolved, keys: &["2", "Return"],         consumed: true, preedit: "", commits: &["你号"], composing: false, page: &[] },
    Row { state: TwoResolved, keys: &["Home", "BackSpace"],   consumed: true, preedit: "ni 好", commits: &[], composing: true, page: &["你", "尼", "泥"] },
    Row { state: TwoResolved, keys: &["Home", "Delete"],      consumed: true, preedit: "i 好", commits: &[], composing: true, page: &["你", "尼", "泥"] },
    // 在 hao 的段首退格:并入前一段,变成 nihao,两段的旧候选都作废。
    Row { state: TwoResolved, keys: &["Left", "Left", "Left", "BackSpace"], consumed: true, preedit: "nihao", commits: &[], composing: true, page: &["好", "号", "浩"] },
    Row { state: TwoResolved, keys: &["Left", "Left", "Left", "BackSpace", "Return"], consumed: true, preedit: "", commits: &["nihao"], composing: false, page: &[] },
    // 在 ni 的段末 Delete:同样并入后一段。
    Row { state: CursorInFirst, keys: &["Delete"],            consumed: true, preedit: "nihao", commits: &[], composing: true, page: &["你", "尼", "泥"] },
    Row { state: CursorInFirst, keys: &[],                    consumed: true, preedit: "ni 好", commits: &[], composing: true, page: &["你", "尼", "泥"] },
    Row { state: CursorInFirst, keys: &["2"],                 consumed: true, preedit: "尼 hao", commits: &[], composing: true, page: &["好", "号", "浩"] },
    Row { state: CursorInFirst, keys: &["2", "Return"],       consumed: true, preedit: "", commits: &["尼好"], composing: false, page: &[] },
    Row { state: CursorInFirst, keys: &["End"],               consumed: true, preedit: "你 hao", commits: &[], composing: true, page: &["好", "号", "浩"] },
    Row { state: CursorInFirst, keys: &["Right"],             consumed: true, preedit: "你 hao", commits: &[], composing: true, page: &["好", "号", "浩"] },
    Row { state: CursorInFirst, keys: &["x", "Return"],       consumed: true, preedit: "", commits: &["nix好"], composing: false, page: &[] },

    // ---- 尾部空格:空格分隔的是段,不是文字 ----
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
        let what = format!("第 {n} 行 {:?} + {:?}", row.state, row.keys);
        if !row.keys.is_empty() {
            assert_eq!(consumed, row.consumed, "{what}:是否消费");
        }
        assert_eq!(rig.commits()[before_commits..], *row.commits, "{what}:上屏");
        assert_eq!(rig.input.composing(), row.composing, "{what}:是否还在组合");
        if row.composing {
            assert_eq!(rig.preedit(), row.preedit, "{what}:预编辑");
            assert_eq!(rig.page(), row.page, "{what}:候选页");
        } else {
            assert!(rig.preedit().is_empty(), "{what}:没有组合时画面是空的,实际 {:?}", rig.preedit());
            assert!(rig.page().is_empty(), "{what}:没有组合时没有候选页");
        }
    }
}

/// 没有组合时不画、不上屏、不发请求:一连串的非字母键什么都不产生。
#[test]
fn keys_without_a_composition_leave_no_trace() {
    let rig = Rig::new();
    for key in ["BackSpace", "Delete", "Return", "KP_Enter", "Escape", "space", "Left", "Right", "Home", "End", "Up", "Down", "Page_Up", "Page_Down", "Tab", "1", "5", "0", "comma"] {
        assert!(!rig.press(key), "{key} 在没有组合时应交还应用");
    }
    assert!(rig.commits().is_empty());
    assert!(rig.host.renders.borrow().is_empty(), "没有组合时不应该画任何东西");
    assert!(rig.resolver.requests.borrow().is_empty());
    assert!(rig.resolver.cancelled.borrow().is_empty());
}

/// Ctrl 组合键:只有 Ctrl+←、Ctrl+→ 在组合中被接收;其余交还应用,组合和画面都不变。
#[test]
fn ctrl_combinations() {
    let rig = State::TwoResolved.build();
    let renders = rig.host.renders.borrow().len();
    for key in ["Return", "BackSpace", "Delete", "space", "a", "Home", "End", "Escape", "1"] {
        assert!(!rig.input.key(keysym(key), true), "Ctrl+{key} 应交还应用");
    }
    assert_eq!(rig.host.renders.borrow().len(), renders, "被交还的 Ctrl 键不能重画");
    assert_eq!(rig.preedit(), "你 hao");
    assert!(rig.commits().is_empty());

    assert!(rig.input.key(keysym("Left"), true));
    assert_eq!(rig.preedit(), "ni 好");
    assert!(rig.input.key(keysym("Left"), true), "已经在第一段:仍被消费(组合中),只是不动");
    assert_eq!(rig.preedit(), "ni 好");
    assert!(rig.input.key(keysym("Right"), true));
    assert_eq!(rig.preedit(), "你 hao");

    let empty = Rig::new();
    assert!(!empty.input.key(keysym("Left"), true), "没有组合时 Ctrl+← 交还应用");
}

/// 长按退格:自动重复送来成百上千次,在清空的那一次之后,后面的每一次都必须交还应用,不能吃掉应用里的退格。
#[test]
fn held_backspace_stops_consuming_exactly_when_the_composition_is_empty() {
    let rig = Rig::new();
    let letters = "abcdefghij".repeat(30); // 300 个字母
    rig.type_text(&letters);
    for i in 0..letters.len() {
        assert!(rig.press("BackSpace"), "第 {} 次退格应删掉一个字母", i + 1);
    }
    assert!(!rig.input.composing());
    for _ in 0..50 {
        assert!(!rig.press("BackSpace"), "组合已空,退格交还应用");
    }
    assert!(rig.commits().is_empty(), "退格不上屏");
    assert!(rig.preedit().is_empty());
}

/// 同一个键连按:回车只上屏一次;再按交还应用。
#[test]
fn a_repeated_enter_commits_once() {
    let rig = State::TwoResolved.build();
    assert!(rig.press("Return"));
    assert!(!rig.press("Return"), "第二个回车要交给应用(换行、发送),不能被输入法吃掉");
    assert!(!rig.press("Return"));
    assert_eq!(rig.commits(), ["你好"]);
}

// ---------------------------------------------------------------------------
// 长输入矩阵
// ---------------------------------------------------------------------------

const LENGTHS: [usize; 7] = [1, 2, 63, 64, 65, 200, 1000];

fn pattern(n: usize) -> String {
    // 不用词表里的拼音:答复时 candidates() 给出大写字母,和原始字母区分得开。
    "bcdfg".chars().cycle().take(n).collect()
}

#[test]
fn one_long_segment_commits_every_letter_and_leaves_nothing_behind() {
    for n in LENGTHS {
        let letters = pattern(n);

        // 没有答复:回车上屏原始字母。
        let rig = Rig::new();
        rig.type_text(&letters);
        assert_eq!(rig.preedit(), letters, "{n}:回显");
        assert_eq!(rig.resolver.requests.borrow().len(), n, "{n}:每个字母一个请求");
        assert!(rig.press("Return"));
        assert_eq!(rig.commits(), [letters.clone()], "{n}:没有答复时上屏原始字母");
        assert!(!rig.input.composing());
        let last = rig.resolver.requests.borrow().last().cloned().unwrap();
        assert_eq!(rig.resolver.cancelled.borrow().last().copied(), Some((last.0, last.1)), "{n}:上屏后取消还没回来的最新请求");

        // 全部答复:回车上屏选中的候选(这里是大写的字母),长度不变。
        let rig = Rig::new();
        rig.type_text(&letters);
        rig.answer_pending();
        assert!(rig.press("Return"));
        assert_eq!(rig.commits(), [letters.to_uppercase()], "{n}:答复之后上屏候选");

        // 退格删到空:每个字母删一次,最后一次清空,再按交还应用;没有残留请求。
        let rig = Rig::new();
        rig.type_text(&letters);
        for _ in 0..n {
            assert!(rig.press("BackSpace"));
        }
        assert!(!rig.input.composing(), "{n}:删空");
        assert!(!rig.press("BackSpace"));
        assert!(rig.commits().is_empty());
        let requests = rig.resolver.requests.borrow().clone();
        let cancelled = rig.resolver.cancelled.borrow().clone();
        // 段在删到最后一个字母时消失:只有它当时还没回来的请求(最新一个修订)被取消。
        if n >= 1 {
            assert!(
                cancelled.iter().any(|(id, rev)| requests.iter().any(|r| r.0 == *id && r.1 == *rev)),
                "{n}:删空时没有取消还没回来的请求"
            );
        }

        // Esc:丢弃,不上屏。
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
    // 光标走到中间,插一个、删一个,其余字母不动。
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
    // 编辑过的段,旧结果作废(不能再选它);新结果回来之前继续画上一页,只是为了版面不缩。
    assert_eq!(rig.page(), before, "等结果时画上一页");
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
        // 全部没答复:原始字母按序连起来。
        let raw = {
            let r = Rig::new();
            for i in 0..words {
                r.type_text(&pattern(3 + i % 3));
                r.type_text(" ");
            }
            assert!(r.press("Return"));
            r.commits()
        };
        assert_eq!(raw, [expected_raw.clone()], "{words} 段:没答复时按序上屏原始字母");
        rig.answer_pending();
        assert!(rig.press("Return"));
        assert_eq!(rig.commits(), [expected_resolved], "{words} 段:答复之后按序上屏候选");
    }
}

/// 窗口策略下一路打下去:已上屏的和还在组合里的合起来,正好是打过的全部内容,一个不丢、不重复。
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
            rig.answer_pending(); // 一边打一边有答复,窗口策略才会上屏前面的段
            let view = rig.input.view();
            assert!(view.segments.len() <= window + 1, "窗口 {window}:组合里最多留 {} 段,实际 {}", window + 1, view.segments.len());
        }
        assert!(rig.press("Return"));
        let all: String = rig.commits().concat();
        assert_eq!(all, typed, "窗口 {window}:边打边上屏加最后回车,合起来应是打过的全部");
        assert!(rig.commits().len() > 1, "窗口 {window}:前面的段应已经陆续上屏");
    }
}

/// 不能因为输入长就变慢:5000 个字母在一秒的量级,不是二次方的爆炸。
#[test]
fn typing_five_thousand_letters_is_fast() {
    let rig = Rig::new();
    let letters = pattern(5000);
    let started = Instant::now();
    rig.type_text(&letters);
    assert!(rig.press("Return"));
    let took = started.elapsed();
    assert_eq!(rig.commits(), [letters]);
    assert!(took < Duration::from_secs(10), "5000 个字母(含每键重画)用了 {took:?}");
}

// -- 面板输入(自动切块)下,空格 = 全部确认 ------------------------------------

fn panel_rig() -> Rig {
    let rig = Rig::new();
    rig.input.set_auto_chunk(true);
    rig
}

/// 结果都到了:空格把整句上屏,与回车一样,不留尾部空格。
#[test]
fn panel_space_commits_everything_when_all_segments_are_resolved() {
    let rig = panel_rig();
    rig.type_text("ni");
    rig.answer_pending();
    assert!(rig.press("space"));
    assert_eq!(rig.commits().concat(), "你");
    assert!(!rig.input.composing(), "上屏后组合应结束");
}

/// 还有段在等结果:空格先不上屏,最后一段到了才整句上屏。
#[test]
fn panel_space_waits_for_pending_segments_then_commits() {
    let rig = panel_rig();
    rig.type_text("ni");
    assert!(rig.press("space"));
    assert!(rig.commits().is_empty(), "结果没到,不该上屏");
    assert!(rig.input.composing());
    rig.answer_pending();
    assert_eq!(rig.commits().concat(), "你");
    assert!(!rig.input.composing());
}

/// 等待期间继续输入、退格或 Esc:空格的“全部确认”作废,结果到了也不自动上屏。
#[test]
fn panel_space_wait_is_cancelled_by_any_other_key() {
    for key in ["a", "BackSpace", "Left", "Down"] {
        let rig = panel_rig();
        rig.type_text("ni");
        assert!(rig.press("space"));
        assert!(rig.press(key), "{key}");
        rig.answer_pending();
        assert!(rig.commits().is_empty(), "按了 {key} 之后结果到了不该自动上屏");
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

/// 没开自动切块(原位输入、普通流式):空格的含义不变,不上屏。
#[test]
fn space_keeps_its_old_meaning_without_auto_chunk() {
    let rig = Rig::new();
    rig.type_text("ni");
    rig.answer_pending();
    assert!(rig.press("space"));
    assert!(rig.commits().is_empty());
    assert!(rig.input.composing());
}

/// 面板输入下回车 = 英文:不管结果到没到,上屏的都是打的原始字母,小写原样。
#[test]
fn panel_return_commits_the_typed_letters_as_english() {
    for answered in [false, true] {
        let rig = panel_rig();
        rig.type_text("ni");
        if answered {
            rig.answer_pending();
        }
        assert!(rig.press("Return"));
        assert_eq!(rig.commits().concat(), "ni", "答复过={answered}");
        assert!(!rig.input.composing());
    }
}

/// 面板输入下等空格上屏的期间按回车:立刻改为英文上屏。
#[test]
fn panel_return_while_waiting_for_space_commit_sends_english() {
    let rig = panel_rig();
    rig.type_text("ni");
    assert!(rig.press("space"));
    assert!(rig.press("Return"));
    rig.answer_pending();
    assert_eq!(rig.commits().concat(), "ni");
}

// -- 面板输入:整句打完,逐批选词(决策 0047) ---------------------------------------

/// 一口气打完整句,数字键选前两个字,接着打字:选好的不再被重新判断,只有后面的字母重新解析,最后整句上屏。
#[test]
fn panel_picking_a_prefix_candidate_then_typing_only_re_resolves_the_rest() {
    let rig = panel_rig();
    rig.type_text("nihaoshijie");
    rig.answer_pending();
    assert_eq!(rig.page(), ["你好世界", "你好", "你"]);

    assert!(rig.press("2")); // 你好,只吃 nihao
    let view = rig.host.last_view().unwrap();
    assert!(view.preedit.starts_with("你好 "), "前两个字已定下:{}", view.preedit);
    rig.answer_pending();

    let before = rig.resolver.requests.borrow().len();
    rig.type_text("x");
    let asked: Vec<String> = rig.resolver.requests.borrow()[before..].iter().map(|r| r.2.clone()).collect();
    assert_eq!(asked, ["shijiex"], "只判断后面的字母,不带 nihao");
    rig.answer_pending();

    assert!(rig.press("space"));
    assert_eq!(rig.commits().concat(), "你好SHIJIEX", "前面选好的原样上屏,后面的字母一个不丢");
}

/// 再选一次:剩下的部分也可以继续逐批确认,每一批都不影响已经定下的。
#[test]
fn panel_can_pick_batch_after_batch() {
    let rig = panel_rig();
    rig.type_text("nihaoshijie");
    rig.answer_pending();
    assert!(rig.press("2"));
    rig.answer_pending();
    // 光标在剩下的那段上,候选只是它的;整句精修(0046 第 8 条)借左边已选的"你好"把"世界"排到最前。
    assert_eq!(rig.page(), ["世界", "SHIJIE"]);
    assert!(rig.press("1")); // 剩下的也选完了:直接上屏,不用再按空格
    assert_eq!(rig.commits().concat(), "你好世界");
    assert!(!rig.input.composing());
}

/// 用户报告的整句:选了"你好呀"以后,后面的 nizhidaoma 不能没有。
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

// -- 面板输入下,选中的候选吃完全部拼音就直接上屏,不用再按空格 ---------------------

/// 数字键选中整段候选:直接上屏,组合结束。
#[test]
fn panel_picking_a_candidate_that_uses_all_letters_commits_without_space() {
    let rig = panel_rig();
    rig.type_text("ni");
    rig.answer_pending();
    assert!(rig.press("2")); // 尼
    assert_eq!(rig.commits().concat(), "尼");
    assert!(!rig.input.composing(), "不必再按空格");
}

/// 鼠标点候选与数字键一样。
#[test]
fn panel_clicking_a_candidate_that_uses_all_letters_commits_without_space() {
    let rig = panel_rig();
    rig.type_text("ni");
    rig.answer_pending();
    rig.input.pick_row(0);
    assert_eq!(rig.commits().concat(), "你");
    assert!(!rig.input.composing());
}

/// 只吃前缀的候选不上屏;剩下的字母也选完之后,整句上屏。
#[test]
fn panel_commits_after_the_last_prefix_pick_uses_the_rest_of_the_letters() {
    let rig = panel_rig();
    rig.type_text("nihaoshijie");
    rig.answer_pending();
    assert!(rig.press("2")); // 你好,只吃前 5 个字母
    assert!(rig.commits().is_empty(), "还有字母没用完,不该上屏");
    assert!(rig.input.composing());
    rig.answer_pending();
    assert!(rig.press("1")); // 剩下的 shijie 整段(整句精修把"世界"排在最前)
    assert_eq!(rig.commits().concat(), "你好世界");
    assert!(!rig.input.composing());
}

/// 没开自动切块(经典流式):选中整段候选仍只是确认这一段,上屏要空格或回车。
#[test]
fn without_panel_mode_picking_a_whole_candidate_still_waits_for_space() {
    let rig = Rig::new();
    rig.type_text("ni");
    rig.answer_pending();
    assert!(rig.press("2"));
    assert!(rig.commits().is_empty());
    assert!(rig.input.composing());
}

/// 没有这一项的数字键被吞掉,不会误上屏。
#[test]
fn panel_digit_without_such_candidate_does_not_commit() {
    let rig = panel_rig();
    rig.type_text("ni");
    rig.answer_pending();
    assert!(rig.press("5")); // 只有 3 项
    assert!(rig.commits().is_empty());
    assert!(rig.input.composing());
}
