//! 前端核心里各模块共用的数据类型(拼音结果、候选页、调用结果、画给用户看的拼音状态)。
//! 对应 C++ 的 `pinyin-client.h`(`CandidatePageView`、`PinyinReply`、`CallResult`)和 `pinyin-view.h`(`PinyinView`、`CaretRect`)。

use pinshuo_proto::client::{ClientErrorCode, PinyinOutcome, PreferredReason};

/// 多拼音后端的一条通道(决策 0014)。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Lane {
    pub engine_id: String,
    /// 这一段组合里仍在参与。
    pub active: bool,
}

/// `CandidatePage` 的前端副本。`texts` 只有当前页(Gateway 决定每页多少个,`page_size` 回显)。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CandidatePageView {
    pub snapshot: u64,
    pub page_index: u32,
    pub page_count: u32,
    pub page_size: u32,
    pub total: u32,
    pub texts: Vec<String>,
    pub highlight_in_page: u32,
    /// 多拼音后端的来源信息;单后端时为空。`sources` 与 `texts` 等长才有效,长度不符当作没有。
    pub sources: Vec<Vec<String>>,
    pub lanes: Vec<Lane>,
    pub preferred: PreferredReason,
}

/// `PinyinResult` 的前端副本。
#[derive(Debug, Clone)]
pub struct PinyinReply {
    pub outcome: PinyinOutcome,
    pub commit_text: String,
    pub preedit: String,
    pub cursor: u32,
    pub has_page: bool,
    pub page: CandidatePageView,
    pub composition_lost: bool,
}

impl Default for PinyinReply {
    fn default() -> Self {
        Self {
            outcome: PinyinOutcome::Unhandled,
            commit_text: String::new(),
            preedit: String::new(),
            cursor: 0,
            has_page: false,
            page: CandidatePageView::default(),
            composition_lost: false,
        }
    }
}

/// 一次调用的结果。
/// - `Ok`:拿到了业务结果(包括 UNHANDLED、COMPOSING 等拼音结果)。
/// - `Transport`:gRPC 层失败:连不上、超时、后端断开等。
/// - `Business`:Gateway 返回了 `ClientError`(例如 `CAPABILITY_UNAVAILABLE`、`UNKNOWN_SESSION`)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallKind {
    Ok,
    Transport,
    Business,
}

#[derive(Debug, Clone)]
pub struct CallResult {
    pub kind: CallKind,
    pub error_code: ClientErrorCode,
    /// 只含方法名与状态码或错误码,不含识别文字、拼音和 Gateway 的错误说明(日志用)。
    pub detail: String,
}

impl CallResult {
    pub fn ok() -> Self {
        Self { kind: CallKind::Ok, error_code: ClientErrorCode::Unspecified, detail: String::new() }
    }
    pub fn is_ok(&self) -> bool {
        self.kind == CallKind::Ok
    }
}

/// 画给用户看的拼音状态,拼音控制器和候选卡片视图共用。
#[derive(Debug, Clone)]
pub struct PinyinView {
    pub composing: bool,
    pub preedit: String,
    /// 字节偏移,在 `preedit` 范围内。
    pub cursor: u32,
    /// 当前页,由 Gateway 给出;翻页和高亮都由 Gateway 决定。
    pub page: CandidatePageView,
    /// 系统自带的预编辑和候选窗此刻要不要画。界面辅助进程确认显示了候选卡片(并且能取代系统界面)时为假:
    /// 适配层这时不画预编辑和候选窗(`composing` 为真也一样),卡片替它们画。辅助进程不可用或没确认时为真。
    pub system_ui: bool,
    /// 流式分段输入(决策 0021)的分段条;同步组合为空。非空时候选卡片在预编辑下面画一排段,并且接收鼠标。
    pub segments: Vec<SegmentChip>,
}

impl Default for PinyinView {
    fn default() -> Self {
        Self { composing: false, preedit: String::new(), cursor: 0, page: CandidatePageView::default(), system_ui: true, segments: Vec::new() }
    }
}

/// 用户在候选卡上用鼠标点的东西(流式分段输入)。卡片校验过它画的是不是最新的那一张,才转给控制器。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CardPick {
    /// 分段条的第 n 段(`PinyinView.segments` 的下标)。
    Segment(usize),
    /// 候选页的第 n 行(页内下标)。
    Row(usize),
}

/// 分段条里的一段。`text` 属于输入内容:只给卡片画,不进日志。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SegmentChip {
    /// 已解析的段是选中的候选,否则是拼音字母。
    pub text: String,
    /// 这一段的当前修订已有解析结果。
    pub resolved: bool,
    /// 光标所在的段;候选页是它的。
    pub focused: bool,
}

/// 光标矩形,全局逻辑像素,原点在虚拟桌面左上角(契约 `protocol/ui/ui.proto` 的坐标约定)。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct CaretRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}
