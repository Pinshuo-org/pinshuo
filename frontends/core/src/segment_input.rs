//! 分段流式输入的键盘路径和画面(决策 0021):把 [`SegmentedComposition`](crate::segments::SegmentedComposition)
//! 接到适配层(`PinyinHost`)上。原型:不连 Gateway,解析请求交给 [`SegmentResolver`],结果以后经
//! [`SegmentedInput::resolved`] 交回来。真正的解析器(向 Gateway 要一段的候选)要等协议改动后再写。
//!
//! 与现有的 `PinyinController` 并行存在,互不影响:现有的同步往返路径一行没改。
//!
//! 按键(组合中):
//!
//! | 键 | 作用 |
//! | --- | --- |
//! | 字母 | 在光标处插入,本地回显,请求解析这一段 |
//! | 空格 | 见 [`SegmentedComposition::space`](crate::segments::SegmentedComposition::space):关闭、拆开或确认,**不上屏**。开了自动切块(面板输入)时改为“全部确认”:与回车一样整个上屏;还有段在等结果就等它们到齐再上屏 |
//! | 1 到 5 | 选光标所在段当前页的第 n 项,确认并跳到末尾;没有第 n 项时吞掉 |
//! | 回车 | 整个组合上屏。开了自动切块(面板输入)时改为把打的原始字母当英文原样上屏 |
//! | Esc | 丢弃整个组合 |
//! | 退格、Delete | 删字母;段首退格并入前一段 |
//! | ← → | 逐字母移动,跨过段边界 |
//! | Ctrl+← Ctrl+→ | 按段跳转(适配层要把带 Ctrl 的方向键交给这里,见 [`SegmentedInput::key`]) |
//! | Home、End | 到首尾 |
//! | ↑ ↓、PageUp PageDown | 光标所在段的候选高亮和翻页 |
//! | 标点和符号 | 先把整个组合上屏,再把这个键交还应用(返回 `false`);控制器随后按全角/半角、中英文标点设置转换(`pinyin.rs`) |
//!
//! 线程:全部在框架的主线程上调用,与 `PinyinController` 相同。

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::pinyin::PinyinHost;
use crate::segments::{
    CommitPolicy, Effect, Resolution, SegmentId, SegmentState, SegmentedComposition, SegmentedView,
    PAGE_SIZE,
};
use crate::types::{CandidatePageView, PinyinView, SegmentChip};

// X11 keysym(与 fcitx5 的 FcitxKey_* 和 IBus 的 IBUS_KEY_* 同值)。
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

/// 解析一段字母(向 Gateway 要候选)。实现不得阻塞按键(决策 0021 第 1 条);结果以后经
/// [`SegmentedInput::resolved`] 在主线程上交回。
pub trait SegmentResolver {
    /// `supersedes`:这一段还没回来的旧请求的修订号,实现可以取消它。
    fn resolve(&self, id: SegmentId, revision: u64, letters: &str, supersedes: Option<u64>);
    /// 这一段没了,它还没回来的请求不用等了。
    fn cancel(&self, id: SegmentId, revision: u64);
}

pub struct SegmentedInput {
    host: Rc<dyn PinyinHost>,
    resolver: Rc<dyn SegmentResolver>,
    composition: RefCell<SegmentedComposition>,
    policy: Cell<CommitPolicy>,
    /// 上一次画出去的候选页:光标所在的段在等新结果时继续画它(见 `hold_page`)。
    held_page: RefCell<Option<CandidatePageView>>,
    /// 面板输入下按了空格,但还有段在等解析结果:等最后一段到了再整个上屏(见 `space_commits_all`)。
    /// 再输入、编辑、移动、Esc、重置都会取消它。
    commit_when_ready: Cell<bool>,
}

impl SegmentedInput {
    pub fn new(host: Rc<dyn PinyinHost>, resolver: Rc<dyn SegmentResolver>) -> Self {
        Self {
            host,
            resolver,
            composition: RefCell::new(SegmentedComposition::new()),
            policy: Cell::new(CommitPolicy::Manual),
            held_page: RefCell::new(None),
            commit_when_ready: Cell::new(false),
        }
    }

    pub fn set_commit_policy(&self, policy: CommitPolicy) {
        self.policy.set(policy);
    }

    /// 自动切块(决策 0046):已解析的段按字分格,点一个字把它隔出来改。默认关;组合进行中切换会立刻重画。
    pub fn set_auto_chunk(&self, on: bool) {
        self.composition.borrow_mut().set_auto_chunk(on);
        if self.composing() {
            self.render();
        }
    }

    pub fn composing(&self) -> bool {
        !self.composition.borrow().is_empty()
    }

    /// 当前画面的副本。
    pub fn view(&self) -> SegmentedView {
        self.composition.borrow().view()
    }

