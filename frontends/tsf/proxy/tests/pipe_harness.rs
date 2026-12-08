//! C++ 的 frontends/tsf/tests/pipe-harness.cpp 的 Rust 版:7 个场景、35 条断言,逐条对应。
//! 真的代理服务端(含拼音控制器)+ DLL 一侧的客户端(走真的线协议)+ 假 Gateway(真 tonic,脚本应答)。
//! 传输用 TCP 回环代替命名管道(管道本身只能在 Windows 上测)。
mod common;

use common::*;
use pinshuo_tsf_ipc::{MOD_ALT, MOD_CTRL, MOD_SHIFT, MOD_SUPER};

const KEY_N: u32 = 'n' as u32;
const KEY_2: u32 = '2' as u32;
const KEY_SPACE: u32 = ' ' as u32;

/// 一条断言:失败就 panic,信息里带上说明。
fn check(ok: bool, what: &str) {
    assert!(ok, "FAIL {what}");
    println!("PASS {what}");
}

fn strings(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

/// 字母开始组合,数字选词上屏。13 条。
#[test]
fn compose() {
    let env = Env::new();
    let gw = &env.gw;
    gw.push_open_session("tsf-py");
    gw.push_composing("n", &["那", "哪", "呢", "拿", "内"]);
    gw.push_select_committed("哪");
    gw.push_close_session();
    let mut dll = env.client();

    let r = dll.key(KEY_N, 0, false, true);
    check(r.as_ref().is_some_and(|r| r.eaten), "probe: letter n would be eaten");
    check(gw.count("OpenSession") == 0 && gw.count("PinyinKey") == 0, "a probe sends nothing to the Gateway");

    let r = dll.key(KEY_N, 0, false, false);
    check(r.as_ref().is_some_and(|r| r.eaten), "letter n starts a composition and is eaten");
    let r = r.unwrap();
    let render = r.last_render();
    check(render.is_some_and(|s| s.composing && s.preedit == "n"), "the preedit shows n");
    check(render.is_some_and(|s| s.candidates == strings(&["那", "哪", "呢", "拿", "内"])), "the candidates are the Gateway's page");
    check(gw.count("OpenSession") == 1 && gw.count("PinyinKey") == 1, "one session opened, one PinyinKey sent");

    let r = dll.key(KEY_2, 0, false, true);
    check(r.as_ref().is_some_and(|r| r.eaten), "probe: digit 2 is eaten while composing");
    let r = dll.key(KEY_2, 0, false, false);
    check(r.as_ref().is_some_and(|r| r.eaten), "digit 2 selects the second candidate");
    let r = r.unwrap();
    check(r.commits() == strings(&["哪"]), "the selected candidate is committed");
    check(r.last_render().is_some_and(|s| !s.composing), "the composition is cleared");
    check(gw.count("PinyinSelect") == 1, "PinyinSelect is called once");

    let r = dll.key(KEY_SPACE, 0, false, true);
    check(r.as_ref().is_some_and(|r| !r.eaten), "probe: with no composition, space goes to the application");
    let r = dll.key(KEY_2, 0, false, false);
    check(r.as_ref().is_some_and(|r| !r.eaten), "with no composition, a digit goes to the application");

    // 额外(不在 C++ 的 35 条里):选的是第二个候选,下标和快照要真的到达 Gateway
    let sel = gw.calls().into_iter().find(|c| c.method == "PinyinSelect").unwrap();
    assert_eq!((sel.index_in_page, sel.snapshot, sel.session_id.as_str()), (1, 1, "tsf-py"));
}

/// 带 Ctrl、Alt、Shift、Super 的键和抬起事件交还应用,不发请求。6 条。
#[test]
fn modifiers_and_release() {
    let env = Env::new();
    let mut dll = env.client();
    let r = dll.key(KEY_N, MOD_CTRL, false, false);
    check(r.as_ref().is_some_and(|r| !r.eaten), "Ctrl+n goes to the application");
    let r = dll.key(KEY_N, MOD_ALT, false, false);
    check(r.as_ref().is_some_and(|r| !r.eaten), "Alt+n goes to the application");
    let r = dll.key(KEY_N, MOD_SHIFT, false, false);
    check(r.as_ref().is_some_and(|r| !r.eaten), "Shift+n goes to the application");
    let r = dll.key(KEY_N, MOD_SUPER, false, true);
    check(r.as_ref().is_some_and(|r| !r.eaten), "probe: Super+n goes to the application");
    let r = dll.key(KEY_N, 0, true, false);
    check(r.as_ref().is_some_and(|r| !r.eaten), "a key release is not eaten");
    check(env.gw.count("OpenSession") == 0 && env.gw.count("PinyinKey") == 0, "none of them reaches the Gateway");
}

/// 失焦:组合先 PinyinReset,再 CloseSession(按到达先后)。3 条。
#[test]
fn focus_out() {
    let env = Env::new();
    let gw = &env.gw;
    gw.push_open_session("tsf-focus");
    gw.push_composing("n", &["那"]);
    gw.push_reset_ok();
    gw.push_close_session();
    let mut dll = env.client();
    let r = dll.key(KEY_N, 0, false, false);
    check(r.as_ref().is_some_and(|r| r.eaten), "a composition is open");
    let r = dll.focus(false);
    check(r.is_some(), "focus out is acknowledged");
    let (mut reset_seq, mut close_seq) = (0, 0);
    for c in gw.calls() {
        if c.method == "PinyinReset" {
            reset_seq = c.seq;
        }
        if c.method == "CloseSession" {
            close_seq = c.seq;
        }
    }
    check(reset_seq != 0 && close_seq != 0 && reset_seq < close_seq, "PinyinReset comes before CloseSession");
    // 额外:失焦的回复里带着"清空预编辑"的重画,DLL 才会把预编辑撤掉
    assert!(r.unwrap().last_render().is_some_and(|s| !s.composing), "focus out clears the preedit on the DLL side");
}

/// 鼠标点候选:与按数字键相同。4 条。
#[test]
fn pick_row() {
    let env = Env::new();
    let gw = &env.gw;
    gw.push_open_session("tsf-pick");
    gw.push_composing("n", &["那", "哪", "呢"]);
    gw.push_select_committed("呢");
    gw.push_close_session();
    let mut dll = env.client();
    let r = dll.key(KEY_N, 0, false, false);
    check(r.as_ref().is_some_and(|r| r.eaten), "a composition is open");
    let r = dll.pick_row(2);
    check(r.is_some(), "PickRow is answered");
    check(r.is_some_and(|r| r.commits() == strings(&["呢"])), "the clicked candidate is committed");
    let index = gw.calls().iter().filter(|c| c.method == "PinyinSelect").map(|c| c.index_in_page).next_back().unwrap_or(99);
    check(index == 2, "the in-page index reaches the Gateway");
}

/// DLL 一侧突然断开(应用崩溃):代理替它清理,组合先 PinyinReset 再 CloseSession。3 条。
#[test]
fn disconnect_cleans_up() {
    let env = Env::new();
    let gw = &env.gw;
    gw.push_open_session("tsf-drop");
    gw.push_composing("n", &["那"]);
    gw.push_reset_ok();
    gw.push_close_session();
    {
        let mut dll = env.client();
        let r = dll.key(KEY_N, 0, false, false);
        check(r.as_ref().is_some_and(|r| r.eaten), "a composition is open");
        // 不发 Bye:丢掉连接就是断开
    }
    check(wait_for(|| gw.count("CloseSession") == 1, 3000), "the proxy closes the session after the connection drops");
    let (mut reset_seq, mut close_seq) = (0, 0);
    for c in gw.calls() {
        if c.method == "PinyinReset" {
            reset_seq = c.seq;
        }
        if c.method == "CloseSession" {
            close_seq = c.seq;
        }
    }
    // C++ 版只数了 Reset 的次数;这里连顺序一起断言(Reset 先于 Close)
    check(gw.count("PinyinReset") == 1 && reset_seq < close_seq, "the open composition is reset first");
}

/// 两条连接各有各的会话,互不干扰。4 条。
#[test]
fn two_connections() {
    let env = Env::new();
    let gw = &env.gw;
    gw.push_open_session("tsf-a");
    gw.push_open_session("tsf-b");
    gw.push_composing("a", &["啊"]);
    gw.push_composing("b", &["不"]);
    let mut a = env.client();
    let mut b = env.client();
    let ra = a.key('a' as u32, 0, false, false);
    check(ra.as_ref().is_some_and(|r| r.eaten), "connection A composes");
    let rb = b.key('b' as u32, 0, false, false);
    check(rb.as_ref().is_some_and(|r| r.eaten), "connection B composes");
    let x = ra.as_ref().and_then(|r| r.last_render());
    let y = rb.as_ref().and_then(|r| r.last_render());
    check(x.is_some_and(|s| s.preedit == "a") && y.is_some_and(|s| s.preedit == "b"), "each connection gets its own preedit");
    check(gw.count("OpenSession") == 2, "two sessions are opened");
}

/// Gateway 不认识这个调用(队列空):键交还应用,代理不崩,下一次照常。2 条。
#[test]
fn gateway_failure() {
    let env = Env::new();
    env.gw.push_open_session("tsf-fail");
    let mut dll = env.client();
    let r = dll.key(KEY_N, 0, false, false);
    check(r.as_ref().is_some_and(|r| !r.eaten), "a failed Gateway call hands the key back");
    let r = dll.key(KEY_SPACE, 0, false, true);
    check(r.is_some(), "the proxy still answers afterwards");
}
