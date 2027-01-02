//! Turns the interface protocol's `Scene` into the flat state the UI displays. Pure logic, does not depend on Qt, and can be tested on its own.

use pinshuo_proto::client::{Capability, CapabilityStatus, ForkModel, LaneState, ServiceState, StatusReason};
use pinshuo_proto::ui::{CommitOption, CommitOptionKind, ExitStyle, Scene, VoiceChoice, VoiceLane};
use serde_json::{json, Value};

use crate::diff;
use crate::engines;

/// Separator between candidates (ASCII unit separator). QML splits on `split("\u001f")`.
pub const CANDIDATE_SEPARATOR: char = '\u{1f}';

#[derive(Debug, Default, Clone, PartialEq)]
pub struct View {
    pub card_visible: bool,
    pub preedit: String,
    /// Candidates on the current page, joined with `CANDIDATE_SEPARATOR`.
    pub candidates: String,
    /// Parallel to `candidates`: thumbnail file paths on this host (empty for text candidates), joined with `CANDIDATE_SEPARATOR`. Empty when no candidate is a picture (decision 0067).
    pub thumbnails: String,
    pub highlight: i32,
    pub page_index: i32,
    pub page_count: i32,
    pub run_text: String,
    /// Index on the page of the candidate just committed; -1 if none.
    pub picked: i32,
    /// Multiple pinyin backends: aligned with `candidates`, one item per candidate (JSON, see `pinyin_sources_json`); empty for a single backend or when there is no source info.
    pub cand_sources: String,
    /// Multiple pinyin backends: one item per configured backend (JSON, see `pinyin_lanes_json`); empty for a single backend.
    pub pinyin_lanes: String,
    /// Multiple pinyin backends: the reason for the first (preferred) item: 0 none, 1 the first item of the anchor engine, 2 majority agreement.
    pub pinyin_preferred: i32,

    pub voice_visible: bool,
    pub voice_phase: i32,
    pub voice_level: f32,
    pub voice_draft: String,
    pub voice_outcome: i32,
    pub voice_final: String,
    /// Continuous recording (decision 0078): 0 no, 1 standing by, 2 hearing somebody, 3 finishing, 4 paused in a sensitive field.
    pub voice_dictation: i32,
    /// Silence countdown of continuous recording (decision 0079): milliseconds left when the scene was sent, and the whole timeout. 0 and 0 without one.
    pub voice_idle_left: i32,
    pub voice_idle_total: i32,
    /// Comparison result the verification animation needs (JSON, see `verify::segments_json`); empty when there is no draft to compare or the state is not "finished".
    pub voice_verify: String,
    /// Multiple engines: one item per lane (JSON, see `lanes_json`); empty when there is no lane view.
    pub lanes: String,
    /// `live_forks_json` of the same lanes; empty outside the lane view.
    pub live_forks: String,
    /// Multiple engines: the choice card (JSON, see `choice_json`); empty when there is no choice card.
    pub choice: String,
    /// Multiple engines: the pick-rate bar (JSON array, see `record_json`); empty when there is no history.
    pub record: String,

    pub notice_visible: bool,
    pub notice_text: String,

    pub exit_immediate: bool,
}

