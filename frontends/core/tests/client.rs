//! Behavior of `Connection` and `Client` against a real tonic server (the fake Gateway): request fields, reply conversion, error classification, deadlines, and event streams.

mod common;

use std::sync::mpsc;
use std::time::{Duration, Instant};

use common::fake_gateway::{FakeGateway, Scripted};
use common::host::*;
use pinshuo_frontend_core::address::GatewayAddress;
use pinshuo_frontend_core::client::{Client, PinyinEventStream, SessionEventStream};
use pinshuo_frontend_core::connection::Connection;
use pinshuo_frontend_core::types::CallKind;
use pinshuo_proto::client as pb;
use pinshuo_proto::client::ClientErrorCode as Code;

struct Rig {
    gw: FakeGateway,
    client: Client,
    _dir: tempfile::TempDir,
}

fn rig() -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let gw = FakeGateway::start_unix(&dir.path().join("g.sock")).unwrap();
    let address = GatewayAddress {
        target: gw.target().to_string(),
    };
    let client = Client::new(
        Connection::new(&address).unwrap(),
        Duration::from_millis(700),
        "test-frontend",
    );
    Rig {
        gw,
        client,
        _dir: dir,
    }
}

fn business<T>(code: Code) -> Scripted<T>
where
    T: Default,
    Scripted<T>: WithCode,
{
    Scripted::ok(T::default()).with_code(code)
}

// Helper: attaches the Error branch to each kind of Response.
trait WithCode {
    fn with_code(self, code: Code) -> Self;
}

macro_rules! impl_with_code {
    ($resp:ident, $module:ident) => {
        impl WithCode for Scripted<pb::$resp> {
            fn with_code(mut self, code: Code) -> Self {
                self.response.outcome = Some(pb::$module::Outcome::Error(pb::ClientError {
                    code: code as i32,
                    ..Default::default()
                }));
                self
            }
        }
    };
}
impl_with_code!(OpenSessionResponse, open_session_response);
impl_with_code!(CloseSessionResponse, close_session_response);
impl_with_code!(PinyinKeyResponse, pinyin_key_response);
impl_with_code!(PinyinSelectResponse, pinyin_select_response);
impl_with_code!(PinyinResetResponse, pinyin_reset_response);
impl_with_code!(SpeechPressResponse, speech_press_response);
impl_with_code!(SpeechReleaseResponse, speech_release_response);
impl_with_code!(SpeechCancelResponse, speech_cancel_response);
impl_with_code!(SpeechChooseResponse, speech_choose_response);

#[test]
fn open_session_sends_the_frontend_id_and_returns_the_id() {
    let r = rig();
    r.gw.open_session.push(open_ok("abc"));
    assert_eq!(r.client.open_session().unwrap(), "abc");
    assert_eq!(r.gw.calls_of("OpenSession")[0].frontend_id, "test-frontend");
}

#[test]
fn business_errors_carry_the_code_and_a_detail_without_gateway_text() {
    let r = rig();
    r.gw.open_session
        .push(business(Code::CapabilityUnavailable));
    let e = r.client.open_session().unwrap_err();
    assert_eq!(e.kind, CallKind::Business);
    assert_eq!(e.error_code, Code::CapabilityUnavailable);
    assert_eq!(e.detail, "OpenSession refused with ClientError code 3");
}

#[test]
fn transport_errors_carry_the_grpc_status_number() {
    let r = rig();
    r.gw.open_session.push(open_down(tonic::Code::Unavailable));
    let e = r.client.open_session().unwrap_err();
    assert_eq!(e.kind, CallKind::Transport);
    assert_eq!(e.error_code, Code::Unspecified);
    assert_eq!(e.detail, "OpenSession failed with gRPC status 14");
    // Queue empty: UNIMPLEMENTED = 12, so an extra call fails instead of passing silently.
    let e = r.client.open_session().unwrap_err();
    assert_eq!(e.detail, "OpenSession failed with gRPC status 12");
}

