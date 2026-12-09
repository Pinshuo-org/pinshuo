//! 拼音控制器的场景测试:对应 C++ 的 `frontends/fcitx5/tests/pinyin-harness.cpp` 里与框架无关的那部分。
//! 真的假 Gateway(tonic 服务端,Unix socket)、真的 `Client`、真的 `GatewaySession`;只有适配层是测试替身。
//! fcitx5 专有的部分(插件加载、日志文件、输入上下文的生命周期)不在这里,它们属于 fcitx5 适配层的测试。

mod common;

use std::time::{Duration, Instant};

use common::host::*;
use pinshuo_proto::client::ClientErrorCode as Code;
use pinshuo_proto::client::PinyinOutcome as Out;

/// 字母组合拼音:预编辑、每页 5 个候选、按键都被处理、请求带上会话。
#[test]
fn composing() {
    let c = Ctx::new();
    c.gw.open_session.push(open_ok("s-1"));
    c.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "n", &N, 0, 1)));
    assert!(
        c.press("n"),
        "the first letter is consumed (it starts a composition)"
    );
    assert_eq!(c.preedit(), "n");
    assert_eq!(
        c.candidates(),
        first_page(&N),
        "the first page of 5 of 9 candidates"
    );

    c.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "ni", &NI, 0, 2)));
    assert!(c.press("i"));
    assert_eq!(c.preedit(), "ni");
    assert_eq!(
        c.candidates(),
        first_page(&NI),
        "exactly the first page of 5 of 7 candidates"
    );
    assert_eq!(c.cursor(), 0, "the first candidate is highlighted");
    assert_eq!(
        c.keys_sent(),
        [0x4E, 0x49],
        "each letter is sent as its virtual key (N, I)"
    );
    assert_eq!(c.gw.calls_of("PinyinKey").last().unwrap().session_id, "s-1");
    assert_eq!(
        c.gw.count("OpenSession"),
        1,
        "one session is opened for the composition"
    );
    assert_eq!(c.gw.calls_of("OpenSession")[0].frontend_id, "fcitx5");
    assert!(
        c.session.pinyin_composing(),
        "the session knows the pinyin side is composing"
    );
}

/// 上下键移动高亮:高亮跟随 Gateway 返回的 highlight_in_page。
#[test]
fn highlight_follows_the_gateway() {
    let c = Ctx::new();
    c.type_ni(1);
    c.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "ni", &NI, 1, 2)));
    assert!(c.press("Down"));
    assert_eq!(c.cursor(), 1);
    c.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "ni", &NI, 2, 2)));
    c.press("Down");
    assert_eq!(c.cursor(), 2);
    c.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "ni", &NI, 1, 2)));
    c.press("Up");
    assert_eq!(c.cursor(), 1);
    assert_eq!(c.keys_sent(), [0x4E, 0x49, 0x28, 0x28, 0x26]);
}

/// PgDn、PgUp 翻页:发 PinyinKey(0x22)、PinyinKey(0x21),新页由 Gateway 给出。
/// '=' 和 '-' 不是翻页键:原样发给 Gateway,Gateway 说未处理时交还应用、组合不变。
#[test]
fn paging_goes_through_pinyin_key() {
    let c = Ctx::new();
    c.type_ni(1);
    c.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "ni", &NI, 5, 2)));
    assert!(c.press("Page_Down"));
    assert_eq!(
        c.candidates(),
        strings(&["呢", "妮"]),
        "PgDn shows the second page (2 candidates)"
    );
    assert_eq!(c.cursor(), 0);

    c.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "ni", &NI, 0, 2)));
    c.press("Page_Up");
    assert_eq!(
        c.candidates(),
        first_page(&NI),
        "PgUp returns to the first page"
    );

    for key in ["equal", "minus"] {
        c.gw.pinyin_key
            .push(key_ok(result(Out::Unhandled, "", "ni", &NI, 0, 2)));
        assert!(
            !c.press(key),
            "{key} is not a page key: unhandled goes to the application"
        );
        assert_eq!(c.preedit(), "ni");
        assert_eq!(c.candidates(), first_page(&NI));
    }
    assert_eq!(c.keys_sent(), [0x4E, 0x49, 0x22, 0x21, 0xBB, 0xBD]);
    assert_eq!(
        c.gw.count("PinyinPage"),
        0,
        "page keys never use PinyinPage"
    );
    assert_eq!(c.gw.count("PinyinSelect"), 0);
}

