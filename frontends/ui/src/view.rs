//! 把界面协议的 `Scene` 变成界面要显示的扁平状态。纯逻辑,不依赖 Qt,可以单独测试。

use pinshuo_proto::client::{Capability, CapabilityStatus, LaneState, ServiceState, StatusReason};
use pinshuo_proto::ui::{ExitStyle, Scene, VoiceChoice, VoiceLane};
use serde_json::{json, Value};

use crate::diff;
use crate::engines;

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
    /// 多拼音后端:与 `candidates` 对齐,每个候选一项(JSON,见 `pinyin_sources_json`);单后端或没有来源信息为空。
    pub cand_sources: String,
    /// 多拼音后端:每个配置的后端一项(JSON,见 `pinyin_lanes_json`);单后端为空。
    pub pinyin_lanes: String,
    /// 多拼音后端:第一项(优选)的缘由,0 没有,1 锚定引擎的第一项,2 多数一致。
    pub pinyin_preferred: i32,
    /// 流式分段输入的分段条(JSON 数组,见 `segments_json`);没有分段(同步组合)为空。非空时卡片接收鼠标。
    pub segments: String,

    pub voice_visible: bool,
    pub voice_phase: i32,
    pub voice_level: f32,
    pub voice_draft: String,
    pub voice_outcome: i32,
    pub voice_final: String,
    /// 校验动画要的对比结果(JSON,见 `verify::segments_json`);没有草稿可比或不是"完成"为空。
    pub voice_verify: String,
    /// 多引擎:每条通道一项(JSON,见 `lanes_json`);没有通道视图为空。
    pub lanes: String,
    /// 多引擎:选择卡(JSON,见 `choice_json`);没有选择卡为空。
    pub choice: String,
    /// 多引擎:选中率条(JSON 数组,见 `record_json`);没有历史记录为空。
    pub record: String,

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
                // 至少两路(含已退出的)才是多后端;只有一条通道时不画。
                if page.lanes.len() >= 2 {
                    v.pinyin_lanes = pinyin_lanes_json(&page.lanes);
                    v.cand_sources = pinyin_sources_json(&page.sources, page.texts.len());
                    v.pinyin_preferred = if page.page_index == 0 { page.preferred.clamp(0, 2) } else { 0 };
                }
            }
            if let Some(picked) = card.picked_in_page {
                v.picked = picked as i32;
            }
            v.segments = segments_json(&card.segments);
        }

        if let Some(voice) = &scene.voice {
            v.voice_visible = true;
            v.voice_phase = voice.phase;
            // 音量限制在 0 到 1;NaN 当作 0。
            v.voice_level = if voice.level.is_finite() { voice.level.clamp(0.0, 1.0) } else { 0.0 };
            v.voice_draft = voice.draft.clone();
            v.voice_outcome = voice.outcome;
            v.voice_final = voice.final_text.clone();
            // 完成并且前端给了草稿和最终文字:界面要做校验动画(草稿与最终文字对比)。
            const ENDED: i32 = 3;
            const FINAL: i32 = 1;
            if voice.phase == ENDED && voice.outcome == FINAL && !voice.draft.trim().is_empty() && !voice.final_text.trim().is_empty() {
                v.voice_verify = crate::verify::segments_json(&crate::verify::verify_segments(voice.draft.trim(), voice.final_text.trim()));
            }
            // 多引擎:选择卡取代通道视图;通道只有一条时不是多引擎,画原来的面板。
            if let Some(choice) = &voice.choice {
                v.choice = choice_json(choice);
            } else if voice.lanes.len() >= 2 {
                v.lanes = lanes_json(&voice.lanes);
            }
            if !v.choice.is_empty() || !v.lanes.is_empty() {
                v.record = record_json(&voice.record);
            }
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

impl View {
    /// 前端收起一个还在聆听或识别的语音面板、而且是按 LINGER 收起的:最终文字已经上屏。
    /// (前端对没听清和出错发的是带结果的 ENDED 面板;取消、失焦、被拼音接管走 IMMEDIATE。
    /// 所以聆听或识别之后的 LINGER 收起只会出现在"识别完成,文字已提交"时。)
    /// `previous` 是上一个 Scene 里语音面板的 (阶段, 结果),没有语音面板为 None。
    pub fn voice_finished_by_hide(&self, previous: Option<(i32, i32)>) -> bool {
        const LISTENING: i32 = 1;
        const RECOGNIZING: i32 = 2;
        !self.voice_visible && !self.exit_immediate && matches!(previous, Some((p, _)) if p == LISTENING || p == RECOGNIZING)
    }

    /// 把语音面板改成"完成"(ENDED/FINAL)。界面自己在动画结束后收起它。
    /// 不放最终文字:前端没有在 Scene 里给它,界面也不需要。
    pub fn mark_voice_done(&mut self) {
        self.voice_visible = true;
        self.voice_phase = 3;
        self.voice_outcome = 1;
        self.voice_level = 0.0;
        self.voice_draft.clear();
        self.voice_final.clear();
        self.voice_verify.clear();
        self.lanes.clear();
        self.choice.clear();
        self.record.clear();
    }

    /// 界面此刻的状态(JSON)。截图目录里每个 Scene 写一份,测试用它检查界面拿到的数据。
    /// 文字内容属于输入,只给测试目录用,不进日志。
    pub fn state_json(&self) -> Value {
        json!({
            "card": self.card_visible,
            "sources": serde_json::from_str::<Value>(&self.cand_sources).unwrap_or(Value::Null),
            "pinyin_lanes": serde_json::from_str::<Value>(&self.pinyin_lanes).unwrap_or(Value::Null),
            "preferred": self.pinyin_preferred,
            "segments": serde_json::from_str::<Value>(&self.segments).unwrap_or(Value::Null),
            "voice": self.voice_visible,
            "phase": self.voice_phase,
            "outcome": self.voice_outcome,
            "lanes": serde_json::from_str::<Value>(&self.lanes).unwrap_or(Value::Null),
            "choice": serde_json::from_str::<Value>(&self.choice).unwrap_or(Value::Null),
            "record": serde_json::from_str::<Value>(&self.record).unwrap_or(Value::Null),
        })
    }
}

fn lane_state_name(state: i32) -> &'static str {
    match LaneState::try_from(state).unwrap_or(LaneState::Unspecified) {
        LaneState::Listening => "listen",
        LaneState::Recognizing => "recognizing",
        LaneState::Ready => "ready",
        LaneState::NoSpeech => "no_speech",
        LaneState::Failed => "failed",
        LaneState::Unspecified => "",
    }
}