impl View {
    /// No panel is present.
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
                if card.thumbnails.len() == page.texts.len()
                    && card.thumbnails.iter().any(|t| !t.is_empty())
                {
                    v.thumbnails = card.thumbnails.join(&CANDIDATE_SEPARATOR.to_string());
                }
                // An out-of-range highlight falls back to the last item, or 0 when the page is empty: the UI must not crash on a bad value from the protocol.
                let last = texts.len().saturating_sub(1) as u32;
                v.highlight = page.highlight_in_page.min(last) as i32;
                v.page_index = page.page_index as i32;
                v.page_count = page.page_count as i32;
                // Only two or more lanes (including exited ones) make it multi-backend; with a single lane nothing is drawn.
                if page.lanes.len() >= 2 {
                    v.pinyin_lanes = pinyin_lanes_json(&page.lanes);
                    v.cand_sources = pinyin_sources_json(&page.sources, page.texts.len());
                    v.pinyin_preferred = if page.page_index == 0 { page.preferred.clamp(0, 2) } else { 0 };
                }
            }
            if let Some(picked) = card.picked_in_page {
                v.picked = picked as i32;
            }
        }

        if let Some(voice) = &scene.voice {
            v.voice_visible = true;
            v.voice_phase = voice.phase;
            // Volume is clamped to 0 to 1; NaN counts as 0.
            v.voice_level = if voice.level.is_finite() { voice.level.clamp(0.0, 1.0) } else { 0.0 };
            v.voice_draft = voice.draft.clone();
            v.voice_outcome = voice.outcome;
            v.voice_final = voice.final_text.clone();
            v.voice_dictation = voice.dictation.clamp(0, 4);
            v.voice_idle_total = voice.idle_total_ms.min(i32::MAX as u32) as i32;
            v.voice_idle_left = voice.idle_left_ms.min(voice.idle_total_ms).min(i32::MAX as u32) as i32;
            // Finished and the frontend gave the draft and final text: the UI runs the verification animation (draft vs final text).
            const ENDED: i32 = 3;
            const FINAL: i32 = 1;
            if voice.phase == ENDED && voice.outcome == FINAL && !voice.draft.trim().is_empty() && !voice.final_text.trim().is_empty() {
                v.voice_verify = crate::verify::segments_json(&crate::verify::verify_segments(voice.draft.trim(), voice.final_text.trim()));
            }
            // Multiple engines: the choice card replaces the lane view; with one lane it is not multi-engine, so the original panel is drawn.
            if let Some(choice) = &voice.choice {
                v.choice = choice_json(choice, &voice.record);
            } else if voice.lanes.len() >= 2 {
                v.lanes = lanes_json(&voice.lanes);
                v.live_forks = live_forks_json(&voice.lanes);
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
    /// The frontend collapsed a voice panel that was still listening or recognizing, and it collapsed by LINGER: the final text has already landed on screen.
    /// (For unheard speech and errors the frontend sends an ENDED panel with a result; cancel, focus loss and takeover by pinyin go through IMMEDIATE.
    /// So a LINGER collapse after listening or recognizing only happens when "recognition finished and the text was committed".)
    /// `previous` is the voice panel's (phase, outcome) in the previous Scene; None when there is no voice panel.
    pub fn voice_finished_by_hide(&self, previous: Option<(i32, i32)>) -> bool {
        const LISTENING: i32 = 1;
        const RECOGNIZING: i32 = 2;
        !self.voice_visible && !self.exit_immediate && matches!(previous, Some((p, _)) if p == LISTENING || p == RECOGNIZING)
    }

    /// Changes the voice panel to "finished" (ENDED/FINAL). The UI collapses it itself after the animation ends.
    /// Does not carry the final text: the frontend does not put it in the Scene, and the UI does not need it.
    pub fn mark_voice_done(&mut self) {
        self.voice_visible = true;
        self.voice_phase = 3;
        self.voice_outcome = 1;
        self.voice_level = 0.0;
        self.voice_draft.clear();
        self.voice_final.clear();
        self.voice_dictation = 0;
        self.voice_idle_left = 0;
        self.voice_idle_total = 0;
        self.voice_verify.clear();
        self.lanes.clear();
        self.live_forks.clear();
        self.choice.clear();
        self.record.clear();
    }

    /// The UI's current state (JSON). One is written per Scene into the snapshot directory; tests use it to check the data the UI received.
    /// Text content is input; it goes only to the test directory and is not logged.
    pub fn state_json(&self) -> Value {
        json!({
            "card": self.card_visible,
            "sources": serde_json::from_str::<Value>(&self.cand_sources).unwrap_or(Value::Null),
            "pinyin_lanes": serde_json::from_str::<Value>(&self.pinyin_lanes).unwrap_or(Value::Null),
            "preferred": self.pinyin_preferred,
            "voice": self.voice_visible,
            "phase": self.voice_phase,
            "outcome": self.voice_outcome,
            "dictation": self.voice_dictation,
            "idleLeft": self.voice_idle_left,
            "idleTotal": self.voice_idle_total,
            "live": serde_json::from_str::<Value>(&self.live_forks).unwrap_or(Value::Null),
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

/// Maximum number of lanes drawn in the engine bar. It was 6, which cut off the 7th pinyin backend (WeChat IME), so it was raised to 8; any larger layout must be measured separately.
pub const MAX_PINYIN_LANES: usize = 8;

/// Lanes of the multiple pinyin backends (JSON array, in configuration order): `id`, `name`, `color`, `on` (whether it still takes part in this composition).
/// The UI's engine bar and the dot matrix on the right of candidate rows are both ordered this way, so the same engine sits in the same column on every row.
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

/// Source of each candidate on the current page (JSON array, one per candidate): `ids` (the engine identifiers that gave it).
/// If the count does not match the number of candidates, it is treated as having no source info and an empty string is returned: the UI would rather draw nothing than put the dots on the wrong candidate.
pub fn pinyin_sources_json(sources: &[pinshuo_proto::client::CandidateSources], texts: usize) -> String {
    if sources.len() != texts {
        return String::new();
    }
    let items: Vec<Value> = sources.iter().map(|s| json!({"ids": s.engine_ids})).collect();
    Value::Array(items).to_string()
}

/// Whether this Scene's voice panel has anything the mouse can click: a choice card, or a lane view while recognizing (at least two lanes).
/// A click carries the `scene_seq` of the most recent such Scene; the frontend only accepts clicks for Scenes that show a choice card or lane view,
/// so any kind missed here would have its clicks silently dropped by the frontend as stale (decision 0028).
pub fn voice_scene_takes_clicks(scene: &Scene) -> bool {
    scene.voice.as_ref().is_some_and(|v| v.choice.is_some() || v.lanes.len() >= 2)
}

/// The toneless reading of each character of `text`, the character itself where it has none. The fork view takes two readings that sound the same
/// and are written differently as homophones.
fn sounds(text: &str) -> Vec<String> {
    use pinyin::ToPinyin;
    text.chars().map(|c| c.to_pinyin().map_or_else(|| c.to_lowercase().to_string(), |p| p.plain().to_owned())).collect()
}

/// How the voiceprint vote shows among the engines of a reading (decision 0092).
const VOICEPRINT: (&str, &str) = ("声纹", "#c08a2e");

/// What one engine counts for on the recommended route (decision 0092): the square of its share of picked places, smoothed so that an
/// engine with no record counts like one picked half the time. With equal records this is counting engines.
fn weight_of(record: &[pinshuo_proto::client::EngineRecord], id: &str) -> f64 {
    let (won, places) = record.iter().find(|r| r.engine_id == id).map_or((0, 0), |r| (r.won.min(r.places), r.places));
    let rate = (f64::from(won) + 5.0) / (f64::from(places) + 10.0);
    rate * rate
}

/// The reading the voiceprint votes for at each fork of `pieces`, in order. A vote names a stretch of one item's text in letters and
/// digits; it goes to the fork that holds the stretch in that item's reading. Votes that fall in one fork and disagree cancel out, and
/// linked forks (one column in the view) take the same vote.
fn voiced(pieces: &[diff::Piece], votes: &[pinshuo_proto::client::VoiceVote]) -> Vec<Option<usize>> {
    let forks: Vec<_> = pieces.iter().filter_map(|p| match p { diff::Piece::Fork(fork) => Some(fork), diff::Piece::Same(_) => None }).collect();
    let letters = |text: &str| text.chars().filter(|c| c.is_alphanumeric()).count();
    let mut found: Vec<Option<Option<usize>>> = vec![None; forks.len()]; // None: no vote yet; Some(None): they disagree
    for vote in votes {
        let row = vote.item as usize;
        let (start, end) = (vote.start as usize, (vote.start + vote.len) as usize);
        let (mut at, mut fork) = (0, 0);
        for piece in pieces {
            match piece {
                diff::Piece::Same(text) => at += letters(text),
                diff::Piece::Fork(f) => {
                    let Some(&reading) = f.of.get(row) else { break };
                    let next = at + f.readings.get(reading).map_or(0, |(text, _)| letters(text));
                    let inside = if start == end { at <= start && start <= next } else { at <= start && end <= next };
                    if inside && f.readings.get(reading).is_some_and(|(_, rows)| rows.contains(&row)) {
                        for (g, other) in forks.iter().enumerate() {
                            if other.link == forks[fork].link {
                                found[g] = Some(match found[g] {
                                    Some(before) if before != Some(reading) => None,
                                    _ => Some(reading),
                                });
                            }
                        }
                        break;
                    }
                    at = next;
                    fork += 1;
                }
            }
        }
    }
    found.into_iter().map(Option::flatten).collect()
}

/// One piece of the fork view: a string read the same by all, or `{r: [{t, s, names, colors, w}], of, link}`. `ids` gives the engines of a
/// row; `w` is the weight of the reading on the recommended route; `vote` is the reading the voiceprint votes for.
fn piece_json<'a>(
    piece: &diff::Piece,
    ids: impl Fn(usize) -> &'a [String],
    record: &[pinshuo_proto::client::EngineRecord],
    vote: Option<usize>,
    model: Option<(&ForkModel, usize)>, // with the row committed by default
) -> Value {
    match piece {
        diff::Piece::Same(text) => json!(text),
        diff::Piece::Fork(fork) => {
            let chances = model.and_then(|(model, auto)| reading_chances(model, fork, fork.of.get(auto).copied(), &ids, record));
            let readings: Vec<Value> = fork
                .readings
                .iter()
                .enumerate()
                .map(|(n, (text, rows))| {
                    let ids: Vec<&String> = rows.iter().flat_map(|&r| ids(r).iter()).collect();
                    let mut names: Vec<String> = ids.iter().map(|id| engines::describe(id).0.into()).collect();
                    let mut colors: Vec<String> = ids.iter().map(|id| engines::describe(id).1.into()).collect();
                    let mut weight: f64 = ids.iter().map(|id| weight_of(record, id)).sum();
                    if vote == Some(n) {
                        // As much as an engine nothing is known about: more made the recommended route worse offline (decision 0092).
                        weight += weight_of(&[], "");
                        names.push(VOICEPRINT.0.into());
                        colors.push(VOICEPRINT.1.into());
                    }
                    let mut reading = json!({"t": text, "s": sounds(text), "names": names, "colors": colors, "w": weight});
                    if let Some(chances) = &chances {
                        reading["p"] = json!(chances[n]);
                    }
                    reading
                })
                .collect();
            json!({"r": readings, "of": fork.of, "link": fork.link})
        }
    }
}

/// How likely each reading of `fork` is to be the one confirmed, by the Gateway's model (decision 0095); None for a model of another shape.
/// The features and their order are those of `gateway/src/frontend/speech_fill.rs`. The voiceprint vote is not in them.
fn reading_chances<'a>(model: &ForkModel, fork: &diff::Fork, default: Option<usize>, ids: &impl Fn(usize) -> &'a [String], record: &[pinshuo_proto::client::EngineRecord]) -> Option<Vec<f64>> {
    let [share, fraction, by_default, empty, single, none, none_many] = <[f64; 7]>::try_from(model.weights.as_slice()).ok()?;
    let readings: Vec<(&str, Vec<&String>)> = fork.readings.iter().map(|(text, rows)| (text.as_str(), rows.iter().flat_map(|&r| ids(r).iter()).collect())).collect();
    let said: usize = readings.iter().map(|(_, ids)| ids.len()).sum();
    let total: f64 = readings.iter().flat_map(|(_, ids)| ids).map(|id| weight_of(record, id)).sum();
    let mut scores: Vec<f64> = readings
        .iter()
        .enumerate()
        .map(|(n, (text, ids))| {
            let weight: f64 = ids.iter().map(|id| weight_of(record, id)).sum();
            share * weight / total.max(f64::MIN_POSITIVE)
                + fraction * ids.len() as f64 / said.max(1) as f64
                + if default == Some(n) { by_default } else { 0.0 }
                + if text.chars().any(char::is_alphanumeric) { 0.0 } else { empty }
                + if ids.len() == 1 { single } else { 0.0 }
                + ids.iter().map(|id| model.engine_bias.get(*id).copied().unwrap_or(0.0)).sum::<f64>()
        })
        .collect();
    scores.push(none + none_many * readings.len() as f64 / 4.0);
    let top = scores.iter().copied().fold(f64::MIN, f64::max);
    let exps: Vec<f64> = scores.iter().map(|s| (s - top).exp()).collect();
    let sum: f64 = exps.iter().sum();
    Some(exps.into_iter().take(readings.len()).map(|e| e / sum).collect())
}

/// The reading to take at every fork so that the pieces read `sentence`, spaces aside (the view puts them between English words); None when
/// these forks cannot make it.
fn picks_of(pieces: &[diff::Piece], sentence: &str) -> Option<Vec<usize>> {
    fn walk(pieces: &[diff::Piece], rest: &[char], at: usize, seen: &mut std::collections::HashSet<(usize, usize)>, picks: &mut Vec<usize>) -> bool {
        let Some((first, more)) = pieces.split_first() else { return at == rest.len() };
        // A place already found to lead nowhere is not tried again, or many forks would take exponential time.
        if !seen.insert((pieces.len(), at)) {
            return false;
        }
        let after = |text: &str| text.chars().filter(|c| !c.is_whitespace()).try_fold(at, |i, c| (rest.get(i) == Some(&c)).then_some(i + 1));
        match first {
            diff::Piece::Same(text) => after(text).is_some_and(|next| walk(more, rest, next, seen, picks)),
            diff::Piece::Fork(fork) => fork.readings.iter().enumerate().any(|(n, (text, _))| {
                picks.push(n);
                let found = after(text).is_some_and(|next| walk(more, rest, next, seen, picks));
                if !found {
                    picks.pop();
                }
                found
            }),
        }
    }
    let rest: Vec<char> = sentence.chars().filter(|c| !c.is_whitespace()).collect();
    let mut picks = Vec::new();
    walk(pieces, &rest, 0, &mut Default::default(), &mut picks).then_some(picks)
}

/// The fork view while recognition is still going on (decision 0088): `{forks, highlight, autoIndex}`, the shape of the choice card's, so one QML
/// component draws both. Empty when fewer than two lanes have something to compare.
pub fn live_forks_json(lanes: &[VoiceLane]) -> String {
    let texts: Vec<(&str, bool)> = lanes
        .iter()
        .map(|l| (l.text.as_str(), !matches!(LaneState::try_from(l.state), Ok(LaneState::Listening | LaneState::Recognizing))))
        .collect();
    let Some(pieces) = diff::live_forks(&texts) else { return String::new() };
    let forks: Vec<Value> = pieces.iter().map(|p| piece_json(p, |row| std::slice::from_ref(&lanes[row].engine_id), &[], None, None)).collect();
    json!({"forks": forks, "highlight": 0, "autoIndex": 0}).to_string()
}

/// Lane view (JSON array, one item per lane): `id`, `name`, `color`, `state`, `marks` ([text, "s"|"d"] segments, "d" for changed),
/// `groups` (one number per segment of `marks`: the rank of its reading at that spot, so lanes that read it the same way get the same color),
/// `diffs` (number of changes against the other lanes; None when they share too few characters).
/// While any lane is still recognizing it is treated as "still speaking": changes at the tail are not marked.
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
            json!({"id": lane.engine_id, "name": name, "color": color, "state": lane_state_name(lane.state), "marks": segs, "groups": m.groups, "diffs": m.diffs})
        })
        .collect();
    Value::Array(items).to_string()
}

