//! Supplements to pipe_harness: a few behaviors the C++ tests did not cover but the proxy depends on (protocol errors, effect order, session loss, cleanup on stop).
mod common;

use common::*;
use pinshuo_proto::client as cpb;
use pinshuo_tsf_ipc::{FromProxy, ToProxy};

const KEY_N: u32 = 'n' as u32;

fn closed_by_peer(dll: &mut DllClient) -> bool {
    // Peer closed: read EOF or a connection error; a read timeout means it is not closed, returns false
    use std::io::Read;
    let mut buf = [0u8; 1];
    dll.stream.set_read_timeout(Some(std::time::Duration::from_secs(3))).unwrap();
    match dll.stream.read(&mut buf) {
        Ok(0) => true,
        Ok(_) => false,
        Err(e) => !matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut),
    }
}

#[test]
fn hello_with_wrong_version_closes_the_connection() {
    let env = Env::new();
    let mut s = std::net::TcpStream::connect(env.proxy_addr).unwrap();
    use std::io::Write;
    s.write_all(&ToProxy::Hello { version: 99, instance: 1, pid: 1, features: 0 }.encode()).unwrap();
    let mut dll = DllClient { stream: s };
    assert!(closed_by_peer(&mut dll), "a version mismatch must close the connection");
}

#[test]
fn unknown_message_and_bad_frame_length_close_the_connection() {
    let env = Env::new();
    // Unknown message type 0x55
    let mut dll = env.client();
    dll.send_raw(&[1, 0, 0, 0, 0x55]);
    assert!(closed_by_peer(&mut dll), "unknown message type closes");
    // A proxy-direction type sent from the DLL is also a protocol error
    let mut dll = env.client();
    dll.send_raw(&FromProxy::KeyReply { eaten: true }.encode());
    assert!(closed_by_peer(&mut dll), "a proxy-direction message from the DLL closes");
    // Frame length over the limit
    let mut dll = env.client();
    dll.send_raw(&[0x01, 0x00, 0x10, 0x00, 0x04]);
    assert!(closed_by_peer(&mut dll), "an oversized frame length closes");
    // Other connections are unaffected
    let mut other = env.client();
    assert!(other.key(KEY_N, 0, false, true).is_some_and(|r| r.eaten));
}

#[test]
fn effects_come_before_the_key_reply_and_commit_before_render() {
    let env = Env::new();
    let gw = &env.gw;
    gw.push_open_session("s");
    gw.push_composing("ni", &["你", "尼"]);
    gw.push_select_committed("你");
    gw.push_close_session();
    let mut dll = env.client();
    dll.key(KEY_N, 0, false, false).unwrap();
    let r = dll.key('1' as u32, 0, false, false).unwrap();
    assert!(r.eaten);
    // The redraw that clears the preedit comes after the committed text; KeyReply is last (request() returns only once it reads KeyReply, so all effects come before it)
    assert!(matches!(r.effects.as_slice(), [Effect::Commit(t), Effect::Render(s)] if t == "你" && !s.composing), "{:?}", r.effects);
}

#[test]
fn reset_from_the_application_resets_but_keeps_the_session() {
    let env = Env::new();
    let gw = &env.gw;
    gw.push_open_session("s");
    gw.push_composing("n", &["那"]);
    gw.push_reset_ok();
    let mut dll = env.client();
    dll.key(KEY_N, 0, false, false).unwrap();
    let r = dll.reset().unwrap();
    assert!(r.last_render().is_some_and(|s| !s.composing));
    assert_eq!(gw.count("PinyinReset"), 1);
    assert_eq!(gw.count("CloseSession"), 0, "Reset keeps the session open");
}

#[test]
fn focus_in_does_not_touch_the_gateway_and_focus_out_without_composition_only_closes() {
    let env = Env::new();
    let gw = &env.gw;
    gw.push_open_session("s");
    gw.push_composing("n", &["那"]);
    gw.push_select_committed("那");
    gw.push_close_session();
    let mut dll = env.client();
    assert!(dll.focus(true).is_some_and(|r| !r.eaten));
    assert!(gw.calls().is_empty());
    dll.key(KEY_N, 0, false, false).unwrap();
    dll.key('1' as u32, 0, false, false).unwrap(); // commits; composition cleared, session still open
    assert!(dll.focus(false).is_some());
    assert_eq!(gw.count("PinyinReset"), 0, "no composition: nothing to reset");
    assert_eq!(gw.count("CloseSession"), 1);
}

