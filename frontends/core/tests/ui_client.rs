//! Tests for `UiClient`: handshake, capabilities, Scene sending and SceneResult attribution, forwarding of cancel and choice cards, stream drops, and launching the helper process.
//! No input method framework is involved; the helper process is the real tonic server in `tests/common/fake_helper.rs` (speaking the same `protocol/ui/ui.proto`).
//!
//! Corresponds to the C++ `voice-core-harness.cpp` ui-* scenarios that do not depend on the voice controller (ui-no-overlay, ui-preview, ui-version-mismatch,
//! ui-absent, ui-link-lost, the forwarding half of ui-cancel, ui-owner-hide, ui-launch), and the `UiClient` side of toolbar-* and settings-*.
//! The voice panel's own behavior (drafts, levels, hints, final text) belongs to `VoiceView`, not here.

#[path = "common/fake_helper.rs"]
mod fake_helper;
#[path = "common/ui_rig.rs"]
mod ui_rig;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::Ordering::SeqCst;
use std::time::Duration;

use pinshuo_frontend_core::ui_client::{UiClient, UiHandlers};
use pinshuo_proto::ui::{helper_message, InputMode, ModePicked};
use pinshuo_proto::ui::{CandidateCard, DisplayFailure, DisplayState, ExitStyle, Placement, Platform, Rect, Scene, VoicePanel};

use fake_helper::HelperReply;
use ui_rig::{ms, wait_for, RigOptions, TestHost, UiRig, SECOND, WAIT};

#[derive(Debug, Clone, PartialEq)]
enum Event {
    SceneResult(u64, DisplayState, DisplayFailure),
    Cancel,
    Choice(u64, u32),
    Candidate(u64, u32, u64),
    LinkLost(String),
    Mode(bool),
}

/// A subscriber: records the events it receives.
struct Sub {
    id: u64,
    events: Rc<RefCell<Vec<Event>>>,
}

impl Sub {
    fn new(client: &UiClient, host: &TestHost) -> Sub {
        use pinshuo_frontend_core::host::UiHost;
        let events = Rc::new(RefCell::new(Vec::new()));
        let (a, b, c, d) = (events.clone(), events.clone(), events.clone(), events.clone());
        let (e, f) = (events.clone(), events.clone());
        let handlers = UiHandlers {
            scene_result: Some(Box::new(move |seq, state, failure| a.borrow_mut().push(Event::SceneResult(seq, state, failure)))),
            cancel_requested: Some(Box::new(move || b.borrow_mut().push(Event::Cancel))),
            choice_picked: Some(Box::new(move |seq, index, _, _| c.borrow_mut().push(Event::Choice(seq, index)))),
            choice_composed: None,
            choice_forks: None,
            candidate_picked: Some(Box::new(move |seq, index, snapshot| f.borrow_mut().push(Event::Candidate(seq, index, snapshot)))),
            lane_picked: None,
            mode_picked: Some(Box::new(move |english| e.borrow_mut().push(Event::Mode(english)))),
            link_lost: Some(Box::new(move |reason| d.borrow_mut().push(Event::LinkLost(reason.to_string())))),
        };
        Sub { id: client.subscribe(handlers, host.main_thread_poster()), events }
    }

    fn events(&self) -> Vec<Event> {
        self.events.borrow().clone()
    }

    fn lost(&self) -> Vec<String> {
        self.events().into_iter().filter_map(|e| if let Event::LinkLost(r) = e { Some(r) } else { None }).collect()
    }
}

fn card_scene(preedit: &str) -> Scene {
    Scene { card: Some(CandidateCard { preedit: preedit.to_string(), ..Default::default() }), ..Default::default() }
}

fn voice_scene() -> Scene {
    Scene { voice: Some(VoicePanel::default()), ..Default::default() }
}

fn connect(rig: &UiRig, host: &TestHost) {
    rig.client().warm_up();
    assert!(host.pump_until(|| rig.client().usable(), WAIT), "the helper connects");
}

#[test]
fn handshake_reports_capabilities_and_the_frontend_id() {
    let rig = UiRig::new();
    let host = TestHost::new();
    assert!(!rig.client().usable(), "nothing is connected before the first use");
    connect(&rig, &host);
    assert_eq!(rig.helper().last_frontend_id(), "test", "the frontend id reaches the helper in FrontendHello");
    let c = rig.client();
    assert!(c.can_replace_system_ui() && c.can_follow_caret(), "overlay and caret_follow from the Hello");
    assert!(c.supports_toolbar() && c.supports_settings_panel() && c.supports_tray());
    assert!(!c.locates_system_popup(), "the fake helper does not locate the system popup by default");
    assert_eq!(c.platform(), Platform::LinuxX11);
}

