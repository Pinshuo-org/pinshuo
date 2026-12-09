//! 分段流式拼音组合的纯状态机(决策 0021),没有 I/O、没有时钟、不依赖任何输入法框架。
//!
//! 组合是**分段列表**:一段是用户在两个空格之间连续打的字母。按键立刻改本地状态(本地回显),并产出 [`Effect`]
//! 让调用方去解析(向 Gateway 要这一段的候选)或上屏。解析结果以后到达,经 [`SegmentedComposition::resolved`]
//! 带着段 id 和修订号交回来:修订号落后(这一段之后又被编辑过)或段已不存在的结果被丢弃,所以结果可以乱序、迟到。
//!
//! 光标是 `(段下标, 段内偏移)`,偏移按字母算。段下标等于段数表示"最后一个空格之后的空位"(只有输入过尾部空格才有)。
//! 用户可以用 [`move_left`](SegmentedComposition::move_left)、[`prev_segment`](SegmentedComposition::prev_segment)、
//! [`focus_segment`](SegmentedComposition::focus_segment) 回到任何一段,在段内插入或删除字母;只有这一段被重新解析。
//!
//! 空格的含义由光标位置决定(决策 0021 第 3 条):
//! - 在最后一段的段末:关闭这一段,光标进入空位。
//! - 在段内字母之间:在这里拆成两段。
//! - 其余情况(非最后一段的两端、已有尾部空格):确认这一段(锁定),光标跳到末尾。
//!
//! 空格不上屏;上屏由 [`commit_all`](SegmentedComposition::commit_all)(回车)或
//! [`drain_committable`](SegmentedComposition::drain_committable)(窗口策略)产生。
//!
//! 这是原型:还没有接进 `pinyin.rs` 的控制器,也没有对应的协议。见决策 0021 的"实现情况"。

/// 段 id,在一次组合里唯一,不复用。
pub type SegmentId = u64;

/// 候选页大小,与 Gateway 的页大小一致(`pinyin.rs` 的数字键 1 到 5)。
pub const PAGE_SIZE: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SegmentState {
    /// 这一段的当前修订还没有解析结果:显示原始字母。
    Pending,
    /// 有解析结果,选中项是首选或后台整合给的最优项。
    Stable,
    /// 用户确认或挑选过:后到的更新不能让选中项消失。
    Locked,
}

/// 一次解析的结果。`snapshot` 只增不减:同一修订上快照号不高于已有结果的更新被忽略(与 0018 相同)。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Resolution {
    pub snapshot: u64,
    pub texts: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Segment {
    id: SegmentId,
    letters: String,
    revision: u64,
    /// 已发出、结果还没回来的最新请求的修订号。
    in_flight: Option<u64>,
    resolution: Option<Resolution>,
    chosen: usize,
    user_chosen: bool,
    confirmed: bool,
}

impl Segment {
    fn new(id: SegmentId, letters: String) -> Self {
        Self {
            id,
            letters,
            revision: 0,
            in_flight: None,
            resolution: None,
            chosen: 0,
            user_chosen: false,
            confirmed: false,
        }
    }