/// 引擎条最多画几路。原来是 6,第 7 个拼音后端(微信输入法)被截掉了,所以放宽到 8;再多的版式要另外量过。
pub const MAX_PINYIN_LANES: usize = 8;

/// 多拼音后端的各路(JSON 数组,按配置顺序):`id`、`name`、`color`、`on`(这一段组合里是否仍在参与)。
/// 界面的"引擎条"和候选行右侧的圆点矩阵都按这个顺序排列,所以同一个引擎在每一行的同一列。
pub fn pinyin_lanes_json(lanes: &[pinshuo_proto::client::PinyinLane]) -> String {
    use pinshuo_proto::client::PinyinLaneState;
    let items: Vec<Value> = lanes
        .iter()
        .take(MAX_PINYIN_LANES)
        .map(|lane| {
            let (name, color) = engines::describe(&lane.engine_id);
            let on = PinyinLaneState::try_from(lane.state) == Ok(PinyinLaneState::Active);
            json!({"id": lane.engine_id, "name": name, "color": color, "on": on})
        })
        .collect();
    Value::Array(items).to_string()
}

/// 分段条(JSON 数组,按输入顺序):`text`、`resolved`(已有解析结果)、`focused`(光标所在的段)。
/// 没有分段返回空串(界面据此不画分段条,卡片也保持点击穿透)。不截断:点击回传的是数组下标,
/// 必须与协议里的 `segments` 下标一致;太长由界面横向滚动。至多一段高亮:协议里出现多个 focused 时只认第一个,界面不能因为坏值画出两个光标。
pub fn segments_json(segments: &[pinshuo_proto::ui::CardSegment]) -> String {
    if segments.is_empty() {
        return String::new();
    }
    let mut seen_focus = false;
    let items: Vec<Value> = segments
        .iter()
        .map(|s| {
            let focused = s.focused && !seen_focus;
            seen_focus |= focused;
            json!({"text": s.text, "resolved": s.resolved, "focused": focused})
        })
        .collect();
    Value::Array(items).to_string()
}

/// 当前页每个候选的来源(JSON 数组,与候选一一对应):`ids`(给出它的引擎标识)。
/// 数量与候选数不符时视为没有来源信息,返回空串:界面宁可不画,也不把圆点标在错的候选上。
pub fn pinyin_sources_json(sources: &[pinshuo_proto::client::CandidateSources], texts: usize) -> String {
    if sources.len() != texts {
        return String::new();
    }
    let items: Vec<Value> = sources.iter().map(|s| json!({"ids": s.engine_ids})).collect();
    Value::Array(items).to_string()
}