/// Pick-rate bar (JSON array, one item per engine): `id`, `name`, `color`, `places` (denominator), `won`, `pct` (integer percentage; when `places` is 0 this key is absent,
/// the UI shows "no record" rather than 0%). When no item has a record (the Gateway gave none, or all are 0), an empty array is returned and the UI draws nothing for this row, as Taijie does when it has no history.
pub fn record_json(record: &[pinshuo_proto::client::EngineRecord]) -> String {
    if record.iter().all(|r| r.places == 0) {
        return "[]".to_string();
    }
    let items: Vec<Value> = record
        .iter()
        .take(6)
        .map(|r| {
            let (name, color) = engines::describe(&r.engine_id);
            let mut o = json!({"id": r.engine_id, "name": name, "color": color, "places": r.places, "won": r.won});
            if r.places > 0 {
                let pct = ((r.won.min(r.places) as f64 / r.places as f64) * 100.0).round() as u32;
                o["pct"] = json!(pct);
            }
            o
        })
        .collect();
    Value::Array(items).to_string()
}

/// (engine count of the largest item, total engine count, whether there is a majority). Majority: the largest item has at least 60%, and strictly more than the second item.
fn tally(items: &[pinshuo_proto::client::SpeechChoiceItem]) -> (usize, usize, bool) {
    let mut votes: Vec<usize> = items.iter().map(|i| i.engine_ids.len()).collect();
    let total: usize = votes.iter().sum();
    votes.sort_unstable_by(|a, b| b.cmp(a));
    let top = votes.first().copied().unwrap_or(0);
    let majority = votes.get(1).is_some_and(|second| top > *second && top * 10 >= total * 6);
    (top, total, majority)
}