/// 空格上屏高亮项:发 PinyinKey(0x20),不发 PinyinSelect。Gateway 选中高亮项并回上屏结果。
#[test]
fn space_commits_what_the_gateway_answers() {
    let c = Ctx::new();
    c.type_ni(2);
    c.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "ni", &NI, 1, 2)));
    c.press("Down");
    c.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "ni", &NI, 2, 2)));
    c.press("Down");
    assert_eq!(c.cursor(), 2);
    c.gw.pinyin_key
        .push(key_ok(result(Out::Committed, "尼", "", &[], 0, 1)));
    assert!(c.press("space"));
    assert_eq!(*c.host.commits.borrow(), ["尼"]);
    assert_eq!(c.preedit(), "");
    assert!(
        c.candidates().is_empty(),
        "the candidate window is hidden after a full commit"
    );
    assert_eq!(c.keys_sent(), [0x4E, 0x49, 0x28, 0x28, 0x20]);
    assert_eq!(
        c.gw.count("PinyinSelect"),
        0,
        "Space sends no PinyinSelect: the gateway picks the highlighted candidate"
    );
    assert_eq!(c.gw.calls_of("PinyinKey").last().unwrap().session_id, "s-1");
    assert!(!c.session.pinyin_composing(), "the composition is over");
}

/// 跨页高亮后空格:翻到第二页,高亮第二页的第二个候选(妮),空格仍发 PinyinKey(0x20)。
#[test]
fn space_after_a_cross_page_highlight() {
    let c = Ctx::new();
    c.type_ni(1);
    c.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "ni", &NI, 5, 2)));
    c.press("Page_Down");
    assert_eq!(c.candidates(), strings(&["呢", "妮"]));
    c.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "ni", &NI, 6, 2)));
    c.press("Down");
    assert_eq!(c.cursor(), 1);
    c.gw.pinyin_key
        .push(key_ok(result(Out::Committed, "妮", "", &[], 0, 1)));
    assert!(c.press("space"));
    assert_eq!(*c.host.commits.borrow(), ["妮"]);
    assert_eq!(c.keys_sent(), [0x4E, 0x49, 0x22, 0x28, 0x20]);
    assert_eq!(c.gw.count("PinyinSelect"), 0);
}

/// 数字键:该页有的候选才上屏;该页没有的数字被吞掉,不发请求,组合不变。
#[test]
fn digits_select_only_what_the_page_has() {
    let c = Ctx::new();
    c.gw.open_session.push(open_ok("s-1"));
    c.gw.pinyin_key.push(key_ok(result(
        Out::Composing,
        "",
        "n",
        &["那", "哪", "呢"],
        0,
        1,
    )));
    c.press("n");
    assert!(
        c.press("5"),
        "digit 5 is consumed although the page has no 5th candidate"
    );
    assert_eq!(c.preedit(), "n");
    assert_eq!(c.candidates(), strings(&["那", "哪", "呢"]));
    assert_eq!(c.gw.count("PinyinSelect"), 0);

    c.gw.pinyin_select
        .push(select_ok(result(Out::Committed, "哪", "", &[], 0, 1)));
    assert!(c.press("2"));
    assert_eq!(*c.host.commits.borrow(), ["哪"]);
    let selects = c.gw.calls_of("PinyinSelect");
    assert_eq!(selects.len(), 1);
    assert_eq!(selects[0].index_in_page, 1, "digit 2 sends index 1");
    assert_eq!(selects[0].snapshot, 1, "the page's snapshot is sent back");
    assert_eq!(selects[0].session_id, "s-1");
    assert_eq!(
        c.keys_sent(),
        [0x4E],
        "digits 5 and 2 are never sent as PinyinKey"
    );
}