/// 这个 Scene 的语音面板里有没有能被鼠标点的东西:选择卡,或识别中的通道视图(至少两路)。
/// 点击带的 `scene_seq` 取最近一个这样的 Scene 的 seq,前端只认画着选择卡或通道视图的 Scene 的点击,
/// 所以这里漏掉哪一种,那一种的点击就会被前端当成过期的悄悄丢掉(决策 0028)。
pub fn voice_scene_takes_clicks(scene: &Scene) -> bool {
    scene.voice.as_ref().is_some_and(|v| v.choice.is_some() || v.lanes.len() >= 2)
}

/// 通道视图(JSON 数组,每条通道一项):`id`、`name`、`color`、`state`、`marks`([文字, "s"|"d"] 段落,"d" 为有改动)、
/// `diffs`(与其他通道的改动数,None 为共有的字太少)。
/// 有通道还在识别时按"还在说"处理:末尾的改动不标。
pub fn lanes_json(lanes: &[VoiceLane]) -> String {
    let live = lanes.iter().any(|l| matches!(LaneState::try_from(l.state), Ok(LaneState::Listening | LaneState::Recognizing)));
    let texts: Vec<&str> = lanes.iter().map(|l| l.text.as_str()).collect();
    let marks = diff::lane_marks(&texts, live);
    let items: Vec<Value> = lanes
        .iter()
        .zip(marks)
        .map(|(lane, m)| {
            let (name, color) = engines::describe(&lane.engine_id);
            let segs: Vec<Value> = m.segs.iter().map(|(t, d)| json!([t, if *d { "d" } else { "s" }])).collect();
            json!({"id": lane.engine_id, "name": name, "color": color, "state": lane_state_name(lane.state), "marks": segs, "diffs": m.diffs})
        })
        .collect();
    Value::Array(items).to_string()
}

/// 选中率条(JSON 数组,每个引擎一项):`id`、`name`、`color`、`picks`(分母)、`won`、`pct`(整数百分比;`picks` 为 0 时没有这个键,
/// 界面写"无记录",不写 0%)。没有一项有记录(Gateway 没给或全是 0)时返回空数组,界面就不画这一条,和台阶没有历史时一样。
pub fn record_json(record: &[pinshuo_proto::client::EngineRecord]) -> String {
    if record.iter().all(|r| r.picks == 0) {
        return "[]".to_string();
    }
    let items: Vec<Value> = record
        .iter()
        .take(6)
        .map(|r| {
            let (name, color) = engines::describe(&r.engine_id);
            let mut o = json!({"id": r.engine_id, "name": name, "color": color, "picks": r.picks, "won": r.won});
            if r.picks > 0 {
                let pct = ((r.won.min(r.picks) as f64 / r.picks as f64) * 100.0).round() as u32;
                o["pct"] = json!(pct);
            }
            o
        })
        .collect();
    Value::Array(items).to_string()
}

/// (最多的一项的引擎数, 全部引擎数, 是否多数一致)。多数一致:最多的一项至少占 60%,并且严格多于第二项。
fn tally(items: &[pinshuo_proto::client::SpeechChoiceItem]) -> (usize, usize, bool) {
    let mut votes: Vec<usize> = items.iter().map(|i| i.engine_ids.len()).collect();
    let total: usize = votes.iter().sum();
    votes.sort_unstable_by(|a, b| b.cmp(a));
    let top = votes.first().copied().unwrap_or(0);
    let majority = votes.get(1).is_some_and(|second| top > *second && top * 10 >= total * 6);
    (top, total, majority)
}