/// Choice card (JSON): `rows` (each item: `name` with the engine names joined, `color`, `ids`, `diffs`, and the `fold` and `full` cells),
/// (`folds` are the fold levels, from loose to tight; the UI picks the first one that fits the card width; `fold` is level 0.)
/// `cols` (column widths in characters), `aligned`, `highlight`, `auto` (name of the item picked when the countdown ends),
/// `cd`/`cdTotal` (countdown in milliseconds, 0 for none), `differences` (total number of differences, from the Gateway). Cells are [kind, text], kind "d" or "s".
/// Also `autoIndex` (index of the item picked when the countdown ends), `votes` (number of engines for the largest item), `total` (number of engines with a result) and
/// `majority` (majority agreement; the UI collapses the choice card into one line, decision 0027; same rule as the Gateway's `speech_merge::has_majority`, so change both together).
fn option_json(option: &CommitOption) -> Option<Value> {
    let kind = match CommitOptionKind::try_from(option.kind).ok()? {
        CommitOptionKind::Suffix => "suffix",
        CommitOptionKind::Translate => "translate",
        CommitOptionKind::Unspecified => return None,
    };
    Some(json!({ "kind": kind, "on": option.on }))
}

pub fn choice_json(choice: &VoiceChoice, record: &[pinshuo_proto::client::EngineRecord]) -> String {
    let texts: Vec<&str> = choice.items.iter().map(|i| i.text.as_str()).collect();
    let layout = diff::choice_layout(&texts);
    let n = choice.items.len();
    let cell = |c: &diff::Cell| json!([if c.diff { "d" } else { "s" }, c.text]);
    // With more than three engines only the first two names are written, plus a count of the rest (ten engines saying the same sentence would overflow the title row and the name column).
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
    // The fork view (decision 0088): the sentence committed by default, with the differing places marked out; null when the texts are not aligned.
    let auto_row = if n == 0 { 0 } else { (choice.auto_index as usize).min(n - 1) };
    let highlight_row = usize::try_from(choice.highlight).unwrap_or(auto_row);
    let aligned_forks = diff::choice_forks(&texts, diff::fork_base(&texts, auto_row, highlight_row));
    let left_out = aligned_forks.as_ref().map(|(_, out)| out.clone()).unwrap_or_default();
    // Where the sentence the frontend would commit stands in these forks, so they show it as picked.
    let picks = aligned_forks.as_ref().filter(|_| !choice.composed.is_empty()).and_then(|(pieces, _)| picks_of(pieces, &choice.composed));
    let forks = aligned_forks.map(|(pieces, _)| {
        let voted = voiced(&pieces, &choice.voice_votes);
        let mut fork = 0;
        pieces
            .iter()
            .map(|piece| {
                let vote = match piece {
                    diff::Piece::Fork(_) => {
                        fork += 1;
                        voted[fork - 1]
                    }
                    diff::Piece::Same(_) => None,
                };
                piece_json(piece, |row| &choice.items[row].engine_ids, record, vote, choice.fork_model.as_ref().map(|m| (m, auto_row)))
            })
            .collect::<Vec<_>>()
    });
    let highlight = if n == 0 { 0 } else { (choice.highlight as usize).min(n - 1) };
    let (votes, total, majority) = tally(&choice.items);
    let auto = choice.items.get(choice.auto_index as usize).map(|i| item_name(&i.engine_ids)).unwrap_or_default();
    json!({
        "rows": rows,
        "forks": forks,
        "picks": picks,
        // The last arrow or digit for the forks and its running number, so each press is applied once.
        "key": [choice.fork_key_seq, choice.fork_key, choice.fork_column],
        // Switches offered after the commit button (decision 0090).
        "options": choice.options.iter().filter_map(option_json).collect::<Vec<_>>(),
        // Items that share too little to take part in the forks: highlighting one shows its own text.
        "out": left_out,
        "texts": texts,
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
        // Repeated differences count once: when the aligned layout has removed repeats, its count is used (it can only be lower than the Gateway's).
        "differences": if layout.aligned && layout.repeats > 0 { layout.rows.iter().map(|r| r.diffs as u32).max().unwrap_or(0).min(choice.differences.max(1)) } else { choice.differences },
    })
    .to_string()
}