/// 部分上屏后空格:剩余拼音留在预编辑,候选重新生成;两次空格都发 PinyinKey(0x20)。
#[test]
fn partial_commit_keeps_the_rest_of_the_pinyin() {
    let c = Ctx::new();
    c.type_ni(1);
    c.gw.pinyin_key.push(key_ok(result(
        Out::Committed,
        "你",
        "hao",
        &["好", "号", "毫"],
        0,
        2,
    )));
    c.press("space");
    assert_eq!(*c.host.commits.borrow(), ["你"]);
    assert_eq!(c.preedit(), "hao");
    assert_eq!(c.candidates(), strings(&["好", "号", "毫"]));

    c.gw.pinyin_key
        .push(key_ok(result(Out::Committed, "好", "", &[], 0, 1)));
    c.press("space");
    assert_eq!(*c.host.commits.borrow(), ["你", "好"]);
    assert_eq!(c.preedit(), "");
    assert!(c.candidates().is_empty());
    assert_eq!(c.keys_sent(), [0x4E, 0x49, 0x20, 0x20]);
    assert_eq!(c.gw.count("PinyinSelect"), 0);
}

/// 退格:交给 Gateway(VK_BACK 0x08);组合为空后退格交还应用。
#[test]
fn backspace_belongs_to_the_gateway_until_the_composition_is_empty() {
    let c = Ctx::new();
    c.type_ni(1);
    c.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "n", &N, 0, 3)));
    assert!(c.press("BackSpace"));
    assert_eq!(c.preedit(), "n");
    assert_eq!(c.candidates(), first_page(&N));

    c.gw.pinyin_key
        .push(key_ok(result(Out::Cancelled, "", "", &[], 0, 1)));
    assert!(
        c.press("BackSpace"),
        "the BackSpace that empties the composition is consumed"
    );
    assert_eq!(c.preedit(), "");
    assert!(c.candidates().is_empty());

    let before = c.keys_sent().len();
    assert!(
        !c.press("BackSpace"),
        "BackSpace with no composition goes to the application"
    );
    assert_eq!(c.keys_sent().len(), before, "and sends no request");
}

/// Esc:发 PinyinKey(0x1B),由 Gateway 清空组合,键被吞掉;没有组合时交还应用,不发请求。插件不在本地清空,也不发 PinyinReset。
#[test]
fn escape_is_sent_to_the_gateway() {
    let c = Ctx::new();
    c.type_ni(1);
    c.gw.pinyin_key
        .push(key_ok(result(Out::Cancelled, "", "", &[], 0, 1)));
    assert!(c.press("Escape"));
    assert_eq!(c.preedit(), "");
    assert!(c.candidates().is_empty());
    assert_eq!(c.keys_sent(), [0x4E, 0x49, 0x1B]);
    assert_eq!(c.gw.count("PinyinReset"), 0, "Escape sends no PinyinReset");

    let before = c.keys_sent().len();
    assert!(!c.press("Escape"));
    assert_eq!(c.keys_sent().len(), before);
    assert_eq!(c.gw.count("PinyinReset"), 0);
}

/// 未处理的键:没有组合时的无关键不发请求;组合中 Gateway 说未处理时交还应用且组合不变。
#[test]
fn unhandled_keys_go_back_to_the_application() {
    let c = Ctx::new();
    for key in ["Tab", "1", "equal"] {
        assert!(
            !c.press(key),
            "{key} with no composition goes to the application"
        );
    }
    assert_eq!(c.gw.count("OpenSession"), 0);
    assert_eq!(
        c.gw.count("PinyinKey"),
        0,
        "none of those keys reaches the gateway"
    );

    c.type_ni(1);
    c.gw.pinyin_key
        .push(key_ok(result(Out::Unhandled, "", "ni", &NI, 0, 2)));
    assert!(!c.press("7"));
    assert_eq!(c.preedit(), "ni");
    assert_eq!(c.candidates(), first_page(&NI));

    c.gw.pinyin_key
        .push(key_ok(result(Out::Unhandled, "", "ni", &NI, 0, 2)));
    assert!(!c.press("0"));

    let before = c.keys_sent().len();
    c.gw.pinyin_key
        .push(key_ok(result(Out::Unhandled, "", "ni", &NI, 0, 2)));
    assert!(!c.press("Tab"));
    assert_eq!(c.keys_sent().len(), before + 1);
    assert_eq!(
        *c.keys_sent().last().unwrap(),
        0x09,
        "Tab is sent as virtual key 0x09"
    );
    assert_eq!(c.preedit(), "ni", "the preedit survives those keys");
}