#[test]
fn an_answer_without_an_outcome_is_a_transport_failure() {
    let r = rig();
    r.gw.open_session
        .push(Scripted::ok(pb::OpenSessionResponse::default()));
    r.gw.pinyin_key
        .push(Scripted::ok(pb::PinyinKeyResponse::default()));
    r.gw.pinyin_select
        .push(Scripted::ok(pb::PinyinSelectResponse::default()));
    let e = r.client.open_session().unwrap_err();
    assert_eq!(
        (e.kind, e.detail.as_str()),
        (CallKind::Transport, "OpenSession returned no outcome")
    );
    let e = r.client.pinyin_key("s", 0x41).unwrap_err();
    assert_eq!(
        (e.kind, e.detail.as_str()),
        (CallKind::Transport, "PinyinKey returned no outcome")
    );
    let e = r.client.pinyin_select("s", 0, 0).unwrap_err();
    assert_eq!(
        (e.kind, e.detail.as_str()),
        (CallKind::Transport, "PinyinSelect returned no outcome")
    );
}

#[test]
fn close_reset_and_the_speech_calls_map_errors_and_send_their_fields() {
    let r = rig();
    r.gw.close_session.push(close_ok());
    r.gw.close_session.push(business(Code::UnknownSession));
    assert!(r.client.close_session("s-9").is_ok());
    assert_eq!(
        r.client.close_session("s-9").unwrap_err().error_code,
        Code::UnknownSession
    );

    r.gw.pinyin_reset.push(reset_ok());
    r.gw.pinyin_reset.push(business(Code::InvalidRequest));
    assert!(r.client.pinyin_reset("s-1").is_ok());
    assert_eq!(
        r.client.pinyin_reset("s-1").unwrap_err().error_code,
        Code::InvalidRequest
    );

    r.gw.speech_press
        .push(Scripted::ok(pb::SpeechPressResponse::default()));
    r.gw.speech_press.push(business(Code::PinyinComposing));
    assert!(r
        .client
        .speech_press("s-1", &strings(&["doubao", "sensevoice"]), pb::InputFieldKind::Unspecified, "zh-en")
        .is_ok());
    assert_eq!(
        r.client.speech_press("s-1", &[], pb::InputFieldKind::Normal, "").unwrap_err().error_code,
        Code::PinyinComposing
    );
    let presses = r.gw.calls_of("SpeechPress");
    assert_eq!(presses[0].speech_engines, ["doubao", "sensevoice"]);
    assert!(presses[1].speech_engines.is_empty());
    assert_eq!(presses[0].field_kind, pb::InputFieldKind::Unspecified as i32, "the field kind travels with the press");
    assert_eq!(presses[1].field_kind, pb::InputFieldKind::Normal as i32);
    assert_eq!(presses[0].translate, "zh-en", "the translation direction travels with the press");
    assert_eq!(presses[1].translate, "", "empty is off");

    r.gw.speech_release
        .push(Scripted::ok(pb::SpeechReleaseResponse::default()));
    r.gw.speech_release.push(business(Code::NotInSpeech));
    assert!(r.client.speech_release("s-1").is_ok());
    assert_eq!(
        r.client.speech_release("s-1").unwrap_err().error_code,
        Code::NotInSpeech
    );

    r.gw.speech_cancel
        .push(Scripted::ok(pb::SpeechCancelResponse::default()));
    r.gw.speech_cancel.push(business(Code::UnknownSession));
    assert!(r.client.speech_cancel("s-1").is_ok());
    assert_eq!(
        r.client.speech_cancel("s-1").unwrap_err().detail,
        "SpeechCancel refused with ClientError code 2"
    );

    r.gw.speech_choose
        .push(Scripted::ok(pb::SpeechChooseResponse::default()));
    r.gw.speech_choose.push(business(Code::InvalidRequest));
    assert!(r
        .client
        .speech_choose("s-1", 77, pb::ChooseAction::Confirm, 2)
        .is_ok());
    assert_eq!(
        r.client
            .speech_choose("s-1", 78, pb::ChooseAction::Move, 9)
            .unwrap_err()
            .error_code,
        Code::InvalidRequest
    );
    let chooses = r.gw.calls_of("SpeechChoose");
    assert_eq!(
        (chooses[0].choice_id, chooses[0].action, chooses[0].index),
        (77, pb::ChooseAction::Confirm as i32, 2)
    );
    assert_eq!(
        (chooses[1].choice_id, chooses[1].action, chooses[1].index),
        (78, pb::ChooseAction::Move as i32, 9)
    );
    assert_eq!(chooses[1].session_id, "s-1");
}

