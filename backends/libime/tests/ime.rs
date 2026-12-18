//! Behavior tests for the libime adapter: uses the real system dictionary and language model from Fedora's libime-data (skipped, not failed, if absent).
//! Assertions use only words that are certainly in the dictionary, such as "你好" and "开发者", and do not compare candidate-order details.

use pinshuo_backend_libime::ffi::AVAILABLE;
use pinshuo_backend_libime::ime::LibimeIme;
use pinshuo_backend_wanxiang::keymap::{XK_BACKSPACE, XK_ESCAPE, XK_RETURN};
use pinshuo_backend_wanxiang::Ime;

const DICT: &str = "/usr/share/libime/sc.dict";
const LM: &str = "/usr/lib64/libime/zh_CN.lm";

/// Returns `None` when libime or the data is absent, so the test is skipped (running `cargo test` on the host should not fail).
fn ime() -> Option<LibimeIme> {
    if !AVAILABLE || !std::path::Path::new(DICT).is_file() || !std::path::Path::new(LM).is_file() {
        eprintln!("skipped: no libime development package or libime-data (run in the Fedora 45 toolchain container)");
        return None;
    }
    Some(LibimeIme::open(DICT, LM).expect("load libime"))
}

fn type_text(ime: &LibimeIme, id: u64, text: &str) {
    for c in text.chars() {
        assert!(ime.process_key(id, c as u32, 0), "letter {c} should be handled");
    }
}

fn index_of(ime: &LibimeIme, id: u64, text: &str) -> usize {
    let ctx = ime.context(id).expect("session exists");
    ctx.candidates
        .iter()
        .position(|c| c == text)
        .unwrap_or_else(|| panic!("no candidate {text}: {:?}", ctx.candidates))
}

#[test]
fn typing_gives_a_preedit_and_candidates() {
    let Some(ime) = ime() else { return };
    let id = ime.create_session().expect("create session");
    assert!(!ime.context(id).expect("session").composing, "no composition when nothing has been typed");
    type_text(&ime, id, "nihao");
    let ctx = ime.context(id).expect("session");
    assert!(ctx.composing);
    assert_eq!(ctx.preedit.replace(' ', ""), "nihao", "the preedit without syllable separators is the input: {:?}", ctx.preedit);
    assert_eq!(ctx.sel_start, 0);
    assert!(ctx.candidates.iter().any(|c| c == "你好"), "{:?}", ctx.candidates);
}

#[test]
fn selecting_the_whole_composition_commits_it() {
    let Some(ime) = ime() else { return };
    let id = ime.create_session().expect("create session");
    type_text(&ime, id, "nihao");
    let index = index_of(&ime, id, "你好");
    assert!(ime.select(id, index));
    assert_eq!(ime.take_commit(id).as_deref(), Some("你好"));
    assert!(ime.take_commit(id).is_none(), "empty after taking");
    assert!(!ime.context(id).expect("session").composing, "composition ends after the whole text is selected");
}

#[test]
fn partial_selection_keeps_the_selected_text_in_the_preedit() {
    let Some(ime) = ime() else { return };
    let id = ime.create_session().expect("create session");
    type_text(&ime, id, "nihaoma");
    let index = index_of(&ime, id, "你");
    assert!(ime.select(id, index));
    assert!(ime.take_commit(id).is_none(), "remaining pinyin is left, nothing committed");
    let ctx = ime.context(id).expect("session");
    assert!(ctx.composing);
    assert!(ctx.sel_start > 0, "selected text stays at the start of the preedit: {:?}", ctx);
    assert!(ctx.preedit.starts_with('你'), "{:?}", ctx.preedit);
}

#[test]
fn return_commits_the_raw_pinyin() {
    let Some(ime) = ime() else { return };
    let id = ime.create_session().expect("create session");
    type_text(&ime, id, "nihao");
    assert!(ime.process_key(id, XK_RETURN, 0));
    assert_eq!(ime.take_commit(id).as_deref(), Some("nihao"));
    assert!(!ime.context(id).expect("session").composing);
}

#[test]
fn backspace_and_escape() {
    let Some(ime) = ime() else { return };
    let id = ime.create_session().expect("create session");
    assert!(!ime.process_key(id, XK_BACKSPACE, 0), "empty composition does not handle backspace");
    type_text(&ime, id, "nihao");
    assert!(ime.process_key(id, XK_BACKSPACE, 0));
    assert_eq!(ime.context(id).expect("session").preedit.replace(' ', ""), "niha");
    assert!(ime.process_key(id, XK_ESCAPE, 0));
    assert!(!ime.context(id).expect("session").composing);
    assert!(!ime.process_key(id, XK_ESCAPE, 0), "empty composition does not handle Esc");
}

#[test]
fn sessions_are_independent() {
    let Some(ime) = ime() else { return };
    let a = ime.create_session().expect("create session");
    let b = ime.create_session().expect("create session");
    type_text(&ime, a, "nihao");
    assert!(!ime.context(b).expect("session").composing);
    ime.destroy_session(a);
    assert!(ime.context(a).is_none(), "session does not exist after destroy");
    type_text(&ime, b, "shijie");
    assert!(ime.context(b).expect("session").candidates.iter().any(|c| c == "世界"));
}