/// 选择卡(JSON):`rows`(每项:`name` 为引擎名连起来、`color`、`ids`、`diffs`、`fold` 和 `full` 格子)、
/// (`folds` 是各档折叠,从宽到紧,界面按卡片宽度挑第一个放得下的;`fold` 是第 0 档。)
/// `cols`(各列列宽,字数)、`aligned`、`highlight`、`auto`(倒计时到点选用的那一项的名字)、
/// `cd`/`cdTotal`(倒计时毫秒,0 为没有)、`differences`(总处数,来自 Gateway)。格子是 [kind, text],kind 为 "d" 或 "s"。
/// 另有 `autoIndex`(倒计时到点选用的项的序号)、`votes`(票数最多的一项有几个引擎)、`total`(全部有结果的引擎数)和
/// `majority`(多数一致,界面把选择卡折叠成一行,决策 0027;规则同 Gateway 的 `speech_merge::has_majority`,改一处要一起改)。
pub fn choice_json(choice: &VoiceChoice) -> String {
    let texts: Vec<&str> = choice.items.iter().map(|i| i.text.as_str()).collect();
    let layout = diff::choice_layout(&texts);
    let n = choice.items.len();
    let cell = |c: &diff::Cell| json!([if c.diff { "d" } else { "s" }, c.text]);
    // 多于三个引擎时只写前两个,再加"等 N 路"(十个引擎说同一句时,全写出来会撑坏标题行和名字列)。
    let item_name = |ids: &[String]| -> String {
        let shown = if ids.len() > 3 { 2 } else { ids.len() };
        let names = ids.iter().take(shown).map(|id| engines::describe(id).0).collect::<Vec<_>>().join(" + ");
        if shown < ids.len() { format!("{names} 等 {} 路", ids.len()) } else { names }
    };
    let rows: Vec<Value> = choice
        .items
        .iter()
        .zip(layout.rows.iter())
        .map(|(item, row)| {
            let color = item.engine_ids.first().map(|id| engines::describe(id).1).unwrap_or("#9aa0a8");
            json!({
                "name": item_name(&item.engine_ids),
                "color": color,
                "ids": item.engine_ids,
                "names": item.engine_ids.iter().map(|id| engines::describe(id).0).collect::<Vec<_>>(),
                "colors": item.engine_ids.iter().map(|id| engines::describe(id).1).collect::<Vec<_>>(),
                "diffs": row.diffs,
                "fold": row.fold.iter().map(cell).collect::<Vec<_>>(),
                "folds": row.folds.iter().map(|level| level.iter().map(cell).collect::<Vec<_>>()).collect::<Vec<_>>(),
                "full": row.full.iter().map(cell).collect::<Vec<_>>(),
            })
        })
        .collect();
    let highlight = if n == 0 { 0 } else { (choice.highlight as usize).min(n - 1) };
    let (votes, total, majority) = tally(&choice.items);
    let auto = choice.items.get(choice.auto_index as usize).map(|i| item_name(&i.engine_ids)).unwrap_or_default();
    json!({
        "rows": rows,
        "cols": layout.cols,
        "aligned": layout.aligned,
        "highlight": highlight,
        "autoIndex": if n == 0 { 0 } else { (choice.auto_index as usize).min(n - 1) },
        "votes": votes,
        "total": total,
        "majority": majority,
        "auto": auto,
        "cd": choice.countdown_ms,
        "cdTotal": choice.countdown_total_ms,
        // 重复的差异只算一处:对齐的布局里去过重的,就用它的处数(只会比 Gateway 给的少)。
        "differences": if layout.aligned && layout.repeats > 0 { layout.rows.iter().map(|r| r.diffs as u32).max().unwrap_or(0).min(choice.differences.max(1)) } else { choice.differences },
    })
    .to_string()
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
        StatusReason::Failed => "引擎失败",
        _ => "",
    };
    // 没有固定文字的原因(如请求超时,Gateway 归为 OTHER)用 detail 说明;detail 不含输入内容。
    let why = if why.is_empty() { status.detail.trim().to_string() } else { why.to_string() };
    match ServiceState::try_from(status.state).unwrap_or(ServiceState::Unspecified) {
        ServiceState::Degraded => Some(if why.is_empty() { format!("{what}变慢") } else { format!("{what}变慢：{why}") }),
        ServiceState::Unavailable => Some(if why.is_empty() { format!("{what}暂不可用") } else { format!("{what}暂不可用：{why}") }),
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
                ..Default::default()
            }),
            run_text: "今天".into(),
            picked_in_page: None,
            segments: vec![],
        }
    }

    fn seg(text: &str, resolved: bool, focused: bool) -> pinshuo_proto::ui::CardSegment {
        pinshuo_proto::ui::CardSegment { text: text.into(), resolved, focused }
    }

    #[test]
    fn a_card_without_segments_has_no_strip() {
        let scene = Scene { card: Some(card(&["你好"], 0)), ..Default::default() };
        assert_eq!(View::from_scene(&scene).segments, "");
    }

    #[test]
    fn segments_keep_order_text_state_and_the_protocol_indexes() {
        let mut c = card(&["好", "号"], 0);
        c.segments = vec![seg("你", true, false), seg("hao", false, true), seg("ma", false, false)];
        let v = View::from_scene(&Scene { card: Some(c), ..Default::default() });
        let parsed: Value = serde_json::from_str(&v.segments).unwrap();
        assert_eq!(
            parsed,
            json!([
                {"text": "你", "resolved": true, "focused": false},
                {"text": "hao", "resolved": false, "focused": true},
                {"text": "ma", "resolved": false, "focused": false},
            ])
        );
        assert_eq!(v.state_json()["segments"], parsed);
    }

    #[test]
    fn only_the_first_focused_segment_counts_and_long_strips_are_not_truncated() {
        let mut segments = vec![seg("a", false, true), seg("b", false, true)];
        segments.extend((0..60).map(|i| seg(&format!("s{i}"), true, false)));
        let parsed: Value = serde_json::from_str(&segments_json(&segments)).unwrap();
        let arr = parsed.as_array().unwrap();
        assert_eq!(arr.len(), 62, "下标要与协议一致，不截断");
        assert_eq!(arr.iter().filter(|s| s["focused"] == true).count(), 1);
        assert_eq!(arr[0]["focused"], true);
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
            lanes: Vec::new(),
            choice: None,
            record: Vec::new(),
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
        assert_eq!(notice_text(&status(ServiceState::Degraded, StatusReason::SlowResponse)).as_deref(), Some("语音变慢：响应较慢"));
        assert_eq!(notice_text(&status(ServiceState::Unavailable, StatusReason::Failed)).as_deref(), Some("语音暂不可用：引擎失败"));
        let timed_out = CapabilityStatus { detail: "请求超过 2000 毫秒未返回".into(), ..status(ServiceState::Unavailable, StatusReason::Other) };
        assert_eq!(notice_text(&timed_out).as_deref(), Some("语音暂不可用：请求超过 2000 毫秒未返回"));
        let scene = Scene { notice: Some(Notice { status: Some(status(ServiceState::Unavailable, StatusReason::Restarting)) }), ..Scene::default() };
        let v = View::from_scene(&scene);
        assert!(v.notice_visible);
        assert_eq!(v.notice_text, "语音暂不可用：正在重启");
    }

    #[test]
    fn exit_style_immediate_is_recorded() {
        let v = View::from_scene(&Scene { exit: ExitStyle::Immediate as i32, ..Scene::default() });
        assert!(v.exit_immediate);
        assert!(!View::from_scene(&Scene::default()).exit_immediate);
    }

    #[test]
    fn lingering_hide_after_listening_or_recognizing_means_done() {
        let linger = View::from_scene(&Scene { exit: ExitStyle::Linger as i32, ..Scene::default() });
        let immediate = View::from_scene(&Scene { exit: ExitStyle::Immediate as i32, ..Scene::default() });
        assert!(linger.voice_finished_by_hide(Some((1, 0))));
        assert!(linger.voice_finished_by_hide(Some((2, 0))));
        // 已经结束的面板(提示)、没有语音面板、IMMEDIATE(取消、失焦)都不算完成。
        assert!(!linger.voice_finished_by_hide(Some((3, 2))));
        assert!(!linger.voice_finished_by_hide(None));
        assert!(!immediate.voice_finished_by_hide(Some((2, 0))));
        // 还有语音面板的 Scene 不是收起。
        let still = View { voice_visible: true, ..View::default() };
        assert!(!still.voice_finished_by_hide(Some((1, 0))));
    }

    #[test]
    fn a_final_panel_with_draft_and_final_text_carries_the_verification() {
        let ended = |draft: &str, fin: &str, outcome: VoiceOutcome| {
            View::from_scene(&Scene {
                voice: Some(VoicePanel { phase: SpeechPhase::Ended as i32, level: 0.0, draft: draft.into(), outcome: outcome as i32, final_text: fin.into(), lanes: Vec::new(), choice: None, record: Vec::new() }),
                ..Scene::default()
            })
        };
        let v = ended("我想用写完输入", "我想用豆包输入", VoiceOutcome::Final);
        assert_eq!(v.voice_verify, r#"[["eq","我想用","我想用"],["chg","写完","豆包"],["eq","输入","输入"]]"#);
        // 没有草稿(从没出过中间结果)、没有最终文字、不是 FINAL:不做校验动画。
        assert!(ended("", "你好", VoiceOutcome::Final).voice_verify.is_empty());
        assert!(ended("你好", "", VoiceOutcome::Final).voice_verify.is_empty());
        assert!(ended("你好", "你好吗", VoiceOutcome::NoSpeech).voice_verify.is_empty());
    }

    #[test]
    fn marking_done_shows_an_ended_final_panel_without_text() {
        let mut v = View { voice_draft: "秘密".into(), voice_final: "秘密".into(), voice_level: 0.7, ..View::default() };
        v.mark_voice_done();
        assert!(v.voice_visible && !v.is_empty());
        assert_eq!((v.voice_phase, v.voice_outcome), (3, 1));
        assert!(v.voice_draft.is_empty() && v.voice_final.is_empty() && v.voice_verify.is_empty());
        assert_eq!(v.voice_level, 0.0);
    }

    #[test]
    fn multi_pinyin_page_carries_lanes_sources_and_the_reason() {
        use pinshuo_proto::client::{CandidateSources, PinyinLane, PinyinLaneState, PreferredReason};
        let mut c = card(&["你好", "拟好"], 0);
        let page = c.page.as_mut().unwrap();
        page.sources = vec![
            CandidateSources { engine_ids: vec!["doubao".into(), "sogou".into()] },
            CandidateSources { engine_ids: vec!["doubao".into()] },
        ];
        page.lanes = vec![
            PinyinLane { engine_id: "doubao".into(), state: PinyinLaneState::Active as i32 },
            PinyinLane { engine_id: "sogou".into(), state: PinyinLaneState::Dropped as i32 },
        ];
        page.preferred = PreferredReason::Consensus as i32;
        let v = View::from_scene(&Scene { card: Some(c), ..Default::default() });
        assert_eq!(v.pinyin_preferred, 2);
        let lanes: Value = serde_json::from_str(&v.pinyin_lanes).unwrap();
        assert_eq!(lanes[0]["name"], "豆包");
        assert_eq!(lanes[0]["on"], true);
        assert_eq!(lanes[1]["name"], "搜狗");
        assert_eq!(lanes[1]["on"], false);
        let src: Value = serde_json::from_str(&v.cand_sources).unwrap();
        assert_eq!(src[0]["ids"], json!(["doubao", "sogou"]));
        assert_eq!(src[1]["ids"], json!(["doubao"]));
    }

    #[test]
    fn single_lane_or_no_lanes_is_not_multi_pinyin() {
        use pinshuo_proto::client::{PinyinLane, PinyinLaneState, PreferredReason};
        let mut c = card(&["你好"], 0);
        let page = c.page.as_mut().unwrap();
        page.lanes = vec![PinyinLane { engine_id: "doubao".into(), state: PinyinLaneState::Active as i32 }];
        page.preferred = PreferredReason::Anchor as i32;
        let v = View::from_scene(&Scene { card: Some(c), ..Default::default() });
        assert!(v.pinyin_lanes.is_empty() && v.cand_sources.is_empty());
        assert_eq!(v.pinyin_preferred, 0, "单路没有优选可言");
        assert!(View::from_scene(&Scene { card: Some(card(&["你好"], 0)), ..Default::default() }).pinyin_lanes.is_empty());
    }

    #[test]
    fn sources_that_do_not_match_the_candidates_are_dropped() {
        use pinshuo_proto::client::CandidateSources;
        let one = [CandidateSources { engine_ids: vec!["doubao".into()] }];
        assert_eq!(pinyin_sources_json(&one, 2), "");
        assert_ne!(pinyin_sources_json(&one, 1), "");
    }

    #[test]
    fn the_preferred_reason_only_shows_on_the_first_page() {
        use pinshuo_proto::client::{PinyinLane, PinyinLaneState, PreferredReason};
        let mut c = card(&["你好"], 0);
        let page = c.page.as_mut().unwrap();
        page.page_index = 1;
        page.lanes = vec![
            PinyinLane { engine_id: "doubao".into(), state: PinyinLaneState::Active as i32 },
            PinyinLane { engine_id: "sogou".into(), state: PinyinLaneState::Active as i32 },
        ];
        page.preferred = PreferredReason::Anchor as i32;
        assert_eq!(View::from_scene(&Scene { card: Some(c), ..Default::default() }).pinyin_preferred, 0);
    }
}