    pub fn id(&self) -> SegmentId {
        self.id
    }
    pub fn letters(&self) -> &str {
        &self.letters
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn resolution(&self) -> Option<&Resolution> {
        self.resolution.as_ref()
    }
    pub fn chosen(&self) -> usize {
        self.chosen
    }

    pub fn state(&self) -> SegmentState {
        if self.resolution.is_none() {
            SegmentState::Pending
        } else if self.user_chosen || self.confirmed {
            SegmentState::Locked
        } else {
            SegmentState::Stable
        }
    }

    /// 选中的候选文字;没有解析结果,或解析结果没有候选时为 `None`。
    pub fn text(&self) -> Option<&str> {
        self.resolution
            .as_ref()
            .and_then(|r| r.texts.get(self.chosen))
            .map(String::as_str)
    }

    /// 这一段在组合里显示的文字:选中的候选,没有就是原始字母(本地回显)。
    pub fn display(&self) -> &str {
        self.text().unwrap_or(&self.letters)
    }

    /// 字母变了(或刚建):作废旧结果和用户的选择,发一次新的解析请求,取代还没回来的旧请求。
    fn edited(&mut self, effects: &mut Vec<Effect>) {
        self.revision += 1;
        self.resolution = None;
        self.chosen = 0;
        self.user_chosen = false;
        self.confirmed = false;
        effects.push(Effect::Resolve {
            id: self.id,
            revision: self.revision,
            letters: self.letters.clone(),
            supersedes: self.in_flight,
        });
        self.in_flight = Some(self.revision);
    }
}

/// 状态机要调用方做的事。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// 解析这一段的字母。`supersedes` 是这一段还没回来的旧请求的修订号(可以取消排队中的请求)。
    Resolve {
        id: SegmentId,
        revision: u64,
        letters: String,
        supersedes: Option<u64>,
    },
    /// 这一段没了(删空、并入别的段、组合被清掉),它还没回来的请求不用等了。
    Cancel { id: SegmentId, revision: u64 },
    /// 把这段文字上屏。
    Commit(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Cursor {
    pub segment: usize,
    /// 段内偏移,按字母(字节,字母都是 ASCII)。
    pub offset: usize,
}

/// 上屏策略(决策 0021 第 6 条)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CommitPolicy {
    /// 只在 [`SegmentedComposition::commit_all`] 时上屏。
    #[default]
    Manual,
    /// 组合里的段超过 `n`(至少 1)个时,把最前面的、已有解析且光标不在其中的段按序上屏。
    Window(usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentView {
    pub id: SegmentId,
    pub letters: String,
    /// 不在编辑的段显示的文字(选中的候选或原始字母)。
    pub text: String,
    pub state: SegmentState,
    pub focused: bool,
}

/// 光标所在段的候选页。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidatesView {
    pub snapshot: u64,
    pub texts: Vec<String>,
    pub page_index: usize,
    pub page_count: usize,
    pub highlight_in_page: usize,
    pub total: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentedView {
    pub segments: Vec<SegmentView>,
    pub cursor: Cursor,
    /// 画给应用的预编辑:光标所在的段显示原始字母,其余段显示选中的文字,段之间一个空格。
    pub preedit: String,
    /// `preedit` 里的光标字节偏移。
    pub cursor_byte: usize,
    pub candidates: Option<CandidatesView>,
}

#[derive(Debug, Clone, Default)]
pub struct SegmentedComposition {
    segments: Vec<Segment>,
    cursor: Cursor,
    /// 最后一段后面有一个空格(用户打过空格、之后没有再删掉)。
    trailing_space: bool,
    next_id: SegmentId,
}

impl SegmentedComposition {
    pub fn new() -> Self {
        Self {
            next_id: 1,
            ..Self::default()
        }
    }

    pub fn is_empty(&self) -> bool {
        self.segments.is_empty()
    }
    pub fn segments(&self) -> &[Segment] {
        &self.segments
    }
    pub fn cursor(&self) -> Cursor {
        self.cursor
    }
    pub fn has_trailing_space(&self) -> bool {
        self.trailing_space
    }

    fn fresh_id(&mut self) -> SegmentId {
        if self.next_id == 0 {
            self.next_id = 1;
        }
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// 光标在空位(最后一个空格之后)。
    fn at_slot(&self) -> bool {
        self.cursor.segment == self.segments.len()
    }

    fn end_cursor(&self) -> Cursor {
        let n = self.segments.len();
        if n == 0 || self.trailing_space {
            Cursor {
                segment: n,
                offset: 0,
            }
        } else {
            Cursor {
                segment: n - 1,
                offset: self.segments[n - 1].letters.len(),
            }
        }
    }

    fn remove_segment(&mut self, index: usize, effects: &mut Vec<Effect>) {
        let removed = self.segments.remove(index);
        if let Some(revision) = removed.in_flight {
            effects.push(Effect::Cancel {
                id: removed.id,
                revision,
            });
        }
        if self.segments.is_empty() {
            self.trailing_space = false;
            self.cursor = Cursor::default();
        }
    }

    // -- 输入 ---------------------------------------------------------------

    /// 在光标处插入一个字母(只收 ASCII 字母,大小写不分)。光标在空位时开一个新段。
    pub fn type_letter(&mut self, c: char) -> Vec<Effect> {
        let c = c.to_ascii_lowercase();
        if !c.is_ascii_lowercase() {
            return Vec::new();
        }
        let mut effects = Vec::new();
        if self.at_slot() {
            let id = self.fresh_id();
            let mut segment = Segment::new(id, c.to_string());
            segment.edited(&mut effects);
            self.segments.push(segment);
            self.trailing_space = false;
            self.cursor = Cursor {
                segment: self.segments.len() - 1,
                offset: 1,
            };
        } else {
            let Cursor { segment, offset } = self.cursor;
            let target = &mut self.segments[segment];
            target.letters.insert(offset, c);
            target.edited(&mut effects);
            self.cursor.offset += 1;
        }
        effects
    }

    /// 空格,含义见模块文档。
    pub fn space(&mut self) -> Vec<Effect> {
        let n = self.segments.len();
        if n == 0 || self.at_slot() {
            return Vec::new(); // 空组合,或已经在尾部空格之后:连按空格不再产生新的东西
        }
        let Cursor {
            segment: si,
            offset,
        } = self.cursor;
        let len = self.segments[si].letters.len();
        let mut effects = Vec::new();
        if offset > 0 && offset < len {
            let right_letters = self.segments[si].letters.split_off(offset);
            self.segments[si].edited(&mut effects);
            let id = self.fresh_id();
            let mut right = Segment::new(id, right_letters);
            right.edited(&mut effects);
            self.segments.insert(si + 1, right);
            self.cursor = Cursor {
                segment: si + 1,
                offset: 0,
            };
        } else if si == n - 1 && offset == len && !self.trailing_space {
            self.trailing_space = true;
            self.cursor = Cursor {
                segment: n,
                offset: 0,
            };
        } else {
            self.segments[si].confirmed = true;
            self.cursor = self.end_cursor();
        }
        effects
    }

    /// 退格。空位上:删掉尾部空格;段首:删掉前面的空格,本段并入前一段;其余:删掉光标前的字母。
    pub fn backspace(&mut self) -> Vec<Effect> {
        let mut effects = Vec::new();
        let Cursor {
            segment: si,
            offset,
        } = self.cursor;
        if self.segments.is_empty() {
            return effects;
        }
        if self.at_slot() {
            self.trailing_space = false;
            self.cursor = self.end_cursor();
        } else if offset > 0 {
            self.segments[si].letters.remove(offset - 1);
            self.cursor.offset -= 1;
            self.after_letters_removed(si, &mut effects);
        } else if si > 0 {
            self.merge_with_previous(si, &mut effects);
        }
        effects
    }

    /// 向前删除。段末:删掉后面的空格(下一段并入本段;最后一段则删掉尾部空格);其余:删掉光标后的字母。
    pub fn delete(&mut self) -> Vec<Effect> {
        let mut effects = Vec::new();
        if self.segments.is_empty() || self.at_slot() {
            return effects;
        }
        let Cursor {
            segment: si,
            offset,
        } = self.cursor;
        let len = self.segments[si].letters.len();
        if offset < len {
            self.segments[si].letters.remove(offset);
            self.after_letters_removed(si, &mut effects);
        } else if si + 1 < self.segments.len() {
            self.merge_with_previous(si + 1, &mut effects);
        } else if self.trailing_space {
            self.trailing_space = false;
        }
        effects
    }

    /// 段内删掉字母之后:删空就去掉这一段,否则重新解析。
    fn after_letters_removed(&mut self, si: usize, effects: &mut Vec<Effect>) {
        if self.segments[si].letters.is_empty() {
            self.remove_segment(si, effects);
            if !self.segments.is_empty() {
                // 删掉的是最后一段:它前面的空格成了尾部空格,光标回到空位;否则光标停在后一段的段首。
                if si == self.segments.len() {
                    self.trailing_space = true;
                }
                self.cursor = Cursor {
                    segment: si,
                    offset: 0,
                };
            }
        } else {
            self.segments[si].edited(effects);
        }
    }

    /// 第 `si` 段(`si >= 1`)并入前一段:删掉它们之间的空格。光标停在接合处。
    fn merge_with_previous(&mut self, si: usize, effects: &mut Vec<Effect>) {
        let joined = self.segments[si].letters.clone();
        let join_at = self.segments[si - 1].letters.len();
        self.remove_segment(si, effects);
        let target = &mut self.segments[si - 1];
        target.letters.push_str(&joined);
        target.edited(effects);
        self.cursor = Cursor {
            segment: si - 1,
            offset: join_at,
        };
    }

    // -- 光标 ---------------------------------------------------------------

    /// 左移一个位置。段首再左移跨过空格,到前一段的段末。
    pub fn move_left(&mut self) -> bool {
        let Cursor {
            segment: si,
            offset,
        } = self.cursor;
        if self.segments.is_empty() {
            return false;
        }
        if self.at_slot() {
            self.cursor = Cursor {
                segment: si - 1,
                offset: self.segments[si - 1].letters.len(),
            };
        } else if offset > 0 {
            self.cursor.offset -= 1;
        } else if si > 0 {
            self.cursor = Cursor {
                segment: si - 1,
                offset: self.segments[si - 1].letters.len(),
            };
        } else {
            return false;
        }
        true
    }

    /// 右移一个位置。段末再右移跨过空格,到下一段的段首(或空位)。
    pub fn move_right(&mut self) -> bool {
        let Cursor {
            segment: si,
            offset,
        } = self.cursor;
        if self.segments.is_empty() || self.at_slot() {
            return false;
        }
        let n = self.segments.len();
        if offset < self.segments[si].letters.len() {
            self.cursor.offset += 1;
        } else if si + 1 < n {
            self.cursor = Cursor {
                segment: si + 1,
                offset: 0,
            };
        } else if self.trailing_space {
            self.cursor = Cursor {
                segment: n,
                offset: 0,
            };
        } else {
            return false;
        }
        true
    }

    /// 聚焦第 `index` 段(鼠标点中,或键盘按段跳转),光标在它的段末。`index` 等于段数且有尾部空格时到空位。
    pub fn focus_segment(&mut self, index: usize) -> bool {
        let n = self.segments.len();
        let target = if index < n {
            Cursor {
                segment: index,
                offset: self.segments[index].letters.len(),
            }
        } else if index == n && self.trailing_space {
            Cursor {
                segment: n,
                offset: 0,
            }
        } else {
            return false;
        };
        let changed = target != self.cursor;
        self.cursor = target;
        changed
    }

    pub fn prev_segment(&mut self) -> bool {
        let n = self.segments.len();
        if n == 0 {
            return false;
        }
        let si = self.cursor.segment;
        if si == 0 {
            return false;
        }
        self.focus_segment(si - 1)
    }

    pub fn next_segment(&mut self) -> bool {
        let si = self.cursor.segment;
        if si >= self.segments.len() {
            return false;
        }
        self.focus_segment(si + 1)
    }

    pub fn home(&mut self) -> bool {
        if self.segments.is_empty() {
            return false;
        }
        let changed = self.cursor != Cursor::default();
        self.cursor = Cursor::default();
        changed
    }

    pub fn end(&mut self) -> bool {
        if self.segments.is_empty() {
            return false;
        }
        let target = self.end_cursor();
        let changed = target != self.cursor;
        self.cursor = target;
        changed
    }

    // -- 选词 ---------------------------------------------------------------

    fn focused_resolved(&mut self) -> Option<&mut Segment> {
        let si = self.cursor.segment;
        self.segments.get_mut(si).filter(|s| s.resolution.is_some())
    }

    /// 高亮移到下一个候选(用户挑选,锁定)。
    pub fn highlight_next(&mut self) -> bool {
        let Some(segment) = self.focused_resolved() else {
            return false;
        };
        let total = segment.resolution.as_ref().map_or(0, |r| r.texts.len());
        if segment.chosen + 1 >= total {
            return false;
        }
        segment.chosen += 1;
        segment.user_chosen = true;
        true
    }

    pub fn highlight_prev(&mut self) -> bool {
        let Some(segment) = self.focused_resolved() else {
            return false;
        };
        if segment.chosen == 0 {
            return false;
        }
        segment.chosen -= 1;
        segment.user_chosen = true;
        true
    }

    /// 翻到下一页(高亮落在下一页的第一项)。
    pub fn page_down(&mut self) -> bool {
        let Some(segment) = self.focused_resolved() else {
            return false;
        };
        let total = segment.resolution.as_ref().map_or(0, |r| r.texts.len());
        let next = (segment.chosen / PAGE_SIZE + 1) * PAGE_SIZE;
        if next >= total {
            return false;
        }
        segment.chosen = next;
        segment.user_chosen = true;
        true
    }

    pub fn page_up(&mut self) -> bool {
        let Some(segment) = self.focused_resolved() else {
            return false;
        };
        let page = segment.chosen / PAGE_SIZE;
        if page == 0 {
            return false;
        }
        segment.chosen = (page - 1) * PAGE_SIZE;
        segment.user_chosen = true;
        true
    }

    /// 选光标所在段当前页的第 `row` 项(数字键或鼠标点候选)。选中即确认这一段,光标跳到末尾。
    pub fn select_in_page(&mut self, row: usize) -> bool {
        let Some(segment) = self.focused_resolved() else {
            return false;
        };
        let total = segment.resolution.as_ref().map_or(0, |r| r.texts.len());
        let index = segment.chosen / PAGE_SIZE * PAGE_SIZE + row;
        if row >= PAGE_SIZE || index >= total {
            return false;
        }
        segment.chosen = index;
        segment.user_chosen = true;
        segment.confirmed = true;
        self.cursor = self.end_cursor();
        true
    }

    // -- 解析结果 -----------------------------------------------------------

    /// 一段的解析结果到了。返回结果是否被采用。
    ///
    /// 丢弃:段已不存在;修订号不是这一段当前的(之后又被编辑过);同一修订上快照号不比已有结果高。
    /// 用户挑选过的文字不会因为后到的更新消失:在新候选里找得到就跟过去,找不到就插回原来的位置。
    pub fn resolved(&mut self, id: SegmentId, revision: u64, resolution: Resolution) -> bool {
        let Some(segment) = self.segments.iter_mut().find(|s| s.id == id) else {
            return false;
        };
        if revision != segment.revision {
            return false;
        }
        if segment.in_flight == Some(revision) {
            segment.in_flight = None;
        }
        if let Some(old) = &segment.resolution {
            if resolution.snapshot <= old.snapshot {
                return false;
            }
        }
        let pinned = if segment.user_chosen {
            segment.text().map(str::to_owned)
        } else {
            None
        };
        let mut resolution = resolution;
        match pinned {
            Some(text) => match resolution.texts.iter().position(|t| *t == text) {
                Some(index) => segment.chosen = index,
                None => {
                    let at = segment.chosen.min(resolution.texts.len());
                    resolution.texts.insert(at, text);
                    segment.chosen = at;
                }
            },
            None => segment.chosen = 0,
        }
        segment.resolution = Some(resolution);
        true
    }

    // -- 上屏和清除 ---------------------------------------------------------

    /// 回车:把整个组合上屏(没有解析结果的段上屏原始字母,与现在回车上屏拼音一致),清空。
    pub fn commit_all(&mut self) -> Vec<Effect> {
        let text: String = self.segments.iter().map(|s| s.display()).collect();
        let mut effects = self.clear();
        if !text.is_empty() {
            effects.push(Effect::Commit(text));
        }
        effects
    }

    /// Esc:丢弃整个组合。
    pub fn clear(&mut self) -> Vec<Effect> {
        let effects = self
            .segments
            .iter()
            .filter_map(|s| {
                s.in_flight
                    .map(|revision| Effect::Cancel { id: s.id, revision })
            })
            .collect();
        self.segments.clear();
        self.cursor = Cursor::default();
        self.trailing_space = false;
        effects
    }

    /// 窗口策略:按 `policy` 取出可以上屏的前缀。`Manual` 什么也不做。
    ///
    /// 只上屏有解析结果的段,且光标不在它们里面、也不在它们之前(光标回到某段时,它和它之后的段都不会被上屏)。
    pub fn drain_committable(&mut self, policy: CommitPolicy) -> Vec<Effect> {
        let CommitPolicy::Window(limit) = policy else {
            return Vec::new();
        };
        let limit = limit.max(1);
        let mut text = String::new();
        while self.segments.len() > limit
            && self.cursor.segment > 0
            && self.segments[0].resolution.is_some()
        {
            text.push_str(self.segments[0].display());
            self.segments.remove(0);
            self.cursor.segment -= 1;
        }
        if text.is_empty() {
            Vec::new()
        } else {
            vec![Effect::Commit(text)]
        }
    }

    // -- 画面 ---------------------------------------------------------------

    pub fn view(&self) -> SegmentedView {
        let n = self.segments.len();
        let mut preedit = String::new();
        let mut cursor_byte = 0;
        let mut segments = Vec::with_capacity(n);
        for (i, segment) in self.segments.iter().enumerate() {
            if i > 0 {
                preedit.push(' ');
            }
            let focused = i == self.cursor.segment;
            if focused {
                cursor_byte = preedit.len() + self.cursor.offset;
                preedit.push_str(&segment.letters);
            } else {
                preedit.push_str(segment.display());
            }
            segments.push(SegmentView {
                id: segment.id,
                letters: segment.letters.clone(),
                text: segment.display().to_owned(),
                state: segment.state(),
                focused,
            });
        }
        if self.trailing_space {
            preedit.push(' ');
        }
        if self.at_slot() {
            cursor_byte = preedit.len();
        }
        let candidates = self
            .segments
            .get(self.cursor.segment)
            .and_then(|s| s.resolution.as_ref().map(|r| (s, r)))
            .filter(|(_, r)| !r.texts.is_empty())
            .map(|(s, r)| {
                let total = r.texts.len();
                let page_index = s.chosen / PAGE_SIZE;
                let start = page_index * PAGE_SIZE;
                CandidatesView {
                    snapshot: r.snapshot,
                    texts: r.texts[start..(start + PAGE_SIZE).min(total)].to_vec(),
                    page_index,
                    page_count: total.div_ceil(PAGE_SIZE),
                    highlight_in_page: s.chosen - start,
                    total,
                }
            });
        SegmentedView {
            segments,
            cursor: self.cursor,
            preedit,
            cursor_byte,
            candidates,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 假解析器:字母 → 候选。词典里没有的,候选是大写的字母(便于看出来)。
    fn lookup(letters: &str) -> Vec<String> {
        let table: &[(&str, &[&str])] = &[
            ("ni", &["你", "尼", "泥"]),
            ("hao", &["好", "号", "浩"]),
            ("nihao", &["你好", "拟好"]),
            ("ma", &["吗", "妈", "马", "骂", "麻", "码", "蚂"]),
            ("nih", &["你h"]),
            ("n", &["嗯", "你"]),
        ];
        table
            .iter()
            .find(|(k, _)| *k == letters)
            .map(|(_, v)| v.iter().map(|s| s.to_string()).collect())
            .unwrap_or_else(|| vec![letters.to_uppercase()])
    }

    /// 取出 `Resolve` 请求,按调用方指定的顺序交回结果,模拟乱序和迟到。
    #[derive(Default)]
    struct Pending(Vec<(SegmentId, u64, String)>);

    impl Pending {
        fn take(&mut self, effects: Vec<Effect>) -> Vec<Effect> {
            let mut rest = Vec::new();
            for effect in effects {
                match effect {
                    Effect::Resolve {
                        id,
                        revision,
                        letters,
                        ..
                    } => self.0.push((id, revision, letters)),
                    other => rest.push(other),
                }
            }
            rest
        }
        /// 把积压的请求按 `order`(下标)答复,返回被采用的个数。
        fn answer(
            &mut self,
            c: &mut SegmentedComposition,
            order: &[usize],
            snapshot: u64,
        ) -> usize {
            order
                .iter()
                .filter(|&&i| {
                    let (id, revision, letters) = self.0[i].clone();
                    c.resolved(
                        id,
                        revision,
                        Resolution {
                            snapshot,
                            texts: lookup(&letters),
                        },
                    )
                })
                .count()
        }
        fn answer_all(&mut self, c: &mut SegmentedComposition, snapshot: u64) -> usize {
            let order: Vec<usize> = (0..self.0.len()).collect();
            let used = self.answer(c, &order, snapshot);
            self.0.clear();
            used
        }
    }

    fn type_str(c: &mut SegmentedComposition, p: &mut Pending, text: &str) {
        for ch in text.chars() {
            if ch == ' ' {
                let rest = p.take(c.space());
                assert!(rest.is_empty());
            } else {
                let rest = p.take(c.type_letter(ch));
                assert!(rest.is_empty());
            }
        }
    }

    fn texts(c: &SegmentedComposition) -> Vec<String> {
        c.segments()
            .iter()
            .map(|s| s.display().to_owned())
            .collect()
    }

    #[test]
    fn letters_echo_locally_before_any_answer() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "nihao");
        let view = c.view();
        assert_eq!(view.preedit, "nihao", "没有任何应答时显示原始字母");
        assert_eq!(view.cursor_byte, 5);
        assert_eq!(c.segments()[0].state(), SegmentState::Pending);
        assert!(view.candidates.is_none());
        assert_eq!(p.0.len(), 5, "每个字母一次解析请求");
    }

    #[test]
    fn stale_answers_are_dropped_and_the_latest_wins_in_any_order() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "nihao");
        // 请求下标 0..4 对应修订 1..5;最新的先到,旧的后到。
        let used = p.answer(&mut c, &[4, 3, 0, 2, 1], 1);
        assert_eq!(used, 1, "只有最新修订被采用");
        assert_eq!(texts(&c), vec!["你好"]);
        assert_eq!(c.segments()[0].state(), SegmentState::Stable);
    }

    #[test]
    fn supersedes_names_the_unanswered_request() {
        let mut c = SegmentedComposition::new();
        let first = c.type_letter('n');
        let second = c.type_letter('i');
        assert_eq!(first.len(), 1);
        match (&first[0], &second[0]) {
            (
                Effect::Resolve {
                    revision: r1,
                    supersedes: None,
                    ..
                },
                Effect::Resolve {
                    revision: r2,
                    supersedes: Some(s),
                    ..
                },
            ) => {
                assert_eq!(s, r1, "第二个请求取代第一个");
                assert!(r2 > r1);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn space_closes_the_last_segment_and_the_next_letter_starts_a_new_one() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "ni hao");
        assert_eq!(c.segments().len(), 2);
        assert_eq!(c.segments()[0].letters(), "ni");
        assert_eq!(c.segments()[1].letters(), "hao");
        // 乱序答复:后一段先到。
        p.answer_all(&mut c, 1);
        assert_eq!(texts(&c), vec!["你", "好"]);
        assert_eq!(
            c.view().preedit,
            "你 hao",
            "光标所在段显示原始字母,其余显示选中的文字"
        );
    }

    #[test]
    fn trailing_space_gives_an_empty_slot_that_backspace_removes() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "ni ");
        assert!(c.has_trailing_space());
        assert_eq!(
            c.cursor(),
            Cursor {
                segment: 1,
                offset: 0
            }
        );
        assert_eq!(c.view().preedit, "ni ");
        assert!(c.space().is_empty(), "连按空格不再产生新的东西");
        assert!(c.backspace().is_empty());
        assert!(!c.has_trailing_space());
        assert_eq!(
            c.cursor(),
            Cursor {
                segment: 0,
                offset: 2
            },
            "退格只删空格,字母还在"
        );
        assert_eq!(c.segments()[0].letters(), "ni");
    }

    #[test]
    fn editing_one_segment_leaves_the_others_untouched() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "ni hao ma");
        p.answer_all(&mut c, 1);
        let before: Vec<(SegmentId, u64)> = c
            .segments()
            .iter()
            .map(|s| (s.id(), s.revision()))
            .collect();
        // 回到第一段,在 "ni" 后面补一个字母:只有这一段重新解析。
        assert!(c.focus_segment(0));
        let effects = p.take(c.type_letter('h'));
        assert!(effects.is_empty());
        assert_eq!(p.0.len(), 1, "只发出一个解析请求");
        assert_eq!(p.0[0].2, "nih");
        assert_eq!(c.segments()[0].state(), SegmentState::Pending);
        for (segment, (_, revision)) in c.segments().iter().zip(&before).skip(1) {
            assert_eq!(segment.revision(), *revision, "其余段修订号不变");
            assert_eq!(segment.state(), SegmentState::Stable, "其余段的结果保留");
        }
        assert_eq!(texts(&c), vec!["nih", "好", "吗"]);
    }

    #[test]
    fn typing_in_the_middle_of_a_segment() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "nhao");
        assert!(c.home());
        assert!(c.move_right());
        p.take(c.type_letter('i'));
        assert_eq!(c.segments()[0].letters(), "nihao");
        assert_eq!(
            c.cursor(),
            Cursor {
                segment: 0,
                offset: 2
            }
        );
        assert_eq!(c.view().cursor_byte, 2);
    }

    #[test]
    fn space_in_the_middle_splits_the_segment() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "nihao");
        p.answer_all(&mut c, 1);
        assert_eq!(texts(&c), vec!["你好"]);
        assert!(c.home());
        for _ in 0..2 {
            assert!(c.move_right());
        }
        let effects = c.space();
        let resolves: Vec<_> = effects
            .iter()
            .filter_map(|e| match e {
                Effect::Resolve { letters, .. } => Some(letters.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(resolves, vec!["ni", "hao"], "两段都重新解析");
        assert_eq!(c.segments().len(), 2);
        assert_eq!(
            c.cursor(),
            Cursor {
                segment: 1,
                offset: 0
            }
        );
        assert!(c
            .segments()
            .iter()
            .all(|s| s.state() == SegmentState::Pending));
    }

    #[test]
    fn backspace_at_a_segment_start_merges_with_the_previous_one() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "ni hao");
        let hao_id = c.segments()[1].id();
        let hao_revision = c.segments()[1].revision();
        for _ in 0..3 {
            assert!(c.move_left());
        }
        assert_eq!(
            c.cursor(),
            Cursor {
                segment: 1,
                offset: 0
            }
        );
        let effects = c.backspace();
        assert_eq!(c.segments().len(), 1);
        assert_eq!(c.segments()[0].letters(), "nihao");
        assert_eq!(
            c.cursor(),
            Cursor {
                segment: 0,
                offset: 2
            },
            "光标停在接合处"
        );
        assert!(
            effects.contains(&Effect::Cancel {
                id: hao_id,
                revision: hao_revision
            }),
            "并入的那一段还没回来的请求被取消:{effects:?}"
        );
        assert!(effects
            .iter()
            .any(|e| matches!(e, Effect::Resolve { letters, .. } if letters == "nihao")));
    }

    #[test]
    fn forward_delete_at_a_segment_end_merges_the_next_segment() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "ni hao");
        p.answer_all(&mut c, 1);
        assert!(c.focus_segment(0));
        p.take(c.delete());
        assert_eq!(c.segments().len(), 1);
        assert_eq!(c.segments()[0].letters(), "nihao");
        assert_eq!(
            c.cursor(),
            Cursor {
                segment: 0,
                offset: 2
            }
        );
    }

    #[test]
    fn deleting_the_last_letter_removes_the_segment() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "ni h");
        assert_eq!(c.segments().len(), 2);
        let effects = c.backspace();
        assert_eq!(c.segments().len(), 1, "第二段删空就没了");
        assert!(effects.iter().any(|e| matches!(e, Effect::Cancel { .. })));
        assert!(c.has_trailing_space(), "它前面的空格成了尾部空格");
        assert_eq!(
            c.cursor(),
            Cursor {
                segment: 1,
                offset: 0
            },
            "光标回到空位"
        );
        assert_eq!(c.view().preedit, "ni ");
    }

    #[test]
    fn deleting_a_middle_segment_keeps_the_cursor_at_the_next_segment_start() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "ni h ma");
        assert!(c.focus_segment(1));
        c.backspace();
        assert_eq!(c.segments().len(), 2);
        assert_eq!(
            c.cursor(),
            Cursor {
                segment: 1,
                offset: 0
            }
        );
        assert_eq!(c.segments()[1].letters(), "ma");
    }

    #[test]
    fn emptying_the_whole_composition() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "n");
        let effects = c.backspace();
        assert!(c.is_empty());
        assert!(matches!(effects[..], [Effect::Cancel { .. }]));
        assert_eq!(c.cursor(), Cursor::default());
        assert!(c.backspace().is_empty());
        assert!(!c.move_left() && !c.move_right() && !c.home() && !c.end());
    }

    #[test]
    fn cursor_walks_across_segment_boundaries_and_the_trailing_slot() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "ni hao ");
        let mut seen = vec![c.cursor()];
        while c.move_left() {
            seen.push(c.cursor());
        }
        let expected = [
            (2, 0),
            (1, 3),
            (1, 2),
            (1, 1),
            (1, 0),
            (0, 2),
            (0, 1),
            (0, 0),
        ];
        let expected: Vec<Cursor> = expected
            .iter()
            .map(|&(segment, offset)| Cursor { segment, offset })
            .collect();
        assert_eq!(seen, expected);
        let mut back = vec![c.cursor()];
        while c.move_right() {
            back.push(c.cursor());
        }
        let mut reversed = expected.clone();
        reversed.reverse();
        assert_eq!(back, reversed, "右移走回同一条路");
    }

    #[test]
    fn segment_jumps_home_and_end() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "ni hao ma");
        assert!(c.prev_segment());
        assert_eq!(
            c.cursor(),
            Cursor {
                segment: 1,
                offset: 3
            }
        );
        assert!(c.prev_segment());
        assert_eq!(
            c.cursor(),
            Cursor {
                segment: 0,
                offset: 2
            }
        );
        assert!(!c.prev_segment());
        assert!(c.next_segment());
        assert!(c.home());
        assert_eq!(c.cursor(), Cursor::default());
        assert!(c.end());
        assert_eq!(
            c.cursor(),
            Cursor {
                segment: 2,
                offset: 2
            }
        );
        assert!(!c.next_segment(), "最后一段、没有尾部空格:没有下一段");
        assert!(!c.focus_segment(3));
    }

    #[test]
    fn choosing_a_candidate_locks_the_segment_and_survives_later_updates() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "ni hao");
        p.answer_all(&mut c, 1);
        assert!(c.focus_segment(0));
        let page = c.view().candidates.expect("光标段有候选");
        assert_eq!(page.texts, vec!["你", "尼", "泥"]);
        assert!(c.select_in_page(1));
        assert_eq!(c.segments()[0].display(), "尼");
        assert_eq!(c.segments()[0].state(), SegmentState::Locked);
        assert_eq!(
            c.cursor(),
            Cursor {
                segment: 1,
                offset: 3
            },
            "选中即确认并跳到末尾"
        );

        // 同一修订上后到的更新:候选顺序变了,用户选的"尼"跟着走。
        let seg = &c.segments()[0];
        let (id, rev) = (seg.id(), seg.revision());
        let updated = Resolution {
            snapshot: 2,
            texts: vec!["泥".into(), "你".into(), "尼".into(), "拟".into()],
        };
        assert!(c.resolved(id, rev, updated));
        assert_eq!(c.segments()[0].display(), "尼");
        // 选中的文字不在新候选里:插回原来的位置,不会消失。
        let gone = Resolution {
            snapshot: 3,
            texts: vec!["泥".into(), "你".into(), "拟".into()],
        };
        assert!(c.resolved(id, rev, gone));
        assert_eq!(c.segments()[0].display(), "尼");
        // 快照号不升的更新被忽略。
        assert!(!c.resolved(
            id,
            rev,
            Resolution {
                snapshot: 3,
                texts: vec!["x".into()]
            }
        ));
        assert_eq!(c.segments()[0].display(), "尼");
    }

    #[test]
    fn editing_a_locked_segment_drops_the_choice() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "ni ");
        p.answer_all(&mut c, 1);
        assert!(c.focus_segment(0));
        assert!(c.select_in_page(2));
        assert_eq!(c.segments()[0].display(), "泥");
        assert!(c.focus_segment(0));
        p.take(c.type_letter('h'));
        assert_eq!(c.segments()[0].state(), SegmentState::Pending);
        assert_eq!(c.segments()[0].display(), "nih", "字母变了,原来的选择作废");
    }

    #[test]
    fn highlight_pages_and_digit_selection() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "ma");
        p.answer_all(&mut c, 1);
        let view = c.view();
        let page = view.candidates.expect("有候选");
        assert_eq!((page.page_index, page.page_count, page.total), (0, 2, 7));
        assert_eq!(page.texts.len(), 5);
        assert!(c.page_down());
        let page = c.view().candidates.expect("第二页");
        assert_eq!((page.page_index, page.highlight_in_page), (1, 0));
        assert_eq!(page.texts, vec!["码", "蚂"]);
        assert!(!c.page_down(), "没有第三页");
        assert!(!c.select_in_page(2), "第二页只有两项");
        assert!(c.select_in_page(1));
        assert_eq!(c.segments()[0].display(), "蚂");
        assert!(c.page_up());
        assert!(c.highlight_next());
        assert!(c.highlight_prev());
    }

    #[test]
    fn space_in_a_non_last_segment_confirms_and_jumps_to_the_end() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "ni hao ma");
        p.answer_all(&mut c, 1);
        assert!(c.focus_segment(0));
        assert!(c.space().is_empty());
        assert_eq!(c.segments()[0].state(), SegmentState::Locked);
        assert_eq!(
            c.cursor(),
            Cursor {
                segment: 2,
                offset: 2
            },
            "跳到末尾"
        );
        assert_eq!(
            c.segments()[1].state(),
            SegmentState::Stable,
            "别的段不受影响"
        );
    }

    #[test]
    fn confirming_a_pending_segment_locks_it_once_the_answer_arrives() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "ni hao");
        assert!(c.focus_segment(0));
        c.space();
        assert_eq!(c.segments()[0].state(), SegmentState::Pending);
        p.answer_all(&mut c, 1);
        assert_eq!(c.segments()[0].state(), SegmentState::Locked);
    }

    #[test]
    fn enter_commits_everything_and_unanswered_segments_commit_their_letters() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "ni hao ma");
        // 只答复前两段。
        p.answer(&mut c, &[1, 3, 4, 5, 6, 7, 8][..0], 1);
        let (ni, hao) = (c.segments()[0].clone(), c.segments()[1].clone());
        c.resolved(
            ni.id(),
            ni.revision(),
            Resolution {
                snapshot: 1,
                texts: lookup("ni"),
            },
        );
        c.resolved(
            hao.id(),
            hao.revision(),
            Resolution {
                snapshot: 1,
                texts: lookup("hao"),
            },
        );
        let effects = c.commit_all();
        assert!(effects.contains(&Effect::Commit("你好ma".into())));
        assert!(
            effects.iter().any(|e| matches!(e, Effect::Cancel { .. })),
            "没回来的请求被取消"
        );
        assert!(c.is_empty());
    }

    #[test]
    fn escape_clears_and_cancels_in_flight_requests() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "ni hao");
        let effects = c.clear();
        assert_eq!(effects.len(), 2);
        assert!(effects.iter().all(|e| matches!(e, Effect::Cancel { .. })));
        assert!(c.is_empty());
        // 迟到的答复找不到段,被丢弃。
        assert_eq!(p.answer_all(&mut c, 1), 0);
    }

    #[test]
    fn a_late_answer_for_a_removed_segment_is_dropped() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "ni h");
        c.backspace();
        // 请求 3("h" 的请求)属于已删掉的段。
        let (id, revision, _) = p.0[2].clone();
        assert!(!c.resolved(
            id,
            revision,
            Resolution {
                snapshot: 1,
                texts: vec!["好".into()]
            }
        ));
    }

    #[test]
    fn window_policy_commits_the_front_but_never_under_or_after_the_cursor() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "ni hao ma ni ");
        p.answer_all(&mut c, 1);
        assert_eq!(c.segments().len(), 4);
        assert!(c.drain_committable(CommitPolicy::Manual).is_empty());

        // 光标回到第 1 段:它和它之后的都不能上屏。
        assert!(c.focus_segment(0));
        assert!(c.drain_committable(CommitPolicy::Window(2)).is_empty());
        assert_eq!(c.segments().len(), 4);

        // 光标在末尾:上屏最前面的,直到只剩 2 段。
        assert!(c.end());
        let effects = c.drain_committable(CommitPolicy::Window(2));
        assert_eq!(effects, vec![Effect::Commit("你好".into())]);
        assert_eq!(c.segments().len(), 2);
        assert_eq!(
            c.cursor(),
            Cursor {
                segment: 2,
                offset: 0
            },
            "光标下标随之左移"
        );
    }

    #[test]
    fn window_policy_waits_for_unanswered_front_segments() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "ni hao ma ");
        assert!(
            c.drain_committable(CommitPolicy::Window(1)).is_empty(),
            "最前面的段还没有解析结果"
        );
        let ni = c.segments()[0].clone();
        c.resolved(
            ni.id(),
            ni.revision(),
            Resolution {
                snapshot: 1,
                texts: lookup("ni"),
            },
        );
        let effects = c.drain_committable(CommitPolicy::Window(1));
        assert_eq!(
            effects,
            vec![Effect::Commit("你".into())],
            "后面的段没解析好,上屏停在这里"
        );
    }

    #[test]
    fn non_letters_are_ignored_and_case_is_folded() {
        let mut c = SegmentedComposition::new();
        assert!(c.type_letter('1').is_empty());
        assert!(c.type_letter('\'').is_empty());
        assert!(c.is_empty());
        c.type_letter('N');
        c.type_letter('I');
        assert_eq!(c.segments()[0].letters(), "ni");
    }

    #[test]
    fn view_reports_states_and_the_cursor_inside_the_focused_segment() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "ni hao");
        let (ni, _) = (c.segments()[0].clone(), ());
        c.resolved(
            ni.id(),
            ni.revision(),
            Resolution {
                snapshot: 1,
                texts: lookup("ni"),
            },
        );
        let view = c.view();
        assert_eq!(view.preedit, "你 hao");
        assert_eq!(view.cursor_byte, "你 hao".len(), "光标在最后一段段末");
        assert_eq!(view.segments[0].state, SegmentState::Stable);
        assert_eq!(view.segments[1].state, SegmentState::Pending);
        assert!(view.segments[1].focused && !view.segments[0].focused);
        assert!(c.move_left());
        assert_eq!(c.view().cursor_byte, "你 ha".len());
        assert!(c.focus_segment(0));
        let view = c.view();
        assert_eq!(
            view.preedit, "ni hao",
            "光标移到第一段:它显示原始字母,第二段显示自己的文字"
        );
        assert_eq!(view.cursor_byte, 2);
    }
}