#[test]
fn the_pinyin_reply_carries_the_whole_page_including_multi_pinyin_info() {
    let r = rig();
    let mut page = page_of(&NI, 1, 7);
    page.sources = vec![
        pb::CandidateSources {
            engine_ids: vec!["a".into(), "b".into()],
        },
        pb::CandidateSources {
            engine_ids: vec!["a".into()],
        },
        pb::CandidateSources { engine_ids: vec![] },
        pb::CandidateSources {
            engine_ids: vec!["b".into()],
        },
        pb::CandidateSources {
            engine_ids: vec!["a".into()],
        },
    ];
    page.lanes = vec![
        pb::PinyinLane {
            engine_id: "a".into(),
            state: pb::PinyinLaneState::Active as i32,
        },
        pb::PinyinLane {
            engine_id: "b".into(),
            state: pb::PinyinLaneState::Dropped as i32,
        },
    ];
    page.preferred = pb::PreferredReason::Consensus as i32;
    let mut res = result(pb::PinyinOutcome::Composing, "", "ni", &NI, 1, 7);
    res.page = Some(page);
    r.gw.pinyin_key.push(key_ok(res));
    let reply = r.client.pinyin_key("s-1", 0x49).unwrap();
    assert_eq!(reply.outcome, pb::PinyinOutcome::Composing);
    assert_eq!(
        (
            reply.preedit.as_str(),
            reply.cursor,
            reply.has_page,
            reply.composition_lost
        ),
        ("ni", 2, true, false)
    );
    let p = reply.page;
    assert_eq!(
        (
            p.snapshot,
            p.page_index,
            p.page_count,
            p.page_size,
            p.total,
            p.highlight_in_page
        ),
        (7, 0, 2, 5, 7, 1)
    );
    assert_eq!(p.texts, first_page(&NI));
    assert_eq!(p.sources.len(), 5);
    assert_eq!(p.sources[0], ["a", "b"]);
    assert!(p.sources[2].is_empty());
    assert_eq!(p.lanes.len(), 2);
    assert!((p.lanes[0].engine_id.as_str(), p.lanes[0].active) == ("a", true));
    assert!(
        (p.lanes[1].engine_id.as_str(), p.lanes[1].active) == ("b", false),
        "DROPPED is not active"
    );
    assert_eq!(p.preferred, pb::PreferredReason::Consensus);
    assert_eq!(r.gw.calls_of("PinyinKey")[0].virtual_key, 0x49);
}

#[test]
fn sources_with_the_wrong_length_are_treated_as_absent() {
    let r = rig();
    let mut page = page_of(&NI, 0, 1);
    page.sources = vec![pb::CandidateSources {
        engine_ids: vec!["a".into()],
    }]; // 5 candidates, but only 1 source
    let mut res = result(pb::PinyinOutcome::Composing, "", "ni", &NI, 0, 1);
    res.page = Some(page);
    r.gw.pinyin_key.push(key_ok(res));
    let reply = r.client.pinyin_key("s-1", 0x49).unwrap();
    assert!(reply.page.sources.is_empty());
    assert_eq!(reply.page.texts.len(), 5);
}

#[test]
fn an_answer_without_a_page_has_no_page() {
    let r = rig();
    r.gw.pinyin_key.push(key_ok(result(
        pb::PinyinOutcome::Committed,
        "你",
        "",
        &[],
        0,
        1,
    )));
    let reply = r.client.pinyin_key("s-1", 0x20).unwrap();
    assert_eq!(
        (reply.has_page, reply.commit_text.as_str(), reply.outcome),
        (false, "你", pb::PinyinOutcome::Committed)
    );
    assert!(reply.page.texts.is_empty());
}

#[test]
fn select_sends_index_and_snapshot() {
    let r = rig();
    r.gw.pinyin_select.push(select_ok(result(
        pb::PinyinOutcome::Committed,
        "尼",
        "",
        &[],
        0,
        1,
    )));
    assert_eq!(
        r.client.pinyin_select("s-3", 2, 41).unwrap().commit_text,
        "尼"
    );
    let call = &r.gw.calls_of("PinyinSelect")[0];
    assert_eq!(
        (call.session_id.as_str(), call.index_in_page, call.snapshot),
        ("s-3", 2, 41)
    );
}

