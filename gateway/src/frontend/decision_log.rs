//! 决策事件的采集点(决策 0049):把"一次决策"记进导出缓冲(`crate::export`)。
//!
//! 各处理路径只调用这里的函数,不直接拼协议消息。没开导出(配置里没有 `export_listen`)时,每个函数第一步就返回,
//! 连载荷也不构造。写缓冲不阻塞、不失败,所以不会影响候选返回。
//!
//! - 拼音:选词前拍一张快照(预编辑字母、候选列表、各候选的来源),选词成功上屏后才记;失败、取消的不记。
//!   输入框类型为敏感(`st.no_learn`)的组合不记。
//! - 语音:每种选定方式一个函数入口,`SpeechSelection` 标明是人确认的、各路一致、倒计时自动选用、点了某一路,还是单引擎。
//! - 更正:上屏后紧接着的退格撤销了选词,记一条 `Correction` 指向那次决策的 `seq`。
//!
//! 记下的内容是用户的输入记录:这里不写日志;调用方的日志只含数量和状态。

use std::time::Duration;

use pinshuo_proto::client as pb;
use pinshuo_proto::ingest::{
    decision_event::Payload, Correction, CorrectionKind, PinyinCandidate, PinyinDecision, SpeechDecision, SpeechLane,
    SpeechSelection,
};

use super::pinyin_merge::{Merged, Origin};
use super::session::{Core, SessionState};

/// 一次拼音选词的快照里最多带多少个候选(含被选中的)。
const SHOWN_MAX: usize = 10;

/// 选词之前拍下的快照。上屏成功后用 [`PinyinSnapshot::commit`] 补上结果并记入缓冲。
pub(super) struct PinyinSnapshot {
    letters: String,
    rank: u32,
    consumed: u32,
    sources: Vec<String>,
    from_personal_lexicon: bool,
    shown: Vec<PinyinCandidate>,
    backends_total: u32,
}

impl PinyinSnapshot {
    /// 多拼音后端的选词:`merged` 是融合后的全表,`index` 是被选中的下标,`ids` 是组合开始时的后端列表(`Source.lane` 的下标)。
    /// 没开导出或输入框敏感时返回 `None`。
    pub fn multi(
        core: &Core,
        st: &SessionState,
        letters: &str,
        merged: &[Merged],
        index: usize,
        ids: &[String],
        backends_total: usize,
    ) -> Option<Self> {
        if !recording(core, st) {
            return None;
        }
        let chosen = merged.get(index)?;
        let names = |m: &Merged| -> Vec<String> {
            m.sources.iter().filter_map(|s| ids.get(s.lane).cloned()).collect()
        };
        // 被选中的一项一定要在 shown 里:选在 SHOWN_MAX 之后时,把前 SHOWN_MAX - 1 项和它放在一起。
        let mut shown: Vec<PinyinCandidate> = merged
            .iter()
            .take(SHOWN_MAX)
            .map(|m| PinyinCandidate { text: m.text.clone(), consumed: m.consumed, sources: names(m) })
            .collect();
        if index >= SHOWN_MAX {
            shown.truncate(SHOWN_MAX - 1);
            shown.push(PinyinCandidate { text: chosen.text.clone(), consumed: chosen.consumed, sources: names(chosen) });
        }
        Some(Self {
            letters: letters.to_string(),
            rank: index as u32,
            consumed: chosen.consumed,
            sources: names(chosen),
            from_personal_lexicon: chosen.origin == Origin::Lexicon,
            shown,
            backends_total: backends_total as u32,
        })
    }

