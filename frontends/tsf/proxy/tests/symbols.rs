//! Behavior of full-width/half-width and Chinese/English punctuation (symbol mode) in the TSF proxy: with no composition, symbol keys are converted by the proxy and committed,
//! punctuation during a composition still belongs to the backend; with default settings nothing changes. A real proxy server + fake Gateway, with symbol mode given by the test.
mod common;

use common::*;
use pinshuo_symbols::{PunctStyle, SymbolMode, SymbolWidth};
use pinshuo_tsf_ipc::{MOD_CTRL, MOD_SHIFT};
use std::sync::{Arc, Mutex};

const KEY_N: u32 = 'n' as u32;

fn env_with(mode: SymbolMode) -> (Env, Arc<Mutex<SymbolMode>>) {
    let cell = Arc::new(Mutex::new(mode));
    let source = cell.clone();
    (Env::with_symbols(Arc::new(move || *source.lock().unwrap())), cell)
}

fn full() -> SymbolMode {
    SymbolMode { width: SymbolWidth::Full, punct: PunctStyle::English }
}

fn chinese() -> SymbolMode {
    SymbolMode { width: SymbolWidth::Half, punct: PunctStyle::Chinese }
}

#[test]
fn default_settings_leave_symbols_to_the_application() {
    let (env, _) = env_with(SymbolMode::default());
    let mut dll = env.client();
    for sym in [',', '.', '!', '(', '"'] {
        let mods = if "!(\"".contains(sym) { MOD_SHIFT } else { 0 };
        let r = dll.key(sym as u32, mods, false, true).unwrap();
        assert!(!r.eaten, "probe {sym}");
        let r = dll.key(sym as u32, mods, false, false).unwrap();
        assert!(!r.eaten && r.commits().is_empty(), "key {sym}");
    }
    assert_eq!(env.gw.count("OpenSession"), 0);
}

#[test]
fn full_width_commits_the_wide_form_including_shift_symbols() {
    let (env, _) = env_with(full());
    let mut dll = env.client();
    assert!(dll.key(',' as u32, 0, false, true).unwrap().eaten, "probe is eaten");
    let r = dll.key(',' as u32, 0, false, false).unwrap();
    assert!(r.eaten);
    assert_eq!(r.commits(), vec!["\u{ff0c}".to_string()]);
    let r = dll.key('!' as u32, MOD_SHIFT, false, false).unwrap();
    assert!(r.eaten);
    assert_eq!(r.commits(), vec!["\u{ff01}".to_string()]);
    // Digits and space are not converted; Shift+letter and Ctrl+symbol still belong to the application
    assert!(!dll.key('1' as u32, 0, false, false).unwrap().eaten);
    assert!(!dll.key(' ' as u32, 0, false, false).unwrap().eaten);
    assert!(!dll.key('A' as u32, MOD_SHIFT, false, false).unwrap().eaten);
    assert!(!dll.key(',' as u32, MOD_CTRL, false, false).unwrap().eaten);
    assert_eq!(env.gw.count("OpenSession"), 0, "symbol conversion never opens a session");
}

#[test]
fn chinese_punctuation_pairs_quotes_and_follows_the_switch() {
    let (env, cell) = env_with(chinese());
    let mut dll = env.client();
    assert_eq!(dll.key('.' as u32, 0, false, false).unwrap().commits(), vec!["。".to_string()]);
    assert_eq!(dll.key('"' as u32, MOD_SHIFT, false, false).unwrap().commits(), vec!["“".to_string()]);
    assert_eq!(dll.key('"' as u32, MOD_SHIFT, false, false).unwrap().commits(), vec!["”".to_string()]);
    // The floating bar changed the settings: takes effect on the next key
    *cell.lock().unwrap() = SymbolMode::default();
    let r = dll.key('.' as u32, 0, false, false).unwrap();
    assert!(!r.eaten && r.commits().is_empty());
}

#[test]
fn punctuation_while_composing_still_belongs_to_the_backend() {
    let (env, _) = env_with(full());
    let gw = &env.gw;
    gw.push_open_session("tsf-sym");
    gw.push_composing("n", &["那", "哪"]);
    let mut dll = env.client();
    assert!(dll.key(KEY_N, 0, false, false).unwrap().eaten);
    // During composition, the probe's judgment is still that keys in composition are all consumed, and it does not change because of symbol conversion
    assert!(dll.key(',' as u32, 0, false, true).unwrap().eaten);
}

// The mode is per thread in `ascii_mode`, and the proxy handles every connection on one thread: one test covers both directions.
#[test]
fn a_shift_tap_leaves_letters_and_symbols_to_the_application_until_the_next_tap() {
    let (env, _) = env_with(full());
    let mut dll = env.client();
    let shift = 0xffe1;
    assert!(!dll.key(shift, 0, true, false).unwrap().eaten, "Shift is never consumed");
    for sym in ['a', ','] {
        assert!(!dll.key(sym as u32, 0, false, true).unwrap().eaten, "probe {sym}");
        assert!(!dll.key(sym as u32, 0, false, false).unwrap().eaten, "key {sym}");
    }
    dll.key(shift, 0, true, false).unwrap();
    assert!(dll.key(',' as u32, 0, false, false).unwrap().eaten, "back in Chinese mode");
}