/// 按键路由表(与 `map_key_sym` 和 Gateway 的键路径一致)。
#[rustfmt::skip]
const FORWARDED: [(&str, u32); 30] = [
    ("BackSpace", 0x08), ("Tab", 0x09), ("Return", 0x0D), ("KP_Enter", 0x0D), ("Escape", 0x1B),
    ("Page_Up", 0x21), ("Page_Down", 0x22), ("End", 0x23), ("Home", 0x24), ("Left", 0x25),
    ("Up", 0x26), ("Right", 0x27), ("Down", 0x28), ("Insert", 0x2D), ("Delete", 0x2E),
    ("0", 0x30), ("7", 0x37), ("9", 0x39), ("KP_0", 0x60), ("KP_1", 0x61),
    ("semicolon", 0xBA), ("equal", 0xBB), ("comma", 0xBC), ("minus", 0xBD), ("period", 0xBE),
    ("slash", 0xBF), ("grave", 0xC0), ("bracketleft", 0xDB), ("backslash", 0xDC), ("bracketright", 0xDD),
];

#[test]
fn every_key_in_the_routing_table_reaches_the_gateway_only_while_composing() {
    let c = Ctx::new();
    for (name, _) in FORWARDED {
        assert!(
            !c.press(name),
            "without a composition, {name} goes to the application"
        );
    }
    assert_eq!(c.gw.count("OpenSession"), 0);
    assert_eq!(c.gw.count("PinyinKey"), 0);

    c.type_ni(1);
    let before = c.keys_sent().len();
    let mut expected: Vec<u32> = Vec::new();
    for (name, vk) in FORWARDED {
        c.gw.pinyin_key
            .push(key_ok(result(Out::Unhandled, "", "ni", &NI, 0, 2)));
        assert!(
            !c.press(name),
            "the gateway's unhandled answer sends {name} to the application"
        );
        expected.push(vk);
    }
    assert_eq!(
        c.keys_sent()[before..],
        expected[..],
        "each key reaches the gateway with its virtual key, in table order"
    );
    assert_eq!(c.preedit(), "ni");
    assert_eq!(c.candidates(), first_page(&NI));

    // 表外的键(没有虚拟键):组合中也不发给 Gateway。
    let outside = c.keys_sent().len();
    for name in ["F1", "Caps_Lock", "KP_Add"] {
        assert!(
            !c.press(name),
            "{name} goes to the application while composing"
        );
    }
    assert_eq!(c.keys_sent().len(), outside);
    assert_eq!(c.preedit(), "ni");
}

/// Gateway 返回 CAPABILITY_UNAVAILABLE:按键交还应用,组合丢弃;下一次按键重试;会话不重开。
#[test]
fn capability_unavailable_drops_the_composition_and_keeps_the_session() {
    let c = Ctx::new();
    c.gw.open_session.push(open_ok("s-1"));
    c.gw.pinyin_key.push(key_error(Code::CapabilityUnavailable));
    assert!(!c.press("n"));
    assert_eq!(c.preedit(), "");
    assert!(c.candidates().is_empty());

    c.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "n", &N, 0, 1)));
    assert!(c.press("n"), "the next key retries and is consumed");
    assert_eq!(c.preedit(), "n");

    c.gw.pinyin_key.push(key_error(Code::CapabilityUnavailable));
    assert!(!c.press("i"));
    assert_eq!(
        c.preedit(),
        "",
        "the composition is dropped on the frontend too"
    );

    c.gw.pinyin_key.push(key_ok(result(
        Out::Composing,
        "",
        "i",
        &["一", "衣", "医"],
        0,
        3,
    )));
    assert!(c.press("i"));
    assert_eq!(
        c.gw.count("OpenSession"),
        1,
        "the session is kept, not reopened"
    );
    assert_eq!(c.gw.count("PinyinKey"), 4);
}

