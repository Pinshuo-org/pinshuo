//! 把界面协议的 `Scene` 变成界面要显示的扁平状态。纯逻辑,不依赖 Qt,可以单独测试。

use pinshuo_proto::client::{Capability, CapabilityStatus, ServiceState, StatusReason};
use pinshuo_proto::ui::{ExitStyle, Scene};

/// 候选之间的分隔符(ASCII 单元分隔符)。QML 里用 `split("\u001f")` 拆开。
pub const CANDIDATE_SEPARATOR: char = '\u{1f}';

#[derive(Debug, Default, Clone, PartialEq)]
pub struct View {
    pub card_visible: bool,
    pub preedit: String,
    /// 当前页候选,用 `CANDIDATE_SEPARATOR` 连接。
    pub candidates: String,
    pub highlight: i32,
    pub page_index: i32,
    pub page_count: i32,
    pub run_text: String,
    /// 刚上屏的候选在页内的下标;没有为 -1。
    pub picked: i32,

    pub voice_visible: bool,
    pub voice_phase: i32,
    pub voice_level: f32,
    pub voice_draft: String,
    pub voice_outcome: i32,
    pub voice_final: String,

    pub notice_visible: bool,
    pub notice_text: String,

    pub exit_immediate: bool,
}

impl View {
    /// 没有任何面板出席。
    pub fn is_empty(&self) -> bool {
        !self.card_visible && !self.voice_visible && !self.notice_visible
    }

    pub fn from_scene(scene: &Scene) -> View {
        let mut v = View { picked: -1, exit_immediate: scene.exit == ExitStyle::Immediate as i32, ..View::default() };

        if let Some(card) = &scene.card {
            v.card_visible = true;
            v.preedit = card.preedit.clone();
            v.run_text = card.run_text.clone();
            if let Some(page) = &card.page {
                let texts: Vec<&str> = page.texts.iter().map(String::as_str).collect();
                v.candidates = texts.join(&CANDIDATE_SEPARATOR.to_string());
                // 高亮越界时落到最后一项,页为空时为 0:界面不能因为协议里的坏值而崩。
                let last = texts.len().saturating_sub(1) as u32;
                v.highlight = page.highlight_in_page.min(last) as i32;
                v.page_index = page.page_index as i32;
                v.page_count = page.page_count as i32;
            }
            if let Some(picked) = card.picked_in_page {
                v.picked = picked as i32;
            }
        }

        if let Some(voice) = &scene.voice {
            v.voice_visible = true;
            v.voice_phase = voice.phase;
            // 音量限制在 0 到 1;NaN 当作 0。
            v.voice_level = if voice.level.is_finite() { voice.level.clamp(0.0, 1.0) } else { 0.0 };
            v.voice_draft = voice.draft.clone();
            v.voice_outcome = voice.outcome;
            v.voice_final = voice.final_text.clone();
        }

        if let Some(notice) = &scene.notice {
            if let Some(status) = &notice.status {
                if let Some(text) = notice_text(status) {
                    v.notice_visible = true;
                    v.notice_text = text;
                }
            }
        }
        v
    }
}