#[cfg(test)]
mod multi_tests {
    use super::*;
    use pinshuo_proto::client::{SpeechChoiceItem, SpeechPhase};
    use pinshuo_proto::ui::VoicePanel;

    fn lane(id: &str, state: LaneState, text: &str) -> VoiceLane {
        VoiceLane { engine_id: id.into(), state: state as i32, text: text.into(), level: 0.0 }
    }

    fn item(ids: &[&str], text: &str) -> SpeechChoiceItem {
        SpeechChoiceItem { engine_ids: ids.iter().map(|s| s.to_string()).collect(), text: text.into() }
    }

    fn voice_with(lanes: Vec<VoiceLane>, choice: Option<VoiceChoice>) -> Scene {
        Scene {
            seq: 1,
            voice: Some(VoicePanel { phase: SpeechPhase::Recognizing as i32, lanes, choice, ..Default::default() }),
            ..Default::default()
        }
    }

    #[test]
    fn clicks_are_taken_by_the_choice_and_by_two_or_more_lanes_only() {
        let two = vec![lane("doubao", LaneState::Recognizing, "你好"), lane("sensevoice", LaneState::Recognizing, "")];
        assert!(voice_scene_takes_clicks(&voice_with(two.clone(), None)), "the lanes view takes clicks while recognizing");
        assert!(!voice_scene_takes_clicks(&voice_with(two[..1].to_vec(), None)), "one lane is the plain panel");
        assert!(!voice_scene_takes_clicks(&Scene::default()), "no voice panel");
        let choice = VoiceChoice { items: vec![item(&["doubao"], "甲"), item(&["xunfei"], "乙")], ..Default::default() };
        assert!(voice_scene_takes_clicks(&voice_with(vec![], Some(choice))), "the choice card takes clicks");
    }