/// The deadline for selecting a candidate is wider than for an ordinary call: when much pinyin remains, the backend takes several hundred milliseconds to select, and if the frontend gave up waiting it would lose text already committed.
#[test]
fn a_slow_select_still_lands_within_its_own_deadline() {
    let dir = tempfile::tempdir().unwrap();
    let gw = FakeGateway::start_unix(&dir.path().join("g.sock")).unwrap();
    let address = GatewayAddress {
        target: gw.target().to_string(),
    };
    let client = Client::new(
        Connection::new(&address).unwrap(),
        Duration::from_millis(200),
        "t",
    );
    // A 600 ms selection reply: the ordinary call's 200 ms cannot wait for it, but the selection's own deadline can.
    gw.pinyin_select.push(
        select_ok(result(pb::PinyinOutcome::Committed, "今天", "", &[], 0, 1))
            .delayed(Duration::from_millis(600)),
    );
    assert_eq!(client.pinyin_select("s", 0, 0).unwrap().commit_text, "今天");
    // The same slow key press still fails under the ordinary call deadline.
    gw.pinyin_key.push(
        key_ok(result(pb::PinyinOutcome::Composing, "", "n", &["你"], 0, 1))
            .delayed(Duration::from_millis(600)),
    );
    assert!(client.pinyin_key("s", 78).is_err());
}

#[test]
fn the_deadline_is_per_call_kind() {
    let dir = tempfile::tempdir().unwrap();
    let gw = FakeGateway::start_unix(&dir.path().join("g.sock")).unwrap();
    let address = GatewayAddress {
        target: gw.target().to_string(),
    };
    let client = Client::new(
        Connection::new(&address).unwrap(),
        Duration::from_millis(200),
        "t",
    )
    .with_speech_timeout(Duration::from_millis(900));
    // Ordinary call times out at 200 ms.
    gw.pinyin_reset
        .push(reset_ok().delayed(Duration::from_millis(600)));
    let start = Instant::now();
    let e = client.pinyin_reset("s").unwrap_err();
    assert_eq!(
        e.detail, "PinyinReset failed with gRPC status 4",
        "DEADLINE_EXCEEDED is 4"
    );
    assert!(
        start.elapsed() < Duration::from_millis(500),
        "{:?}",
        start.elapsed()
    );
    // A voice call uses its own (longer) timeout: a 600 ms reply arrives within 900 ms.
    gw.speech_press
        .push(Scripted::ok(pb::SpeechPressResponse::default()).delayed(Duration::from_millis(600)));
    assert!(client.speech_press("s", &[], pb::InputFieldKind::Unspecified, "").is_ok());
}

#[test]
fn get_capabilities_decodes_the_answer() {
    let r = rig();
    let caps = r
        .client
        .connection()
        .get_capabilities(Duration::from_secs(2))
        .unwrap();
    assert_eq!(caps.protocol_version, 1);
    let pinyin = caps
        .capabilities
        .iter()
        .find(|c| c.capability == pb::Capability::Pinyin as i32)
        .unwrap();
    assert!(pinyin.usable);
    let speech = caps
        .capabilities
        .iter()
        .find(|c| c.capability == pb::Capability::Speech as i32)
        .unwrap();
    assert_eq!(speech.state, pb::ServiceState::Degraded as i32);
    assert_eq!(r.gw.capability_requests(), 1);
}

#[test]
fn get_capabilities_failure_is_one_sentence_with_the_status() {
    let dir = tempfile::tempdir().unwrap();
    let address = GatewayAddress {
        target: format!("unix:{}", dir.path().join("nobody.sock").display()),
    };
    let connection = Connection::new(&address).unwrap();
    let message = connection
        .get_capabilities(Duration::from_millis(500))
        .unwrap_err();
    assert!(
        message.starts_with("GetCapabilities failed with gRPC status "),
        "{message}"
    );
}

