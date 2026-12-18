//! Full-width/half-width and Chinese/English punctuation (`pinshuo-symbols`) wired into the pinyin controller: with no composition, symbol keys are converted per the setting and committed by the controller;
//! punctuation during composition still belongs to the backend, and letters and digits are unaffected. The setting source is a `Cell` in the test, so the config directory is not touched.

mod common;

use std::cell::Cell;
use std::rc::Rc;

use common::host::*;
use pinshuo_proto::client::PinyinOutcome as Out;
use pinshuo_symbols::{PunctStyle, SymbolMode, SymbolWidth};

const COMMA: u32 = 0x2c;
const PERIOD: u32 = 0x2e;
const BANG: u32 = 0x21; // Shift+1
const LPAREN: u32 = 0x28; // Shift+9
const DQUOTE: u32 = 0x22; // Shift+'

fn mode(width: SymbolWidth, punct: PunctStyle) -> SymbolMode {
    SymbolMode { width, punct }
}

/// The controller's symbol mode comes from the returned `Cell`: changing it is the same as clicking the button on the floating bar.
fn with_mode(c: &Ctx, initial: SymbolMode) -> Rc<Cell<SymbolMode>> {
    let cell = Rc::new(Cell::new(initial));
    let source = cell.clone();
    c.ctl.set_symbol_source(Rc::new(move || source.get()));
    cell
}

fn commits(c: &Ctx) -> Vec<String> {
    c.host.commits.borrow().clone()
}

#[test]
fn the_default_hands_every_symbol_back_to_the_application() {
    let c = Ctx::new();
    with_mode(&c, SymbolMode::default());
    for sym in [COMMA, PERIOD, BANG, LPAREN, DQUOTE] {
        assert!(!c.ctl.key(sym), "{sym:#x}");
    }
    assert!(commits(&c).is_empty());
    assert_eq!(c.gw.count("PinyinKey"), 0, "no request is sent for symbol keys without a composition");
}

#[test]
fn full_width_commits_the_fullwidth_form_including_shifted_symbols() {
    let c = Ctx::new();
    with_mode(&c, mode(SymbolWidth::Full, PunctStyle::English));
    for sym in [COMMA, PERIOD, BANG, LPAREN] {
        assert!(c.ctl.key(sym), "{sym:#x} consumed");
    }
    assert_eq!(commits(&c), ["，", "．", "！", "（"]);
    assert_eq!(c.gw.count("PinyinKey"), 0);
}

#[test]
fn chinese_punctuation_commits_chinese_marks_and_pairs_quotes() {
    let c = Ctx::new();
    with_mode(&c, mode(SymbolWidth::Half, PunctStyle::Chinese));
    for sym in [COMMA, PERIOD, DQUOTE, DQUOTE, BANG] {
        assert!(c.ctl.key(sym));
    }
    assert_eq!(commits(&c), ["，", "。", "“", "”", "！"]);
}

#[test]
fn a_switch_takes_effect_on_the_very_next_key() {
    let c = Ctx::new();
    let mode_cell = with_mode(&c, SymbolMode::default());
    assert!(!c.ctl.key(COMMA));
    mode_cell.set(mode(SymbolWidth::Full, PunctStyle::English));
    assert!(c.ctl.key(COMMA));
    mode_cell.set(mode(SymbolWidth::Full, PunctStyle::Chinese));
    assert!(c.ctl.key(PERIOD));
    mode_cell.set(SymbolMode::default());
    assert!(!c.ctl.key(COMMA));
    assert_eq!(commits(&c), ["，", "。"]);
}

#[test]
fn digits_space_and_function_keys_are_never_converted() {
    let c = Ctx::new();
    with_mode(&c, mode(SymbolWidth::Full, PunctStyle::Chinese));
    for sym in [0x31u32, 0x30, 0x20, 0xff0d, 0xff1b, 0xff09] {
        assert!(!c.ctl.key(sym), "{sym:#x}");
    }
    assert!(commits(&c).is_empty());
}

#[test]
fn letters_still_start_a_composition_in_full_width_mode() {
    let c = Ctx::new();
    with_mode(&c, mode(SymbolWidth::Full, PunctStyle::Chinese));
    c.type_ni(1);
    assert_eq!(c.preedit(), "ni");
    assert!(commits(&c).is_empty());
}

#[test]
fn symbols_during_a_composition_still_go_to_the_backend() {
    let c = Ctx::new();
    with_mode(&c, mode(SymbolWidth::Full, PunctStyle::Chinese));
    c.type_ni(1);
    c.gw.pinyin_key.push(key_ok(result(Out::Unhandled, "", "ni", &NI, 0, 1)));
    assert!(!c.ctl.key(COMMA), "backend says unhandled, key passed back to the application");
    assert_eq!(c.keys_sent().last(), Some(&0xBC), "the comma is sent to the Gateway as usual");
    assert!(commits(&c).is_empty(), "the controller does not commit symbols during composition");
    assert!(!c.ctl.key(BANG), "symbols without a virtual key send no request");
    assert_eq!(c.preedit(), "ni", "composition unchanged");
}

#[test]
fn after_the_composition_is_committed_the_next_symbol_is_converted() {
    let c = Ctx::new();
    with_mode(&c, mode(SymbolWidth::Half, PunctStyle::Chinese));
    c.type_ni(1);
    c.gw.pinyin_key.push(key_ok(result(Out::Committed, "你", "", &[], 0, 2)));
    assert!(c.press("space"));
    assert_eq!(commits(&c), ["你"]);
    assert!(c.ctl.key(COMMA));
    assert_eq!(commits(&c), ["你", "，"]);
}

#[test]
fn streaming_commits_the_composition_then_the_converted_symbol() {
    let c = Ctx::new();
    c.gw.open_session.push(open_ok("s-1"));
    assert!(c.ctl.set_streaming(true));
    with_mode(&c, mode(SymbolWidth::Half, PunctStyle::Chinese));
    assert!(c.ctl.key('n' as u32));
    assert!(c.ctl.key('i' as u32));
    assert!(c.ctl.composing() || c.ctl.streaming());
    assert!(c.ctl.key(COMMA), "the converted symbol is committed by the controller, key consumed");
    let done = commits(&c);
    assert_eq!(done.last().map(String::as_str), Some("，"), "{done:?}");
    assert!(done.len() >= 2, "composition commits first, symbol after: {done:?}");
    assert!(!c.ctl.composing());
}

#[test]
fn streaming_without_a_composition_converts_too() {
    let c = Ctx::new();
    assert!(c.ctl.set_streaming(true));
    with_mode(&c, mode(SymbolWidth::Full, PunctStyle::English));
    assert!(c.ctl.key(BANG));
    assert_eq!(commits(&c), ["！"]);
}
