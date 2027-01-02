//! Multi-engine: lanes, choice card, keyboard takeover by the choice card, mouse picks, and the selection rate bar (decision 0007).
//! Corresponds to C++ `voice-core-harness.cpp`: choice-keysyms, choice-fallback-preedit, choice-digit, choice-move-confirm,
//! choice-esc-cancel、choice-swallows-keys、choice-stale、choice-session-gone、choice-while-held、choice-lanes-one-engine、
//! choice-ui-scene、choice-record、choice-mouse。

mod common;
#[path = "common/fake_helper.rs"]
mod fake_helper;
#[path = "common/ui_rig.rs"]
mod ui_rig;
#[path = "common/voice_rig.rs"]
mod voice_rig;

use std::sync::OnceLock;

use pinshuo_frontend_core::voice::{choice_key_from_keysym, ChoiceKey, ChoiceKeyKind as K};
use pinshuo_proto::client as pb;
use pinshuo_proto::ui::{helper_message::Message as HelperBody, ChoiceComposed, ChoiceForks, ForkKey, ForkMark};
use ui_rig::UiRig;
use voice_rig::*;

fn isolate_config() {
    static DIR: OnceLock<tempfile::TempDir> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("XDG_CONFIG_HOME", dir.path());
        std::env::remove_var("PINSHUO_SPEECH_ENGINES");
        dir
    });
}

fn rig() -> Rig {
    isolate_config();
    Rig::new()
}

fn choose_calls(r: &Rig) -> Vec<common::fake_gateway::Call> {
    r.calls_named("SpeechChoose")
}

fn kind_of(sym: u32, shift: bool, chord: bool) -> ChoiceKey {
    choice_key_from_keysym(sym, shift, chord)
}

// Key symbol table: digits (including the keypad), arrow keys, Tab, Enter, Esc, modifier keys; digits with Ctrl/Alt/Super do not count as a choice.
#[test]
fn choice_keysyms() {
    let k = |sym: u32| kind_of(sym, false, false);
    assert!(k(0x31).kind == K::Digit && k(0x31).digit == 1, "keysym 1 is digit 1");
    assert!(k(0x39).kind == K::Digit && k(0x39).digit == 9, "keysym 9 is digit 9");
    assert!(k(0xffb3).kind == K::Digit && k(0xffb3).digit == 3, "keypad 3 is digit 3");
    assert!(k(0xff54).kind == K::Down && k(0xff53).kind == K::Right, "Down and Right");
    assert!(k(0xff52).kind == K::Up && k(0xff51).kind == K::Left, "Up and Left");
    assert!(k(0xff09).kind == K::Next && kind_of(0xff09, true, false).kind == K::Previous, "Tab next, Shift+Tab previous");
    assert!(k(0xfe20).kind == K::Previous, "ISO_Left_Tab is previous");
    assert!(k(0xff0d).kind == K::Confirm && k(0xff8d).kind == K::Confirm, "Return and KP_Enter confirm");
    assert!(k(0xff1b).kind == K::Cancel, "Escape cancels");
    assert!(k(0xffe1).kind == K::Modifier && k(0xffe4).kind == K::Modifier && k(0xffeb).kind == K::Modifier, "Shift_L, Control_R and Super_L are modifiers");
    assert!(k(0x61).kind == K::Other && k(0x30).kind == K::Other, "a letter and 0 are other keys");
    assert!(kind_of(0x32, false, true).kind == K::Other, "Ctrl/Alt/Super with a digit is other, not a pick");
}

// Multiple engines, no helper process: lanes and the choice card are drawn in the preedit, in a fixed format.
#[test]
fn choice_fallback_preedit() {
    let r = rig();
    r.begin_segment();
    r.gw.push_event(ev_lanes(
        &[lane("doubao", pb::LaneState::Recognizing, "你好"), lane("xunfei", pb::LaneState::Recognizing, "")],
        &[],
    ));
    assert!(
        r.pump_until(|| r.host.preedit() == "豆包:你好  讯飞:…"),
        "two lanes are drawn in the preedit as one line per engine, a silent lane shows an ellipsis"
    );
    r.start_choice(5, &two_items(), 0, 1);
    assert_eq!(
        r.host.preedit(),
        "[1 豆包:你好]  2 讯飞:你号  (1 处不同)",
        "the choice is drawn in the preedit with the highlighted item in brackets and the difference count"
    );
    assert!(r.voice.choice_active(), "the choice is open");
    assert!(!r.host.warning_contains("你好"), "no recognized text in warnings");
    assert!(!r.host.log_contains("你好") && !r.host.log_contains("你号"), "no recognized text in any log line");
}