#[test]
fn loopback_tcp_works_too() {
    let gw = FakeGateway::start_loopback().unwrap();
    assert!(gw.target().starts_with("127.0.0.1:"));
    let address = GatewayAddress {
        target: gw.target().to_string(),
    };
    let client = Client::new(
        Connection::new(&address).unwrap(),
        Duration::from_millis(700),
        "t",
    );
    gw.open_session.push(open_ok("tcp-1"));
    assert_eq!(client.open_session().unwrap(), "tcp-1");
}

/// The connection is lazy: the call fails while the Gateway is not up yet; after it comes up, the next call on the same Client succeeds (no rebuild needed).
#[test]
fn the_channel_is_lazy_and_reconnects_when_the_gateway_appears() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("late.sock");
    let address = GatewayAddress {
        target: format!("unix:{}", path.display()),
    };
    let client = Client::new(
        Connection::new(&address).expect("creating the connection must not need a server"),
        Duration::from_millis(500),
        "t",
    );
    assert_eq!(client.open_session().unwrap_err().kind, CallKind::Transport);

    let gw = FakeGateway::start_unix(&path).unwrap();
    gw.open_session.push(open_ok("late"));
    assert_eq!(client.open_session().unwrap(), "late");
}

/// The server restarts (a new fake Gateway at the same path): the old connection breaks, and the next call reconnects.
#[test]
fn a_restarted_gateway_is_reached_again() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("g.sock");
    let address = GatewayAddress {
        target: format!("unix:{}", path.display()),
    };
    let client = Client::new(
        Connection::new(&address).unwrap(),
        Duration::from_millis(700),
        "t",
    );
    {
        let gw = FakeGateway::start_unix(&path).unwrap();
        gw.open_session.push(open_ok("one"));
        assert_eq!(client.open_session().unwrap(), "one");
    }
    let _ = std::fs::remove_file(&path);
    let gw = FakeGateway::start_unix(&path).unwrap();
    gw.open_session.push(open_ok("two"));
    // The first call may hit the old connection being dropped; retry a few times at most, it must recover.
    let mut got = None;
    for _ in 0..5 {
        if let Ok(id) = client.open_session() {
            got = Some(id);
            break;
        }
        gw.open_session.push(open_ok("two"));
    }
    assert_eq!(got.as_deref(), Some("two"));
}

// ---------------------------------------------------------------------------
// Event stream
// ---------------------------------------------------------------------------

fn pinyin_event(seq: u64, event: pb::pinyin_event::Event) -> pb::PinyinEvent {
    pb::PinyinEvent {
        seq,
        event: Some(event),
    }
}

#[test]
fn the_session_event_stream_waits_for_the_first_event_and_delivers_in_order() {
    let r = rig();
    let (tx, rx) = mpsc::channel();
    let (end_tx, end_rx) = mpsc::channel();
    let stream = SessionEventStream::start(
        r.client.connection(),
        "s-1",
        move |e| tx.send(e).unwrap(),
        move |ok| end_tx.send(ok).unwrap(),
    );
    assert!(
        stream.wait_ready(Duration::from_secs(3)),
        "the initial status event makes the stream ready"
    );
    let first = rx.recv_timeout(Duration::from_secs(3)).unwrap();
    assert!(matches!(
        first.event,
        Some(pb::session_event::Event::Status(_))
    ));
    assert_eq!(first.seq, 1);

    for text in ["草稿一", "草稿二"] {
        r.gw.push_event(pb::SessionEvent {
            seq: 0,
            event: Some(pb::session_event::Event::Draft(pb::SpeechDraft {
                text: text.into(),
            })),
        });
    }
    let mut texts = Vec::new();
    while texts.len() < 2 {
        let e = rx.recv_timeout(Duration::from_secs(3)).unwrap();
        if let Some(pb::session_event::Event::Draft(d)) = e.event {
            texts.push(d.text);
        }
    }
    assert_eq!(texts, ["草稿一", "草稿二"]);
    assert_eq!(r.gw.calls_of("SessionEvents")[0].session_id, "s-1");

    // Server ends normally: on_end(true).
    r.gw.close_events();
    assert!(end_rx.recv_timeout(Duration::from_secs(3)).unwrap());
}