#[test]
fn unknown_session_hands_the_key_back_and_reopens_next_time() {
    let env = Env::new();
    let gw = &env.gw;
    gw.push_open_session("old");
    gw.push_composing("n", &["那"]);
    gw.push_key_error(cpb::ClientErrorCode::UnknownSession);
    gw.push_open_session("new");
    gw.push_composing("m", &["吗"]);
    gw.push_reset_ok();
    gw.push_close_session();
    let mut dll = env.client();
    assert!(dll.key(KEY_N, 0, false, false).unwrap().eaten);
    // Second key: the Gateway says the session does not exist → key handed back to the application, composition cleared
    let r = dll.key('a' as u32, 0, false, false).unwrap();
    assert!(!r.eaten && r.last_render().is_some_and(|s| !s.composing), "{r:?}");
    // The next input reopens the session
    let r = dll.key('m' as u32, 0, false, false).unwrap();
    assert!(r.eaten);
    assert_eq!(gw.count("OpenSession"), 2);
    assert_eq!(gw.calls().iter().filter(|c| c.method == "PinyinKey").map(|c| c.session_id.as_str()).collect::<Vec<_>>(), ["old", "old", "new"]);
}

#[test]
fn composition_lost_clears_before_applying_the_result() {
    let env = Env::new();
    let gw = &env.gw;
    gw.push_open_session("s");
    gw.push_composing("n", &["那"]);
    let mut lost = composing_result("m", &["吗"]);
    lost.composition_lost = true;
    gw.push_key_result(lost);
    let mut dll = env.client();
    dll.key(KEY_N, 0, false, false).unwrap();
    let r = dll.key('m' as u32, 0, false, false).unwrap();
    assert!(r.eaten);
    // Within one request, clear first and then draw the new result; the two redraws are not merged into one losing information: the new result is what is left at the end
    assert_eq!(r.last_render().map(|s| s.preedit.as_str()), Some("m"));
    assert_eq!(r.effects.iter().filter(|e| matches!(e, Effect::Render(_))).count(), 1, "consecutive renders collapse to the last one: {:?}", r.effects);
}

#[test]
fn stopping_the_server_cleans_up_open_compositions() {
    let mut env = Env::new();
    let gw = &env.gw;
    gw.push_open_session("s");
    gw.push_composing("n", &["那"]);
    gw.push_reset_ok();
    gw.push_close_session();
    let mut dll = env.client();
    dll.key(KEY_N, 0, false, false).unwrap();
    env.server.take().unwrap().stop();
    assert_eq!(env.gw.count("PinyinReset"), 1);
    assert_eq!(env.gw.count("CloseSession"), 1);
    assert!(closed_by_peer(&mut dll));
}

#[test]
fn a_slow_gateway_times_out_instead_of_hanging_the_loop() {
    // No script and no Gateway: connection refused; the call should fail within the timeout, the letter is typed as it is, and the proxy keeps answering
    let gw_port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    }; // Close the listener: nobody is on the port
    let gateway = pinshuo_tsf_proxy::gateway::TonicGateway::connect(&format!("127.0.0.1:{gw_port}"), std::time::Duration::from_millis(300)).unwrap();
    let transport = pinshuo_tsf_proxy::transport::tcp::TcpTransport::bind_loopback().unwrap();
    let addr = transport.local_addr();
    let mut server = pinshuo_tsf_proxy::server::Server::start_with_symbols(transport, std::sync::Arc::new(gateway), std::sync::Arc::new(pinshuo_symbols::SymbolMode::default));
    let mut dll = DllClient::connect(addr);
    let t = std::time::Instant::now();
    let r = dll.key(KEY_N, 0, false, false).unwrap();
    assert!(r.eaten, "typed by the proxy: a host drops a key the probe claimed");
    assert!(t.elapsed() < std::time::Duration::from_secs(2), "took {:?}", t.elapsed());
    assert!(dll.key(KEY_N, 0, false, true).is_some_and(|r| r.eaten), "still answering");
    server.stop();
}