// A digit key selects and confirms; keys after confirmation and before SpeechFinal are only swallowed; SpeechFinal commits and ends the panel.
#[test]
fn choice_digit() {
    let r = rig();
    r.begin_segment();
    push_choose_ok(&r.gw);
    push_close_session(&r.gw);
    r.start_choice(7, &two_items(), 0, 0);
    assert!(!r.voice.handle_choice_key(kind(K::Modifier)), "a bare modifier is not consumed");
    assert!(r.voice.handle_choice_key(kind(K::Other)), "an unrelated letter is swallowed");
    assert!(
        r.voice.handle_choice_key(key_of(K::Digit, 9)) && choose_calls(&r).is_empty(),
        "a digit beyond the items is swallowed without a call"
    );
    assert!(r.voice.handle_choice_key(key_of(K::Digit, 2)), "digit 2 is consumed");
    assert!(r.pump_until(|| choose_calls(&r).len() == 1), "one SpeechChoose is sent");
    let calls = choose_calls(&r);
    assert!(
        calls[0].choice_id == 7 && calls[0].action == pb::ChooseAction::Confirm as i32 && calls[0].index == 1,
        "digit 2 confirms index 1 of choice 7"
    );
    assert!(
        r.voice.handle_choice_key(key_of(K::Digit, 1)) && choose_calls(&r).len() == 1,
        "after the confirm, further keys are swallowed without a second call"
    );
    r.gw.push_event(ev_final("你号"));
    r.gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    assert!(r.pump_until(|| !r.host.commits().is_empty() && !r.voice.active()), "SpeechFinal commits the chosen text and ENDED ends the segment");
    assert_eq!(r.host.commits(), vec!["你号".to_string()], "the committed text is the chosen one");
    assert!(!r.voice.choice_active() && r.host.preedit().is_empty(), "the choice is closed and the preedit is cleared");
    assert!(!r.voice.handle_choice_key(key_of(K::Digit, 1)), "with no choice open the keys go back to the application");
}

// Down, Tab, Up move the highlight (it changes locally at once), each one sends MOVE; Enter confirms the highlighted item.
#[test]
fn choice_move_confirm() {
    let r = rig();
    r.begin_segment();
    for _ in 0..4 {
        push_choose_ok(&r.gw);
    }
    r.start_choice(7, &two_items(), 0, 0);
    assert!(r.voice.handle_choice_key(kind(K::Next)), "Down is consumed");
    assert_eq!(r.host.preedit(), "1 豆包:你好  [2 讯飞:你号]", "the highlight moves at once, before the Gateway answers");
    assert!(r.voice.handle_choice_key(kind(K::Next)), "Tab is consumed");
    assert_eq!(r.host.preedit(), "[1 豆包:你好]  2 讯飞:你号", "the highlight wraps to the first item");
    assert!(r.voice.handle_choice_key(kind(K::Previous)), "Shift+Tab is consumed");
    assert_eq!(r.host.preedit(), "1 豆包:你好  [2 讯飞:你号]", "the highlight wraps back to the last item");
    let moves = choose_calls(&r);
    let move_action = pb::ChooseAction::Move as i32;
    assert!(
        moves.len() == 3 && moves[0].action == move_action && moves[0].index == 1 && moves[1].index == 0 && moves[2].index == 1 && moves[2].choice_id == 7,
        "each move sends MOVE for the new index with choice 7"
    );
    // The Gateway pushes back the confirmed highlight (the countdown has stopped): this changes nothing on screen.
    r.gw.push_event(ev_choice(7, &two_items(), 1, 0, 0, &[]));
    assert!(
        r.pump_until(|| r.voice.choice_active()) && r.host.preedit() == "1 豆包:你好  [2 讯飞:你号]",
        "the Gateway's echo keeps the highlight"
    );
    assert!(r.voice.handle_choice_key(kind(K::Confirm)), "Enter is consumed");
    let all = choose_calls(&r);
    assert!(
        all.len() == 4 && all[3].action == pb::ChooseAction::Confirm as i32 && all[3].index == 1 && all[3].choice_id == 7,
        "Enter confirms the highlighted item (index 1) of choice 7, after the moves"
    );
    assert!(all[3].seq > all[2].seq, "CONFIRM is sent after the last MOVE");
}

// Esc cancels: SpeechCancel, nothing is committed; the session closes with shutdown.
#[test]
fn choice_esc_cancel() {
    let r = rig();
    r.begin_segment();
    push_speech_cancel_ok(&r.gw);
    push_close_session(&r.gw);
    r.start_choice(7, &two_items(), 0, 0);
    assert!(r.host.holds_escape(), "Esc is held while the card is open");
    assert!(r.voice.handle_choice_key(kind(K::Cancel)), "Esc is consumed");
    assert!(!r.host.holds_escape(), "Esc is given back when the card closes");
    assert_eq!(r.gw.count("SpeechCancel"), 1, "Esc sends SpeechCancel once");
    assert!(r.host.commits().is_empty(), "nothing is committed after Esc");
    assert!(!r.voice.choice_active() && !r.voice.active() && r.host.preedit().is_empty(), "Esc clears the choice and the panel");
    assert!(choose_calls(&r).is_empty(), "Esc sends no SpeechChoose");
    r.voice.shutdown();
    assert_eq!(r.gw.count("CloseSession"), 1, "the session closes cleanly at shutdown");
}

