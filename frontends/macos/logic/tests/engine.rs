//! The macOS engine end to end on Linux: a real fake Gateway over loopback TCP (the transport the Mac uses), a real `Client` and session,
//! the real key routing; only the IMK surface and the main queue are test doubles.

mod common;

use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use common::fake_gateway::{FakeGateway, Scripted};
use common::host::*;
use common::{FakeMicrophone, RecordingSurface, TestDispatcher};
use pinshuo_frontend_core::address::GatewayAddress;
use pinshuo_frontend_core::client::Client;
use pinshuo_frontend_core::connection::Connection;
use pinshuo_macos_logic::engine::{Engine, LogFn, CALL_TIMEOUT};
use pinshuo_macos_logic::keys::{flags, key_code, MacKey};
use pinshuo_macos_logic::main_thread::MainThread;
use pinshuo_proto::client as pb;
use pinshuo_proto::client::PinyinOutcome as Out;

const ANSI_N: u16 = 0x2D;
const ANSI_I: u16 = 0x22;
const ANSI_1: u16 = 0x12;
const ANSI_2: u16 = 0x13;

struct Rig {
    gw: FakeGateway,
    surface: Rc<RecordingSurface>,
    queue: Arc<TestDispatcher>,
    engine: Engine,
}

fn rig(key: usize) -> Rig {
    let gw = FakeGateway::start_loopback().expect("fake gateway");
    let address = GatewayAddress {
        target: gw.target().to_string(),
    };
    let client = Rc::new(Client::new(
        Connection::new(&address).unwrap(),
        CALL_TIMEOUT,
        "macos",
    ));
    let surface = Rc::new(RecordingSurface::default());
    let queue = TestDispatcher::new();
    let log: LogFn = Arc::new(|_, _| {});
    let engine = Engine::new(
        key,
        &client,
        surface.clone(),
        MainThread::new(queue.clone()),
        log,
        Rc::new(FakeMicrophone),
        None,
    );
    Rig {
        gw,
        surface,
        queue,
        engine,
    }
}

fn letter(code: u16, c: char) -> MacKey {
    MacKey::new(code, &c.to_string(), 0)
}

fn marked(r: &Rig) -> Option<String> {
    r.surface.marked.borrow().as_ref().map(|(t, _)| t.clone())
}

fn shown(r: &Rig) -> Vec<String> {
    r.surface
        .candidates
        .borrow()
        .as_ref()
        .map(|c| c.texts.clone())
        .unwrap_or_default()
}

#[test]
fn typing_shows_marked_text_and_candidates_then_space_commits() {
    let r = rig(1);
    r.gw.open_session.push(open_ok("s-1"));
    r.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "n", &N, 0, 1)));
    r.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "ni", &NI, 0, 2)));
    assert!(r.engine.key_down(&letter(ANSI_N, 'n')));
    assert!(r.engine.key_down(&letter(ANSI_I, 'i')));
    assert_eq!(marked(&r).as_deref(), Some("ni"));
    assert_eq!(
        r.surface.marked.borrow().as_ref().unwrap().1,
        2,
        "caret at the end, in UTF-16 units"
    );
    assert_eq!(shown(&r), first_page(&NI));
    assert_eq!(r.engine.candidate_texts(), first_page(&NI));
    assert!(r.engine.composing());

    r.gw.pinyin_key
        .push(key_ok(result(Out::Committed, "你", "", &[], 0, 3)));
    assert!(r.engine.key_down(&MacKey::new(key_code::SPACE, " ", 0)));
    assert_eq!(*r.surface.inserted.borrow(), vec!["你".to_string()]);
    assert_eq!(marked(&r), None);
    assert!(shown(&r).is_empty());
    assert!(!r.engine.composing());
    assert!(
        !r.surface
            .calls
            .borrow()
            .iter()
            .skip_while(|c| *c != "insert")
            .any(|c| c == "clear_marked"),
        "no clear after insertText replaced the marked text"
    );
    let _ = r.queue.pump_until(Duration::from_millis(50), || false);
}

#[test]
fn digit_selects_the_row_and_click_selects_by_text() {
    let r = rig(2);
    r.gw.open_session.push(open_ok("s-2"));
    r.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "n", &N, 0, 7)));
    assert!(r.engine.key_down(&letter(ANSI_N, 'n')));
    r.gw.pinyin_select
        .push(select_ok(result(Out::Committed, "哪", "", &[], 0, 8)));
    assert!(r.engine.key_down(&MacKey::new(ANSI_2, "2", 0)));
    assert_eq!(*r.surface.inserted.borrow(), vec!["哪".to_string()]);
    let selects = r.gw.calls_of("PinyinSelect");
    assert_eq!(selects.len(), 1);
    assert_eq!(selects[0].index_in_page, 1, "digit 2 is row 1");

    r.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "n", &N, 0, 9)));
    assert!(r.engine.key_down(&letter(ANSI_N, 'n')));
    r.gw.pinyin_select
        .push(select_ok(result(Out::Committed, "呢", "", &[], 0, 10)));
    assert!(r.engine.pick_text("呢"));
    assert_eq!(
        r.surface.inserted.borrow().last().map(String::as_str),
        Some("呢")
    );
    assert!(!r.engine.pick_text("不在这页"));
}