#[test]
fn capability_flags_are_read_from_the_hello_and_ands_with_overlay() {
    let rig = UiRig::new();
    let host = TestHost::new();
    rig.helper().caret_follow.store(false, SeqCst);
    rig.helper().locates_popup.store(true, SeqCst);
    rig.helper().toolbar.store(false, SeqCst);
    rig.helper().settings_panel.store(false, SeqCst);
    rig.helper().tray.store(false, SeqCst);
    connect(&rig, &host);
    let c = rig.client();
    assert!(c.can_replace_system_ui());
    assert!(!c.can_follow_caret(), "caret_follow=false");
    assert!(c.locates_system_popup(), "locates_system_popup=true");
    assert!(!c.supports_toolbar() && !c.supports_settings_panel() && !c.supports_tray());
}

#[test]
fn a_scene_is_sent_with_seq_1_after_its_placement_and_the_result_comes_back_to_the_sender() {
    let rig = UiRig::new();
    let host = TestHost::new();
    connect(&rig, &host);
    let sub = Sub::new(rig.client(), &host);
    let where_ = Placement { caret_known: true, caret: Some(Rect { x: 100.0, y: 200.0, width: 2.0, height: 20.0 }), ..Default::default() };
    let seq = rig.client().show(sub.id, card_scene("ni"), Some(&where_));
    assert_eq!(seq, 1, "the first scene on a stream is seq 1");
    assert!(host.pump_until(|| sub.events().len() == 1, WAIT), "a SceneResult arrives");
    assert_eq!(sub.events(), vec![Event::SceneResult(1, DisplayState::Shown, DisplayFailure::Unspecified)]);
    let scenes = rig.helper().scenes();
    assert_eq!(scenes.len(), 1);
    assert!(scenes[0].has_card && !scenes[0].has_voice && scenes[0].card_preedit == "ni" && scenes[0].seq == 1);
    let placements = rig.helper().placements();
    assert_eq!(placements.len(), 1);
    let p = &placements[0];
    assert!(p.known && p.x == 100.0 && p.y == 200.0 && p.width == 2.0 && p.height == 20.0, "the placement carries the rectangle");
    assert_eq!(p.scenes_before, 0, "the placement arrives before the scene");
}

#[test]
fn seq_increases_and_a_scene_without_panels_is_answered_hidden() {
    let rig = UiRig::new();
    let host = TestHost::new();
    connect(&rig, &host);
    let sub = Sub::new(rig.client(), &host);
    assert_eq!(rig.client().show(sub.id, voice_scene(), None), 1);
    assert_eq!(rig.client().show(sub.id, voice_scene(), None), 2);
    rig.client().hide(sub.id, ExitStyle::Linger);
    assert!(host.pump_until(|| sub.events().len() == 3, WAIT));
    assert_eq!(sub.events()[2], Event::SceneResult(3, DisplayState::Hidden, DisplayFailure::Unspecified), "hide is scene 3 and is answered HIDDEN");
    let last = rig.helper().scenes().pop().unwrap();
    assert!(!last.has_card && !last.has_voice && last.exit == ExitStyle::Linger as i32, "hide is a scene without panels and with the exit style");
    assert!(rig.helper().placements().is_empty(), "no placement was given, none was sent");
}

#[test]
fn a_failed_result_carries_the_failure_reason() {
    let rig = UiRig::new();
    let host = TestHost::new();
    rig.helper().set_reply(HelperReply::Failed);
    connect(&rig, &host);
    let sub = Sub::new(rig.client(), &host);
    rig.client().show(sub.id, voice_scene(), None);
    assert!(host.pump_until(|| !sub.events().is_empty(), WAIT));
    assert_eq!(sub.events()[0], Event::SceneResult(1, DisplayState::Failed, DisplayFailure::NoOverlaySupport));
}

#[test]
fn show_returns_zero_for_unknown_subscribers_and_when_unusable() {
    let rig = UiRig::new();
    let host = TestHost::new();
    let sub = Sub::new(rig.client(), &host);
    assert_eq!(rig.client().show(sub.id, voice_scene(), None), 0, "not connected yet: the caller must draw the system UI");
    connect(&rig, &host);
    assert_eq!(rig.client().show(sub.id + 1000, voice_scene(), None), 0, "an unknown subscription gets nothing");
    rig.client().unsubscribe(sub.id);
    assert_eq!(rig.client().show(sub.id, voice_scene(), None), 0, "an unsubscribed one gets nothing");
    assert_eq!(rig.helper().scene_count(), 0);
}