#[test]
fn stopping_a_stream_ends_the_callbacks_and_does_not_report_an_end() {
    let r = rig();
    let (tx, rx) = mpsc::channel();
    let (end_tx, end_rx) = mpsc::channel();
    let stream = SessionEventStream::start(
        r.client.connection(),
        "s-1",
        move |e| tx.send(e).unwrap(),
        move |ok| end_tx.send(ok).unwrap(),
    );
    assert!(stream.wait_ready(Duration::from_secs(3)));
    rx.recv_timeout(Duration::from_secs(3)).unwrap();
    let start = Instant::now();
    stream.stop();
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "stop() returns promptly: {:?}",
        start.elapsed()
    );
    stream.stop(); // idempotent
    r.gw.push_event(pb::SessionEvent {
        seq: 0,
        event: Some(pb::session_event::Event::Draft(pb::SpeechDraft {
            text: "晚了".into(),
        })),
    });
    assert!(
        rx.recv_timeout(Duration::from_millis(300)).is_err(),
        "no event after stop()"
    );
    assert!(
        end_rx.recv_timeout(Duration::from_millis(300)).is_err(),
        "stop() is not reported as an end"
    );
}

#[test]
fn dropping_a_stream_stops_it() {
    let r = rig();
    let (tx, rx) = mpsc::channel();
    let stream = SessionEventStream::start(
        r.client.connection(),
        "s-1",
        move |e| tx.send(e).unwrap(),
        |_| {},
    );
    assert!(stream.wait_ready(Duration::from_secs(3)));
    drop(stream);
    r.gw.push_event(pb::SessionEvent {
        seq: 0,
        event: Some(pb::session_event::Event::Draft(pb::SpeechDraft {
            text: "x".into(),
        })),
    });
    while rx.recv_timeout(Duration::from_millis(300)).is_ok() {
        // Drain the initial events that arrived before drop.
    }
    r.gw.push_event(pb::SessionEvent {
        seq: 0,
        event: Some(pb::session_event::Event::Draft(pb::SpeechDraft {
            text: "y".into(),
        })),
    });
    assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());
}

#[test]
fn a_stream_to_a_dead_gateway_is_not_ready_and_ends_with_false() {
    let dir = tempfile::tempdir().unwrap();
    let address = GatewayAddress {
        target: format!("unix:{}", dir.path().join("nobody.sock").display()),
    };
    let connection = Connection::new(&address).unwrap();
    let (end_tx, end_rx) = mpsc::channel();
    let stream = SessionEventStream::start(
        &connection,
        "s-1",
        |_| {},
        move |ok| end_tx.send(ok).unwrap(),
    );
    assert!(
        !stream.wait_ready(Duration::from_secs(5)),
        "no first event: not ready"
    );
    assert!(!end_rx.recv_timeout(Duration::from_secs(5)).unwrap());
}

#[test]
fn wait_ready_with_a_zero_timeout_returns_at_once() {
    let r = rig();
    let stream = SessionEventStream::start(r.client.connection(), "s-1", |_| {}, |_| {});
    let start = Instant::now();
    let _ = stream.wait_ready(Duration::ZERO);
    assert!(start.elapsed() < Duration::from_millis(200));
}

#[test]
fn the_pinyin_event_stream_delivers_events_and_reports_the_end() {
    let r = rig();
    let (tx, rx) = mpsc::channel();
    let (end_tx, end_rx) = mpsc::channel();
    let _stream = PinyinEventStream::start(
        r.client.connection(),
        "s-5",
        move |e| tx.send(e).unwrap(),
        move |ok| end_tx.send(ok).unwrap(),
    );
    r.gw.push_pinyin_event(pinyin_event(
        0,
        pb::pinyin_event::Event::CompositionLost(pb::ClientError::default()),
    ));
    let e = rx.recv_timeout(Duration::from_secs(3)).unwrap();
    assert_eq!(e.seq, 1, "the fake numbers events from 1");
    assert!(matches!(
        e.event,
        Some(pb::pinyin_event::Event::CompositionLost(_))
    ));
    assert_eq!(r.gw.calls_of("PinyinEvents")[0].session_id, "s-5");
    r.gw.close_pinyin_events();
    assert!(end_rx.recv_timeout(Duration::from_secs(3)).unwrap());
}