    /// 单拼音后端的选词:`texts` 是引擎的全表候选,`index` 是被选中的下标,`engine` 是这个后端的 id(取不到就是空)。
    /// 引擎不报消耗的字母数,上屏后由预编辑剩余的字母数反推,见 [`PinyinSnapshot::commit`]。
    pub fn single(core: &Core, st: &SessionState, letters: &str, texts: &[String], index: usize, engine: &str) -> Option<Self> {
        if !recording(core, st) {
            return None;
        }
        let sources: Vec<String> = (!engine.is_empty()).then(|| engine.to_string()).into_iter().collect();
        let mut shown: Vec<PinyinCandidate> = texts
            .iter()
            .take(SHOWN_MAX)
            .map(|text| PinyinCandidate { text: text.clone(), consumed: 0, sources: sources.clone() })
            .collect();
        if index >= SHOWN_MAX {
            if let Some(text) = texts.get(index) {
                shown.truncate(SHOWN_MAX - 1);
                shown.push(PinyinCandidate { text: text.clone(), consumed: 0, sources: sources.clone() });
            }
        }
        Some(Self {
            letters: letters.to_string(),
            rank: index as u32,
            consumed: 0,
            sources,
            from_personal_lexicon: false,
            shown,
            backends_total: 1,
        })
    }

    /// 选词的结果出来了。只有上屏了(`COMMITTED`)才记;记下后把 `seq` 留在会话里,给紧接着的退格撤销用。
    pub fn commit(self, core: &Core, st: &mut SessionState, result: &pb::PinyinResult) {
        st.last_decision_seq = None;
        if result.code != pb::PinyinOutcome::Committed as i32 {
            return;
        }
        // 引擎没报消耗字母数(consumed 为 0)时,由"预编辑原有字母数 减 剩余字母数"反推。
        let consumed = if self.consumed != 0 {
            self.consumed
        } else {
            let left = super::pinyin_multi::letters(&result.preedit).len();
            self.letters.len().saturating_sub(left) as u32
        };
        let payload = PinyinDecision {
            letters: self.letters,
            text: result.commit_text.clone(),
            consumed,
            rank: self.rank,
            sources: self.sources,
            from_personal_lexicon: self.from_personal_lexicon,
            shown: self.shown,
            backends_total: self.backends_total,
        };
        st.last_decision_seq = core.record_decision(|| Payload::Pinyin(payload));
    }
}

/// 上屏后紧接着的退格撤销了选词:记一条更正,指向最近那次拼音决策。取走 `last_decision_seq`,同一次决策不会被更正两次。
pub(super) fn undone_by_backspace(core: &Core, st: &mut SessionState) {
    if let Some(target_seq) = st.last_decision_seq.take() {
        core.record_decision(|| {
            Payload::Correction(Correction {
                target_seq,
                kind: CorrectionKind::UndoneByBackspace as i32,
                text: String::new(),
                chosen_engines: Vec::new(),
            })
        });
    }
}

/// 一段语音的最终选定。`lanes` 是各引擎自己的结果(引擎 id,文字),只在开了导出时才构造。
pub(super) fn speech(
    core: &Core,
    selection: SpeechSelection,
    text: &str,
    chosen_engines: &[String],
    deliberation: Option<Duration>,
    lanes: impl FnOnce() -> Vec<(String, String)>,
) -> Option<u64> {
    let seq = core.record_decision(|| {
        Payload::Speech(SpeechDecision {
            lanes: lanes().into_iter().map(|(engine_id, text)| SpeechLane { engine_id, text }).collect(),
            text: text.to_string(),
            chosen_engines: chosen_engines.to_vec(),
            selection: selection as i32,
            deliberation_ms: deliberation.map_or(0, |d| d.as_millis().min(u128::from(u32::MAX)) as u32),
        })
    });
    // 记在最近一次选择上,重新打开选择卡后改选时,更正事件靠它指回这条决策。
    if let Some(last) = core.last_choice().as_mut() {
        last.decision_seq = seq;
    }
    seq
}

/// 重新打开的选择卡上人改选了一项:记一条更正,指向这段语音原来的决策,带上新选的文字和引擎。
/// 原来的决策没有记下来(导出当时没开、或被取消)时不记,因为更正没有可指的对象。
pub(super) fn rechosen(core: &Core, target_seq: Option<u64>, text: &str, chosen_engines: &[String]) {
    let Some(target_seq) = target_seq else { return };
    core.record_decision(|| {
        Payload::Correction(Correction {
            target_seq,
            kind: CorrectionKind::Rechosen as i32,
            text: text.to_string(),
            chosen_engines: chosen_engines.to_vec(),
        })
    });
}

fn recording(core: &Core, st: &SessionState) -> bool {
    core.export.is_some() && !st.no_learn
}
