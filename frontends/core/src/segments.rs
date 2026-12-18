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

use std::borrow::Cow;

use crate::syllables;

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
    /// 与 `texts` 等长,每项是选中这个候选后消耗的字母数(决策 0047)。小于这一段字母数的只吃前缀。
    /// 空(后端或旧 Gateway 没报)、长度不符、某项为 0 或超过字母数:都按整段处理,见 [`Resolution::normalize`]。
    pub consumed: Vec<u32>,
}

impl Resolution {
    /// 整理 `consumed`,使它与 `texts` 等长、每项在 1 到字母数之间;不合规的按整段。
    ///
    /// 后备推断:后端没报消耗字数时,Gateway 把候选都当整段。字母能干净地切成 `m` 个音节(没有打了一半的尾巴),
    /// 候选又全是汉字、只有 `n < m` 个字时,它不可能拼出全部字母(一个字一个音节,`m` 是最少的音节数),
    /// 按前 `n` 个音节算它的消耗,选中时剩下的字母另起一段(决策 0047)。含英文、标点或更长的词(预测)不动。
    fn normalize(&mut self, letters: &str) {
        let total = letters.len();
        let whole = u32::try_from(total).unwrap_or(u32::MAX);
        if self.consumed.len() != self.texts.len() {
            self.consumed = vec![whole; self.texts.len()];
        }
        for c in &mut self.consumed {
            if *c == 0 || *c > whole {
                *c = whole;
            }
        }
        let split = syllables::split(letters);
        if split.syllables.is_empty() || !split.tail.is_empty() {
            return;
        }
        for (text, c) in self.texts.iter().zip(self.consumed.iter_mut()) {
            if *c != whole || !syllables::all_han(text) {
                continue;
            }
            let n = text.chars().count();
            if n < split.syllables.len() {
                *c = u32::try_from(split.syllables[n - 1].end).unwrap_or(whole);
            }
        }
    }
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
    /// 整句精修(决策 0046 第 8 条)给这一段的候选:整句解析里能和左右已确认的文字接上的那一截。排在候选页最前面。
    refined: Vec<String>,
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
            refined: Vec::new(),
        }
    }

    /// 把整句精修的候选并进这一段的候选页:它们在最前面,其余照旧(去重)。用户挑选过的文字仍是选中项,否则选首项。
    fn merge_refined(&mut self) {
        if self.refined.is_empty() {
            return;
        }
        let Some(resolution) = self.resolution.as_mut() else {
            return;
        };
        let whole = u32::try_from(self.letters.len()).unwrap_or(u32::MAX);
        let pinned = if self.user_chosen {
            resolution
                .texts
                .get(self.chosen)
                .cloned()
                .zip(resolution.consumed.get(self.chosen).copied())
        } else {
            None
        };
        let mut texts = self.refined.clone();
        let mut consumed = vec![whole; texts.len()];
        for (text, &c) in resolution.texts.iter().zip(&resolution.consumed) {
            let seen = texts.iter().zip(&consumed).any(|(t, &k)| t == text && k == c);
            if !seen {
                texts.push(text.clone());
                consumed.push(c);
            }
        }
        self.chosen = pinned
            .and_then(|(p, c)| {
                texts
                    .iter()
                    .zip(&consumed)
                    .position(|(t, &k)| *t == p && k == c)
            })
            .unwrap_or(0);
        resolution.texts = texts;
        resolution.consumed = consumed;
    }

    /// 从一段已有的文字切出来的段(决策 0046):带着那段文字作为"用户选中"的结果,马上要去向后端要候选;
    /// 候选到了以后选中项仍是这段文字(见 [`SegmentedComposition::resolved`] 对用户挑选的保护)。
    /// `confirmed` 为真:这一段已经消化,状态是锁定;为假:它是接下来要改的那一块。
    fn seeded(
        id: SegmentId,
        letters: String,
        text: String,
        confirmed: bool,
        effects: &mut Vec<Effect>,
    ) -> Self {
        let mut segment = Self::new(id, letters);
        segment.revision = 1;
        segment.in_flight = Some(1);
        segment.resolution = Some(Resolution {
            snapshot: 0,
            texts: vec![text],
            consumed: vec![u32::try_from(segment.letters.len()).unwrap_or(u32::MAX)],
        });
        segment.user_chosen = true;
        segment.confirmed = confirmed;
        effects.push(Effect::Resolve {
            id,
            revision: 1,
            letters: segment.letters.clone(),
            supersedes: None,
        });
        segment
    }

    /// 给这一段装上一份现成的候选(都整段对得上它的字母)。
    fn consumed_fill(&mut self, texts: Vec<String>, snapshot: u64) {
        let whole = u32::try_from(self.letters.len()).unwrap_or(u32::MAX);
        self.resolution = Some(Resolution {
            snapshot,
            consumed: vec![whole; texts.len()],
            texts,
        });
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

    /// 选中的候选消耗了几个字母(决策 0047);没有解析结果时是整段。
    pub fn chosen_consumed(&self) -> usize {
        self.consumed_at(self.chosen)
    }

    /// 第 `index` 个候选消耗的字母数;没报、不合规都是整段。
    fn consumed_at(&self, index: usize) -> usize {
        let len = self.letters.len();
        self.resolution
            .as_ref()
            .and_then(|r| r.consumed.get(index))
            .map(|&c| c as usize)
            .filter(|&c| c > 0 && c < len)
            .unwrap_or(len)
    }

    /// 选中的候选只吃了这一段字母的前缀(剩下的字母还没有文字)。
    pub fn is_partial(&self) -> bool {
        self.text().is_some() && self.chosen_consumed() < self.letters.len()
    }

    /// 这一段在组合里显示的文字:选中的候选,没有就是原始字母(本地回显)。选中的候选只吃前缀时,
    /// 后面接着没吃掉的字母,上屏也一样,不让字母凭空消失(决策 0047)。
    pub fn display(&self) -> Cow<'_, str> {
        match self.text() {
            None => Cow::Borrowed(&self.letters),
            Some(text) if !self.is_partial() => Cow::Borrowed(text),
            Some(text) => Cow::Owned(format!("{text}{}", &self.letters[self.chosen_consumed()..])),
        }
    }

    /// 字母变了(或刚建):作废旧结果和用户的选择,发一次新的解析请求,取代还没回来的旧请求。
    fn edited(&mut self, effects: &mut Vec<Effect>) {
        self.revision += 1;
        self.resolution = None;
        self.chosen = 0;
        self.user_chosen = false;
        self.confirmed = false;
        self.refined.clear();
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

/// 卡片分段条上的一格(决策 0046)。没开自动切块时每段一格,与 `segments` 一一对应;开了以后,
/// 能按字对齐的段每个字一格,点哪一格就把哪个字隔出来改。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChipView {
    pub text: String,
    pub resolved: bool,
    pub focused: bool,
    /// 这一格属于第几段。
    pub segment: usize,
    /// 这一格是那一段里的第几个字;`None` 表示整段一格。
    pub chunk: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentedView {
    pub segments: Vec<SegmentView>,
    pub chips: Vec<ChipView>,
    pub cursor: Cursor,
    /// 画给应用的预编辑:光标所在的段显示原始字母,其余段显示选中的文字,段之间一个空格。
    pub preedit: String,
    /// `preedit` 里的光标字节偏移。
    pub cursor_byte: usize,
    pub candidates: Option<CandidatesView>,
}

/// 一次整句精修(决策 0046 第 8 条):被改的那一块旁边都是已确认的段时,把整句的字母也发去解析,
/// 回来的整句候选里,左边是左侧已确认的文字、右边是右侧已确认的文字的,中间那一截就是这一块在上下文里的候选。
#[derive(Debug, Clone)]
struct Refine {
    /// 请求用的段号(从组合的段号里取,不对应任何一段)。
    id: SegmentId,
    revision: u64,
    snapshot: u64,
    /// 结果已经回来(不用再取消)。
    done: bool,
    /// 被改的那一段。
    target: SegmentId,
    /// 请求发出时被改那一段的字母(用来核对中间那一截能对上几个音节)。
    letters: String,
    left: String,
    right: String,
}

#[derive(Debug, Clone, Default)]
pub struct SegmentedComposition {
    segments: Vec<Segment>,
    cursor: Cursor,
    /// 最后一段后面有一个空格(用户打过空格、之后没有再删掉)。
    trailing_space: bool,
    next_id: SegmentId,
    /// 自动切块(决策 0046):已解析的段按"一字一音节"对齐,画面按字分格,点一个字把它隔出来。默认关。
    auto_chunk: bool,
    refine: Option<Refine>,
}

impl SegmentedComposition {
    pub fn new() -> Self {
        Self {
            next_id: 1,
            ..Self::default()
        }
    }

    /// 打开或关闭自动切块。只影响画面和点选;已有的段不变。
    pub fn set_auto_chunk(&mut self, on: bool) {
        self.auto_chunk = on;
    }

    pub fn auto_chunk(&self) -> bool {
        self.auto_chunk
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
            let finished = self.auto_chunk
                && self.segments[segment].confirmed
                && offset == self.segments[segment].letters.len();
            if finished {
                // 面板输入:光标在已确认(选中过)的段末,新字母另起一段,前面的选择不再被重新判断(决策 0047)。
                let id = self.fresh_id();
                let mut next = Segment::new(id, c.to_string());
                next.edited(&mut effects);
                self.segments.insert(segment + 1, next);
                self.cursor = Cursor {
                    segment: segment + 1,
                    offset: 1,
                };
            } else {
                let target = &mut self.segments[segment];
                target.letters.insert(offset, c);
                target.edited(&mut effects);
                self.cursor.offset += 1;
            }
        }
        self.plan_refine(&mut effects);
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
        self.plan_refine(&mut effects);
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
        self.plan_refine(&mut effects);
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

    /// 选光标所在段当前页的第 `row` 项(数字键或鼠标点候选)。没有这一项时返回 `None`,什么也不变。
    ///
    /// 选中整段候选即确认这一段,光标跳到末尾。选中的候选只吃了前缀(`consumed` 小于字母数)时,这一段按
    /// 它吃掉的字母数拆成两段:左段带着选中的文字锁定,不再被重新判断;剩下的字母成为新的右段,光标落在它的末尾,
    /// 接着打字或选词只影响右段(决策 0047)。要执行的事(右段的解析请求等)在返回值里。
    pub fn select_in_page(&mut self, row: usize) -> Option<Vec<Effect>> {
        let si = self.cursor.segment;
        let segment = self.focused_resolved()?;
        let total = segment.resolution.as_ref().map_or(0, |r| r.texts.len());
        let index = segment.chosen / PAGE_SIZE * PAGE_SIZE + row;
        if row >= PAGE_SIZE || index >= total {
            return None;
        }
        segment.chosen = index;
        segment.user_chosen = true;
        let used = segment.consumed_at(index);
        if used < segment.letters.len() {
            return Some(self.split_after_pick(si, used));
        }
        segment.confirmed = true;
        self.cursor = self.end_cursor();
        Some(Vec::new())
    }

    /// 面板输入(自动切块开着)下选词之后:所有段都已确认、有文字、没有剩下的字母(选中的候选吃完了全部拼音)时,
    /// 整个组合直接上屏,不必再按空格。其他情况(没开自动切块、还有没确认的段或剩下的字母)什么也不做。
    /// 只在 [`select_in_page`](Self::select_in_page) 真的选中了一项之后调用;经典路径和普通流式模式不走这条。
    pub fn commit_if_complete(&mut self) -> Vec<Effect> {
        let complete = self.auto_chunk
            && !self.segments.is_empty()
            && self
                .segments
                .iter()
                .all(|s| s.confirmed && s.text().is_some() && !s.is_partial());
        if complete {
            self.commit_all()
        } else {
            Vec::new()
        }
    }

    /// 第 `si` 段选中了一个只吃前 `used` 个字母的候选:拆成左右两段(见 [`select_in_page`](Self::select_in_page))。
    /// 左段用原来候选里同样吃 `used` 个字母的那些(整段对得上它的字母),不用再向后端要;右段向后端要候选。
    fn split_after_pick(&mut self, si: usize, used: usize) -> Vec<Effect> {
        let old = self.segments.remove(si);
        let mut effects = Vec::new();
        if let Some(revision) = old.in_flight {
            effects.push(Effect::Cancel {
                id: old.id,
                revision,
            });
        }
        let resolution = old.resolution.unwrap_or_default();
        let (mut texts, mut chosen) = (Vec::new(), 0);
        for (i, text) in resolution.texts.iter().enumerate() {
            if resolution.consumed.get(i).map(|&c| c as usize) == Some(used) {
                if i == old.chosen {
                    chosen = texts.len();
                }
                texts.push(text.clone());
            }
        }
        let left_id = self.fresh_id();
        let mut left = Segment::new(left_id, old.letters[..used].to_owned());
        left.revision = 1;
        left.consumed_fill(texts, resolution.snapshot);
        left.chosen = chosen;
        left.user_chosen = true;
        left.confirmed = true;
        let right_id = self.fresh_id();
        let mut right = Segment::new(right_id, old.letters[used..].to_owned());
        right.edited(&mut effects);
        let right_len = right.letters.len();
        self.segments.insert(si, left);
        self.segments.insert(si + 1, right);
        self.cursor = Cursor {
            segment: si + 1,
            offset: right_len,
        };
        self.plan_refine(&mut effects);
        effects
    }

    // -- 解析结果 -----------------------------------------------------------

    /// 一段的解析结果到了。返回结果是否被采用。
    ///
    /// 丢弃:段已不存在;修订号不是这一段当前的(之后又被编辑过);同一修订上快照号不比已有结果高。
    /// 用户挑选过的文字不会因为后到的更新消失:在新候选里找得到就跟过去,找不到就插回原来的位置。
    pub fn resolved(&mut self, id: SegmentId, revision: u64, resolution: Resolution) -> bool {
        if self.refine.as_ref().is_some_and(|r| r.id == id) {
            return self.refine_resolved(revision, resolution);
        }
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
            segment
                .text()
                .map(str::to_owned)
                .map(|text| (text, segment.chosen_consumed() as u32))
        } else {
            None
        };
        let mut resolution = resolution;
        resolution.normalize(&segment.letters);
        match pinned {
            Some((text, used)) => {
                let found = resolution
                    .texts
                    .iter()
                    .zip(&resolution.consumed)
                    .position(|(t, &c)| *t == text && c == used);
                match found {
                    Some(index) => segment.chosen = index,
                    None => {
                        let at = segment.chosen.min(resolution.texts.len());
                        resolution.texts.insert(at, text);
                        resolution.consumed.insert(at, used);
                        segment.chosen = at;
                    }
                }
            }
            None => segment.chosen = 0,
        }
        segment.resolution = Some(resolution);
        segment.merge_refined();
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

    /// 面板输入下的回车:把打的原始字母当英文直接上屏(各段的字母连起来,不管有没有解析结果),清空。
    pub fn commit_raw(&mut self) -> Vec<Effect> {
        let text: String = self.segments.iter().map(|s| s.letters.as_str()).collect();
        let mut effects = self.clear();
        if !text.is_empty() {
            effects.push(Effect::Commit(text));
        }
        effects
    }

    /// Esc:丢弃整个组合。
    pub fn clear(&mut self) -> Vec<Effect> {
        let mut effects: Vec<Effect> = self
            .segments
            .iter()
            .filter_map(|s| {
                s.in_flight
                    .map(|revision| Effect::Cancel { id: s.id, revision })
            })
            .collect();
        if let Some(r) = self.refine.take() {
            if !r.done {
                effects.push(Effect::Cancel {
                    id: r.id,
                    revision: r.revision,
                });
            }
        }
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
            text.push_str(&self.segments[0].display());
            self.segments.remove(0);
            self.cursor.segment -= 1;
        }
        if text.is_empty() {
            Vec::new()
        } else {
            vec![Effect::Commit(text)]
        }
    }

    // -- 整句精修(决策 0046 第 8 条) -------------------------------------------

    /// 这次编辑该不该发一个整句精修请求,发的话是什么:自动切块开着、光标所在的段刚被编辑(`effects` 里有它的解析请求)、
    /// 它的字母切得完整、其余每一段都是锁定的有文字的段、整句字母不超过协议的 64 个。
    fn refine_plan(
        &self,
        effects: &[Effect],
    ) -> Option<(SegmentId, String, String, String, String)> {
        if !self.auto_chunk || self.segments.len() < 2 {
            return None;
        }
        let index = self.cursor.segment;
        let mid = self.segments.get(index)?;
        effects
            .iter()
            .find(|e| matches!(e, Effect::Resolve { id, .. } if *id == mid.id))?;
        let split = syllables::split(&mid.letters);
        if split.syllables.is_empty() || !split.tail.is_empty() {
            return None;
        }
        let (mut left, mut right, mut letters) = (String::new(), String::new(), String::new());
        for (i, segment) in self.segments.iter().enumerate() {
            letters.push_str(&segment.letters);
            if i == index {
                continue;
            }
            if segment.state() != SegmentState::Locked || segment.is_partial() {
                return None;
            }
            let text = segment.text()?;
            if i < index {
                left.push_str(text);
            } else {
                right.push_str(text);
            }
        }
        (letters.len() <= 64).then(|| (mid.id, letters, left, right, mid.letters.clone()))
    }

    /// 按 [`refine_plan`](Self::refine_plan) 发出、取代或取消整句精修请求。
    fn plan_refine(&mut self, effects: &mut Vec<Effect>) {
        match self.refine_plan(effects) {
            Some((target, sentence, left, right, letters)) => {
                let (id, revision, supersedes) = match self.refine.take() {
                    Some(old) => (
                        old.id,
                        old.revision + 1,
                        (!old.done).then_some(old.revision),
                    ),
                    None => (self.fresh_id(), 1, None),
                };
                effects.push(Effect::Resolve {
                    id,
                    revision,
                    letters: sentence,
                    supersedes,
                });
                self.refine = Some(Refine {
                    id,
                    revision,
                    snapshot: 0,
                    done: false,
                    target,
                    letters,
                    left,
                    right,
                });
            }
            None => {
                if let Some(old) = self.refine.take() {
                    if !old.done {
                        effects.push(Effect::Cancel {
                            id: old.id,
                            revision: old.revision,
                        });
                    }
                }
            }
        }
    }

    /// 整句精修的结果到了:取整句候选里"左边是左侧文字、右边是右侧文字、中间一截能对上被改那一段的字母"的,
    /// 把中间那一截并进被改那一段的候选页最前面。返回候选页是否变了。
    fn refine_resolved(&mut self, revision: u64, resolution: Resolution) -> bool {
        let Some(refine) = self.refine.as_mut() else {
            return false;
        };
        if revision != refine.revision || resolution.snapshot <= refine.snapshot {
            return false;
        }
        refine.snapshot = resolution.snapshot;
        refine.done = true;
        let (target, left, right, letters) = (
            refine.target,
            refine.left.clone(),
            refine.right.clone(),
            refine.letters.clone(),
        );
        let mut middles: Vec<String> = Vec::new();
        for text in &resolution.texts {
            let Some(rest) = text.strip_prefix(left.as_str()) else {
                continue;
            };
            let Some(middle) = rest.strip_suffix(right.as_str()) else {
                continue;
            };
            if !middle.is_empty()
                && syllables::align(&letters, middle).is_some()
                && !middles.iter().any(|m| m == middle)
            {
                middles.push(middle.to_owned());
            }
        }
        let Some(segment) = self.segments.iter_mut().find(|s| s.id == target) else {
            return false;
        };
        if middles.is_empty() || middles == segment.refined {
            return false;
        }
        segment.refined = middles;
        segment.merge_refined();
        segment.resolution.is_some()
    }

    // -- 自动切块(决策 0046) -------------------------------------------------

    /// 第 `index` 段按字对齐的结果:有解析结果、选中项全是汉字、字母恰好切成同样多的音节。至少两个字才算(一个字就是整段)。
    fn chunks_of(&self, index: usize) -> Option<Vec<syllables::Chunk>> {
        let segment = self.segments.get(index)?;
        if segment.is_partial() {
            return None;
        }
        let chunks = syllables::align(&segment.letters, segment.text()?)?;
        (chunks.len() >= 2).then_some(chunks)
    }

    /// 分段条上每一格对应的(段下标,段里第几个字)。没开自动切块时每段一格。
    fn chip_targets(&self) -> Vec<(usize, Option<usize>)> {
        let mut targets = Vec::new();
        for index in 0..self.segments.len() {
            match self.auto_chunk.then(|| self.chunks_of(index)).flatten() {
                Some(chunks) => targets.extend((0..chunks.len()).map(|k| (index, Some(k)))),
                None => targets.push((index, None)),
            }
        }
        targets
    }

    /// 鼠标点中分段条的第 `chip` 格。没开自动切块时就是 [`focus_segment`](Self::focus_segment)。
    /// 点中的是某段里的一个字:把它隔出来(见 [`isolate`](Self::isolate));点中整段一格:聚焦那一段。
    /// 返回(光标或段有没有变,要执行的事)。
    pub fn pick_chip(&mut self, chip: usize) -> (bool, Vec<Effect>) {
        if !self.auto_chunk {
            return (self.focus_segment(chip), Vec::new());
        }
        match self.chip_targets().get(chip).copied() {
            Some((index, Some(chunk))) => {
                let effects = self.isolate(index, chunk);
                (!effects.is_empty(), effects)
            }
            Some((index, None)) => (self.focus_segment(index), Vec::new()),
            None => (self.focus_segment(chip), Vec::new()),
        }
    }

    /// 把第 `index` 段里的第 `chunk` 个字隔出来(决策 0046):这一段按字拆成左、中、右三段,左右两段带着原来的文字锁定,
    /// 中间那个字成为光标所在的段,马上去要它自己的候选(选中项仍是原来的字),用户可以直接改它的拼音。
    /// 左右两段也各要一次候选,以后点进去就能换词;选中项不会因此变。没有解析结果、不能按字对齐或下标越界时什么也不做。
    pub fn isolate(&mut self, index: usize, chunk: usize) -> Vec<Effect> {
        let Some(chunks) = self.chunks_of(index) else {
            return Vec::new();
        };
        if chunk >= chunks.len() {
            return Vec::new();
        }
        let old = self.segments.remove(index);
        let text = old.text().unwrap_or_default().to_owned();
        let mut effects = Vec::new();
        if let Some(revision) = old.in_flight {
            effects.push(Effect::Cancel {
                id: old.id,
                revision,
            });
        }
        let mid = &chunks[chunk];
        // (字母范围, 文字范围, 已消化)
        let mut pieces: Vec<(std::ops::Range<usize>, std::ops::Range<usize>, bool)> = Vec::new();
        if chunk > 0 {
            pieces.push((0..mid.letters.start, 0..mid.text.start, true));
        }
        pieces.push((mid.letters.clone(), mid.text.clone(), false));
        if chunk + 1 < chunks.len() {
            pieces.push((
                mid.letters.end..old.letters.len(),
                mid.text.end..text.len(),
                true,
            ));
        }
        let mid_position = usize::from(chunk > 0);
        let mid_len = mid.letters.len();
        for (offset, (letters, span, confirmed)) in pieces.into_iter().enumerate() {
            let id = self.fresh_id();
            let segment = Segment::seeded(
                id,
                old.letters[letters].to_owned(),
                text[span].to_owned(),
                confirmed,
                &mut effects,
            );
            self.segments.insert(index + offset, segment);
        }
        self.cursor = Cursor {
            segment: index + mid_position,
            offset: mid_len,
        };
        effects
    }

    // -- 画面 ---------------------------------------------------------------

    /// 分段条上的格子。光标所在的段:不能按字对齐时显示拼音(按音节隔开,好看出怎么切的),能对齐时每个字一格,
    /// 光标所在音节对应的字高亮。
    fn chips(&self) -> Vec<ChipView> {
        let mut chips = Vec::new();
        for (index, segment) in self.segments.iter().enumerate() {
            let focused = index == self.cursor.segment;
            match self.auto_chunk.then(|| self.chunks_of(index)).flatten() {
                Some(chunks) => {
                    let text = segment.text().unwrap_or_default();
                    let under_cursor = focused.then(|| {
                        chunks
                            .iter()
                            .position(|c| self.cursor.offset <= c.letters.end)
                            .unwrap_or(chunks.len() - 1)
                    });
                    for (k, chunk) in chunks.iter().enumerate() {
                        chips.push(ChipView {
                            text: text[chunk.text.clone()].to_owned(),
                            resolved: true,
                            focused: under_cursor == Some(k),
                            segment: index,
                            chunk: Some(k),
                        });
                    }
                }
                None => {
                    let text = if self.auto_chunk && (focused || segment.text().is_none()) {
                        spaced(&segment.letters)
                    } else {
                        segment.display().into_owned()
                    };
                    chips.push(ChipView {
                        text,
                        resolved: segment.state() != SegmentState::Pending,
                        focused,
                        segment: index,
                        chunk: None,
                    });
                }
            }
        }
        chips
    }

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
                preedit.push_str(&segment.display());
            }
            segments.push(SegmentView {
                id: segment.id,
                letters: segment.letters.clone(),
                text: segment.display().into_owned(),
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
        let chips = self.chips();
        SegmentedView {
            segments,
            chips,
            cursor: self.cursor,
            preedit,
            cursor_byte,
            candidates,
        }
    }
}