// The held Esc (a system hot key on macOS) cancels like the key itself.
#[test]
fn choice_held_escape_cancels() {
    let r = rig();
    r.begin_segment();
    push_speech_cancel_ok(&r.gw);
    r.start_choice(7, &two_items(), 0, 0);
    r.host.press_held_escape();
    assert_eq!(r.gw.count("SpeechCancel"), 1);
    assert!(!r.voice.choice_active() && !r.host.holds_escape() && r.host.commits().is_empty());
}

// While the choice card is open, the keyboard belongs to voice: non-modifier keys are swallowed, modifier keys pass through, and none send an RPC.
#[test]
fn choice_swallows_keys() {
    let r = rig();
    r.begin_segment();
    r.start_choice(7, &two_items(), 0, 0);
    assert!(r.voice.handle_choice_key(kind(K::Other)), "other keys are swallowed while choosing");
    assert!(!r.voice.handle_choice_key(kind(K::Modifier)), "modifiers are handed back to the application");
    assert!(r.gw.count("SpeechChoose") == 0 && r.gw.count("PinyinKey") == 0, "neither key sends an RPC");
    assert!(r.voice.choice_active(), "the choice stays open");
}

// Stale choices: a push with a smaller number, a push after confirmation, or a push after the segment ended, is ignored.
#[test]
fn choice_stale() {
    let r = rig();
    r.begin_segment();
    push_choose_ok(&r.gw);
    r.start_choice(5, &two_items(), 0, 0);
    r.gw.push_event(ev_choice(4, &[item(&["doubao"], "旧"), item(&["xunfei"], "旧二")], 1, 3000, 0, &[]));
    r.gw.push_event(ev_marker()); // marker: the earlier one has been handled. It draws nothing, so we can tell whether the old choice was drawn
    assert!(r.pump_until(|| r.host.log_contains(MARKER_LOG)), "the marker event is handled after the older choice");
    assert!(!r.host.preedit().contains('旧') && !r.host.shown().iter().any(|s| s.contains('旧')), "the older choice never reaches the preedit");
    assert_eq!(r.host.preedit(), "[1 豆包:你好]  2 讯飞:你号", "the current choice is kept as it was");
    r.gw.push_event(ev_choice(5, &two_items(), 1, 0, 0, &[])); // a push with the same number: updates the highlight
    assert!(r.pump_until(|| r.host.preedit() == "1 豆包:你好  [2 讯飞:你号]"), "an update of the open choice is applied");
    assert!(r.voice.handle_choice_key(key_of(K::Digit, 1)), "digit 1 confirms");
    assert!(r.pump_until(|| choose_calls(&r).len() == 1), "one CONFIRM is sent");
    // While confirmed and waiting for SpeechFinal, a push for the same choice must not reopen it.
    r.gw.push_event(ev_choice(5, &two_items(), 0, 3000, 0, &[]));
    assert!(
        r.pump_until(|| choose_calls(&r).len() == 1 && r.voice.choice_active()),
        "a repeat of the confirmed choice is ignored"
    );
    r.host.pump_for(ms(100));
    assert!(
        r.voice.handle_choice_key(key_of(K::Digit, 2)) && choose_calls(&r).len() == 1,
        "a key after the confirm is still swallowed without a call"
    );
    r.gw.push_event(ev_final("你号"));
    r.gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    r.pump_until(|| !r.voice.active());
    // A late choice after the segment ended: ignored. Use a voice error as the marker (outside the segment it shows a hint).
    r.gw.push_event(ev_choice(6, &two_items(), 0, 3000, 0, &[]));
    r.gw.push_event(ev_error(pb::ClientErrorCode::CapabilityUnavailable));
    assert!(r.pump_until(|| r.host.preedit() == "语音不可用"), "the marker error is handled after the late choice");
    assert!(!r.voice.choice_active(), "a choice that arrives after the segment ended is ignored");
    assert_eq!(r.host.commits(), vec!["你号".to_string()], "only the one final result is committed");
}