    #[test]
    fn one_lane_is_not_a_multi_engine_view() {
        let v = View::from_scene(&voice_with(vec![lane("doubao", LaneState::Listening, "你好")], None));
        assert!(v.voice_visible && v.lanes.is_empty() && v.choice.is_empty());
    }

    #[test]
    fn two_lanes_listening_carry_names_colours_and_marks() {
        let v = View::from_scene(&voice_with(
            vec![lane("doubao", LaneState::Listening, "我想用包输入"), lane("sensevoice", LaneState::Listening, "我想用报输入")],
            None,
        ));
        let lanes: Value = serde_json::from_str(&v.lanes).unwrap();
        let lanes = lanes.as_array().unwrap();
        assert_eq!(lanes.len(), 2);
        assert_eq!((lanes[0]["name"].as_str(), lanes[0]["color"].as_str(), lanes[0]["state"].as_str()), (Some("豆包"), Some(engines::describe("doubao").1), Some("listen")));
        assert_eq!(lanes[1]["name"], "SenseVoice");
        assert_eq!(lanes[0]["marks"], json!([["我想用", "s"], ["包", "d"], ["输入", "s"]]));
        assert_eq!(lanes[0]["diffs"], 1);
        assert!(v.choice.is_empty());
    }

    #[test]
    fn choice_replaces_the_lanes_and_carries_countdown_and_merged_names() {
        let choice = VoiceChoice {
            items: vec![item(&["doubao", "sensevoice"], "今天天气很好"), item(&["xunfei"], "今天天汽很好")],
            highlight: 1,
            countdown_ms: 1500,
            countdown_total_ms: 3000,
            auto_index: 0,
            differences: 1,
        };
        let scene = Scene {
            seq: 4,
            voice: Some(VoicePanel {
                phase: SpeechPhase::Recognizing as i32,
                lanes: vec![lane("doubao", LaneState::Ready, "今天天气很好"), lane("xunfei", LaneState::Ready, "今天天汽很好")],
                choice: Some(choice),
                ..Default::default()
            }),
            ..Default::default()
        };
        let v = View::from_scene(&scene);
        assert!(v.lanes.is_empty(), "选择卡取代通道视图");
        let c: Value = serde_json::from_str(&v.choice).unwrap();
        assert_eq!(c["highlight"], 1);
        assert_eq!(c["auto"], "豆包 + SenseVoice");
        assert_eq!((c["cd"].as_u64(), c["cdTotal"].as_u64()), (Some(1500), Some(3000)));
        assert_eq!(c["differences"], 1);
        assert_eq!(c["rows"][0]["name"], "豆包 + SenseVoice");
        assert_eq!(c["rows"][0]["color"], engines::describe("doubao").1);
        assert_eq!(c["rows"][1]["fold"], c["rows"][1]["full"]);
        assert_eq!(c["rows"][1]["folds"][0], c["rows"][1]["fold"]);
        assert!(c["rows"][1]["folds"].as_array().is_some_and(|l| l.len() >= 2), "至少有两档折叠");
        assert_eq!(c["aligned"], true);
        assert_eq!(c["cols"], json!([0, 1, 0]));
    }