// ---------------------------------------------------------------- Pinyin event stream (PinyinEvents) push

/// Candidates updated after background merging in the Gateway: the proxy also proactively draws the new page to the DLL even though no request arrived (only Render is sent, no KeyReply).
#[test]
fn candidates_updated_is_pushed_to_the_dll_without_a_request() {
    let env = Env::new();
    let gw = &env.gw;
    gw.push_open_session("s");
    gw.push_composing("ni", &["你", "尼", "泥", "拟", "逆"]); // snapshot 1
    gw.push_close_session();
    let mut dll = env.client();
    dll.key('n' as u32, 0, false, false).unwrap();
    assert!(wait_for(|| gw.count("PinyinEvents") == 1, 3000), "the proxy subscribes to PinyinEvents for the session");
    assert_eq!(gw.calls().iter().find(|c| c.method == "PinyinEvents").map(|c| c.session_id.clone()), Some("s".to_string()));

    gw.push_candidates_updated(1, 2, &["你", "尼", "泥", "拟", "匿"]);
    let Some(FromProxy::Render(state)) = dll.next_push(3000) else { panic!("expected an unsolicited Render") };
    assert!(state.composing);
    assert_eq!(state.preedit, "ni", "the preedit is unchanged by the update");
    assert_eq!(state.candidates, ["你", "尼", "泥", "拟", "匿"]);

    // A snapshot not newer than the current one (here 2, not greater than 2) is ignored: no frame is pushed again.
    gw.push_candidates_updated(2, 2, &["旧", "旧", "旧", "旧", "旧"]);
    assert!(dll.next_push(400).is_none(), "an update that is not newer is ignored");
}

#[test]
fn composition_lost_event_clears_the_composition_on_the_dll() {
    let env = Env::new();
    let gw = &env.gw;
    gw.push_open_session("s");
    gw.push_composing("n", &["那"]);
    gw.push_close_session();
    let mut dll = env.client();
    dll.key(KEY_N, 0, false, false).unwrap();
    assert!(wait_for(|| gw.count("PinyinEvents") == 1, 3000));
    gw.push_composition_lost(1);
    let Some(FromProxy::Render(state)) = dll.next_push(3000) else { panic!("expected a Render that clears the composition") };
    assert!(!state.composing && state.preedit.is_empty() && state.candidates.is_empty(), "{state:?}");
}

/// Updates are only drawn during composition: an update arriving after composition has ended (e.g. after a commit) is ignored and does not redraw the candidate window.
#[test]
fn an_update_after_the_composition_ended_is_ignored() {
    let env = Env::new();
    let gw = &env.gw;
    gw.push_open_session("s");
    gw.push_composing("n", &["那"]);
    gw.push_select_committed("那");
    gw.push_close_session();
    let mut dll = env.client();
    dll.key(KEY_N, 0, false, false).unwrap();
    assert!(wait_for(|| gw.count("PinyinEvents") == 1, 3000));
    let r = dll.pick_row(0).unwrap();
    assert_eq!(r.commits(), ["那"]);
    gw.push_candidates_updated(1, 9, &["那", "哪"]);
    assert!(dll.next_push(400).is_none(), "no candidate window comes back after the commit");
}

/// When the connection drops (DLL exits), the subscription is released together with the controller: the session closes and no stream-reading task is left behind.
#[test]
fn closing_the_connection_closes_the_session_and_drops_the_subscription() {
    let env = Env::new();
    let gw = &env.gw;
    gw.push_open_session("s");
    gw.push_composing("n", &["那"]);
    gw.push_reset_ok();
    gw.push_close_session();
    let mut dll = env.client();
    dll.key(KEY_N, 0, false, false).unwrap();
    assert!(wait_for(|| gw.count("PinyinEvents") == 1, 3000));
    dll.send(&ToProxy::Bye);
    assert!(wait_for(|| gw.count("CloseSession") == 1, 3000), "the session is closed");
}