// Confirm when the Gateway says this choice does not exist (UNKNOWN_SESSION): the panel collapses, the segment ends, no choice is left.
#[test]
fn choice_session_gone() {
    let r = rig();
    r.begin_segment();
    push_choose_err(&r.gw, pb::ClientErrorCode::UnknownSession);
    r.start_choice(7, &two_items(), 0, 0);
    assert!(r.voice.handle_choice_key(key_of(K::Digit, 1)), "digit 1 is consumed even when the Gateway refuses");
    assert_eq!(r.gw.count("SpeechChoose"), 1, "one CONFIRM was attempted");
    assert!(!r.voice.choice_active() && !r.voice.active(), "the choice and the segment end cleanly");
    assert!(r.host.preedit().is_empty() && r.host.commits().is_empty(), "the panel is cleared and nothing is committed");
    assert!(!r.voice.handle_choice_key(key_of(K::Digit, 1)), "after that the keys belong to the application");
}

// The choice appears while the voice key is still held: the release is no longer sent to voice (the keyboard belongs to the choice card), and a new segment afterwards must start normally.
#[test]
fn choice_while_held() {
    let r = rig();
    push_open_session(&r.gw, "choice-held");
    push_speech_press_ok(&r.gw);
    push_speech_press_ok(&r.gw);
    push_choose_ok(&r.gw);
    push_close_session(&r.gw);
    assert!(r.voice.pressed(), "press starts a segment");
    r.start_choice(7, &two_items(), 0, 0);
    assert!(
        !r.voice.released() && r.gw.count("SpeechRelease") == 0,
        "the release of the held key after the choice opened is not a SpeechRelease"
    );
    assert!(r.voice.handle_choice_key(key_of(K::Digit, 1)), "digit 1 confirms the choice");
    r.gw.push_event(ev_final("你好世界"));
    r.gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    assert!(r.pump_until(|| !r.host.commits().is_empty() && !r.voice.active()), "the segment ends");
    assert!(r.voice.pressed() && r.gw.count("SpeechPress") == 2, "the next press starts a new segment (not taken for auto-repeat)");
}

// Lane snapshot: a single lane does not count as multiple engines (no lanes are drawn).
#[test]
fn choice_lanes_one_engine() {
    let r = rig();
    r.begin_segment();
    r.gw.push_event(ev_lanes(&[lane("doubao", pb::LaneState::Recognizing, "你好")], &[]));
    r.gw.push_event(ev_draft("草稿"));
    assert!(r.pump_until(|| r.host.preedit() == "草稿"), "a single lane does not replace the single-engine preedit");
}

// Helper process: lanes go into Scene.voice.lanes; the choice card goes into Scene.voice.choice; after moving the highlight the countdown is 0.
#[test]
fn choice_ui_scene() {
    isolate_config();
    let ui = UiRig::new();
    let r = Rig::with_ui(Some(ui.client().clone()));
    r.begin_segment();
    push_choose_ok(&r.gw);
    r.gw.push_event(ev_lanes(
        &[lane("doubao", pb::LaneState::Recognizing, "你好"), lane("xunfei", pb::LaneState::Recognizing, "你号")],
        &[],
    ));
    assert!(
        r.pump_until(|| ui.helper().scenes().last().is_some_and(|s| s.lanes.len() == 2)),
        "the lanes reach Scene.voice.lanes"
    );
    {
        let last = ui.helper().scenes().last().unwrap().clone();
        assert!(
            last.lanes[0].engine_id == "doubao" && last.lanes[0].text == "你好" && last.lanes[0].state == pb::LaneState::Recognizing as i32,
            "lane 1 carries engine, state and text"
        );
        assert!(last.lanes[1].engine_id == "xunfei" && last.lanes[1].text == "你号", "lane 2 carries engine and text");
    }
    r.start_choice(7, &two_items(), 0, 1);
    assert!(r.pump_until(|| ui.helper().scenes().last().is_some_and(|s| s.has_choice)), "the choice reaches Scene.voice.choice");
    {
        let last = ui.helper().scenes().last().unwrap().clone();
        assert!(last.lanes.is_empty(), "the choice replaces the lanes view");
        assert!(
            last.choice.engine_ids == ["doubao", "xunfei"] && last.choice.texts == ["你好", "你号"],
            "the choice items carry their engines and texts"
        );
        assert!(
            last.choice.highlight == 0 && last.choice.countdown_ms == 3000 && last.choice.countdown_total_ms == 3000 && last.choice.differences == 1,
            "highlight, countdown and differences are carried"
        );
        assert_eq!(last.phase, pb::SpeechPhase::Recognizing as i32, "the panel stays in the recognizing phase while choosing");
    }
    assert!(r.voice.handle_choice_key(kind(K::Next)), "Down moves the highlight");
    assert!(
        r.pump_until(|| ui.helper().scenes().last().is_some_and(|s| s.has_choice && s.choice.highlight == 1 && s.choice.countdown_ms == 0)),
        "after MOVE the scene shows the highlight on item 2 and no countdown"
    );
    assert!(r.host.preedit().is_empty(), "the preedit stays empty while the helper shows the choice");
    assert!(!r.host.warning_contains("你好"), "no recognized text in warnings");
}