/// 传输失败(OpenSession 失败):按键交还应用;下一次按键重新打开会话。
#[test]
fn transport_failure_is_retried_on_the_next_key() {
    let c = Ctx::new();
    c.gw.open_session.push(open_down(tonic::Code::Unavailable));
    assert!(!c.press("n"));
    assert_eq!(c.gw.count("OpenSession"), 1);
    assert_eq!(
        c.gw.count("PinyinKey"),
        0,
        "no key is sent when the session cannot open"
    );
    assert!(c
        .host
        .warns
        .borrow()
        .iter()
        .any(|w| w.contains("OpenSession failed with gRPC status")));

    c.gw.open_session.push(open_ok("s-2"));
    c.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "n", &N, 0, 1)));
    assert!(c.press("n"));
    assert_eq!(c.gw.count("OpenSession"), 2);
    assert_eq!(c.gw.calls_of("PinyinKey").last().unwrap().session_id, "s-2");
}

/// 没有服务端(地址有效):按键交还应用,不崩溃,每次按键都在有限时间内返回。
#[test]
fn gateway_down_returns_within_bounded_time() {
    let dir = tempfile::tempdir().unwrap();
    let host = TestHost::new();
    let target = format!("unix:{}", dir.path().join("nobody-listens.sock").display());
    let client = client_for(&target, Duration::from_millis(700));
    let session =
        pinshuo_frontend_core::session::SessionTable::acquire(1, &client, &warn_to(&host));
    let ctl = pinshuo_frontend_core::pinyin::PinyinController::new(session, host.clone());
    ctl.set_symbol_source(std::rc::Rc::new(pinshuo_symbols::SymbolMode::default));
    for i in 0..2 {
        let start = Instant::now();
        let consumed = ctl.key(keysym("n"));
        let elapsed = start.elapsed();
        assert!(!consumed, "key {i} with no server goes to the application");
        assert!(
            elapsed < Duration::from_millis(1500),
            "key {i} returns in bounded time ({elapsed:?})"
        );
    }
    assert_eq!(host.shown_preedit(), "");
}

/// Gateway 不在时间内回答:同步调用有截止时间,按键交还应用,主线程不会卡死。
#[test]
fn a_late_answer_goes_to_the_application_at_the_deadline() {
    let c = Ctx::new();
    c.gw.open_session.push(open_ok("s-1"));
    c.gw.pinyin_key.push(
        key_ok(result(Out::Composing, "", "n", &N, 0, 1)).delayed(Duration::from_millis(2000)),
    );
    let start = Instant::now();
    let consumed = c.press("n");
    let elapsed = start.elapsed();
    assert!(
        !consumed,
        "a key the gateway answers too late goes to the application"
    );
    assert!(
        elapsed < Duration::from_millis(1500),
        "the key returns at its deadline, not when the gateway answers ({elapsed:?})"
    );
    assert!(
        elapsed >= Duration::from_millis(600),
        "and it did wait for the deadline ({elapsed:?})"
    );
    assert_eq!(c.preedit(), "");
}