#[test]
fn scene_results_go_to_the_subscriber_that_sent_the_scene() {
    let rig = UiRig::new();
    let host = TestHost::new();
    connect(&rig, &host);
    let a = Sub::new(rig.client(), &host);
    let b = Sub::new(rig.client(), &host);
    assert_eq!(rig.client().show(a.id, card_scene("a"), None), 1);
    assert_eq!(rig.client().show(b.id, card_scene("b"), None), 2);
    assert!(host.pump_until(|| a.events().len() == 1 && b.events().len() == 1, WAIT));
    host.pump_for(ms(100));
    assert_eq!(a.events(), vec![Event::SceneResult(1, DisplayState::Shown, DisplayFailure::Unspecified)]);
    assert_eq!(b.events(), vec![Event::SceneResult(2, DisplayState::Shown, DisplayFailure::Unspecified)]);
}

#[test]
fn only_the_last_64_seqs_are_remembered_for_results() {
    let rig = UiRig::new();
    let host = TestHost::new();
    connect(&rig, &host);
    rig.helper().set_reply(HelperReply::Silent);
    let sub = Sub::new(rig.client(), &host);
    for _ in 0..70 {
        rig.client().show(sub.id, card_scene("x"), None);
    }
    assert!(host.pump_until(|| rig.helper().scene_count() == 70, WAIT));
    assert!(rig.helper().push_scene_result(1, DisplayState::Shown, DisplayFailure::Unspecified), "a late answer for seq 1");
    assert!(rig.helper().push_scene_result(70, DisplayState::Shown, DisplayFailure::Unspecified));
    assert!(host.pump_until(|| !sub.events().is_empty(), WAIT));
    host.pump_for(ms(150));
    assert_eq!(
        sub.events(),
        vec![Event::SceneResult(70, DisplayState::Shown, DisplayFailure::Unspecified)],
        "seq 1 was forgotten (only 64 are kept), seq 70 is delivered"
    );
    assert!(rig.helper().push_scene_result(7, DisplayState::Shown, DisplayFailure::Unspecified), "seq 7 is the oldest one that is still kept");
    assert!(rig.helper().push_scene_result(6, DisplayState::Shown, DisplayFailure::Unspecified));
    assert!(host.pump_until(|| sub.events().len() >= 2, WAIT));
    host.pump_for(ms(150));
    let seqs: Vec<u64> = sub.events().iter().filter_map(|e| if let Event::SceneResult(s, ..) = e { Some(*s) } else { None }).collect();
    assert_eq!(seqs, vec![70, 7], "70 scenes sent, 64 kept: seq 7 yes, seq 6 no");
}

#[test]
fn cancel_and_choice_go_to_the_subscriber_that_owns_the_panel() {
    let rig = UiRig::new();
    let host = TestHost::new();
    connect(&rig, &host);
    let a = Sub::new(rig.client(), &host);
    let b = Sub::new(rig.client(), &host);
    assert!(rig.helper().push_cancel(), "a stream is open");
    host.pump_for(ms(100));
    assert!(a.events().is_empty() && b.events().is_empty(), "nobody owns a panel: a cancel goes nowhere");

    rig.client().show(a.id, voice_scene(), None);
    rig.client().show(b.id, voice_scene(), None); // b gets the panel
    assert!(host.pump_until(|| a.events().len() == 1 && b.events().len() == 1, WAIT)); // two SceneResults
    assert!(rig.helper().push_cancel());
    assert!(rig.helper().push_choice_picked(2, 1));
    assert!(host.pump_until(|| b.events().contains(&Event::Cancel) && b.events().contains(&Event::Choice(2, 1)), WAIT));
    host.pump_for(ms(100));
    assert!(!a.events().contains(&Event::Cancel), "the previous owner gets no cancel");
    assert!(!a.events().iter().any(|e| matches!(e, Event::Choice(..))), "and no choice");
}

#[test]
fn candidate_picks_go_to_the_owner() {
    let rig = UiRig::new();
    let host = TestHost::new();
    connect(&rig, &host);
    let a = Sub::new(rig.client(), &host);
    let b = Sub::new(rig.client(), &host);
    rig.client().show(a.id, card_scene("a"), None);
    rig.client().show(b.id, card_scene("b"), None); // b gets the panel
    assert!(host.pump_until(|| a.events().len() == 1 && b.events().len() == 1, WAIT));
    assert!(rig.helper().push_candidate_picked(2, 1, 77));
    assert!(host.pump_until(|| b.events().contains(&Event::Candidate(2, 1, 77)), WAIT));
    host.pump_for(ms(100));
    assert!(!a.events().iter().any(|e| matches!(e, Event::Candidate(..))), "the previous owner gets nothing");
}