// Data for the selection rate bar: SpeechLanes.record goes into the lane Scene's voice.record; the choice card, if it has no record, reuses the one the lanes carried; if it has one, the new one is used;
// with no history (empty), the Scene is also empty.
#[test]
fn choice_record() {
    isolate_config();
    let ui = UiRig::new();
    let r = Rig::with_ui(Some(ui.client().clone()));
    r.begin_segment();
    let record_of = |engine: &str| -> (u32, u32) {
        let all = ui.helper().scenes();
        let mut out = (999, 999);
        if let Some(last) = all.last() {
            for rec in &last.record {
                if rec.engine_id == engine {
                    out = (rec.places, rec.won);
                }
            }
        }
        out
    };
    // No history: the lane Scene carries no record.
    r.gw.push_event(ev_lanes(&[lane("doubao", pb::LaneState::Listening, "你"), lane("xunfei", pb::LaneState::Listening, "你")], &[]));
    assert!(r.pump_until(|| ui.helper().scenes().last().is_some_and(|s| s.lanes.len() == 2)), "the lanes scene is shown");
    assert!(ui.helper().scenes().last().unwrap().record.is_empty(), "no history: the lanes scene carries no record");
    // With history: one entry per engine, in the order the lane snapshot carried.
    r.gw.push_event(ev_lanes(
        &[lane("doubao", pb::LaneState::Recognizing, "你好"), lane("xunfei", pb::LaneState::Recognizing, "你号")],
        &[rec("doubao", 5, 3), rec("xunfei", 5, 2)],
    ));
    assert!(r.pump_until(|| ui.helper().scenes().last().is_some_and(|s| s.record.len() == 2)), "the lanes record reaches Scene.voice.record");
    assert!(record_of("doubao") == (5, 3) && record_of("xunfei") == (5, 2), "places and won are carried per engine");
    assert_eq!(ui.helper().scenes().last().unwrap().record[0].engine_id, "doubao", "the record keeps the engines' order");
    // The choice card carries no record: reuse the lanes' (the choice card appears while the UI still draws this one).
    r.gw.push_event(ev_choice(7, &two_items(), 0, 3000, 1, &[]));
    assert!(r.pump_until(|| ui.helper().scenes().last().is_some_and(|s| s.has_choice)), "the choice scene is shown");
    assert_eq!(record_of("doubao"), (5, 3), "a choice without a record keeps the last known one");
    // The choice card carries a new record: use it (an update pushed by the Gateway).
    r.gw.push_event(ev_choice(7, &two_items(), 1, 0, 1, &[rec("doubao", 6, 3), rec("xunfei", 6, 3)]));
    assert!(
        r.pump_until(|| ui.helper().scenes().last().is_some_and(|s| s.has_choice && s.choice.highlight == 1)),
        "the echo scene is shown"
    );
    assert_eq!(record_of("xunfei"), (6, 3), "a record on the choice replaces the older one");
    assert!(!r.host.warning_contains("你好"), "no recognized text in warnings");
}

// Mouse: the helper process reports a click on item 2 of the choice card -> CONFIRM. A stale scene_seq is ignored.
#[test]
fn choice_mouse() {
    isolate_config();
    let ui = UiRig::new();
    let r = Rig::with_ui(Some(ui.client().clone()));
    r.begin_segment();
    push_choose_ok(&r.gw);
    push_choose_ok(&r.gw);
    r.start_choice(7, &two_items(), 0, 0);
    let mut choice_seq = 0;
    assert!(
        r.pump_until(|| {
            for s in ui.helper().scenes() {
                if s.has_choice {
                    choice_seq = s.seq;
                }
            }
            choice_seq != 0
        }),
        "the helper gets the choice scene"
    );
    assert!(ui.helper().push_choice_picked(choice_seq + 100, 0), "a click for a scene that never carried a choice is sent");
    assert!(ui.helper().push_choice_picked(choice_seq, 1), "a click on the choice scene is sent");
    assert!(r.pump_until(|| choose_calls(&r).len() == 1), "the click sends one SpeechChoose");
    let calls = choose_calls(&r);
    assert!(
        calls[0].choice_id == 7 && calls[0].action == pb::ChooseAction::Confirm as i32 && calls[0].index == 1,
        "the click confirms index 1 of choice 7 (the click for an unknown scene was ignored)"
    );
    r.gw.push_event(ev_final("你号"));
    r.gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    assert!(r.pump_until(|| !r.host.commits().is_empty() && !r.voice.active()), "the final result ends the segment");
    assert_eq!(r.host.commits(), vec!["你号".to_string()], "the clicked text is committed");
}