    /// 一个按下的键。`ctrl` 为真时只认 Ctrl+←、Ctrl+→(按段跳转);带 Ctrl 的其他键不处理,交还应用。
    /// Shift、Alt、Super 由适配层先过滤(与 `PinyinController::key` 相同)。返回是否消费;为假时键交还应用。
    pub fn key(&self, keysym: u32, ctrl: bool) -> bool {
        let composing = self.composing();
        if self.commit_when_ready.get() && !(keysym == KEY_SPACE && !ctrl) {
            self.commit_when_ready.set(false); // 等待期间做了别的事:空格的“全部确认”作废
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
            return false; // 没有组合时只有字母开始组合
        }

        // 光标移动、高亮、翻页和选词不产生要执行的事,只需要重画。
        let effects = {
            let mut c = self.composition.borrow_mut();
            match keysym {
                KEY_SPACE if c.auto_chunk() => {
                    // 面板输入:空格 = 全部确认上屏。还有段在等结果时先记下,等它们到齐再上屏。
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
                // 面板输入:回车 = 把打的字母当英文原样上屏(空格才是确认汉字);其余模式回车上屏当前显示的内容。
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
                    // 没有第 n 项时被吞掉;选中只吃前缀的候选时,剩下的字母另起一段去解析(决策 0047)。
                    // 面板输入下选中的候选吃完了全部拼音,直接上屏,不用再按空格。
                    match c.select_in_page((keysym - 0x31) as usize) {
                        Some(mut effects) => {
                            effects.extend(c.commit_if_complete());
                            effects
                        }
                        None => Vec::new(),
                    }
                }
                0x30 | 0x36..=0x39 => Vec::new(), // 0 和 6 到 9 不是选词键:吞掉,组合不变(与现有路径一致)
                _ if is_punctuation(keysym) => {
                    // 标点:先把整个组合上屏,再把这个键交还应用。
                    let effects = c.commit_all();
                    drop(c);
                    self.finish(effects);
                    return false;
                }
                _ => return false, // Tab 和没有处理的键:交还应用,组合不变
            }
        };
        self.finish(effects);
        true
    }

    /// 鼠标点中候选窗的第 `row` 行(页内下标),与按数字键相同。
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

    /// 鼠标点中分段条的第 `index` 格(或键盘按段跳转到它):聚焦它,光标落在段末。
    /// 开了自动切块时,一格可能是一段里的一个字:点它会把这个字隔出来(见 [`SegmentedComposition::isolate`])。
    pub fn pick_segment(&self, index: usize) {
        self.commit_when_ready.set(false);
        let (changed, effects) = self.composition.borrow_mut().pick_chip(index);
        if changed {
            self.finish(effects);
        }
    }

    /// 一段的解析结果到了(迟到、乱序都可以,见 [`SegmentedComposition::resolved`])。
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

    /// 应用重置了输入框、失焦、切换输入法:丢弃组合并取消还没回来的请求。
    pub fn reset(&self) {
        self.commit_when_ready.set(false);
        let effects = self.composition.borrow_mut().clear();
        self.finish(effects);
    }

    /// 执行状态机要求的事,按窗口策略上屏,然后重画。
    fn finish(&self, effects: Vec<Effect>) {
        self.run(effects);
        let drained = self
            .composition
            .borrow_mut()
            .drain_committable(self.policy.get());
        self.run(drained);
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

/// 可打印的 ASCII 符号(含要 Shift 的 `!`、`?`、`(`):组合中按下它,先把整个组合上屏。
fn is_punctuation(keysym: u32) -> bool {
    pinshuo_symbols::is_symbol_keysym(keysym)
}

/// 光标所在的段刚改过、新结果还没回来时,它没有候选,候选页是空的:系统候选窗和卡片会缩成一行,结果一到又长回来,
/// 每个键都在上下跳(面板输入里,卡片摆在系统候选窗的位置上,候选窗被 KWin 在光标上下翻来翻去,卡片跟着翻)。
/// 所以这段时间继续画上一次画出去的候选页。段在等结果时数字键、翻页和鼠标点候选都不起作用(`focused_resolved`),
/// 画旧页只是为了版面不动;卡片会把这页调暗。已经解析完却确实没有候选的段,如实画成空的。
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

/// 分段画面 → 现有的 `PinyinView`:适配层和候选卡片不用改就能画出来(预编辑里光标所在的段显示拼音,
/// 其余段显示选中的文字;候选页是光标所在段的)。多拼音后端的来源信息(`sources`、`lanes`)这一层没有。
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
        // 又打了一个字母:光标那一段在等结果,候选页是空的。
        let mut waiting = pinyin(&[], 2);
        hold_page(&mut held, &view(SegmentState::Pending), &mut waiting);
        assert_eq!(waiting.page.texts, ["你", "尼"], "等结果时画上一页,版面不缩");
        assert_eq!(waiting.page.snapshot, 1);
        // 新结果到了:画新的,并记住它。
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
        assert!(none.page.texts.is_empty(), "已经解析完却没有候选:如实画成空的");
        let mut later = pinyin(&[], 3);
        hold_page(&mut held, &view(SegmentState::Pending), &mut later);
        assert!(later.page.texts.is_empty(), "空过之后不再倒回更早的一页");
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
        assert!(next.page.texts.is_empty(), "上一段组合的候选不能带到下一段组合");
    }
}