/// 能力状态提示的文字。可用时没有提示。文字里不放任何输入内容。
pub fn notice_text(status: &CapabilityStatus) -> Option<String> {
    let what = match Capability::try_from(status.capability).unwrap_or(Capability::Unspecified) {
        Capability::Pinyin => "拼音",
        Capability::Speech => "语音",
        Capability::Unspecified => "输入",
    };
    let why = match StatusReason::try_from(status.reason).unwrap_or(StatusReason::Unspecified) {
        StatusReason::Starting => "正在启动",
        StatusReason::Restarting => "正在重启",
        StatusReason::SlowResponse => "响应较慢",
        StatusReason::DependencyMissing => "缺少依赖",
        StatusReason::Unreachable => "连不上服务",
        StatusReason::NotConfigured => "未配置",
        _ => "",
    };
    match ServiceState::try_from(status.state).unwrap_or(ServiceState::Unspecified) {
        ServiceState::Degraded => Some(if why.is_empty() { format!("{what}变慢") } else { format!("{what}变慢:{why}") }),
        ServiceState::Unavailable => Some(if why.is_empty() { format!("{what}暂不可用") } else { format!("{what}暂不可用:{why}") }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pinshuo_proto::client::{CandidatePage, SpeechPhase};
    use pinshuo_proto::ui::{CandidateCard, Notice, VoiceOutcome, VoicePanel};

    fn card(texts: &[&str], highlight: u32) -> CandidateCard {
        CandidateCard {
            preedit: "ni'hao".into(),
            cursor: 6,
            page: Some(CandidatePage {
                snapshot: 3,
                page_index: 0,
                page_count: 2,
                page_size: 5,
                total: 8,
                texts: texts.iter().map(|s| s.to_string()).collect(),
                highlight_in_page: highlight,
            }),
            run_text: "今天".into(),
            picked_in_page: None,
        }
    }

    #[test]
    fn empty_scene_has_no_panels() {
        let v = View::from_scene(&Scene::default());
        assert!(v.is_empty());
        assert_eq!(v.picked, -1);
    }

    #[test]
    fn card_maps_candidates_highlight_and_run() {
        let scene = Scene { seq: 1, card: Some(card(&["你好", "拟好", "你号"], 1)), ..Scene::default() };
        let v = View::from_scene(&scene);
        assert!(v.card_visible && !v.is_empty());
        assert_eq!(v.candidates, "你好\u{1f}拟好\u{1f}你号");
        assert_eq!((v.highlight, v.page_index, v.page_count), (1, 0, 2));
        assert_eq!(v.preedit, "ni'hao");
        assert_eq!(v.run_text, "今天");
    }

    #[test]
    fn out_of_range_highlight_is_clamped() {
        let v = View::from_scene(&Scene { card: Some(card(&["你好", "拟好"], 9)), ..Scene::default() });
        assert_eq!(v.highlight, 1);
        let v = View::from_scene(&Scene { card: Some(card(&[], 4)), ..Scene::default() });
        assert_eq!(v.highlight, 0);
    }

    #[test]
    fn between_words_card_has_only_run_text() {
        let between = CandidateCard { run_text: "今天天气".into(), ..CandidateCard::default() };
        let v = View::from_scene(&Scene { card: Some(between), ..Scene::default() });
        assert!(v.card_visible);
        assert!(v.preedit.is_empty() && v.candidates.is_empty());
        assert_eq!(v.run_text, "今天天气");
    }

    #[test]
    fn picked_index_is_kept_including_zero() {
        let mut c = card(&["你好"], 0);
        c.picked_in_page = Some(0);
        assert_eq!(View::from_scene(&Scene { card: Some(c), ..Scene::default() }).picked, 0);
    }

    #[test]
    fn voice_level_is_clamped_and_nan_is_zero() {
        let panel = |level: f32| VoicePanel {
            phase: SpeechPhase::Listening as i32,
            level,
            draft: String::new(),
            outcome: VoiceOutcome::Unspecified as i32,
            final_text: String::new(),
        };
        let level = |l: f32| View::from_scene(&Scene { voice: Some(panel(l)), ..Scene::default() }).voice_level;
        assert_eq!(level(2.5), 1.0);
        assert_eq!(level(-1.0), 0.0);
        assert_eq!(level(f32::NAN), 0.0);
        assert_eq!(level(0.25), 0.25);
    }

    #[test]
    fn notice_only_shows_for_degraded_or_unavailable() {
        let status = |state: ServiceState, reason: StatusReason| CapabilityStatus {
            capability: Capability::Speech as i32,
            state: state as i32,
            reason: reason as i32,
            detail: String::new(),
            usable: state != ServiceState::Unavailable,
        };
        assert_eq!(notice_text(&status(ServiceState::Available, StatusReason::None)), None);
        assert_eq!(notice_text(&status(ServiceState::Degraded, StatusReason::SlowResponse)).as_deref(), Some("语音变慢:响应较慢"));
        assert_eq!(notice_text(&status(ServiceState::Unavailable, StatusReason::Failed)).as_deref(), Some("语音暂不可用"));
        let scene = Scene { notice: Some(Notice { status: Some(status(ServiceState::Unavailable, StatusReason::Restarting)) }), ..Scene::default() };
        let v = View::from_scene(&scene);
        assert!(v.notice_visible);
        assert_eq!(v.notice_text, "语音暂不可用:正在重启");
    }

    #[test]
    fn exit_style_immediate_is_recorded() {
        let v = View::from_scene(&Scene { exit: ExitStyle::Immediate as i32, ..Scene::default() });
        assert!(v.exit_immediate);
        assert!(!View::from_scene(&Scene::default()).exit_immediate);
    }
}