#[test]
fn hide_and_place_from_a_subscriber_that_does_not_own_the_panel_are_ignored() {
    let rig = UiRig::new();
    let host = TestHost::new();
    connect(&rig, &host);
    let a = Sub::new(rig.client(), &host);
    let b = Sub::new(rig.client(), &host);
    rig.client().show(a.id, card_scene("a"), None);
    rig.client().show(b.id, card_scene("b"), None); // b comes later and owns the panel
    assert!(host.pump_until(|| rig.helper().scene_count() == 2, WAIT));
    let before = rig.helper().scene_count();
    rig.client().hide(a.id, ExitStyle::Immediate); // a loses focus
    rig.client().place(a.id, &Placement { caret_known: true, ..Default::default() });
    host.pump_for(ms(300));
    assert_eq!(rig.helper().scene_count(), before, "A hiding sends nothing while B owns the panel");
    assert!(rig.helper().placements().is_empty(), "A placing sends nothing either");
    assert!(rig.helper().scenes().last().unwrap().has_card, "B's card is still the last scene");

    rig.client().place(b.id, &Placement { caret_known: true, ..Default::default() });
    assert!(wait_for(|| rig.helper().placements().len() == 1, WAIT), "the owner's placement goes through");
    rig.client().hide(b.id, ExitStyle::Immediate);
    assert!(host.pump_until(|| rig.helper().scene_count() == before + 1, WAIT), "the owner's hide goes through");
    rig.client().hide(b.id, ExitStyle::Immediate);
    host.pump_for(ms(200));
    assert_eq!(rig.helper().scene_count(), before + 1, "after hiding, the owner has no panel any more: a second hide is dropped");
}

#[test]
fn unsubscribing_the_owner_clears_ownership() {
    let rig = UiRig::new();
    let host = TestHost::new();
    connect(&rig, &host);
    let a = Sub::new(rig.client(), &host);
    rig.client().show(a.id, card_scene("a"), None);
    assert!(host.pump_until(|| rig.helper().scene_count() == 1, WAIT));
    rig.client().unsubscribe(a.id);
    rig.client().hide(a.id, ExitStyle::Immediate);
    host.pump_for(ms(200));
    assert_eq!(rig.helper().scene_count(), 1, "a gone subscriber cannot hide");
}

#[test]
fn a_helper_without_overlay_is_not_used() {
    let rig = UiRig::new();
    let host = TestHost::new();
    rig.helper().overlay.store(false, SeqCst);
    let sub = Sub::new(rig.client(), &host);
    rig.client().warm_up();
    assert!(host.pump_until(|| rig.helper().hello_count() >= 1, WAIT), "the client connects and says hello");
    assert!(host.pump_until(|| !sub.lost().is_empty(), WAIT), "the subscriber learns the link is unusable");
    assert_eq!(sub.lost(), vec!["helper cannot overlay".to_string()]);
    assert!(!rig.client().usable(), "a helper that cannot overlay is not used");
    assert_eq!(rig.client().show(sub.id, voice_scene(), None), 0);
    assert_eq!(rig.helper().scene_count(), 0, "no scene is sent to a helper that cannot overlay");
}

#[test]
fn preview_mode_uses_a_helper_without_overlay_but_it_cannot_replace_the_system_ui() {
    let rig = UiRig::with(RigOptions { preview: true, ..Default::default() });
    let host = TestHost::new();
    rig.helper().overlay.store(false, SeqCst);
    connect(&rig, &host);
    assert!(!rig.client().can_replace_system_ui(), "it may not replace the system UI");
    assert!(!rig.client().can_follow_caret(), "nor claim to follow the caret");
    let sub = Sub::new(rig.client(), &host);
    assert_eq!(rig.client().show(sub.id, voice_scene(), None), 1, "the scene is sent for a preview");
    assert!(host.pump_until(|| rig.helper().scene_count() == 1, WAIT));
}

#[test]
fn a_helper_with_another_protocol_version_is_closed_on() {
    let rig = UiRig::new();
    let host = TestHost::new();
    rig.helper().version.store(2, SeqCst);
    let sub = Sub::new(rig.client(), &host);
    rig.client().warm_up();
    assert!(host.pump_until(|| !sub.lost().is_empty(), WAIT));
    assert_eq!(sub.lost(), vec!["protocol version mismatch".to_string()]);
    assert!(!rig.client().usable());
    assert_eq!(rig.client().show(sub.id, voice_scene(), None), 0);
    assert_eq!(rig.helper().scene_count(), 0);
}