/// Text of a capability status notice. No notice when available. The text never includes input content.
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
    // A reason without fixed text (such as a request timeout, which the Gateway files under OTHER) is explained by detail; detail never contains input content.
    let why = if why.is_empty() { status.detail.trim().to_string() } else { why.to_string() };
    match ServiceState::try_from(status.state).unwrap_or(ServiceState::Unspecified) {
        ServiceState::Degraded => Some(if why.is_empty() { format!("{what}变慢") } else { format!("{what}变慢：{why}") }),
        ServiceState::Unavailable => Some(if why.is_empty() { format!("{what}暂不可用") } else { format!("{what}暂不可用：{why}") }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn fork_readings_carry_their_toneless_sounds() {
        assert_eq!(super::sounds("她们A"), ["ta", "men", "a"]);
        assert_eq!(super::sounds("他"), super::sounds("她"));
    }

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
            thumbnails: vec![],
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
            lanes: Vec::new(),
            choice: None,
            record: Vec::new(),
            dictation: 0,
            idle_left_ms: 0,
            idle_total_ms: 0,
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
        // A panel that has already ended (a notice), no voice panel, or IMMEDIATE (cancel, focus loss) do not count as finished.
        assert!(!linger.voice_finished_by_hide(Some((3, 2))));
        assert!(!linger.voice_finished_by_hide(None));
        assert!(!immediate.voice_finished_by_hide(Some((2, 0))));
        // A Scene that still has a voice panel is not a collapse.
        let still = View { voice_visible: true, ..View::default() };
        assert!(!still.voice_finished_by_hide(Some((1, 0))));
    }

    #[test]
    fn a_final_panel_with_draft_and_final_text_carries_the_verification() {
        let ended = |draft: &str, fin: &str, outcome: VoiceOutcome| {
            View::from_scene(&Scene {
                voice: Some(VoicePanel { phase: SpeechPhase::Ended as i32, level: 0.0, draft: draft.into(), outcome: outcome as i32, final_text: fin.into(), lanes: Vec::new(), choice: None, record: Vec::new(), dictation: 0, idle_left_ms: 0, idle_total_ms: 0 }),
                ..Scene::default()
            })
        };
        let v = ended("我想用写完输入", "我想用豆包输入", VoiceOutcome::Final);
        assert_eq!(v.voice_verify, r#"[["eq","我想用","我想用"],["chg","写完","豆包"],["eq","输入","输入"]]"#);
        // No draft (no interim result ever), no final text, or not FINAL: no verification animation.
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
        assert_eq!(v.pinyin_preferred, 0, "a single lane has no preferred pick");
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
..Default::default()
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
        assert!(v.lanes.is_empty(), "the choice card replaces the lane view");
        let c: Value = serde_json::from_str(&v.choice).unwrap();
        assert_eq!(c["highlight"], 1);
        assert_eq!(c["auto"], "豆包 + SenseVoice");
        assert_eq!((c["cd"].as_u64(), c["cdTotal"].as_u64()), (Some(1500), Some(3000)));
        assert_eq!(c["differences"], 1);
        assert_eq!(c["rows"][0]["name"], "豆包 + SenseVoice");
        assert_eq!(c["rows"][0]["color"], engines::describe("doubao").1);
        assert_eq!(c["rows"][1]["fold"], c["rows"][1]["full"]);
        assert_eq!(c["rows"][1]["folds"][0], c["rows"][1]["fold"]);
        assert!(c["rows"][1]["folds"].as_array().is_some_and(|l| l.len() >= 2), "at least two fold levels");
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
        let read = |sizes: &[usize]| -> Value { serde_json::from_str(&choice_json(&make(sizes), &[])).unwrap() };
        let c = read(&[6, 3, 1]);
        assert_eq!((c["votes"].as_u64(), c["total"].as_u64(), c["majority"].as_bool()), (Some(6), Some(10), Some(true)));
        assert_eq!(read(&[3, 2])["majority"], true, "3/5 is exactly 60%");
        assert_eq!(read(&[4, 3, 3])["majority"], false, "4/10");
        assert_eq!(read(&[2, 2, 1])["majority"], false, "tie");
        assert_eq!(read(&[1, 1])["majority"], false);
        assert_eq!(read(&[])["majority"], false);
    }

    #[test]
    fn highlight_past_the_end_is_clamped_and_empty_choice_is_harmless() {
        let choice = VoiceChoice { items: vec![item(&["doubao"], "你好"), item(&["xunfei"], "拟好")], highlight: 9, ..Default::default() };
        let c: Value = serde_json::from_str(&choice_json(&choice, &[])).unwrap();
        assert_eq!(c["highlight"], 1);
        assert_eq!(c["cd"], 0);
        let empty: Value = serde_json::from_str(&choice_json(&VoiceChoice::default(), &[])).unwrap();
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
        let r = |id: &str, places: u32, won: u32| EngineRecord { engine_id: id.into(), places, won };
        let v: Value = serde_json::from_str(&record_json(&[r("doubao", 884, 584), r("xunfei", 0, 0)])).unwrap();
        assert_eq!(v[0]["pct"], json!(66));
        assert_eq!(v[0]["name"], json!("豆包"));
        assert!(v[1].get("pct").is_none());
        // With no engine having a record, the whole row is not drawn.
        assert_eq!(record_json(&[r("doubao", 0, 0), r("xunfei", 0, 0)]), "[]");
        assert_eq!(record_json(&[]), "[]");
        // Bad data where won exceeds picks never goes above 100%.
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
        assert_eq!(got, ids, "all seven lanes are present, order unchanged");
        assert_eq!(json[6]["name"], "微信");
    }

    #[test]
    fn candidate_thumbnails_follow_texts_and_ignore_mismatched_lengths() {
        let make = |thumbs: Vec<String>| Scene {
            card: Some(pinshuo_proto::ui::CandidateCard {
                preedit: "mao".into(),
                page: Some(pinshuo_proto::client::CandidatePage {
                    texts: vec!["你好".into(), "猫".into()],
                    ..Default::default()
                }),
                thumbnails: thumbs,
                ..Default::default()
            }),
            ..Default::default()
        };
        let v = View::from_scene(&make(vec![String::new(), "/tmp/cat.png".into()]));
        assert_eq!(v.thumbnails, "\u{1f}/tmp/cat.png");
        let v_bad = View::from_scene(&make(vec!["/tmp/only-one.png".into()]));
        assert!(v_bad.thumbnails.is_empty());
    }

    #[test]
    fn a_composed_sentence_is_found_again_in_the_forks() {
        let (pieces, _) = diff::choice_forks(&["周三发布新版本", "周四发步新版本"], 0).expect("aligned");
        assert_eq!(picks_of(&pieces, "周四发布新版本"), Some(vec![1, 0]));
        assert_eq!(picks_of(&pieces, "周五发布新版本"), None);
    }

    #[test]
    fn a_voiceprint_vote_joins_the_reading_it_names_and_weighs_like_an_unknown_engine() {
        use pinshuo_proto::client::{EngineRecord, SpeechChoiceItem, VoiceVote};
        let item = |id: &str, text: &str| SpeechChoiceItem { engine_ids: vec![id.into()], text: text.into() };
        let mut choice = VoiceChoice { items: vec![item("doubao", "我们，用她的"), item("xunfei", "我们用他的")], ..Default::default() };
        let column = |choice: &VoiceChoice, record: &[EngineRecord]| -> Value {
            let view: Value = serde_json::from_str(&choice_json(choice, record)).unwrap();
            view["forks"].as_array().unwrap().iter().find(|p| p.is_object()).unwrap()["r"].clone()
        };
        let reading = |column: &Value, text: &str| column.as_array().unwrap().iter().find(|r| r["t"].as_str().unwrap().contains(text)).unwrap().clone();
        let plain = column(&choice, &[]);
        assert_eq!(reading(&plain, "他")["names"].as_array().unwrap().len(), 1);
        assert_eq!(reading(&plain, "他")["w"], reading(&plain, "她")["w"]);

        choice.voice_votes = vec![VoiceVote { item: 1, start: 3, len: 1 }];
        let voted = column(&choice, &[]);
        assert_eq!(reading(&voted, "他")["names"][1], VOICEPRINT.0);
        assert_eq!(reading(&voted, "他")["w"], 0.5);
        assert_eq!(reading(&voted, "她")["w"], 0.25);

        // A vote that points outside every fork changes nothing.
        choice.voice_votes = vec![VoiceVote { item: 1, start: 0, len: 1 }];
        assert_eq!(column(&choice, &[]), plain);

        // An engine picked far more often outweighs two that seldom are.
        choice.voice_votes.clear();
        let record = vec![EngineRecord { engine_id: "doubao".into(), places: 90, won: 85 }, EngineRecord { engine_id: "xunfei".into(), places: 90, won: 25 }];
        let weighted = column(&choice, &record);
        assert!(reading(&weighted, "她")["w"].as_f64() > reading(&weighted, "他")["w"].as_f64().map(|w| 2.0 * w));
    }

    #[test]
    fn readings_carry_the_models_chance_only_when_there_is_a_model() {
        let mut choice = VoiceChoice { items: vec![item(&["doubao", "azure"], "今天天气很好"), item(&["xunfei"], "今天天汽很好")], ..Default::default() };
        let readings = |choice: &VoiceChoice| {
            let shown: Value = serde_json::from_str(&choice_json(choice, &[])).unwrap();
            shown["forks"].as_array().unwrap().iter().find(|p| p.is_object()).unwrap()["r"].clone()
        };
        assert!(readings(&choice)[0].get("p").is_none());
        // Only the default counts here, against "none of them" at even odds with the other reading.
        choice.fork_model = Some(ForkModel { weights: vec![0.0, 0.0, 10.0, 0.0, 0.0, 0.0, 0.0], ..Default::default() });
        let both = readings(&choice);
        assert!(both[0]["p"].as_f64().unwrap() > 0.99 && both[1]["p"].as_f64().unwrap() < 0.01, "{both}");
    }
}
