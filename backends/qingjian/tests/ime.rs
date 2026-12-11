//! 青简适配的行为测试:用青简仓库自带的样例词库(backends/qingjian-src/assets/sample/dict.tsv),
//! 验证拼说 `Ime` 接口要的语义:打字出候选、整段选词上屏、部分选词当场上屏并保留剩余拼音、回车上屏拼音、退格、Esc、会话独立。
//! 样例词库很小,断言只用"你好"这类一定在里面的词,不比较候选顺序的细节。

use std::path::PathBuf;

use pinshuo_backend_qingjian::ime::QingjianIme;
use pinshuo_backend_wanxiang::keymap::{XK_BACKSPACE, XK_ESCAPE, XK_RETURN};
use pinshuo_backend_wanxiang::Ime;
use qingjian_core::Engine;
use qingjian_dictionary::Dictionary;

fn sample_dict() -> PathBuf {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../qingjian-src/assets/sample/dict.tsv");
    assert!(path.is_file(), "先运行 scripts/fetch-qingjian.sh 取青简源码: {}", path.display());
    path
}

fn ime() -> QingjianIme {
    QingjianIme::new(Engine::new(Dictionary::from_path(sample_dict()).expect("样例词库")))
}

fn type_text(ime: &QingjianIme, id: u64, text: &str) {
    for c in text.chars() {
        assert!(ime.process_key(id, c as u32, 0), "字母 {c} 应被处理");
    }
}

fn index_of(ime: &QingjianIme, id: u64, text: &str) -> usize {
    let ctx = ime.context(id).expect("会话存在");
    ctx.candidates
        .iter()
        .position(|c| c == text)
        .unwrap_or_else(|| panic!("候选里没有 {text}: {:?}", ctx.candidates))
}

#[test]
fn typing_gives_a_preedit_and_candidates() {
    let ime = ime();
    let id = ime.create_session().expect("建会话");
    assert!(!ime.context(id).expect("会话").composing, "没打字时没有组合");
    type_text(&ime, id, "nihao");
    let ctx = ime.context(id).expect("会话");
    assert!(ctx.composing);
    assert_eq!(ctx.preedit, "nihao");
    assert_eq!(ctx.sel_start, 0, "青简选词立即上屏,没有留在预编辑里的已选文字");
    assert!(ctx.candidates.iter().any(|c| c == "你好"), "{:?}", ctx.candidates);
}

#[test]
fn selecting_the_whole_composition_commits_it() {
    let ime = ime();
    let id = ime.create_session().expect("建会话");
    type_text(&ime, id, "nihao");
    let index = index_of(&ime, id, "你好");
    assert!(ime.select(id, index));
    assert_eq!(ime.take_commit(id).as_deref(), Some("你好"));
    assert!(ime.take_commit(id).is_none(), "取走之后清空");
    assert!(!ime.context(id).expect("会话").composing, "整段选完组合结束");
}

#[test]
fn partial_select_commits_now_and_keeps_the_rest() {
    let ime = ime();
    let id = ime.create_session().expect("建会话");
    type_text(&ime, id, "nihaoma");
    // 样例词库里 ni、hao 是单字或词;选"你"消耗 ni,剩 haoma。
    let index = index_of(&ime, id, "你");
    assert!(ime.select(id, index));
    assert_eq!(ime.take_commit(id).as_deref(), Some("你"), "部分选词当场上屏");
    let ctx = ime.context(id).expect("会话");
    assert!(ctx.composing, "剩余拼音还在组合里");
    assert_eq!(ctx.preedit, "haoma");
}

#[test]
fn return_commits_the_raw_pinyin() {
    let ime = ime();
    let id = ime.create_session().expect("建会话");
    type_text(&ime, id, "nihao");
    assert!(ime.process_key(id, XK_RETURN, 0));
    assert_eq!(ime.take_commit(id).as_deref(), Some("nihao"));
    assert!(!ime.context(id).expect("会话").composing);
    assert!(!ime.process_key(id, XK_RETURN, 0), "没有组合时回车不被处理");
}

#[test]
fn backspace_and_escape() {
    let ime = ime();
    let id = ime.create_session().expect("建会话");
    assert!(!ime.process_key(id, XK_BACKSPACE, 0), "没有组合时退格交还给应用");
    type_text(&ime, id, "nihao");
    assert!(ime.process_key(id, XK_BACKSPACE, 0));
    assert_eq!(ime.context(id).expect("会话").preedit, "niha");
    assert!(ime.process_key(id, XK_ESCAPE, 0));
    assert!(!ime.context(id).expect("会话").composing);
    assert!(ime.take_commit(id).is_none(), "Esc 不上屏");
}

#[test]
fn sessions_are_independent_and_invalid_input_is_rejected() {
    let ime = ime();
    let a = ime.create_session().expect("a");
    let b = ime.create_session().expect("b");
    type_text(&ime, a, "ni");
    type_text(&ime, b, "hao");
    assert_eq!(ime.context(a).expect("a").preedit, "ni");
    assert_eq!(ime.context(b).expect("b").preedit, "hao");
    ime.destroy_session(a);
    assert!(ime.context(a).is_none(), "销毁后会话不存在");
    assert!(!ime.process_key(a, 'n' as u32, 0));
    assert!(!ime.select(b, 9999), "下标越界");
    ime.clear(b);
    assert!(!ime.context(b).expect("b").composing);
}
