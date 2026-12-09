//! pipe-harness 之外的补充:C++ 版的测试没覆盖、但代理行为依赖的几条(协议错误、效果顺序、会话丢失、停止时清理)。
mod common;

use common::*;
use pinshuo_proto::client as cpb;
use pinshuo_tsf_ipc::{FromProxy, ToProxy};

const KEY_N: u32 = 'n' as u32;

fn closed_by_peer(dll: &mut DllClient) -> bool {
    // 对端关闭:读到 EOF 或连接错误;读超时说明没关,返回 false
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
    s.write_all(&ToProxy::Hello { version: 99, instance: 1, pid: 1 }.encode()).unwrap();
    let mut dll = DllClient { stream: s };
    assert!(closed_by_peer(&mut dll), "a version mismatch must close the connection");
}

#[test]
fn unknown_message_and_bad_frame_length_close_the_connection() {
    let env = Env::new();
    // 未知消息类型 0x55
    let mut dll = env.client();
    dll.send_raw(&[1, 0, 0, 0, 0x55]);
    assert!(closed_by_peer(&mut dll), "unknown message type closes");
    // 代理方向的类型从 DLL 发来也是协议错误
    let mut dll = env.client();
    dll.send_raw(&FromProxy::KeyReply { eaten: true }.encode());
    assert!(closed_by_peer(&mut dll), "a proxy-direction message from the DLL closes");
    // 帧长度超过上限
    let mut dll = env.client();
    dll.send_raw(&[0x01, 0x00, 0x10, 0x00, 0x04]);
    assert!(closed_by_peer(&mut dll), "an oversized frame length closes");
    // 其它连接不受影响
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
    // 上屏文字先于清空预编辑的重画,KeyReply 在最后(request() 读到 KeyReply 才返回,所以效果都在它之前)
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
    dll.key('1' as u32, 0, false, false).unwrap(); // 上屏,组合清空,会话还开着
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
    // 第二个键:Gateway 说会话不存在 → 键交还应用,组合清空
    let r = dll.key('a' as u32, 0, false, false).unwrap();
    assert!(!r.eaten && r.last_render().is_some_and(|s| !s.composing), "{r:?}");
    // 下一次输入重新打开会话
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
    // 同一次请求里先清空、再画新结果,两次重画没有被合并成一次丢失信息:最后留下的是新结果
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
    // 没有任何脚本也没有 Gateway:连接被拒,调用应当在超时内失败,键交还应用,代理继续应答
    let gw_port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    }; // 关掉监听:端口上没有人
    let gateway = pinshuo_tsf_proxy::gateway::TonicGateway::connect(&format!("127.0.0.1:{gw_port}"), std::time::Duration::from_millis(300)).unwrap();
    let transport = pinshuo_tsf_proxy::transport::tcp::TcpTransport::bind_loopback().unwrap();
    let addr = transport.local_addr();
    let mut server = pinshuo_tsf_proxy::server::Server::start_with_symbols(transport, std::sync::Arc::new(gateway), std::sync::Arc::new(pinshuo_symbols::SymbolMode::default));
    let mut dll = DllClient::connect(addr);
    let t = std::time::Instant::now();
    let r = dll.key(KEY_N, 0, false, false).unwrap();
    assert!(!r.eaten);
    assert!(t.elapsed() < std::time::Duration::from_secs(2), "took {:?}", t.elapsed());
    assert!(dll.key(KEY_N, 0, false, true).is_some_and(|r| r.eaten), "still answering");
    server.stop();
}

// ---------------------------------------------------------------- 拼音事件流(PinyinEvents)推送

/// 候选在 Gateway 后台整合后更新:代理没有收到任何请求也主动把新的一页画给 DLL(只发 Render,没有 KeyReply)。
#[test]
fn candidates_updated_is_pushed_to_the_dll_without_a_request() {
    let env = Env::new();
    let gw = &env.gw;
    gw.push_open_session("s");
    gw.push_composing("ni", &["你", "尼", "泥", "拟", "逆"]); // 快照 1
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

    // 不比当前新的快照(这里是 2,不大于 2)被忽略:不会再推任何帧。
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

/// 更新只在组合中才画:组合已结束(比如上屏了)之后晚到的更新被忽略,不会把候选窗又画出来。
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

/// 连接断开(DLL 退出)时订阅随控制器一起放手:会话关闭,不留读流的任务。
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