#[test]
fn keys_for_the_app_send_nothing() {
    let r = rig(3);
    assert!(!r.engine.key_down(&MacKey::new(ANSI_N, "n", flags::COMMAND)));
    assert!(!r.engine.key_down(&MacKey::new(ANSI_N, "N", flags::SHIFT)));
    assert!(!r
        .engine
        .key_down(&MacKey::new(ANSI_N, "N", flags::CAPS_LOCK)));
    assert!(
        !r.engine.key_down(&MacKey::new(ANSI_1, "1", 0)),
        "a digit with no composition goes to the app"
    );
    assert!(r.gw.calls_of("PinyinKey").is_empty());
    assert!(r.gw.calls_of("OpenSession").is_empty());
}

#[test]
fn gateway_down_hands_keys_to_the_app_without_hanging() {
    let Rig {
        gw,
        surface,
        engine,
        ..
    } = rig(4);
    drop(gw); // nothing listens on the port any more
    let started = std::time::Instant::now();
    assert!(
        !engine.key_down(&letter(ANSI_N, 'n')),
        "the letter goes to the app"
    );
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "bounded by the connect and call deadlines"
    );
    assert!(surface.marked.borrow().is_none());
}

#[test]
fn commit_composition_drops_it_with_a_reset() {
    let r = rig(5);
    r.gw.open_session.push(open_ok("s-5"));
    r.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "n", &N, 0, 1)));
    assert!(r.engine.key_down(&letter(ANSI_N, 'n')));
    r.gw.pinyin_reset.push(reset_ok());
    r.engine.commit_composition();
    assert_eq!(r.gw.calls_of("PinyinReset").len(), 1);
    assert_eq!(marked(&r), None);
    assert!(shown(&r).is_empty());
    assert!(
        r.surface.inserted.borrow().is_empty(),
        "the pinyin letters are not inserted"
    );
}

#[test]
fn deactivate_releases_the_session() {
    let r = rig(6);
    r.gw.open_session.push(open_ok("s-6"));
    r.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "n", &N, 0, 1)));
    assert!(r.engine.key_down(&letter(ANSI_N, 'n')));
    r.gw.pinyin_reset.push(reset_ok());
    r.gw.close_session.push(close_ok());
    r.engine.deactivate();
    assert!(
        r.queue.pump_until(Duration::from_secs(2), || !r
            .gw
            .calls_of("CloseSession")
            .is_empty()),
        "the session is closed"
    );
    assert_eq!(marked(&r), None);
}

/// What the Gateway answers to one press and release; every call is recorded either way.
fn script_voice(gw: &FakeGateway) {
    gw.state().open_session.push(Scripted::ok(pb::OpenSessionResponse {
        outcome: Some(pb::open_session_response::Outcome::Result(pb::OpenSessionResult {
            session_id: "voice".into(),
            protocol_version: 1,
        })),
    }));
    gw.state().speech_press.push(Scripted::ok(pb::SpeechPressResponse {
        outcome: Some(pb::speech_press_response::Outcome::Result(())),
    }));
    gw.state().speech_release.push(Scripted::ok(pb::SpeechReleaseResponse {
        outcome: Some(pb::speech_release_response::Outcome::Result(())),
    }));
}

/// Decision 0085: holding the voice key records, releasing it stops the microphone and ends the segment; the release reaches the Gateway.
#[test]
fn holding_the_voice_key_records_and_releases() {
    let rig = rig(90);
    script_voice(&rig.gw);
    rig.engine.voice_key(true);
    assert_eq!(rig.gw.state().count("SpeechPress"), 1);
    rig.engine.voice_key(false);
    assert_eq!(rig.gw.state().count("SpeechRelease"), 1);
}

#[test]
fn a_key_typed_with_the_voice_key_held_cancels_the_recording_and_goes_to_the_application() {
    let rig = rig(91);
    script_voice(&rig.gw);
    rig.engine.voice_key(true);
    assert!(!rig.engine.key_down(&MacKey::new(ANSI_N, "n", flags::OPTION)));
    assert_eq!(rig.gw.state().count("SpeechCancel"), 1);
    rig.engine.voice_key(false);
    assert_eq!(rig.gw.state().count("SpeechRelease"), 0);
}

#[test]
fn a_shift_tap_switches_to_english_and_back() {
    let r = rig(90);
    r.gw.open_session.push(open_ok("s-1"));
    r.gw.pinyin_key.push(key_ok(result(Out::Composing, "", "n", &N, 0, 1)));
    r.gw.pinyin_key.push(key_ok(result(Out::Committed, "n", "", &[], 0, 2)));
    let tap = || {
        r.engine.modifiers_changed(key_code::SHIFT_L, flags::SHIFT);
        r.engine.modifiers_changed(key_code::SHIFT_L, 0);
    };

    assert!(r.engine.key_down(&letter(ANSI_N, 'n')));
    tap();
    assert_eq!(*r.surface.inserted.borrow(), vec!["n".to_string()], "the letters are committed as typed");
    assert!(!r.engine.composing());
    assert!(!r.engine.key_down(&letter(ANSI_I, 'i')), "English mode: the application gets the key");

    // Shift used to type a capital is not a tap.
    r.engine.modifiers_changed(key_code::SHIFT_L, flags::SHIFT);
    assert!(!r.engine.key_down(&MacKey::new(ANSI_N, "N", flags::SHIFT)));
    r.engine.modifiers_changed(key_code::SHIFT_L, 0);
    assert!(!r.engine.key_down(&letter(ANSI_I, 'i')));

    r.gw.pinyin_key.push(key_ok(result(Out::Composing, "", "n", &N, 0, 3)));
    tap();
    assert!(r.engine.key_down(&letter(ANSI_N, 'n')), "back in Chinese mode");
    let badges: Vec<String> = r.surface.calls.borrow().iter().filter(|c| c.starts_with("mode_")).cloned().collect();
    assert_eq!(badges, ["mode_english", "mode_chinese"]);
}