/// 组合在 Gateway 上丢失:UNHANDLED 结果带 composition_lost 时清空预编辑;之后用户能继续输入;
/// 翻页键得到业务错误 STALE_CANDIDATES 时清空组合并交还按键。
#[test]
fn a_lost_composition_is_cleared() {
    let c = Ctx::new();
    c.type_ni(1);
    c.gw.pinyin_key
        .push(key_ok(lost(result(Out::Unhandled, "", "", &[], 0, 1))));
    assert!(!c.press("7"));
    assert_eq!(c.preedit(), "");
    assert!(c.candidates().is_empty());

    c.gw.pinyin_key.push(key_ok(result(
        Out::Composing,
        "",
        "i",
        &["一", "衣", "医"],
        0,
        3,
    )));
    assert!(c.press("i"), "the user can continue typing after the loss");
    assert_eq!(c.preedit(), "i");
    assert_eq!(c.candidates(), strings(&["一", "衣", "医"]));

    c.gw.pinyin_key.push(key_error(Code::StaleCandidates));
    assert!(!c.press("Page_Down"));
    assert_eq!(c.preedit(), "");
    assert!(
        c.candidates().is_empty(),
        "a refused page key clears the composition"
    );
}

/// composition_lost 随 COMPOSING 结果一起到达:先清空旧预编辑和候选,再显示新结果的预编辑和候选。
#[test]
fn lost_together_with_a_new_composing_result_shows_the_new_result() {
    let c = Ctx::new();
    c.type_ni(1);
    c.gw.pinyin_key.push(key_ok(lost(result(
        Out::Composing,
        "",
        "i",
        &["一", "衣", "医"],
        1,
        3,
    ))));
    assert!(c.press("i"));
    assert_eq!(
        c.preedit(),
        "i",
        "the final preedit is the new result's, not the old one and not empty"
    );
    assert_eq!(c.candidates(), strings(&["一", "衣", "医"]));
    assert_eq!(c.cursor(), 1);
}

/// 失焦、切换输入法:重置组合(PinyinReset)并关闭会话(CloseSession),先后顺序如此;再次输入时开新会话。
#[test]
fn release_resets_then_closes_and_the_next_key_opens_a_new_session() {
    let c = Ctx::new();
    c.type_ni(1);
    c.gw.pinyin_reset.push(reset_ok());
    c.gw.close_session.push(close_ok());
    c.ctl.release();
    assert_eq!(c.preedit(), "");
    assert!(c.candidates().is_empty());
    let resets = c.gw.calls_of("PinyinReset");
    let closes = c.gw.calls_of("CloseSession");
    assert_eq!((resets.len(), closes.len()), (1, 1));
    assert_eq!(
        (resets[0].session_id.as_str(), closes[0].session_id.as_str()),
        ("s-1", "s-1")
    );
    assert!(
        resets[0].seq < closes[0].seq,
        "PinyinReset goes before CloseSession: {:?}",
        c.gw.calls()
    );
    assert!(!c.session.is_open());
    assert_eq!(c.session.users(), 0);

    c.gw.open_session.push(open_ok("s-2"));
    c.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "n", &N, 0, 1)));
    assert!(c.press("n"));
    assert_eq!(c.gw.count("OpenSession"), 2);
    assert_eq!(c.gw.calls_of("PinyinKey").last().unwrap().session_id, "s-2");
}

/// 应用重置输入框:组合清空(PinyinReset),会话保留(不 CloseSession)。
#[test]
fn an_application_reset_keeps_the_session() {
    let c = Ctx::new();
    c.type_ni(1);
    c.gw.pinyin_reset.push(reset_ok());
    c.ctl.reset_by_application();
    assert_eq!(c.preedit(), "");
    assert!(c.candidates().is_empty());
    assert_eq!(c.gw.count("PinyinReset"), 1);
    assert_eq!(c.gw.count("CloseSession"), 0);
    c.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "n", &N, 0, 1)));
    c.press("n");
    assert_eq!(c.gw.count("OpenSession"), 1);
    assert_eq!(
        c.gw.calls_of("PinyinKey").last().unwrap().session_id,
        "s-1",
        "after the reset, typing uses the same session"
    );
}

