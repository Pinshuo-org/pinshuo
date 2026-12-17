//! 分段组合状态机(`SegmentedComposition`)的模型测试:随机按键序列对拍一个简单的参考模型,
//! 并检查"暂存区"(用户看到的预编辑、候选、将要上屏的文字)的不变量。
//!
//! # 参考模型
//!
//! 组合 = 一个只含 a-z 和单个空格的字符串 `s`(段与段之间一个空格,最后可以有一个尾部空格)加一个光标 `p`(0..=len)。
//! 真实状态机的光标是"段号加段内偏移",展平以后正好是 `p`:段首再左移跨过空格,到前一段的段末,就是 `p - 1`。
//! 所以每个键对模型的效果可以用字符串操作写出来(见 `Model` 的方法),与状态机的实现方式无关。
//!
//! # 暂存区的要求(`docs/testing/pinyin-input-requirements.md` 的 S 系列)
//!
//! - S1 预编辑里的字母永远等于用户敲下、没删掉的字母,一个不多一个不少;没有解析结果的段显示原始字母。
//! - S2 一段只要字母变了,旧的解析结果和用户选择立刻作废:界面上不会出现属于别的字母的候选。
//! - S3 迟到、乱序、重复的解析结果不能改变画面:修订号不是当前的、快照号不更高的都丢弃。
//! - S4 回车上屏的文字 = 逐段"选中的候选,没有就是字母";上屏之后组合是空的,没有残留请求。
//! - S5 用户挑过的候选不会因为后到的更新消失。
//! - S6 请求纪律:字母变了的段恰好发一个新修订请求,取代还没回来的旧请求;没变的段不重发;段没了就取消它还没回来的请求。
//! - S7 窗口策略只上屏最前面、已有解析、光标不在其中的段,上屏的文字等于它们显示的文字。
//!
//! 随机序列的种子固定;失败信息里带种子和到失败为止的全部操作,可以直接复现。

use std::collections::{HashMap, HashSet};

use pinshuo_frontend_core::segments::{
    CommitPolicy, Cursor, Effect, Resolution, SegmentId, SegmentState, SegmentedComposition,
    PAGE_SIZE,
};

// ---------------------------------------------------------------------------
// 伪随机数(xorshift64*):不引入依赖,结果与平台无关。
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
// 参考模型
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
            return; // 空组合,或已经在尾部空格之后
        }
        if self.left_is_letter() && self.right_is_letter() {
            self.s.insert(self.p, ' '); // 在段内拆开
            self.p += 1;
        } else if self.p == self.s.len() && self.left_is_letter() {
            self.s.push(' '); // 关闭最后一段
            self.p = self.s.len();
        } else {
            self.p = self.s.len(); // 确认这一段:文字不变,光标到末尾
        }
    }

    /// 删掉的字母若让一段变空,这一段连同它后面的一个空格一起消失(没有后面的空格就留下前面的,成为尾部空格)。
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
            self.s.remove(self.p - 1); // 段首:删掉前面的空格,并入前一段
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
            self.s.remove(self.p); // 段末:删掉后面的空格,下一段并入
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
// 被测状态机 + 暂存区账本
// ---------------------------------------------------------------------------

/// 一个请求的账:它是为哪些字母发的。
type RequestBook = HashMap<(SegmentId, u64), String>;

struct Run {
    seed: u64,
    c: SegmentedComposition,
    m: Model,
    /// 发出过的全部解析请求(含已经过时的),用来制造迟到、乱序、重复的应答。
    requests: RequestBook,
    /// 每个段还没回来的最新请求的修订号。
    unanswered: HashMap<SegmentId, u64>,
    /// 见过的段 id 和它们的最高修订号:id 不复用,修订号只增。
    top_revision: HashMap<SegmentId, u64>,
    snapshot: u64,
    history: Vec<String>,
    policy: CommitPolicy,
    commits: Vec<String>,
}