    #[test]
    fn majority_is_sixty_percent_and_beats_the_runner_up() {
        let ids = |n: usize, p: &str| -> Vec<String> { (0..n).map(|i| format!("{p}{i}")).collect() };
        let make = |sizes: &[usize]| VoiceChoice {
            items: sizes
                .iter()
                .enumerate()
                .map(|(k, n)| SpeechChoiceItem { engine_ids: ids(*n, &format!("e{k}_")), text: format!("结果{k}") })
                .collect(),
            ..Default::default()
        };
        let read = |sizes: &[usize]| -> Value { serde_json::from_str(&choice_json(&make(sizes))).unwrap() };
        let c = read(&[6, 3, 1]);
        assert_eq!((c["votes"].as_u64(), c["total"].as_u64(), c["majority"].as_bool()), (Some(6), Some(10), Some(true)));
        assert_eq!(read(&[3, 2])["majority"], true, "3/5 正好六成");
        assert_eq!(read(&[4, 3, 3])["majority"], false, "4/10");
        assert_eq!(read(&[2, 2, 1])["majority"], false, "并列");
        assert_eq!(read(&[1, 1])["majority"], false);
        assert_eq!(read(&[])["majority"], false);
    }

    #[test]
    fn highlight_past_the_end_is_clamped_and_empty_choice_is_harmless() {
        let choice = VoiceChoice { items: vec![item(&["doubao"], "你好"), item(&["xunfei"], "拟好")], highlight: 9, ..Default::default() };
        let c: Value = serde_json::from_str(&choice_json(&choice)).unwrap();
        assert_eq!(c["highlight"], 1);
        assert_eq!(c["cd"], 0);
        let empty: Value = serde_json::from_str(&choice_json(&VoiceChoice::default())).unwrap();
        assert_eq!(empty["rows"], json!([]));
        assert_eq!(empty["highlight"], 0);
    }