#[test]
fn a_sentence_put_together_on_the_card_is_committed_by_enter() {
    isolate_config();
    let ui = UiRig::new();
    let r = Rig::with_ui(Some(ui.client().clone()));
    r.begin_segment();
    push_choose_ok(&r.gw);
    push_choose_ok(&r.gw);
    push_choose_ok(&r.gw);
    push_choose_ok(&r.gw);
    r.start_choice(7, &two_items(), 0, 0);
    let mut choice_seq = 0;
    assert!(
        r.pump_until(|| {
            for s in ui.helper().scenes() {
                if s.has_choice {
                    choice_seq = s.seq;
                }
            }
            choice_seq != 0
        }),
        "the helper gets the choice scene"
    );
    // Picking readings stops the countdown with a MOVE that keeps the highlight; Enter then confirms with the sentence.
    let composed = ChoiceComposed { scene_seq: choice_seq, text: "你浩".to_string(), suffix: None, translate: None, forks: vec![ForkMark { start: 1, len: 1, by_hand: true, flags: 11 }] };
    assert!(ui.helper().push_message(HelperBody::ChoiceComposed(composed)), "a sentence put together on the choice scene");
    assert!(r.pump_until(|| choose_calls(&r).len() == 1), "composing stops the countdown once");
    assert!(r.voice.handle_choice_key(kind_of(0xff0d, false, false)));
    assert!(r.pump_until(|| choose_calls(&r).len() == 2), "Enter sends CONFIRM");
    let calls = choose_calls(&r);
    assert_eq!((calls[0].action, calls[0].index, calls[0].text.as_str()), (pb::ChooseAction::Move as i32, 0, ""));
    assert_eq!((calls[1].action, calls[1].index, calls[1].text.as_str()), (pb::ChooseAction::Confirm as i32, 0, "你浩"));
    assert_eq!(calls[1].forks, [pb::ForkMark { start: 1, len: 1, by_hand: true, flags: 11 }], "where the forks stand goes with it");
}

// Arrow keys move between items until the helper says the card shows forks; from then on they go to the forks, and the countdown stops.
#[test]
fn choice_arrows_go_to_the_forks_once_they_are_shown() {
    isolate_config();
    let ui = UiRig::new();
    let r = Rig::with_ui(Some(ui.client().clone()));
    r.begin_segment();
    push_choose_ok(&r.gw);
    push_choose_ok(&r.gw);
    r.start_choice(7, &two_items(), 0, 3000);
    let mut choice_seq = 0;
    assert!(
        r.pump_until(|| {
            for s in ui.helper().scenes() {
                if s.has_choice {
                    choice_seq = s.seq;
                }
            }
            choice_seq != 0 && r.voice.helper_showing()
        }),
        "the helper draws the card"
    );
    assert!(ui.helper().push_message(HelperBody::ChoiceForks(ChoiceForks { scene_seq: choice_seq, shown: true })));
    r.host.pump_for(std::time::Duration::from_millis(200));
    assert!(r.voice.handle_choice_key(kind(K::Down)), "Down is consumed");
    let sent = || ui.helper().scenes().iter().rev().find(|s| s.has_choice).map(|s| (s.choice.fork_key, s.choice.highlight));
    assert!(r.pump_until(|| sent() == Some(((1, ForkKey::Down as i32), 0))), "the key reaches the card and the highlight stays: {:?}", sent());
    assert!(r.pump_until(|| choose_calls(&r).len() == 1), "a MOVE stops the countdown");
    assert_eq!(choose_calls(&r)[0].index, 0);
    // A digit names a column here: it never commits an item.
    assert!(r.voice.handle_choice_key(key_of(K::Digit, 2)), "the digit is consumed");
    let column = || ui.helper().scenes().iter().rev().find(|s| s.has_choice).map(|s| (s.choice.fork_key, s.choice.fork_column));
    assert!(r.pump_until(|| column() == Some(((2, ForkKey::Column as i32), 2))), "the digit reaches the card: {:?}", column());
    assert!(choose_calls(&r).iter().all(|c| c.action == pb::ChooseAction::Move as i32));
}