/// 输入上下文销毁(控制器销毁):组合重置并关闭会话,先 PinyinReset 后 CloseSession。
#[test]
fn dropping_the_controller_resets_and_closes() {
    let Ctx {
        gw,
        host,
        session,
        ctl,
        _dir,
    } = Ctx::new();
    gw.open_session.push(open_ok("s-1"));
    gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "n", &N, 0, 1)));
    ctl.key(keysym("n"));
    gw.pinyin_reset.push(reset_ok());
    gw.close_session.push(close_ok());
    drop(ctl);
    let resets = gw.calls_of("PinyinReset");
    let closes = gw.calls_of("CloseSession");
    assert_eq!((resets.len(), closes.len()), (1, 1));
    assert_eq!(
        (resets[0].session_id.as_str(), closes[0].session_id.as_str()),
        ("s-1", "s-1")
    );
    assert!(resets[0].seq < closes[0].seq);
    assert!(!session.is_open());
    drop(host);
}

/// 点击候选窗的一行:与按数字键相同,上屏该行。
#[test]
fn clicking_a_row_selects_it() {
    let c = Ctx::new();
    c.type_ni(1);
    c.gw.pinyin_select
        .push(select_ok(result(Out::Committed, "泥", "", &[], 0, 1)));
    assert_eq!(
        c.candidates().len(),
        5,
        "the candidate window is shown before the click"
    );
    c.ctl.pick_row(1);
    assert_eq!(*c.host.commits.borrow(), ["泥"]);
    let selects = c.gw.calls_of("PinyinSelect");
    assert_eq!(selects.len(), 1);
    assert_eq!(selects[0].index_in_page, 1);

    // 没有组合时的点击什么也不做。
    c.ctl.pick_row(0);
    assert_eq!(c.gw.count("PinyinSelect"), 1);

    // 组合中,越界的行(负数、页里没有的行)什么也不做;页里有的行照常选。
    c.gw.pinyin_key.push(key_ok(result(
        Out::Composing,
        "",
        "n",
        &["那", "哪", "呢"],
        0,
        2,
    )));
    c.press("n");
    for row in [-1, 3, 4, 9] {
        c.ctl.pick_row(row);
    }
    assert_eq!(
        c.gw.count("PinyinSelect"),
        1,
        "rows outside the 3-candidate page send nothing"
    );
    c.gw.pinyin_select
        .push(select_ok(result(Out::Committed, "呢", "", &[], 0, 1)));
    c.ctl.pick_row(2);
    assert_eq!(c.gw.count("PinyinSelect"), 2);
    assert_eq!(c.gw.calls_of("PinyinSelect")[1].index_in_page, 2);
}

/// Enter:组合中发 PinyinKey(0x0D)。带上屏文字则上屏、组合清空;未处理则交还应用、组合不变。没有组合时不开会话、不发请求。
#[test]
fn enter() {
    let c = Ctx::new();
    assert!(!c.press("Return"));
    assert_eq!(c.gw.count("OpenSession"), 0);
    assert_eq!(c.gw.count("PinyinKey"), 0);

    c.gw.open_session.push(open_ok("s-1"));
    c.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "n", &N, 0, 1)));
    c.press("n");
    c.gw.pinyin_key
        .push(key_ok(result(Out::Committed, "你", "", &[], 0, 1)));
    assert!(c.press("Return"));
    assert_eq!(*c.host.commits.borrow(), ["你"]);
    assert_eq!(c.preedit(), "");
    assert_eq!(c.keys_sent(), [0x4E, 0x0D]);

    c.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "n", &N, 0, 2)));
    c.press("n");
    c.gw.pinyin_key
        .push(key_ok(result(Out::Unhandled, "", "n", &N, 0, 2)));
    assert!(
        !c.press("Return"),
        "a Return the gateway does not handle goes to the application"
    );
    assert_eq!(c.preedit(), "n");
    assert_eq!(c.candidates(), first_page(&N));
    assert_eq!(
        c.host.commits.borrow().len(),
        1,
        "an unhandled Return commits nothing"
    );
    assert_eq!(c.keys_sent(), [0x4E, 0x0D, 0x4E, 0x0D]);
}

