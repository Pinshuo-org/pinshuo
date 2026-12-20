//! Data types shared by the modules of the frontend core (pinyin results, candidate pages, call results, the pinyin state shown to the user).
//! Corresponds to the C++ `pinyin-client.h` (`CandidatePageView`, `PinyinReply`, `CallResult`) and `pinyin-view.h` (`PinyinView`, `CaretRect`).

use pinshuo_proto::client::{ClientErrorCode, PinyinOutcome, PreferredReason};

/// One channel of a multi-pinyin-backend setup (decision 0014 / ADR 0014).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Lane {
    pub engine_id: String,
    /// Still taking part in this composition.
    pub active: bool,
}

/// Frontend copy of `CandidatePage`. `texts` holds only the current page (the Gateway decides how many per page; `page_size` echoes it).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CandidatePageView {
    pub snapshot: u64,
    pub page_index: u32,
    pub page_count: u32,
    pub page_size: u32,
    pub total: u32,
    pub texts: Vec<String>,
    pub highlight_in_page: u32,
    /// Source information from a multi-pinyin-backend setup; empty for a single backend. `sources` is valid only if its length equals `texts`; a length mismatch is treated as absent.
    pub sources: Vec<Vec<String>>,
    pub lanes: Vec<Lane>,
    pub preferred: PreferredReason,
    /// Parallel to `texts`: picture id for a picture candidate, empty for a text candidate (ADR 0067).
    pub picture_ids: Vec<String>,
}

/// Frontend copy of `PinyinResult`.
#[derive(Debug, Clone)]
pub struct PinyinReply {
    pub outcome: PinyinOutcome,
    pub commit_text: String,
    /// Valid only for `Committed` (mutually exclusive with `commit_text`): id of the picture to paste (ADR 0067).
    pub commit_image: String,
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
            commit_image: String::new(),
            preedit: String::new(),
            cursor: 0,
            has_page: false,
            page: CandidatePageView::default(),
            composition_lost: false,
        }
    }
}

/// Result of one call.
/// - `Ok`: a business result was obtained (including pinyin results such as UNHANDLED and COMPOSING).
/// - `Transport`: a gRPC-level failure: cannot connect, timeout, backend disconnected, etc.
/// - `Business`: the Gateway returned a `ClientError` (e.g. `CAPABILITY_UNAVAILABLE`, `UNKNOWN_SESSION`).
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
    /// Contains only the method name and status or error code, not recognized text, pinyin, or the Gateway's error description (for logs).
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

/// Pinyin state shown to the user; shared by the pinyin controller and the candidate card view.
#[derive(Debug, Clone)]
pub struct PinyinView {
    pub composing: bool,
    pub preedit: String,
    /// Byte offset, within `preedit`.
    pub cursor: u32,
    /// Current page, given by the Gateway; paging and highlighting are both decided by the Gateway.
    pub page: CandidatePageView,
    /// Whether the system's own preedit and candidate window should be drawn right now. False when the UI helper process has confirmed that the candidate card is shown (and can replace the system UI):
    /// the adapter then does not draw preedit or candidate window (same even if `composing` is true); the card draws them instead. True when the helper is unavailable or has not confirmed.
    pub system_ui: bool,
    /// Segment bar of streaming segmented input (decision 0021 / ADR 0021); empty for synchronous composition. When non-empty, the candidate card draws a row of segments below the preedit and accepts mouse input.
    pub segments: Vec<SegmentChip>,
}

impl Default for PinyinView {
    fn default() -> Self {
        Self { composing: false, preedit: String::new(), cursor: 0, page: CandidatePageView::default(), system_ui: true, segments: Vec::new() }
    }
}

/// A mouse click by the user on the candidate card (streaming segmented input). The card checks that it drew the latest card before passing the click to the controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CardPick {
    /// Segment n of the segment bar (index into `PinyinView.segments`).
    Segment(usize),
    /// Row n of the candidate page (index within the page).
    Row(usize),
}

/// One segment in the segment bar. `text` is input content: it is only drawn on the card and never goes to logs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SegmentChip {
    /// A resolved segment is the selected candidate; otherwise it is the pinyin letters.
    pub text: String,
    /// The current revision of this segment already has a resolved result.
    pub resolved: bool,
    /// The segment under the cursor; the candidate page belongs to it.
    pub focused: bool,
}

/// Caret rectangle in global logical pixels, origin at the top-left of the virtual desktop (coordinate convention of the contract `protocol/ui/ui.proto`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct CaretRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}