/// 字母按音节用空格隔开(`nihao` 变成 `ni hao`),没打完的尾巴接在最后。
fn spaced(letters: &str) -> String {
    let split = syllables::split(letters);
    let mut parts: Vec<&str> = split
        .syllables
        .iter()
        .map(|r| &letters[r.clone()])
        .collect();
    if !split.tail.is_empty() {
        parts.push(&letters[split.tail.clone()]);
    }
    parts.join(" ")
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
            ("shi", &["是", "世", "事"]),
            ("jie", &["界", "姐", "节"]),
            ("shijie", &["世界", "视界"]),
            ("nihaoshijie", &["你好世界", "你好视界"]),
            ("ha", &["蛤", "哈"]),
            (
                "nihashijie",
                &["你哈世界", "你蛤世界", "拟哈世界", "你哈a世界"],
            ),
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
                            ..Default::default()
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
            .map(|s| s.display().into_owned())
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
        assert!(c.select_in_page(1).is_some());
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
            ..Default::default()
        };
        assert!(c.resolved(id, rev, updated));
        assert_eq!(c.segments()[0].display(), "尼");
        // 选中的文字不在新候选里:插回原来的位置,不会消失。
        let gone = Resolution {
            snapshot: 3,
            texts: vec!["泥".into(), "你".into(), "拟".into()],
            ..Default::default()
        };
        assert!(c.resolved(id, rev, gone));
        assert_eq!(c.segments()[0].display(), "尼");
        // 快照号不升的更新被忽略。
        assert!(!c.resolved(
            id,
            rev,
            Resolution {
                snapshot: 3,
                texts: vec!["x".into()],
                ..Default::default()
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
        assert!(c.select_in_page(2).is_some());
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
        assert!(c.select_in_page(2).is_none(), "第二页只有两项");
        assert!(c.select_in_page(1).is_some());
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
                ..Default::default()
            },
        );
        c.resolved(
            hao.id(),
            hao.revision(),
            Resolution {
                snapshot: 1,
                texts: lookup("hao"),
                ..Default::default()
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
                texts: vec!["好".into()],
                ..Default::default()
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
                ..Default::default()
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
                ..Default::default()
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

    // -- 自动切块(决策 0046) -------------------------------------------------

    /// 打完 `nihaoshijie` 并让整句解析成"你好世界",光标在段末。
    fn sentence() -> (SegmentedComposition, Pending) {
        let mut c = SegmentedComposition::new();
        c.set_auto_chunk(true);
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "nihaoshijie");
        p.answer_all(&mut c, 1);
        (c, p)
    }

    fn chips(c: &SegmentedComposition) -> Vec<(String, bool)> {
        c.view()
            .chips
            .iter()
            .map(|chip| (chip.text.clone(), chip.focused))
            .collect()
    }

    #[test]
    fn auto_chunk_off_keeps_one_chip_per_segment() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "nihaoshijie");
        p.answer_all(&mut c, 1);
        let view = c.view();
        assert_eq!(view.chips.len(), 1);
        assert_eq!(view.chips[0].text, "你好世界");
        let (changed, effects) = c.pick_chip(0);
        assert!(
            !changed && effects.is_empty(),
            "点的就是光标所在的段:什么也没变"
        );
    }

    #[test]
    fn auto_chunk_shows_one_chip_per_character_of_an_aligned_segment() {
        let (c, _) = sentence();
        assert_eq!(
            chips(&c),
            vec![
                ("你".to_owned(), false),
                ("好".to_owned(), false),
                ("世".to_owned(), false),
                ("界".to_owned(), true)
            ],
            "光标在段末:最后一个字的音节高亮"
        );
    }

    #[test]
    fn pending_or_unaligned_segments_show_syllable_spaced_letters() {
        let mut c = SegmentedComposition::new();
        c.set_auto_chunk(true);
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "nihaosh");
        assert_eq!(chips(&c), vec![("ni hao sh".to_owned(), true)]);
    }

    #[test]
    fn clicking_a_character_isolates_it_with_both_sides_locked() {
        let (mut c, mut p) = sentence();
        let (changed, effects) = c.pick_chip(1); // 好
        assert!(changed);
        let rest = p.take(effects);
        assert!(rest.is_empty());
        let letters: Vec<&str> = c.segments().iter().map(|s| s.letters()).collect();
        assert_eq!(letters, ["ni", "hao", "shijie"]);
        assert_eq!(texts(&c), vec!["你", "好", "世界"], "文字原样保留");
        let states: Vec<SegmentState> = c.segments().iter().map(|s| s.state()).collect();
        assert_eq!(
            states,
            [
                SegmentState::Locked,
                SegmentState::Locked,
                SegmentState::Locked
            ]
        );
        assert!(
            c.segments()[0].confirmed && !c.segments()[1].confirmed && c.segments()[2].confirmed
        );
        assert_eq!(
            c.cursor(),
            Cursor {
                segment: 1,
                offset: 3
            },
            "光标在被隔出的这个字的拼音末尾"
        );
        assert_eq!(p.0.len(), 3, "三段各要一次候选");
    }

    #[test]
    fn isolated_pieces_keep_their_text_when_candidates_arrive() {
        let (mut c, mut p) = sentence();
        let (_, effects) = c.pick_chip(2); // 世
        p.take(effects);
        p.answer_all(&mut c, 2);
        assert_eq!(texts(&c), vec!["你好", "世", "界"]);
        let view = c.view();
        assert_eq!(
            view.candidates.unwrap().texts,
            ["是", "世", "事"],
            "光标所在的字有自己的候选页,选中项还是原来的字"
        );
    }

    #[test]
    fn editing_the_isolated_middle_leaves_the_sides_alone() {
        let (mut c, mut p) = sentence();
        let (_, effects) = c.pick_chip(1); // 好 -> 中间是 hao
        p.take(effects);
        p.answer_all(&mut c, 2);
        // 把 hao 改成 ha:退格一个字母,只重算这一段。
        let effects = c.backspace();
        assert_eq!(effects.len(), 2, "这一段自己的请求加一个整句精修请求");
        p.take(effects);
        assert_eq!(c.segments()[1].letters(), "ha");
        assert_eq!(c.segments()[1].state(), SegmentState::Pending);
        assert_eq!(c.segments()[0].text(), Some("你"));
        assert_eq!(c.segments()[2].text(), Some("世界"));
        assert_eq!(
            p.0.len(),
            2,
            "被编辑的这一段一个请求,整句精修一个请求(下面的测试看它做什么)"
        );
        assert_eq!(p.0[1].2, "nihashijie");
    }

    /// 隔出 好,把 hao 改成 ha:返回(组合,待答复的请求)。请求 0 是这一段自己的,请求 1 是整句精修。
    fn edited_middle() -> (SegmentedComposition, Pending) {
        let (mut c, mut p) = sentence();
        let (_, effects) = c.pick_chip(1);
        p.take(effects);
        p.answer_all(&mut c, 2);
        let effects = c.backspace();
        p.take(effects);
        assert_eq!(p.0.len(), 2);
        (c, p)
    }

    #[test]
    fn sentence_refinement_puts_the_in_context_candidates_first() {
        let (mut c, mut p) = edited_middle();
        // 这一段自己的候选里 蛤 在前;整句里 你哈世界 排第一,所以哈提到最前面。
        assert_eq!(p.answer(&mut c, &[0], 3), 1);
        assert_eq!(c.view().candidates.unwrap().texts, ["蛤", "哈"]);
        assert_eq!(p.answer(&mut c, &[1], 4), 1);
        let view = c.view();
        assert_eq!(view.candidates.unwrap().texts, ["哈", "蛤"]);
        assert_eq!(
            texts(&c),
            vec!["你", "哈", "世界"],
            "选中项跟着换成整句里的写法"
        );
        // 左边对不上的("拟哈世界")和中间多了字母的("你哈a世界")不算。
    }

    #[test]
    fn sentence_refinement_arriving_first_is_applied_when_the_segment_resolves() {
        let (mut c, mut p) = edited_middle();
        assert_eq!(
            p.answer(&mut c, &[1], 3),
            0,
            "这一段自己还没有候选页,整句精修的结果先存着"
        );
        assert_eq!(p.answer(&mut c, &[0], 4), 1);
        assert_eq!(c.view().candidates.unwrap().texts, ["哈", "蛤"]);
    }

    #[test]
    fn a_new_edit_supersedes_the_old_refinement_and_drops_its_late_answer() {
        let (mut c, mut p) = edited_middle();
        let effects = c.type_letter('o'); // 又改回 hao
        let supersedes: Vec<Option<u64>> = effects
            .iter()
            .filter_map(|e| match e {
                Effect::Resolve {
                    letters,
                    supersedes,
                    ..
                } if letters == "nihaoshijie" => Some(*supersedes),
                _ => None,
            })
            .collect();
        assert_eq!(supersedes, [Some(1)], "整句精修的旧修订被取代");
        p.take(effects);
        // 旧的整句结果(修订 1)迟到:丢弃。
        assert_eq!(p.answer(&mut c, &[1], 5), 0);
    }

    #[test]
    fn no_refinement_without_locked_neighbours_or_when_the_syllable_is_unfinished() {
        // 只有一段:没有邻居。
        let mut c = SegmentedComposition::new();
        c.set_auto_chunk(true);
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "nihao");
        assert_eq!(p.0.len(), 5);
        // 邻居没锁定(普通待定段):不发。
        let mut c = SegmentedComposition::new();
        c.set_auto_chunk(true);
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "ni hao");
        assert!(p.0.iter().all(|(_, _, letters)| letters.len() <= 3));
        // 邻居锁定了,但被改的这一段还有没打完的音节(sh):不发。
        let (mut c, mut p) = sentence();
        let (_, effects) = c.pick_chip(1);
        p.take(effects);
        p.0.clear();
        for ch in ['s', 'h'] {
            let effects = c.type_letter(ch);
            p.take(effects);
        }
        assert!(
            p.0.iter().all(|(_, _, letters)| letters.len() <= 8),
            "只有这一段自己的请求,没有整句"
        );
    }

    #[test]
    fn escape_cancels_a_refinement_that_is_still_out() {
        let (mut c, _p) = edited_middle();
        let effects = c.clear();
        let cancels = effects
            .iter()
            .filter(|e| matches!(e, Effect::Cancel { .. }))
            .count();
        assert!(cancels >= 2, "这一段自己的请求和整句精修的请求都要取消");
    }

    #[test]
    fn clicking_the_first_or_last_character_makes_two_segments() {
        let (mut c, mut p) = sentence();
        let (_, effects) = c.pick_chip(0); // 你
        p.take(effects);
        let letters: Vec<&str> = c.segments().iter().map(|s| s.letters()).collect();
        assert_eq!(letters, ["ni", "haoshijie"]);
        assert_eq!(c.cursor().segment, 0);
        assert_eq!(texts(&c), vec!["你", "好世界"]);

        let (mut c, mut p) = sentence();
        let (_, effects) = c.pick_chip(3); // 界
        p.take(effects);
        let letters: Vec<&str> = c.segments().iter().map(|s| s.letters()).collect();
        assert_eq!(letters, ["nihaoshi", "jie"]);
        assert_eq!(c.cursor().segment, 1);
    }

    #[test]
    fn merging_isolated_pieces_back_re_resolves_them_as_one() {
        let (mut c, mut p) = sentence();
        let (_, effects) = c.pick_chip(2); // 世
        p.take(effects);
        p.answer_all(&mut c, 2);
        // 世(shi)末尾 Delete:并入后面的界(jie),变成 shijie 一段,重新解析。
        let effects = c.delete();
        p.take(effects);
        let letters: Vec<&str> = c.segments().iter().map(|s| s.letters()).collect();
        assert_eq!(letters, ["nihao", "shijie"]);
        p.answer_all(&mut c, 3);
        assert_eq!(texts(&c), vec!["你好", "世界"]);
    }

    #[test]
    fn a_single_character_segment_is_one_chip_and_picking_it_only_focuses() {
        let (mut c, mut p) = sentence();
        let (_, effects) = c.pick_chip(0); // 你 隔出来
        p.take(effects);
        p.answer_all(&mut c, 2);
        assert!(c.focus_segment(1));
        // 现在:你 | 好世界 ;chips = 你(单字段整格) + 好 世 界
        let (changed, effects) = c.pick_chip(0);
        assert!(changed && effects.is_empty());
        assert_eq!(c.cursor().segment, 0);
    }

    #[test]
    fn unaligned_text_is_one_chip_and_cannot_be_isolated() {
        let mut c = SegmentedComposition::new();
        c.set_auto_chunk(true);
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "nih");
        p.answer_all(&mut c, 1); // 候选是 你h:不是全汉字
        assert_eq!(chips(&c).len(), 1);
        assert!(c.isolate(0, 0).is_empty());
    }
    // -- 选中只吃前缀的候选(决策 0047) ------------------------------------------

    /// 一个段 `nihaoshijie`,候选带消耗字母数:整句 11 个,"你好"吃前 5 个,"你"吃前 2 个。
    fn prefix_segment(auto_chunk: bool) -> (SegmentedComposition, Pending) {
        let mut c = SegmentedComposition::new();
        c.set_auto_chunk(auto_chunk);
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "nihaoshijie");
        let (id, revision, letters) = p.0.last().cloned().unwrap();
        assert_eq!(letters, "nihaoshijie");
        p.0.clear();
        assert!(c.resolved(
            id,
            revision,
            Resolution {
                snapshot: 1,
                texts: vec!["你好世界".into(), "你好".into(), "你".into()],
                consumed: vec![11, 5, 2],
            }
        ));
        (c, p)
    }

    fn resolve_letters(effects: &[Effect]) -> Vec<&str> {
        effects
            .iter()
            .filter_map(|e| match e {
                Effect::Resolve { letters, .. } => Some(letters.as_str()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn picking_a_prefix_candidate_splits_off_the_rest_and_typing_only_touches_the_rest() {
        for auto_chunk in [true, false] {
            let (mut c, mut p) = prefix_segment(auto_chunk);
            let effects = c.select_in_page(1).expect("第二项存在"); // 你好,吃前 5 个字母
            assert!(resolve_letters(&effects).contains(&"shijie"), "剩下的字母去向后端要候选");
            assert_eq!(c.segments().len(), 2);
            let (left, right) = (&c.segments()[0], &c.segments()[1]);
            assert_eq!((left.letters(), left.display().as_ref()), ("nihao", "你好"));
            assert_eq!(left.state(), SegmentState::Locked);
            assert_eq!((right.letters(), right.state()), ("shijie", SegmentState::Pending));
            assert_eq!(c.cursor(), Cursor { segment: 1, offset: 6 }, "光标落在剩下那段的末尾");
            let left_revision = left.revision();
            p.take(effects);

            // 接着打字:只有右段重新解析,左段的选择和修订号都不动,也不会有整串的请求。
            let effects = c.type_letter('x');
            assert_eq!(resolve_letters(&effects), vec!["shijiex"]);
            assert_eq!(c.segments().len(), 2);
            assert_eq!(c.segments()[0].display(), "你好");
            assert_eq!(c.segments()[0].revision(), left_revision);
            assert_eq!(c.segments()[1].letters(), "shijiex");
        }
    }

    #[test]
    fn the_left_piece_of_a_split_keeps_only_candidates_that_fit_its_letters() {
        let (mut c, _) = prefix_segment(true);
        c.select_in_page(1).unwrap();
        let left = c.segments()[0].resolution().unwrap();
        assert_eq!(left.texts, vec!["你好"]);
        assert_eq!(left.consumed, vec![5]);
        assert!(c.focus_segment(0));
        assert_eq!(c.view().candidates.unwrap().texts, vec!["你好"]);
    }

    #[test]
    fn picking_a_whole_candidate_does_not_split() {
        let (mut c, _) = prefix_segment(true);
        let effects = c.select_in_page(0).unwrap();
        assert!(effects.is_empty());
        assert_eq!(c.segments().len(), 1);
        assert_eq!(c.segments()[0].display(), "你好世界");
    }

    #[test]
    fn highlighting_a_prefix_candidate_never_drops_the_rest_of_the_letters() {
        let (mut c, _) = prefix_segment(true);
        assert!(c.highlight_next()); // 你好,只吃前 5 个字母
        assert_eq!(c.segments()[0].display(), "你好shijie");
        assert!(c.segments()[0].is_partial());
        assert_eq!(c.view().segments[0].text, "你好shijie");
        let effects = c.commit_all();
        assert_eq!(effects, vec![Effect::Commit("你好shijie".into())]);
    }

    #[test]
    fn a_prefix_candidate_is_not_chunked_or_used_as_refinement_context() {
        let (mut c, _) = prefix_segment(true);
        assert!(c.highlight_next());
        assert_eq!(chips(&c).len(), 1, "对不上整段的候选不按字分格");
        assert!(c.isolate(0, 0).is_empty());
    }

    #[test]
    fn typing_after_a_confirmed_segment_starts_a_new_one_only_in_panel_mode() {
        for auto_chunk in [true, false] {
            let mut c = SegmentedComposition::new();
            c.set_auto_chunk(auto_chunk);
            let mut p = Pending::default();
            type_str(&mut c, &mut p, "nihao");
            p.answer_all(&mut c, 1);
            assert!(c.select_in_page(0).is_some());
            assert_eq!(c.segments()[0].display(), "你好");
            let revision = c.segments()[0].revision();
            let effects = c.type_letter('s');
            if auto_chunk {
                assert_eq!(c.segments().len(), 2, "确认过的段不再被追加");
                assert_eq!(c.segments()[0].display(), "你好");
                assert_eq!(c.segments()[0].revision(), revision);
                assert_eq!(c.cursor(), Cursor { segment: 1, offset: 1 });
                assert_eq!(resolve_letters(&effects), vec!["s"]);
            } else {
                assert_eq!(c.segments().len(), 1, "0021:追加到同一段,选择作废");
                assert_eq!(c.segments()[0].letters(), "nihaos");
                assert_eq!(c.segments()[0].state(), SegmentState::Pending);
            }
        }
    }

    #[test]
    fn a_bad_consumed_list_is_read_as_whole_segments() {
        // 文字都不比音节少,推断也不会把它们当前缀:坏的 consumed 就是整段。
        for consumed in [vec![], vec![5], vec![0, 0, 0], vec![99, 99, 99]] {
            let mut c = SegmentedComposition::new();
            let mut p = Pending::default();
            type_str(&mut c, &mut p, "nihaoshijie");
            let (id, revision, _) = p.0.last().cloned().unwrap();
            let texts: Vec<String> = ["你好世界", "你好视界", "你好世界啊"].map(String::from).to_vec();
            assert!(c.resolved(id, revision, Resolution { snapshot: 1, texts, consumed: consumed.clone() }));
            let effects = c.select_in_page(2).unwrap();
            assert!(effects.is_empty(), "{consumed:?}");
            assert_eq!(c.segments().len(), 1, "{consumed:?}");
        }
    }

    #[test]
    fn a_later_update_keeps_a_chosen_prefix_candidate_by_text_and_length() {
        let (mut c, _) = prefix_segment(false);
        assert!(c.highlight_next()); // 你好 / 5
        let (id, revision) = (c.segments()[0].id(), c.segments()[0].revision());
        // 新结果里还有它:跟过去,连同消耗的长度。
        let texts = ["你好世界", "你好世界啊", "你好"].map(String::from).to_vec();
        assert!(c.resolved(id, revision, Resolution { snapshot: 2, texts, consumed: vec![11, 11, 5] }));
        assert_eq!((c.segments()[0].chosen(), c.segments()[0].chosen_consumed()), (2, 5));
        // 新结果里没有它:插回原来的位置,长度不丢,显示仍带着没吃掉的字母。
        let texts = vec!["你好世界".to_string()];
        assert!(c.resolved(id, revision, Resolution { snapshot: 3, texts, consumed: vec![11] }));
        assert_eq!((c.segments()[0].chosen(), c.segments()[0].chosen_consumed()), (1, 5));
        assert_eq!(c.segments()[0].display(), "你好shijie");
    }

    #[test]
    fn candidates_with_fewer_characters_than_syllables_are_read_as_prefixes_when_nothing_was_reported() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "nihaoshijie");
        let (id, revision, _) = p.0.last().cloned().unwrap();
        // 后端没报消耗字数(consumed 为空):你好 只有 2 个字,而 nihaoshijie 至少 4 个音节,它不可能吃下全部字母。
        let texts = ["你好世界", "你好", "你", "Hello", "你好世界啊"].map(String::from).to_vec();
        assert!(c.resolved(id, revision, Resolution { snapshot: 1, texts, ..Default::default() }));
        let r = c.segments()[0].resolution().unwrap();
        assert_eq!(r.consumed, vec![11, 5, 2, 11, 11], "英文和更长的预测不动");
        let effects = c.select_in_page(1).unwrap();
        assert_eq!(resolve_letters(&effects), vec!["shijie"]);
        assert_eq!(c.segments()[0].display(), "你好");
    }

    #[test]
    fn an_unfinished_syllable_or_initials_are_never_guessed_as_prefixes() {
        for letters in ["nihaosh", "nhsj"] {
            let mut c = SegmentedComposition::new();
            let mut p = Pending::default();
            type_str(&mut c, &mut p, letters);
            let (id, revision, _) = p.0.last().cloned().unwrap();
            let texts = vec!["你好".to_string()];
            assert!(c.resolved(id, revision, Resolution { snapshot: 1, texts, ..Default::default() }));
            assert!(!c.segments()[0].is_partial(), "{letters}");
        }
    }
}