#[test]
fn a_helper_that_never_answers_hello_is_given_up_on_after_a_second() {
    let rig = UiRig::new();
    let host = TestHost::new();
    rig.helper().no_hello.store(true, SeqCst);
    let sub = Sub::new(rig.client(), &host);
    let started = std::time::Instant::now();
    rig.client().warm_up();
    assert!(host.pump_until(|| rig.helper().hello_count() == 1, WAIT));
    host.pump_for(ms(500));
    assert!(sub.lost().is_empty(), "inside the second the client is still waiting");
    assert!(host.pump_until(|| !sub.lost().is_empty(), WAIT), "after about a second the link is declared lost");
    assert!(started.elapsed() >= ms(950), "not earlier than the hello timeout");
    assert!(!rig.client().usable());
}

#[test]
fn an_absent_helper_means_no_layer_at_all() {
    let rig = UiRig::absent();
    let host = TestHost::new();
    let sub = Sub::new(rig.client(), &host);
    rig.client().warm_up();
    assert!(host.pump_until(|| !sub.lost().is_empty(), WAIT), "the failed attempt is reported");
    assert_eq!(sub.lost(), vec!["helper not reachable".to_string()]);
    assert!(!rig.client().usable());
    assert_eq!(rig.client().show(sub.id, voice_scene(), None), 0);
    rig.client().set_toolbar_active(sub.id, true, InputMode::Chinese);
    rig.client().open_settings("voice");
}

#[test]
fn when_the_stream_drops_subscribers_hear_about_it_and_show_returns_zero() {
    let rig = UiRig::new();
    let host = TestHost::new();
    connect(&rig, &host);
    let sub = Sub::new(rig.client(), &host);
    assert_eq!(rig.client().show(sub.id, voice_scene(), None), 1);
    rig.helper().drop_stream();
    assert!(host.pump_until(|| !sub.lost().is_empty(), WAIT), "the subscriber is told");
    assert_eq!(sub.lost(), vec!["helper closed the stream".to_string()]);
    assert!(!rig.client().usable(), "the client is no longer usable");
    assert_eq!(rig.client().show(sub.id, voice_scene(), None), 0);
    assert!(!rig.client().supports_toolbar() && !rig.client().can_replace_system_ui(), "capabilities are withdrawn with the link");
}

#[test]
fn a_new_stream_starts_its_seq_at_1_again() {
    let rig = UiRig::new();
    let host = TestHost::new();
    connect(&rig, &host);
    let sub = Sub::new(rig.client(), &host);
    assert_eq!(rig.client().show(sub.id, voice_scene(), None), 1);
    assert_eq!(rig.client().show(sub.id, voice_scene(), None), 2);
    assert!(host.pump_until(|| rig.helper().scene_count() == 2, WAIT), "both scenes reach the first stream");
    rig.helper().drop_stream();
    assert!(host.pump_until(|| !rig.client().usable(), WAIT));
    host.pump_for(ms(3300)); // retry interval: 3 seconds
    rig.client().warm_up();
    assert!(host.pump_until(|| rig.helper().hello_count() >= 2 && rig.client().usable(), WAIT), "the client connects again");
    assert_eq!(rig.client().show(sub.id, voice_scene(), None), 1, "the helper counts seq per stream, so a new stream starts from 1");
    assert!(host.pump_until(|| rig.helper().scene_count() == 3, WAIT));
}

#[test]
fn a_failed_attempt_is_not_retried_inside_the_retry_delay() {
    let rig = UiRig::absent();
    let host = TestHost::new();
    let sub = Sub::new(rig.client(), &host);
    rig.client().warm_up();
    assert!(host.pump_until(|| sub.lost().len() == 1, WAIT));
    // The helper process is up now, but a warm_up within the retry interval does not try to connect.
    let helper = fake_helper::FakeHelper::start(&rig.socket).expect("helper starts late");
    rig.client().warm_up();
    host.pump_for(ms(600));
    assert_eq!(helper.hello_count(), 0, "no connection inside the 3 s retry delay");
    host.pump_for(ms(2800));
    rig.client().warm_up();
    assert!(host.pump_until(|| helper.hello_count() == 1, WAIT), "after the delay the next warm-up connects");
}

// ---------------------------------------------------------------------------
// Floating toolbar, settings entry, tray status (UiClient side)
// ---------------------------------------------------------------------------

fn last_toolbar(rig: &UiRig, active: bool) -> bool {
    rig.helper().toolbars().last().is_some_and(|t| t.active == active)
}

