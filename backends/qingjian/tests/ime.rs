//! Behavior tests for the Qingjian adapter: uses the sample dictionary shipped with the Qingjian repository (backends/qingjian-src/assets/sample/dict.tsv),
//! and checks the semantics the Pinshuo `Ime` interface requires: typing gives candidates, whole-text selection commits, partial selection commits now and keeps the remaining pinyin, Enter commits the pinyin, backspace, Esc, and sessions are independent.
//! The sample dictionary is very small, so assertions use only words that are certainly in it, such as "你好", and do not compare candidate-order details.

use std::path::PathBuf;

use pinshuo_backend_qingjian::ime::QingjianIme;
use pinshuo_backend_wanxiang::keymap::{XK_BACKSPACE, XK_ESCAPE, XK_RETURN};
use pinshuo_backend_wanxiang::Ime;
use qingjian_core::Engine;
use qingjian_dictionary::Dictionary;

fn sample_dict() -> PathBuf {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../qingjian-src/assets/sample/dict.tsv");
    assert!(path.is_file(), "run scripts/fetch-qingjian.sh first to fetch the Qingjian source: {}", path.display());
    path
}

fn ime() -> QingjianIme {
    QingjianIme::new(Engine::new(Dictionary::from_path(sample_dict()).expect("sample dictionary")))
}

fn type_text(ime: &QingjianIme, id: u64, text: &str) {
    for c in text.chars() {
        assert!(ime.process_key(id, c as u32, 0), "letter {c} should be handled");
    }
}

fn index_of(ime: &QingjianIme, id: u64, text: &str) -> usize {
    let ctx = ime.context(id).expect("session exists");
    ctx.candidates
        .iter()
        .position(|c| c == text)
        .unwrap_or_else(|| panic!("no candidate {text}: {:?}", ctx.candidates))
}

#[test]
fn typing_gives_a_preedit_and_candidates() {
    let ime = ime();
    let id = ime.create_session().expect("create session");
    assert!(!ime.context(id).expect("session").composing, "no composition when nothing has been typed");
    type_text(&ime, id, "nihao");
    let ctx = ime.context(id).expect("session");
    assert!(ctx.composing);
    assert_eq!(ctx.preedit, "nihao");
    assert_eq!(ctx.sel_start, 0, "Qingjian commits a selection at once, so no selected text stays in the preedit");
    assert!(ctx.candidates.iter().any(|c| c == "你好"), "{:?}", ctx.candidates);
}

#[test]
fn selecting_the_whole_composition_commits_it() {
    let ime = ime();
    let id = ime.create_session().expect("create session");
    type_text(&ime, id, "nihao");
    let index = index_of(&ime, id, "你好");
    assert!(ime.select(id, index));
    assert_eq!(ime.take_commit(id).as_deref(), Some("你好"));
    assert!(ime.take_commit(id).is_none(), "empty after taking");
    assert!(!ime.context(id).expect("session").composing, "composition ends after the whole text is selected");
}

#[test]
fn partial_select_commits_now_and_keeps_the_rest() {
    let ime = ime();
    let id = ime.create_session().expect("create session");
    type_text(&ime, id, "nihaoma");
    // In the sample dictionary, ni and hao are single characters or words; selecting "你" consumes ni and leaves haoma.
    let index = index_of(&ime, id, "你");
    assert!(ime.select(id, index));
    assert_eq!(ime.take_commit(id).as_deref(), Some("你"), "partial selection commits on the spot");
    let ctx = ime.context(id).expect("session");
    assert!(ctx.composing, "remaining pinyin is still in the composition");
    assert_eq!(ctx.preedit, "haoma");
}

#[test]
fn return_commits_the_raw_pinyin() {
    let ime = ime();
    let id = ime.create_session().expect("create session");
    type_text(&ime, id, "nihao");
    assert!(ime.process_key(id, XK_RETURN, 0));
    assert_eq!(ime.take_commit(id).as_deref(), Some("nihao"));
    assert!(!ime.context(id).expect("session").composing);
    assert!(!ime.process_key(id, XK_RETURN, 0), "Enter is not handled without a composition");
}

#[test]
fn backspace_and_escape() {
    let ime = ime();
    let id = ime.create_session().expect("create session");
    assert!(!ime.process_key(id, XK_BACKSPACE, 0), "without a composition, backspace is handed back to the application");
    type_text(&ime, id, "nihao");
    assert!(ime.process_key(id, XK_BACKSPACE, 0));
    assert_eq!(ime.context(id).expect("session").preedit, "niha");
    assert!(ime.process_key(id, XK_ESCAPE, 0));
    assert!(!ime.context(id).expect("session").composing);
    assert!(ime.take_commit(id).is_none(), "Esc does not commit");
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
    assert!(ime.context(a).is_none(), "session does not exist after destroy");
    assert!(!ime.process_key(a, 'n' as u32, 0));
    assert!(!ime.select(b, 9999), "index out of range");
    ime.clear(b);
    assert!(!ime.context(b).expect("b").composing);
}