// Mouse: while recognition is still in progress (before the choice card appears), a click on one lane of the comparison panel -> PICK_LANE, carrying that lane's engine id.
// A lane with no text, a scene_seq for a lane that was never drawn, and clicks after the choice card appears are all ignored.
#[test]
fn lane_mouse_picks_that_engine_at_once() {
    isolate_config();
    let ui = UiRig::new();
    let r = Rig::with_ui(Some(ui.client().clone()));
    r.begin_segment();
    push_choose_ok(&r.gw);
    r.gw.push_event(ev_lanes(
        &[lane("doubao", pb::LaneState::Recognizing, "你好"), lane("xunfei", pb::LaneState::Recognizing, "")],
        &[],
    ));
    let mut lanes_seq = 0;
    assert!(
        r.pump_until(|| {
            if let Some(s) = ui.helper().scenes().last() {
                if s.lanes.len() == 2 {
                    lanes_seq = s.seq;
                }
            }
            lanes_seq != 0
        }),
        "the helper gets the lanes scene"
    );
    assert!(ui.helper().push_lane_picked(lanes_seq + 100, 0), "a click for a scene that never carried lanes is sent");
    assert!(ui.helper().push_lane_picked(lanes_seq, 1), "a click on the lane without text is sent");
    assert!(ui.helper().push_lane_picked(lanes_seq, 9), "a click past the last lane is sent");
    assert!(ui.helper().push_lane_picked(lanes_seq, 0), "a click on the lane with text is sent");
    assert!(r.pump_until(|| choose_calls(&r).len() == 1), "only the click on a lane with text sends SpeechChoose");
    let calls = choose_calls(&r);
    assert!(
        calls[0].action == pb::ChooseAction::PickLane as i32 && calls[0].engine_id == "doubao",
        "the click picks the first engine (the other clicks were ignored)"
    );
    // A pick already sent is not sent a second time before SpeechFinal.
    assert!(ui.helper().push_lane_picked(lanes_seq, 0), "a second click is sent");
    r.pump_until(|| false);
    assert_eq!(choose_calls(&r).len(), 1, "no second SpeechChoose while the first is pending");
    r.gw.push_event(ev_final("你好"));
    r.gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    assert!(r.pump_until(|| !r.host.commits().is_empty() && !r.voice.active()), "the final result ends the segment");
    assert_eq!(r.host.commits(), vec!["你好".to_string()], "the picked lane's text is committed");
}

// ---------------------------------------------------------------------------
// Double-tap the record key: does not record; reopens the last choice card (decision 0030)
// ---------------------------------------------------------------------------

/// First voice segment: press, the choice card appears, digit 1 confirms and commits "你好世界". Afterwards the choice card has appeared in this session.
fn finish_first_choice(r: &Rig) {
    r.begin_segment();
    r.start_choice(5, &two_items(), 0, 1);
    push_choose_ok(&r.gw);
    assert!(r.voice.handle_choice_key(key_of(K::Digit, 1)), "digit 1 confirms the first choice");
    r.gw.push_event(ev_final("你好世界"));
    r.gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    assert!(r.pump_until(|| !r.host.commits().is_empty() && !r.voice.active()), "the first segment ends");
}

/// Tap: press (starts a voice segment, which records on press), then release at once; the overlay is never drawn.
fn tap(r: &Rig) {
    push_speech_press_ok(&r.gw);
    push_speech_release_ok(&r.gw);
    assert!(r.voice.pressed(), "the tap press is consumed");
    assert!(r.voice.released(), "the tap release is consumed");
}

#[test]
fn double_tap_reopens_the_previous_choice_instead_of_recording() {
    let r = rig();
    push_close_session(&r.gw);
    finish_first_choice(&r);
    assert_eq!(r.gw.count("SpeechPress"), 1);

    tap(&r);
    assert_eq!(r.gw.count("SpeechPress"), 2, "the first tap starts a segment as usual");
    push_reopen_ok(&r.gw);
    assert!(r.voice.pressed(), "the second press is consumed");
    assert_eq!(r.gw.count("SpeechReopenChoice"), 1, "it asks the Gateway for the previous choice");
    assert_eq!(r.gw.count("SpeechPress"), 2, "and does not start another recording");

    // The late events of the tapped segment that was ended arrive first, then the reopened choice card: the former must not close the latter.
    r.gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    r.gw.push_event(ev_no_speech());
    r.gw.push_event(ev_choice(6, &two_items(), 0, 0, 1, &[]));
    assert!(r.pump_until(|| r.voice.choice_active()), "the previous comparison is shown again");
    assert!(r.voice.active(), "the card owns the keyboard like any choice");
    assert_eq!(r.host.preedit(), "[1 豆包:你好]  2 讯飞:你号  (1 处不同)", "the same items, highlight on the one picked last time");
    assert!(r.host.commits().len() == 1, "nothing is inserted yet");

    // Pick the other item: only inserts the new text (does not delete the old), then collapses.
    push_choose_ok(&r.gw);
    assert!(r.voice.handle_choice_key(key_of(K::Digit, 2)), "digit 2 picks the other text");
    let chosen: Vec<_> = choose_calls(&r).into_iter().filter(|c| c.choice_id == 6).collect();
    assert!(chosen.len() == 1 && chosen[0].index == 1, "the reopened card answers with its own choice id");
    r.gw.push_event(ev_final("你号世界"));
    r.gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    assert!(
        r.pump_until(|| r.host.commits().len() == 2 && !r.voice.active()),
        "the other text is committed and the card closes"
    );
    assert_eq!(r.host.commits()[1], "你号世界");
    assert!(!r.voice.choice_active());
}

