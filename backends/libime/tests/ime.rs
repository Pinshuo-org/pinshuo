//! libime 适配的行为测试:用 Fedora libime-data 的真实系统词库和语言模型(没有就跳过,不算失败)。
//! 断言只用"你好""开发者"这类一定在词库里的词,不比较候选顺序的细节。

use pinshuo_backend_libime::ffi::AVAILABLE;
use pinshuo_backend_libime::ime::LibimeIme;
use pinshuo_backend_wanxiang::keymap::{XK_BACKSPACE, XK_ESCAPE, XK_RETURN};
use pinshuo_backend_wanxiang::Ime;

const DICT: &str = "/usr/share/libime/sc.dict";
const LM: &str = "/usr/lib64/libime/zh_CN.lm";

/// 没有 libime 或数据时返回 `None`,测试直接跳过(宿主机跑 `cargo test` 不应失败)。
fn ime() -> Option<LibimeIme> {
    if !AVAILABLE || !std::path::Path::new(DICT).is_file() || !std::path::Path::new(LM).is_file() {
        eprintln!("跳过:没有 libime 开发包或 libime-data(在 Fedora 45 工具链容器里跑)");
        return None;
    }
    Some(LibimeIme::open(DICT, LM).expect("载入 libime"))
}

fn type_text(ime: &LibimeIme, id: u64, text: &str) {
    for c in text.chars() {
        assert!(ime.process_key(id, c as u32, 0), "字母 {c} 应被处理");
    }
}

fn index_of(ime: &LibimeIme, id: u64, text: &str) -> usize {
    let ctx = ime.context(id).expect("会话存在");
    ctx.candidates
        .iter()
        .position(|c| c == text)
        .unwrap_or_else(|| panic!("候选里没有 {text}: {:?}", ctx.candidates))
}

#[test]
fn typing_gives_a_preedit_and_candidates() {
    let Some(ime) = ime() else { return };
    let id = ime.create_session().expect("建会话");
    assert!(!ime.context(id).expect("会话").composing, "没打字时没有组合");
    type_text(&ime, id, "nihao");
    let ctx = ime.context(id).expect("会话");
    assert!(ctx.composing);
    assert_eq!(ctx.preedit.replace(' ', ""), "nihao", "预编辑去掉音节分隔就是输入: {:?}", ctx.preedit);
    assert_eq!(ctx.sel_start, 0);
    assert!(ctx.candidates.iter().any(|c| c == "你好"), "{:?}", ctx.candidates);
}

#[test]
fn selecting_the_whole_composition_commits_it() {
    let Some(ime) = ime() else { return };
    let id = ime.create_session().expect("建会话");
    type_text(&ime, id, "nihao");
    let index = index_of(&ime, id, "你好");
    assert!(ime.select(id, index));
    assert_eq!(ime.take_commit(id).as_deref(), Some("你好"));
    assert!(ime.take_commit(id).is_none(), "取走之后清空");
    assert!(!ime.context(id).expect("会话").composing, "整段选完组合结束");
}

#[test]
fn partial_selection_keeps_the_selected_text_in_the_preedit() {
    let Some(ime) = ime() else { return };
    let id = ime.create_session().expect("建会话");
    type_text(&ime, id, "nihaoma");
    let index = index_of(&ime, id, "你");
    assert!(ime.select(id, index));
    assert!(ime.take_commit(id).is_none(), "还有剩余拼音,不上屏");
    let ctx = ime.context(id).expect("会话");
    assert!(ctx.composing);
    assert!(ctx.sel_start > 0, "已选文字留在预编辑开头: {:?}", ctx);
    assert!(ctx.preedit.starts_with('你'), "{:?}", ctx.preedit);
}

#[test]
fn return_commits_the_raw_pinyin() {
    let Some(ime) = ime() else { return };
    let id = ime.create_session().expect("建会话");
    type_text(&ime, id, "nihao");
    assert!(ime.process_key(id, XK_RETURN, 0));
    assert_eq!(ime.take_commit(id).as_deref(), Some("nihao"));
    assert!(!ime.context(id).expect("会话").composing);
}

#[test]
fn backspace_and_escape() {
    let Some(ime) = ime() else { return };
    let id = ime.create_session().expect("建会话");
    assert!(!ime.process_key(id, XK_BACKSPACE, 0), "空组合不处理退格");
    type_text(&ime, id, "nihao");
    assert!(ime.process_key(id, XK_BACKSPACE, 0));
    assert_eq!(ime.context(id).expect("会话").preedit.replace(' ', ""), "niha");
    assert!(ime.process_key(id, XK_ESCAPE, 0));
    assert!(!ime.context(id).expect("会话").composing);
    assert!(!ime.process_key(id, XK_ESCAPE, 0), "空组合不处理 Esc");
}

#[test]
fn sessions_are_independent() {
    let Some(ime) = ime() else { return };
    let a = ime.create_session().expect("建会话");
    let b = ime.create_session().expect("建会话");
    type_text(&ime, a, "nihao");
    assert!(!ime.context(b).expect("会话").composing);
    ime.destroy_session(a);
    assert!(ime.context(a).is_none(), "销毁后会话不存在");
    type_text(&ime, b, "shijie");
    assert!(ime.context(b).expect("会话").candidates.iter().any(|c| c == "世界"));
}