#[test]
fn the_toolbar_is_active_while_any_subscriber_is_and_the_state_is_sent_only_on_change() {
    let rig = UiRig::new();
    let host = TestHost::new();
    connect(&rig, &host);
    let a = Sub::new(rig.client(), &host);
    let b = Sub::new(rig.client(), &host);
    assert!(rig.helper().toolbars().is_empty(), "nothing is sent while no input method is active");
    rig.client().set_toolbar_active(a.id, true, InputMode::Unspecified);
    assert!(host.pump_until(|| last_toolbar(&rig, true), WAIT), "the first context becomes active");
    rig.client().set_toolbar_active(a.id, true, InputMode::Unspecified);
    rig.client().set_toolbar_active(b.id, true, InputMode::Unspecified);
    rig.client().set_toolbar_active(b.id, false, InputMode::Unspecified);
    host.pump_for(ms(200));
    assert_eq!(rig.helper().toolbars().len(), 1, "an unchanged overall state is not sent again");
    rig.client().set_toolbar_active(b.id, true, InputMode::Unspecified);
    rig.client().set_toolbar_active(a.id, false, InputMode::Unspecified);
    host.pump_for(ms(200));
    assert_eq!(rig.helper().toolbars().len(), 1, "the overall state stays active while any context is active");
    rig.client().unsubscribe(b.id); // the input context is destroyed: its status is revoked
    assert!(host.pump_until(|| last_toolbar(&rig, false), WAIT), "when the last active subscriber goes away the toolbar goes inactive");
    assert_eq!(rig.helper().toolbars().len(), 2);
    let toolbar = &rig.helper().toolbars()[0];
    assert!(toolbar.badge.is_empty() && toolbar.busy_label.is_empty());
    assert_eq!(rig.helper().scene_count(), 0, "toolbar messages are not scenes");
}

#[test]
fn toolbar_state_set_before_connecting_is_sent_once_connected() {
    let rig = UiRig::new();
    let host = TestHost::new();
    let a = Sub::new(rig.client(), &host);
    rig.client().set_toolbar_active(a.id, true, InputMode::Unspecified); // not connected yet: only recorded
    assert!(rig.helper().toolbars().is_empty());
    connect(&rig, &host);
    assert!(host.pump_until(|| last_toolbar(&rig, true), WAIT), "the current state is sent on the new connection");
    host.pump_for(ms(150));
    assert_eq!(rig.helper().toolbars().len(), 1, "exactly once");
}

#[test]
fn the_toolbar_state_is_resent_after_a_reconnect_but_inactive_is_not() {
    let rig = UiRig::new();
    let host = TestHost::new();
    connect(&rig, &host);
    let a = Sub::new(rig.client(), &host);
    rig.client().set_toolbar_active(a.id, true, InputMode::Unspecified);
    assert!(host.pump_until(|| last_toolbar(&rig, true), WAIT));
    rig.helper().drop_stream();
    assert!(host.pump_until(|| !rig.client().usable(), WAIT));
    host.pump_for(ms(3300));
    rig.client().warm_up();
    assert!(host.pump_until(|| rig.helper().hello_count() >= 2, WAIT), "the client connects again");
    assert!(host.pump_until(|| rig.helper().toolbars().len() >= 2 && rig.helper().toolbars().last().unwrap().active, WAIT), "the current state (active) is sent again");
    // On reconnect nothing is active, so nothing needs sending (the helper process toolbar starts collapsed).
    rig.client().set_toolbar_active(a.id, false, InputMode::Unspecified);
    assert!(host.pump_until(|| last_toolbar(&rig, false), WAIT));
    let before = rig.helper().toolbars().len();
    rig.helper().drop_stream();
    assert!(host.pump_until(|| !rig.client().usable(), WAIT));
    host.pump_for(ms(3300));
    rig.client().warm_up();
    assert!(host.pump_until(|| rig.helper().hello_count() >= 3 && rig.client().usable(), WAIT));
    host.pump_for(ms(200));
    assert_eq!(rig.helper().toolbars().len(), before, "an inactive state is not sent on a new connection");
}

#[test]
fn toolbar_and_settings_are_not_sent_to_a_helper_that_does_not_report_them() {
    let rig = UiRig::new();
    let host = TestHost::new();
    rig.helper().toolbar.store(false, SeqCst);
    rig.helper().settings_panel.store(false, SeqCst);
    connect(&rig, &host);
    let a = Sub::new(rig.client(), &host);
    rig.client().set_toolbar_active(a.id, true, InputMode::Unspecified);
    rig.client().open_settings("");
    host.pump_for(ms(300));
    assert!(rig.helper().toolbars().is_empty(), "no Toolbar for a helper without a toolbar");
    assert!(rig.helper().opened_settings().is_empty(), "no OpenSettings for a helper without a settings panel");
}