    #[test]
    fn finishing_clears_the_multi_engine_state() {
        let mut v = View::from_scene(&voice_with(vec![lane("doubao", LaneState::Ready, "a"), lane("sensevoice", LaneState::Ready, "b")], None));
        assert!(!v.lanes.is_empty());
        v.mark_voice_done();
        assert!(v.lanes.is_empty() && v.choice.is_empty());
    }

    #[test]
    fn unknown_engine_and_unknown_state_are_shown_as_they_are() {
        let json = lanes_json(&[lane("mystery", LaneState::Unspecified, "你好"), lane("sensevoice", LaneState::Failed, "")]);
        let v: Value = serde_json::from_str(&json).unwrap();
        assert_eq!((v[0]["name"].as_str(), v[0]["color"].as_str(), v[0]["state"].as_str()), (Some("mystery"), Some(engines::describe("mystery").1), Some("")));
        assert_ne!(v[0]["color"], engines::NEUTRAL);
        assert_eq!(v[1]["state"], "failed");
        assert_eq!(v[1]["marks"], json!([]));
    }

    #[test]
    fn state_json_reports_what_the_bridge_will_show() {
        let v = View::from_scene(&voice_with(vec![lane("doubao", LaneState::Listening, "我"), lane("sensevoice", LaneState::Listening, "你")], None));
        let s = v.state_json();
        assert_eq!((s["voice"].clone(), s["card"].clone()), (json!(true), json!(false)));
        assert_eq!(s["lanes"].as_array().map(Vec::len), Some(2));
        assert!(s["choice"].is_null());
    }

    #[test]
    fn record_strip_has_the_share_and_never_a_zero_for_no_record() {
        use pinshuo_proto::client::EngineRecord;
        let r = |id: &str, picks: u32, won: u32| EngineRecord { engine_id: id.into(), picks, won };
        let v: Value = serde_json::from_str(&record_json(&[r("doubao", 884, 584), r("xunfei", 0, 0)])).unwrap();
        assert_eq!(v[0]["pct"], json!(66));
        assert_eq!(v[0]["name"], json!("豆包"));
        assert!(v[1].get("pct").is_none());
        // 一个引擎都没有记录时整条不画。
        assert_eq!(record_json(&[r("doubao", 0, 0), r("xunfei", 0, 0)]), "[]");
        assert_eq!(record_json(&[]), "[]");
        // won 比 picks 大的坏数据不会超过 100%。
        let v: Value = serde_json::from_str(&record_json(&[r("sensevoice", 4, 9)])).unwrap();
        assert_eq!(v[0]["pct"], json!(100));
    }

    #[test]
    fn seven_pinyin_lanes_are_all_kept() {
        use pinshuo_proto::client::{PinyinLane, PinyinLaneState};
        let ids = ["doubao", "wanxiang", "sogou", "xunfei", "qqpinyin", "baidu", "wetype"];
        let lanes: Vec<PinyinLane> = ids
            .iter()
            .map(|id| PinyinLane { engine_id: (*id).to_string(), state: PinyinLaneState::Active as i32 })
            .collect();
        let json: Value = serde_json::from_str(&pinyin_lanes_json(&lanes)).unwrap();
        let got: Vec<&str> = json.as_array().unwrap().iter().map(|l| l["id"].as_str().unwrap()).collect();
        assert_eq!(got, ids, "七路都在，顺序不变");
        assert_eq!(json[6]["name"], "微信");
    }
}