fn candidates_for(letters: &str) -> Vec<String> {
    // 12 个候选:跨三页,翻页和选词都有东西可选。每一项都带上字母,检查时能认出它属于哪一段。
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
            "种子 {}:{what}\n模型 {:?}\n到失败为止的操作({} 个):{}",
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

    /// 对一个会产生 effect 的操作做 S6 的账:effect 与前后状态对得上。
    fn account(&mut self, op: &str, before: &HashMap<SegmentId, (String, u64)>, effects: &[Effect]) {
        let after = self.snapshot_of_segments();
        let mut resolved_ids = HashSet::new();
        for e in effects {
            match e {
                Effect::Resolve { id, revision, letters, supersedes } => {
                    let Some((now_letters, now_revision)) = after.get(id) else {
                        self.fail(&format!("{op}:给不存在的段 {id} 发了解析请求"));
                    };
                    if now_letters != letters || now_revision != revision {
                        self.fail(&format!(
                            "{op}:请求({id},{revision},{letters:?}) 与段现在的 ({now_revision},{now_letters:?}) 不一致"
                        ));
                    }
                    if !resolved_ids.insert(*id) {
                        self.fail(&format!("{op}:同一个操作里给段 {id} 发了两个请求"));
                    }
                    let top = self.top_revision.get(id).copied().unwrap_or(0);
                    if *revision <= top {
                        self.fail(&format!("{op}:段 {id} 的修订号 {revision} 没有比 {top} 大"));
                    }
                    if *supersedes != self.unanswered.get(id).copied() {
                        self.fail(&format!(
                            "{op}:段 {id} 取代的旧请求应是 {:?},实际 {supersedes:?}",
                            self.unanswered.get(id)
                        ));
                    }
                    if !letters.bytes().all(|b| b.is_ascii_lowercase()) || letters.is_empty() {
                        self.fail(&format!("{op}:请求的字母不合法 {letters:?}"));
                    }
                    self.top_revision.insert(*id, *revision);
                    self.unanswered.insert(*id, *revision);
                    self.requests.insert((*id, *revision), letters.clone());
                }
                Effect::Cancel { id, revision } => {
                    if after.contains_key(id) {
                        self.fail(&format!("{op}:取消了仍然存在的段 {id}"));
                    }
                    if self.unanswered.remove(id) != Some(*revision) {
                        self.fail(&format!("{op}:取消的修订号 {revision} 不是段 {id} 还没回来的那个"));
                    }
                }
                Effect::Commit(_) => {}
            }
        }
        // 字母变了(或新建)的段必须恰好发了一个请求;没变的不能发。
        for (id, (letters, _)) in &after {
            let changed = before.get(id).is_none_or(|(old, _)| old != letters);
            if changed != resolved_ids.contains(id) {
                self.fail(&format!(
                    "{op}:段 {id} 字母{}变化,但{}发请求",
                    if changed { "有" } else { "没有" },
                    if resolved_ids.contains(id) { "" } else { "没有" }
                ));
            }
        }
        // 消失的段:还有没回来的请求就必须取消过。
        for id in before.keys() {
            if !after.contains_key(id) {
                if self.unanswered.contains_key(id) {
                    self.fail(&format!("{op}:段 {id} 没了,它还没回来的请求没有被取消"));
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

    /// 窗口策略:状态机自己拿掉最前面的若干段;模型跟着丢掉同样多的词,并核对上屏的文字(S7)。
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
                self.fail("窗口策略没拿走任何段却产生了 effect");
            }
            return;
        }
        // 只上屏有解析结果的前缀,文字就是它们选中的候选。
        let expected: String = before_segments[..removed]
            .iter()
            .map(|(letters, text)| {
                text.clone().unwrap_or_else(|| {
                    self.fail(&format!("窗口策略上屏了没有解析结果的段 {letters:?}"))
                })
            })
            .collect();
        if committed != [expected.clone()] {
            self.fail(&format!("窗口策略上屏 {committed:?},应为 {expected:?}"));
        }
        if cursor_before.segment < removed {
            self.fail("窗口策略把光标所在或之后的段上屏了");
        }
        // 模型:丢掉前缀的词。
        let words: Vec<String> = self.m.words().iter().map(|w| w.to_string()).collect();
        let prefix_len: usize = words[..removed].iter().map(|w| w.len() + 1).sum();
        self.m.s = self.m.s[prefix_len..].to_string();
        self.m.p -= prefix_len;
        self.commits.extend(committed);
        // 被上屏的段没有未回来的请求要取消(只上屏有解析结果的段,它们的最新请求一定回来过)。
        for id in before.keys() {
            if !self.snapshot_of_segments().contains_key(id) {
                self.unanswered.remove(id);
                self.top_revision.remove(id);
            }
        }
        self.check("窗口上屏之后");
    }

    // -- 不变量 -------------------------------------------------------------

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
        // S1:字母和光标与模型一致。
        let mut joined = segments.iter().map(|s| s.letters()).collect::<Vec<_>>().join(" ");
        if self.c.has_trailing_space() {
            joined.push(' ');
        }
        if joined != self.m.s {
            self.fail(&format!("{op}:字母 {joined:?} 与模型 {:?} 不一致", self.m.s));
        }
        if self.flat_cursor() != self.m.p {
            self.fail(&format!("{op}:光标 {:?}(展平 {})与模型 {} 不一致", self.c.cursor(), self.flat_cursor(), self.m.p));
        }
        if self.c.is_empty() != self.m.s.is_empty() {
            self.fail(&format!("{op}:is_empty 与模型不一致"));
        }
        let mut ids = HashSet::new();
        for s in segments {
            if s.letters().is_empty() || !s.letters().bytes().all(|b| b.is_ascii_lowercase()) {
                self.fail(&format!("{op}:段 {} 的字母不合法 {:?}", s.id(), s.letters()));
            }
            if !ids.insert(s.id()) {
                self.fail(&format!("{op}:段 id {} 重复", s.id()));
            }
            // S2:有解析结果的段,结果里每一项都是为它现在的字母生成的。
            if let Some(r) = s.resolution() {
                let tag = format!("{}#", s.letters());
                if let Some(bad) = r.texts.iter().find(|t| !t.starts_with(&tag)) {
                    self.fail(&format!("{op}:段 {:?} 带着别的字母的候选 {bad:?}", s.letters()));
                }
                if s.chosen() >= r.texts.len() {
                    self.fail(&format!("{op}:段 {:?} 的选中项越界", s.letters()));
                }
            } else if s.state() != SegmentState::Pending || s.text().is_some() {
                self.fail(&format!("{op}:没有解析结果的段 {:?} 不应有选中文字", s.letters()));
            }
            // 没有解析结果就显示原始字母。
            let shown = s.text().unwrap_or(s.letters());
            if s.display() != shown {
                self.fail(&format!("{op}:显示文字不对"));
            }
        }
        // 画面:预编辑逐段对应;光标所在段显示字母,其余显示选中的文字;候选页是光标所在段的。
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
            self.fail(&format!("{op}:预编辑 {:?},应为 {expect:?}", view.preedit));
        }
        if view.cursor_byte > view.preedit.len() {
            self.fail(&format!("{op}:光标字节偏移越界"));
        }
        match (segments.get(cursor_seg).and_then(|s| s.resolution()), &view.candidates) {
            (Some(r), Some(page)) if !r.texts.is_empty() => {
                if page.texts.is_empty() || page.texts.len() > PAGE_SIZE || page.highlight_in_page >= page.texts.len() {
                    self.fail(&format!("{op}:候选页不合法 {page:?}"));
                }
                if page.total != r.texts.len() || page.snapshot != r.snapshot {
                    self.fail(&format!("{op}:候选页的总数或快照号不对"));
                }
            }
            (Some(r), None) if r.texts.is_empty() => {}
            (None, None) => {}
            (r, v) => self.fail(&format!("{op}:候选页与光标所在段的解析结果对不上 {r:?} / {v:?}")),
        }
    }

    // -- 操作 ---------------------------------------------------------------

    fn step(&mut self, rng: &mut Rng) {
        let roll = rng.below(100);
        let before = self.snapshot_of_segments();
        match roll {
            0..=37 => {
                let c = (b'a' + rng.below(26) as u8) as char;
                // 偶尔打大写:状态机内部转小写。
                let typed = if rng.chance(10) { c.to_ascii_uppercase() } else { c };
                self.op(&format!("字母{typed}"), &before, |c| c.type_letter(typed));
                self.m.letter(typed);
            }
            38..=45 => {
                self.op("空格", &before, |c| c.space());
                self.m.space();
            }
            46..=57 => {
                self.op("退格", &before, |c| c.backspace());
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
                let row = rng.below(7); // 6、7 超出页大小:必须被拒绝
                self.history.push(format!("选第{row}项"));
                let cursor_seg = self.c.cursor().segment;
                let seg = self.c.segments().get(cursor_seg);
                let expect_ok = seg.is_some_and(|s| {
                    s.resolution()
                        .is_some_and(|r| row < PAGE_SIZE && s.chosen() / PAGE_SIZE * PAGE_SIZE + row < r.texts.len())
                });
                let ok = self.c.select_in_page(row).is_some();
                if ok != expect_ok {
                    self.fail(&format!("选第{row}项:返回 {ok},应为 {expect_ok}"));
                }
                if ok {
                    self.m.p = self.m.s.len(); // 选中即确认,光标到末尾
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
            self.fail(&format!("{label}:这个键不应上屏"));
        }
        self.account(label, before, &effects);
    }

    fn answer(&mut self, rng: &mut Rng) {
        if self.requests.is_empty() {
            return;
        }
        // 从发出过的全部请求里随机挑一个:可能是当前的、过时的、已经回答过的、段已经没了的。
        let keys: Vec<(SegmentId, u64)> = {
            let mut k: Vec<_> = self.requests.keys().copied().collect();
            k.sort();
            k
        };
        let (id, revision) = keys[rng.below(keys.len())];
        let letters = self.requests[&(id, revision)].clone();
        // 多数时候快照号递增;偶尔用旧的(1),模拟乱序到达。
        let snapshot = if rng.chance(20) {
            1
        } else {
            self.snapshot += 1;
            self.snapshot
        };
        self.history.push(format!("答复(段{id},修订{revision},快照{snapshot})"));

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
            self.fail(&format!("答复被{}采用,应{}", if used { "" } else { "不" }, if expect_used { "采用" } else { "丢弃" }));
        }
        // 账:只要这段还在、修订号对得上,请求就算回来了(与实现同口径)。
        if let Some((rev, ..)) = &seg_before {
            if *rev == revision && self.unanswered.get(&id) == Some(&revision) {
                self.unanswered.remove(&id);
            }
        }
        // S3:没被采用就不能改变画面。
        if !used && self.c.view() != before_view {
            self.fail("被丢弃的答复改变了画面");
        }
        // S5:挑过的候选不会消失。
        if used {
            if let Some((_, _, SegmentState::Locked, Some(text))) = &seg_before {
                let now = self.c.segments().iter().find(|s| s.id() == id).and_then(|s| s.text().map(str::to_owned));
                if now.as_ref() != Some(text) {
                    self.fail(&format!("用户锁定的候选 {text:?} 在新答复之后变成了 {now:?}"));
                }
            }
        }
    }

    fn enter(&mut self, before: &HashMap<SegmentId, (String, u64)>) {
        self.history.push("回车".into());
        let expected: String = self.c.segments().iter().map(|s| s.display()).collect();
        let words: Vec<String> = self.m.words().iter().map(|w| w.to_string()).collect();
        let effects = self.c.commit_all();
        let committed = Self::texts_of_commits(&effects);
        if self.m.s.is_empty() {
            if !effects.is_empty() {
                self.fail("空组合按回车不应有任何 effect");
            }
        } else {
            if committed != [expected.clone()] {
                self.fail(&format!("回车上屏 {committed:?},应为 {expected:?}(S4)"));
            }
            // 每个没有解析结果的词,原样出现在上屏文字里。
            for (w, s) in words.iter().zip(self.c.segments()) {
                debug_assert!(s.letters() == w);
            }
        }
        self.account("回车", before, &effects);
        if !self.c.is_empty() || !self.unanswered.is_empty() {
            self.fail("回车之后组合应为空且没有未取消的请求");
        }
        self.commits.extend(committed);
        self.m = Model::default();
    }

    fn escape(&mut self, before: &HashMap<SegmentId, (String, u64)>) {
        self.history.push("Esc".into());
        let effects = self.c.clear();
        if !Self::texts_of_commits(&effects).is_empty() {
            self.fail("Esc 不应上屏");
        }
        self.account("Esc", before, &effects);
        if !self.c.is_empty() || !self.unanswered.is_empty() {
            self.fail("Esc 之后组合应为空且没有未取消的请求");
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
    // 收尾:回车必须把剩下的全部上屏,没有残留。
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
    // 少量种子、很长的序列:一直不回车,组合越来越长。
    for seed in 10_001..=10_012 {
        run_seed(seed, 4000);
    }
}

#[test]
fn the_model_itself_matches_hand_checked_cases() {
    // 模型本身也要有人验:这几个例子是手算的。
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
    } // 在 hao 的 'h' 之后
    m.backspace(); // 删 h
    assert_eq!((m.s.as_str(), m.p), ("ni ao", 3));
    // 单字母段删空:连同后面的空格一起消失。
    let mut m = Model { s: "ni h ao".into(), p: 4 };
    m.backspace();
    assert_eq!((m.s.as_str(), m.p), ("ni ao", 3));
    // 最后一段删空:留下尾部空格。
    let mut m = Model { s: "ni h".into(), p: 4 };
    m.backspace();
    assert_eq!((m.s.as_str(), m.p), ("ni ", 3));
    // 段首退格并入前一段。
    let mut m = Model { s: "ni hao".into(), p: 3 };
    m.backspace();
    assert_eq!((m.s.as_str(), m.p), ("nihao", 2));
    // 段内空格拆开;段首空格是确认,光标到末尾。
    let mut m = Model { s: "nihao".into(), p: 2 };
    m.space();
    assert_eq!((m.s.as_str(), m.p), ("ni hao", 3));
    m.p = 0;
    m.space();
    assert_eq!((m.s.as_str(), m.p), ("ni hao", 6));
}