/// UNKNOWN_SESSION:Gateway 不再认得这个会话。按键交还应用,本地组合丢弃;下一次按键重新 OpenSession。
#[test]
fn unknown_session_reopens_on_the_next_key() {
    let c = Ctx::new();
    c.type_ni(1);
    c.gw.pinyin_key.push(key_error(Code::UnknownSession));
    assert!(!c.press("k"));
    assert_eq!(c.preedit(), "");
    assert!(c.candidates().is_empty());
    assert_eq!(
        c.gw.count("OpenSession"),
        1,
        "the failing key does not reopen the session by itself"
    );

    c.gw.open_session.push(open_ok("s-2"));
    c.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "n", &N, 0, 3)));
    assert!(c.press("n"));
    assert_eq!(c.gw.count("OpenSession"), 2);
    assert_eq!(c.gw.calls_of("PinyinKey").last().unwrap().session_id, "s-2");
    assert_eq!(c.preedit(), "n");
    assert_eq!(c.candidates(), first_page(&N));
}

fn contains_word(text: &str, word: &str) -> bool {
    if word.is_empty() {
        return false;
    }
    let bytes = text.as_bytes();
    let mut from = 0;
    while let Some(found) = text[from..].find(word) {
        let at = from + found;
        let end = at + word.len();
        let starts = at == 0 || !bytes[at - 1].is_ascii_alphabetic();
        let ends = end >= bytes.len() || !bytes[end].is_ascii_alphabetic();
        if starts && ends {
            return true;
        }
        from = at + 1;
    }
    false
}

/// 日志不得含拼音字母和候选文字:用 zqxv 这个不像任何拼音的序列组合,预编辑显示它;核心写的每条日志里都不能出现它。
#[test]
fn logs_hold_no_pinyin_and_no_candidates() {
    let c = Ctx::new();
    c.gw.open_session.push(open_ok("s-1"));
    let mut pinyin = String::new();
    for letter in ["z", "q", "x", "v"] {
        pinyin.push_str(letter);
        c.gw.pinyin_key
            .push(key_ok(result(Out::Composing, "", &pinyin, &["咋"], 0, 1)));
        c.press(letter);
    }
    assert_eq!(
        c.preedit(),
        "zqxv",
        "the probe sequence is shown as the preedit"
    );

    // 让日志里真的有内容:一次传输失败、一次丢失、一次业务错误。
    c.gw.pinyin_key.push(key_error(Code::UnknownSession));
    c.press("a");
    c.gw.open_session.push(open_ok("s-2"));
    c.gw.pinyin_key
        .push(key_ok(lost(result(Out::Unhandled, "", "", &[], 0, 1))));
    c.press("b");
    let logs = c.host.all_logs();
    assert!(
        !logs.is_empty(),
        "the scenario did write logs, so the check below is not vacuous"
    );
    for line in &logs {
        for shown in ["z", "zq", "zqx", "zqxv", "咋"] {
            assert!(
                !contains_word(line, shown),
                "log line leaks {shown:?}: {line}"
            );
        }
    }
    // 自检:词边界匹配找得到完整的词,忽略藏在别的词里的子串。
    assert!(contains_word("pinshuo: preedit ni", "ni") && contains_word("x:n", "n"));
    assert!(!contains_word("Loaded addon unicode", "ni") && !contains_word("ning", "n"));
}

/// 语音进行中:拼音键不处理,不发请求。
#[test]
fn voice_in_progress_blocks_pinyin_keys() {
    let c = Ctx::new();
    c.session.set_voice_active(true);
    assert!(!c.press("n"));
    assert_eq!(c.gw.count("OpenSession"), 0);
    c.session.set_voice_active(false);
    c.gw.open_session.push(open_ok("s-1"));
    c.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "n", &N, 0, 1)));
    assert!(c.press("n"));
}

/// 面板版本:每次重画都加一,语音据此判断自己的短提示还有没有效。
#[test]
fn every_render_bumps_the_panel_epoch() {
    let c = Ctx::new();
    let before = c.session.panel_epoch();
    c.type_ni(1);
    assert_eq!(c.session.panel_epoch(), before + 2, "two keys, two renders");
}