#[test]
fn esc_closes_a_reopened_card_without_inserting_anything() {
    let r = rig();
    push_close_session(&r.gw);
    finish_first_choice(&r);
    tap(&r);
    push_reopen_ok(&r.gw);
    assert!(r.voice.pressed());
    r.gw.push_event(ev_choice(6, &two_items(), 0, 0, 1, &[]));
    assert!(r.pump_until(|| r.voice.choice_active()));
    push_speech_cancel_ok(&r.gw);
    assert!(r.voice.handle_choice_key(kind(K::Cancel)), "Esc is consumed");
    assert!(!r.voice.choice_active() && !r.voice.active(), "the card is gone");
    assert_eq!(r.gw.count("SpeechCancel"), 1);
    assert_eq!(r.host.commits().len(), 1, "nothing new is inserted");
}

#[test]
fn a_slow_second_press_is_not_a_double_tap() {
    let r = rig();
    push_close_session(&r.gw);
    finish_first_choice(&r);
    tap(&r);
    std::thread::sleep(pinshuo_frontend_core::voice::DOUBLE_TAP_WINDOW + std::time::Duration::from_millis(100));
    assert!(r.voice.pressed(), "the press is taken as usual");
    assert_eq!(r.gw.count("SpeechReopenChoice"), 0, "too late to be a double tap");
}

#[test]
fn double_tap_with_nothing_to_reopen_falls_back_to_a_normal_press() {
    let r = rig();
    push_close_session(&r.gw);
    push_open_session(&r.gw, "choice-none");
    tap(&r);
    push_reopen_err(&r.gw, pb::ClientErrorCode::NoPreviousChoice);
    assert!(r.voice.pressed(), "the second press is taken as usual");
    assert_eq!(r.gw.count("SpeechReopenChoice"), 1, "the Gateway is the one that knows there is nothing to reopen");
    assert!(!r.voice.choice_active());
    assert_eq!(r.gw.count("SpeechPress"), 1, "the tap's segment is still the only one");
}

// On press SpeechPress blocks the main thread, so the overlay timer may fire before the release event: a tap like this still counts as a tap, and double-tap still holds.
#[test]
fn a_tap_whose_overlay_timer_fired_first_still_counts() {
    let r = rig();
    push_close_session(&r.gw);
    finish_first_choice(&r);
    push_speech_press_ok(&r.gw);
    push_speech_release_ok(&r.gw);
    assert!(r.voice.pressed());
    r.host.fire_all_timers(); // the 150 ms overlay timer fires first: "listening" is already drawn
    assert!(r.voice.released(), "the release is consumed");
    push_reopen_ok(&r.gw);
    assert!(r.voice.pressed(), "the second press is consumed");
    assert_eq!(r.gw.count("SpeechReopenChoice"), 1, "it is still a double tap");
}

#[test]
fn a_long_hold_is_not_a_tap() {
    let r = rig();
    push_close_session(&r.gw);
    finish_first_choice(&r);
    push_speech_press_ok(&r.gw);
    push_speech_release_ok(&r.gw);
    assert!(r.voice.pressed());
    std::thread::sleep(pinshuo_frontend_core::voice::TAP_MAX_HOLD + std::time::Duration::from_millis(100));
    assert!(r.voice.released());
    assert!(r.voice.pressed(), "the next press is a normal one");
    assert_eq!(r.gw.count("SpeechReopenChoice"), 0, "a long hold is dictation, not a tap");
}

#[test]
fn speech_heard_during_the_hold_is_not_a_tap() {
    let r = rig();
    push_close_session(&r.gw);
    finish_first_choice(&r);
    push_speech_press_ok(&r.gw);
    push_speech_release_ok(&r.gw);
    assert!(r.voice.pressed());
    r.gw.push_event(ev_draft("你好"));
    assert!(r.pump_until(|| r.host.preedit().contains("你好")), "the draft is shown");
    assert!(r.voice.released());
    assert!(r.voice.pressed(), "the next press is a normal one");
    assert_eq!(r.gw.count("SpeechReopenChoice"), 0, "someone was speaking: not a tap");
}

#[test]
fn a_refused_reopen_falls_back_and_asks_again_next_time() {
    let r = rig();
    push_close_session(&r.gw);
    finish_first_choice(&r);
    tap(&r);
    push_reopen_err(&r.gw, pb::ClientErrorCode::NoPreviousChoice);
    assert!(r.voice.pressed(), "the press is taken as usual when there is nothing to reopen");
    assert_eq!(r.gw.count("SpeechReopenChoice"), 1);
    assert!(!r.voice.choice_active());
    r.gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    assert!(r.pump_until(|| !r.voice.active()), "the tap segment ends");
    tap(&r);
    push_reopen_err(&r.gw, pb::ClientErrorCode::NoPreviousChoice);
    assert!(r.voice.pressed());
    assert_eq!(r.gw.count("SpeechReopenChoice"), 2, "every double tap asks again: the Gateway decides");
}
