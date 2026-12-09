//! 全角/半角、中英文标点(符号模式)在 TSF 代理里的行为:没有组合时符号键由代理转换并上屏,
//! 组合中的标点仍归后端;默认设置下什么都不变。真的代理服务端 + 假 Gateway,符号模式由测试给。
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
    // 数字和空格不转,Shift+字母、Ctrl+符号仍归应用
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
    // 悬浮栏改了设置:下一个键就生效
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
    // 组合中,probe 的判断仍是"组合中的键都吃",不会因为符号转换而变
    assert!(dll.key(',' as u32, 0, false, true).unwrap().eaten);
}
