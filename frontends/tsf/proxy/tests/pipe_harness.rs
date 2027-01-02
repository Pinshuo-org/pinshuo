//! Rust version of the C++ frontends/tsf/tests/pipe-harness.cpp: 7 scenarios and 35 assertions, one-to-one with the C++ version.
//! Real proxy server (including the pinyin controller) + DLL-side client (over the real wire protocol) + fake Gateway (real tonic, scripted replies).
//! The transport uses TCP loopback in place of the named pipe (the pipe itself can only be tested on Windows).
mod common;

use common::*;
use pinshuo_tsf_ipc::{MOD_ALT, MOD_CTRL, MOD_SHIFT, MOD_SUPER};

const KEY_N: u32 = 'n' as u32;
const KEY_2: u32 = '2' as u32;
const KEY_SPACE: u32 = ' ' as u32;

/// One assertion: panics on failure, with the explanation in the message.
fn check(ok: bool, what: &str) {
    assert!(ok, "FAIL {what}");
    println!("PASS {what}");
}

fn strings(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

/// Letters start a composition; digits select a candidate and commit it. 13 assertions.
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

    // Extra (not among the C++ 35 assertions): selects the second candidate; the index and snapshot must really reach the Gateway
    let sel = gw.calls().into_iter().find(|c| c.method == "PinyinSelect").unwrap();
    assert_eq!((sel.index_in_page, sel.snapshot, sel.session_id.as_str()), (1, 1, "tsf-py"));
}

/// Keys with Ctrl, Alt, Shift or Super, and key-up events, are handed back to the application with no request sent. 6 assertions.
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

/// Focus loss: the composition gets PinyinReset first, then CloseSession (in arrival order). 3 assertions.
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
    // Extra: the reply to the focus loss carries a redraw that "clears the preedit", so the DLL actually removes the preedit
    assert!(r.unwrap().last_render().is_some_and(|s| !s.composing), "focus out clears the preedit on the DLL side");
}

/// Mouse click on a candidate: same as pressing the digit key. 4 assertions.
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

/// The DLL side disconnects abruptly (application crash): the proxy cleans up for it; the composition gets PinyinReset, then CloseSession. 3 assertions.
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
        // No Bye: dropping the connection is a disconnect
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
    // The C++ version only counted Reset calls; here the order is asserted too (Reset before Close)
    check(gw.count("PinyinReset") == 1 && reset_seq < close_seq, "the open composition is reset first");
}

/// Two connections each have their own session and do not interfere with each other. 4 assertions.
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

/// The Gateway does not recognize this call (queue empty): the key is handed back to the application, the proxy does not crash, and the next call proceeds as usual. 2 assertions.
#[test]
fn gateway_failure() {
    let env = Env::new();
    env.gw.push_open_session("tsf-fail");
    let mut dll = env.client();
    let r = dll.key(KEY_N, 0, false, false);
    check(r.as_ref().is_some_and(|r| r.eaten), "a failed Gateway call types the letter itself instead of dropping it");
    let r = dll.key(KEY_SPACE, 0, false, true);
    check(r.is_some(), "the proxy still answers afterwards");
}