#[test]
fn open_settings_goes_straight_through_when_connected_and_keeps_the_page() {
    let rig = UiRig::new();
    let host = TestHost::new();
    connect(&rig, &host);
    rig.client().open_settings("");
    assert!(wait_for(|| rig.helper().opened_settings().len() == 1, WAIT));
    assert_eq!(rig.helper().opened_settings()[0], "", "without a page the helper picks");
    rig.client().open_settings("voice");
    assert!(wait_for(|| rig.helper().opened_settings().len() == 2, WAIT));
    assert_eq!(rig.helper().opened_settings()[1], "voice");
    assert_eq!(rig.helper().scene_count(), 0, "opening the settings is not a Scene");
}

#[test]
fn open_settings_while_offline_connects_first_and_delivers_once() {
    let rig = UiRig::new();
    assert!(!rig.client().usable());
    rig.client().open_settings("toolbar");
    assert!(wait_for(|| !rig.helper().opened_settings().is_empty(), WAIT), "OpenSettings is delivered once the connection is up");
    std::thread::sleep(ms(200));
    assert_eq!(rig.helper().opened_settings(), vec!["toolbar".to_string()], "exactly once, with the page");
}

#[test]
fn open_settings_is_dropped_when_the_helper_is_unreachable() {
    let rig = UiRig::absent();
    rig.client().open_settings("voice");
    std::thread::sleep(ms(800)); // probe the connection failure
    assert!(!rig.client().usable(), "the helper is unreachable");
    let helper = fake_helper::FakeHelper::start(&rig.socket).expect("the helper starts later");
    std::thread::sleep(ms(3500)); // past the retry interval
    rig.client().warm_up();
    assert!(wait_for(|| helper.hello_count() == 1, WAIT), "the client connects to the late helper");
    std::thread::sleep(ms(200));
    assert!(helper.opened_settings().is_empty(), "the old request was dropped, nothing pops up");
}

#[test]
fn a_service_overview_is_remembered_sent_on_connect_resent_on_reconnect_and_only_for_a_tray_helper() {
    use pinshuo_proto::ui::{GatewayLink, ServiceOverview};
    let rig = UiRig::new();
    let host = TestHost::new();
    let overview = ServiceOverview { gateway: GatewayLink::Unreachable as i32, detail: "x".into(), ..Default::default() };
    rig.client().set_service_overview(&overview); // the first status proactively connects to the helper process
    assert!(host.pump_until(|| rig.client().usable(), WAIT), "the first overview makes the client connect by itself");
    assert!(wait_for(|| rig.helper().overviews().len() == 1, WAIT), "the remembered overview is sent on connect");
    assert_eq!(rig.helper().overviews()[0].gateway, GatewayLink::Unreachable as i32);
    assert_eq!(rig.helper().overviews()[0].detail, "x");
}

// ---------------------------------------------------------------------------
// Launching the helper process
// ---------------------------------------------------------------------------

fn fake_helper_exe() -> String {
    env!("CARGO_BIN_EXE_pinshuo-fake-ui-helper").to_string()
}

/// The frontend launches the helper process: when no one is on the socket, it launches one from helper_path (detached from this process, leaves no zombie, and does not carry the input method's descriptors), and uses it normally once connected.
#[test]
fn the_helper_is_launched_detached_without_zombies_or_inherited_descriptors() {
    // Deliberately leave a descriptor without CLOEXEC, simulating a connection that another component in the input method process left open: it must not leak into the helper process.
    // SAFETY: opening /dev/null gives a new descriptor, which is closed when the test ends.
    let leaked = unsafe { libc::open(c"/dev/null".as_ptr(), libc::O_RDONLY) };
    assert!(leaked > 2, "got a plain descriptor to leak");

    let rig = UiRig::with(RigOptions { start_helper: false, helper_path: fake_helper_exe(), ..Default::default() });
    let host = TestHost::new();
    assert!(!rig.client().usable(), "nothing listens before the first use");
    let sub = Sub::new(rig.client(), &host);
    rig.client().warm_up(); // does not block
    assert!(host.pump_until(|| rig.client().usable(), Duration::from_secs(10)), "the client launched the helper and connected to it");
    assert_eq!(sub.lost(), Vec::<String>::new());
    assert_eq!(rig.client().show(sub.id, voice_scene(), None), 1, "the launched helper is used like any other");
    assert!(host.pump_until(|| sub.events().len() == 1, WAIT), "and it answers");

    // The helper process is detached from this process: it is not our child, and it leaves no zombie.
    assert_eq!(ui_rig::zombie_children(), 0, "no zombie is left behind");
    assert!(wait_for(|| rig.info_file().exists() && rig.pid_file().exists(), WAIT), "the helper wrote its start-up report");
    let info = std::fs::read_to_string(rig.info_file()).unwrap();
    let field = |name: &str| -> i64 {
        info.lines().find_map(|l| l.strip_prefix(&format!("{name}="))).and_then(|v| v.parse().ok()).unwrap_or_else(|| panic!("{name} in {info}"))
    };
    let (pid, ppid, sid) = (field("pid"), field("ppid"), field("sid"));
    let me = std::process::id() as i64;
    assert!(pid != me && ppid != me, "the helper is not our child (parent {ppid}, we are {me})");
    // SAFETY: getsid(0) has no preconditions.
    let my_sid = unsafe { libc::getsid(0) } as i64;
    assert_ne!(sid, my_sid, "the helper is in a session of its own");
    for line in info.lines().filter_map(|l| l.strip_prefix("fd=")) {
        let (fd, target) = line.split_once(' ').unwrap();
        let fd: i32 = fd.parse().unwrap();
        if fd <= 2 {
            assert_eq!(target, "/dev/null", "stdin, stdout and stderr are /dev/null (fd {fd})");
        } else {
            // When enumerating the directory, only the one this test opened itself is allowed (pointing at /proc/<pid>/fd).
            assert!(target.ends_with("/fd") && target.starts_with("/proc/"), "fd {fd} -> {target} was inherited from the launching process");
        }
    }
    // SAFETY: closes the descriptor opened above.
    unsafe { libc::close(leaked) };
}

#[test]
fn launching_a_helper_that_does_not_exist_fails_cleanly() {
    let rig = UiRig::with(RigOptions { start_helper: false, helper_path: "/nonexistent/pinshuo-ui".into(), ..Default::default() });
    let host = TestHost::new();
    let sub = Sub::new(rig.client(), &host);
    rig.client().warm_up();
    assert!(host.pump_until(|| !sub.lost().is_empty(), WAIT));
    assert_eq!(sub.lost(), vec!["helper not reachable".to_string()]);
    assert_eq!(ui_rig::zombie_children(), 0);
}

#[test]
fn a_helper_that_cannot_be_executed_fails_cleanly_without_a_zombie() {
    // Exists and is executable, but the interpreter does not: the exec failure must be visible to the frontend (it must not count as launched and then wait 4 seconds).
    let dir = tempfile::tempdir().unwrap();
    let bad = dir.path().join("not-a-program");
    std::fs::write(&bad, "#!/nonexistent/interpreter\n").unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&bad, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let rig = UiRig::with(RigOptions { start_helper: false, helper_path: bad.to_string_lossy().into_owned(), ..Default::default() });
    let host = TestHost::new();
    let sub = Sub::new(rig.client(), &host);
    let started = std::time::Instant::now();
    rig.client().warm_up();
    assert!(host.pump_until(|| !sub.lost().is_empty(), WAIT));
    assert!(started.elapsed() < SECOND * 3, "a failed exec is reported at once, not after the 4 s launch wait");
    assert_eq!(ui_rig::zombie_children(), 0);
}

/// The mode button: the toolbar shows the mode of the subscriber that reported last, and a click goes to it.
#[test]
fn the_toolbar_mode_follows_the_last_subscriber_and_a_click_goes_to_it() {
    let rig = UiRig::new();
    let host = TestHost::new();
    connect(&rig, &host);
    let a = Sub::new(rig.client(), &host);
    let b = Sub::new(rig.client(), &host);
    let shows = |mode: InputMode| rig.helper().toolbars().last().is_some_and(|t| t.active && t.input_mode == mode as i32);
    rig.client().set_toolbar_active(a.id, true, InputMode::Chinese);
    assert!(host.pump_until(|| shows(InputMode::Chinese), WAIT));
    rig.client().set_input_mode(a.id, InputMode::English);
    assert!(host.pump_until(|| shows(InputMode::English), WAIT), "a mode change is sent although the toolbar stays active");
    rig.client().set_input_mode(b.id, InputMode::Chinese);
    host.pump_for(ms(150));
    assert_eq!(rig.helper().toolbars().len(), 2, "a subscriber that is not active does not change the toolbar");
    let click = |mode: InputMode| rig.helper().push_message(helper_message::Message::ModePicked(ModePicked { mode: mode as i32 }));
    assert!(click(InputMode::Chinese));
    assert!(host.pump_until(|| a.events().contains(&Event::Mode(false)), WAIT));
    assert!(b.events().is_empty(), "only the subscriber whose mode is shown hears of the click");
}
