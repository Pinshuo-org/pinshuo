//! 外观:配色、字体、动画速度,跟随这台机器。纯逻辑,不依赖 Qt,可以单独测试。
//!
//! 取自台阶输入法的候选卡片(`taijie-candidates` 的 `palette()`):
//! - 配色来自 KDE 的配色方案(`~/.config/kdeglobals`:窗口底色、文字色、强调色),浅色深色都能用,强调色跟着系统;
//!   文字和底色的对比度由 `ensure` 推到目标值之上。读不到时用 Breeze 的浅色或深色。
//! - 字体和字号来自 fcitx5 的 `classicui.conf`,这样卡片和输入法其他部分一致。
//! - 动画速度跟 KDE 的 `AnimationDurationFactor`(系统设置里的动画速度);0 表示减弱动效。
//! `Appearance`(界面协议)里用户明确设置过的项覆盖系统值:配色方案、字体、字号、减弱动效、强调色。
//!
//! 候选卡片主题:设置面板里选的 `candidate-theme`(`system` 或五套主题之一)和 `candidate-scheme`(`auto`、`light`、`dark`)。
//! 五套主题成对存在:每一套都有深色和浅色两个版本,换明暗不换主题,换主题不换明暗。选了具体主题时,配色(含强调色)由主题定,
//! 不再读系统配色和 `Appearance` 的强调色;`system`(默认)保持原来的行为:配色跟系统。明暗的优先级:设置里选的 > `Appearance` > 系统。

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::SystemTime;

use serde_json::json;

type Rgb = (f64, f64, f64);

const WHITE: Rgb = (255.0, 255.0, 255.0);
const BLACK: Rgb = (0.0, 0.0, 0.0);
/// Breeze 的两套配色(窗口底色、文字色、强调色),读不到系统配色或用户指定了浅色/深色时用。
const BREEZE_DARK: (Rgb, Rgb, Rgb) = ((32.0, 35.0, 38.0), (252.0, 252.0, 252.0), (61.0, 174.0, 233.0));
const BREEZE_LIGHT: (Rgb, Rgb, Rgb) = ((239.0, 240.0, 241.0), (35.0, 38.0, 39.0), (61.0, 174.0, 233.0));

const fn rgb(v: u32) -> Rgb {
    (((v >> 16) & 0xff) as f64, ((v >> 8) & 0xff) as f64, (v & 0xff) as f64)
}

/// 一个主题的一种明暗:表面色、文字色、强调色。其余的角色(次要文字、高亮行、徽标……)由 `build` 按对比度规则推出。
#[derive(Debug, PartialEq)]
pub struct Variant {
    pub surface: Rgb,
    pub text: Rgb,
    pub accent: Rgb,
}

/// 候选卡片的一套主题:深色和浅色成对。
#[derive(Debug, PartialEq)]
pub struct CardTheme {
    pub id: &'static str,
    pub name: &'static str,
    pub dark: Variant,
    pub light: Variant,
}

const fn variant(surface: u32, text: u32, accent: u32) -> Variant {
    Variant { surface: rgb(surface), text: rgb(text), accent: rgb(accent) }
}

/// 设置里"跟随系统配色"的值:不用主题,配色读系统。
pub const THEME_SYSTEM: &str = "system";

/// 五套主题。色相错开(青、靛、琥珀、胭脂、苔),深色是各自色相的深底,浅色是同色相的浅底,不是互相反相;
/// 强调色在深色里提亮、在浅色里压深,保证强调色上的字和强调色对表面都够对比度(测试里逐套核对)。
pub const CARD_THEMES: [CardTheme; 5] = [
    CardTheme { id: "dai", name: "黛青", dark: variant(0x1b2628, 0xe4efee, 0x43bfb0), light: variant(0xf0f6f5, 0x1a2b2d, 0x0e7d73) },
    CardTheme { id: "indigo", name: "靛蓝", dark: variant(0x202336, 0xe7e9f7, 0x8794ff), light: variant(0xf1f2fb, 0x1e2243, 0x4150d6) },
    CardTheme { id: "amber", name: "琥珀", dark: variant(0x2a2319, 0xf4ead9, 0xeeaa45), light: variant(0xfaf3e6, 0x3b2c12, 0xa35c00) },
    CardTheme { id: "rouge", name: "胭脂", dark: variant(0x2c1f25, 0xf6e7ec, 0xf27a9a), light: variant(0xfbeff2, 0x3d1c27, 0xc22d5a) },
    CardTheme { id: "moss", name: "苔绿", dark: variant(0x212819, 0xe9f1e2, 0x98d36e), light: variant(0xf2f6ea, 0x232d1c, 0x4b7a1c) },
];

/// 按 id 找主题;`system` 和不认识的都是 None(用系统配色)。
pub fn card_theme(id: &str) -> Option<&'static CardTheme> {
    CARD_THEMES.iter().find(|t| t.id == id)
}

/// 设置里"明暗"的值:`auto` 是 0,`light` 是 1,`dark` 是 2(与 `Appearance.color_scheme` 同一套编号);认不出是 None。
pub fn scheme_index(name: &str) -> Option<i32> {
    match name {
        "auto" => Some(0),
        "light" => Some(1),
        "dark" => Some(2),
        _ => None,
    }
}

fn lin(v: f64) -> f64 {
    let v = v / 255.0;
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

fn lum(c: Rgb) -> f64 {
    0.2126 * lin(c.0) + 0.7152 * lin(c.1) + 0.0722 * lin(c.2)
}

fn contrast(a: Rgb, b: Rgb) -> f64 {
    let (la, lb) = (lum(a), lum(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

fn mix(a: Rgb, b: Rgb, t: f64) -> Rgb {
    (a.0 * (1.0 - t) + b.0 * t, a.1 * (1.0 - t) + b.1 * t, a.2 * (1.0 - t) + b.2 * t)
}

/// 把 fg 朝远离 bg 的方向(深色底朝白、浅色底朝黑)推,直到对比度达到 target。
fn ensure(fg: Rgb, bg: Rgb, target: f64) -> Rgb {
    let pole = if lum(bg) < 0.4 { WHITE } else { BLACK };
    for step in 0..=20 {
        let c = mix(fg, pole, step as f64 / 20.0);
        if contrast(c, bg) >= target {
            return c;
        }
    }
    pole
}

fn hex(c: Rgb) -> String {
    let q = |v: f64| v.round().clamp(0.0, 255.0) as u8;
    format!("#{:02x}{:02x}{:02x}", q(c.0), q(c.1), q(c.2))
}

#[derive(Debug, Clone, PartialEq)]
pub struct Theme {
    pub dark: bool,
    pub surface: String,
    pub text: String,
    pub mute: String,
    pub accent: String,
    pub on_accent: String,
    pub hl: String,
    pub hl_text: String,
    pub cap_bg: String,
    pub cap_text: String,
    pub fresh: String,
    pub pending: String,
    pub family: String,
    /// 候选文字的像素大小(= pt * 4/3)。
    pub font_px: f64,
    /// 动画时长的倍数;0 表示减弱动效(不播动画)。
    pub factor: f64,
}

/// 系统配色里读到的东西。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct System {
    pub colors: Option<(Rgb, Rgb, Rgb)>,
    pub font: Option<(String, f64)>,
    pub factor: Option<f64>,
}

/// 用户在 `Appearance` 里明确设置的项。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Overrides {
    /// 1 浅色,2 深色,其他跟随系统。
    pub scheme: i32,
    pub font_family: Option<String>,
    pub font_pixel_size: Option<u32>,
    pub reduce_motion: Option<bool>,
    pub accent_rgb: Option<u32>,
    /// 设置里选的候选卡片主题;None 是跟随系统配色。
    pub card_theme: Option<&'static CardTheme>,
    /// 设置里选的明暗:1 浅色,2 深色,0 不指定(用 `scheme`,再是系统)。
    pub card_scheme: i32,
}

pub fn compute(system: &System, o: &Overrides) -> Theme {
    // 明暗:设置里选的 > Appearance 的 > 系统。
    let scheme = if o.card_scheme != 0 { o.card_scheme } else { o.scheme };
    let (surface, fg, accent) = match o.card_theme {
        Some(t) => {
            let dark = match scheme {
                1 => false,
                2 => true,
                _ => lum(system.colors.map_or(BREEZE_DARK.0, |c| c.0)) < 0.4,
            };
            let v = if dark { &t.dark } else { &t.light };
            (v.surface, v.text, v.accent)
        }
        None => {
            let (bg, fg, mut accent) = match scheme {
                1 => BREEZE_LIGHT,
                2 => BREEZE_DARK,
                _ => system.colors.unwrap_or(BREEZE_DARK),
            };
            if let Some(rgb) = o.accent_rgb {
                accent = (((rgb >> 16) & 0xff) as f64, ((rgb >> 8) & 0xff) as f64, (rgb & 0xff) as f64);
            }
            let surface = if lum(bg) < 0.4 { mix(bg, WHITE, 0.06) } else { mix(bg, WHITE, 0.72) };
            (surface, fg, accent)
        }
    };
    build(system, o, surface, fg, accent)
}

/// 由表面色、文字色、强调色推出全部角色,对比度保证:文字 ≥ 7,次要文字、待确认文字 ≥ 4.5,新上屏文字 ≥ 3,高亮行文字 ≥ 7。
fn build(system: &System, o: &Overrides, surface: Rgb, fg: Rgb, accent: Rgb) -> Theme {
    let dark = lum(surface) < 0.4;
    // 目标值比标准略高一点:颜色取整成十六进制后对比度会掉零点几,正好踩线的会落到标准之下。
    let text = ensure(fg, surface, 7.1);
    let mute = ensure(mix(text, surface, 0.45), surface, 4.6);
    let on_accent = if contrast(WHITE, accent) >= contrast(BLACK, accent) { WHITE } else { (16.0, 18.0, 20.0) };
    let hl = mix(surface, accent, if dark { 0.24 } else { 0.17 });
    let cap_bg = mix(hl, text, 0.12);
    let (sys_family, sys_pt) = system.font.clone().unwrap_or_else(|| ("Noto Sans CJK SC".to_string(), 15.0));
    let family = o.font_family.clone().unwrap_or(sys_family);
    let font_px = match o.font_pixel_size {
        Some(px) if px > 0 => px as f64,
        _ => sys_pt * 4.0 / 3.0,
    };
    let factor = if o.reduce_motion == Some(true) { 0.0 } else { system.factor.unwrap_or(1.0) };
    Theme {
        dark,
        surface: hex(surface),
        text: hex(text),
        mute: hex(mute),
        accent: hex(accent),
        on_accent: hex(on_accent),
        hl: hex(hl),
        hl_text: hex(ensure(text, hl, 7.1)),
        cap_bg: hex(cap_bg),
        cap_text: hex(ensure(mix(text, cap_bg, 0.3), cap_bg, 4.6)),
        fresh: hex(ensure(accent, surface, 3.1)),
        pending: hex(ensure(accent, surface, 4.6)),
        family,
        font_px,
        factor,
    }
}

/// 设置面板的主题选择要画的样张:每套主题的深浅两个版本,颜色就是运行时用的(同一个 `compute`),所以所见即所得。
/// 第一项是"跟随系统配色"(`system`),只有一个版本,颜色取系统当前的。
pub fn card_theme_swatches(system: &System) -> serde_json::Value {
    let swatch = |t: &Theme| json!({"surface": t.surface, "text": t.text, "mute": t.mute, "accent": t.accent, "onAccent": t.on_accent, "hl": t.hl, "hlText": t.hl_text});
    let pair = |theme: Option<&'static CardTheme>| {
        let at = |scheme| swatch(&compute(system, &Overrides { card_theme: theme, card_scheme: scheme, ..Overrides::default() }));
        (at(2), at(1))
    };
    let mut out = Vec::new();
    for t in &CARD_THEMES {
        let (dark, light) = pair(Some(t));
        out.push(json!({"value": t.id, "label": t.name, "dark": dark, "light": light}));
    }
    let system_now = swatch(&compute(system, &Overrides::default()));
    out.insert(0, json!({"value": THEME_SYSTEM, "label": "跟随系统", "dark": system_now, "light": system_now, "single": true}));
    serde_json::Value::Array(out)
}

impl Theme {
    pub fn to_json(&self) -> String {
        json!({
            "dark": self.dark, "surface": self.surface, "text": self.text, "mute": self.mute, "accent": self.accent,
            "onAccent": self.on_accent, "hl": self.hl, "hlText": self.hl_text, "capBg": self.cap_bg, "capText": self.cap_text,
            "fresh": self.fresh, "pending": self.pending, "family": self.family, "fontPx": self.font_px, "factor": self.factor,
        })
        .to_string()
    }
}

fn parse_rgb(text: &str) -> Option<Rgb> {
    let v: Vec<f64> = text.split(',').take(3).filter_map(|p| p.trim().parse::<f64>().ok()).collect();
    (v.len() == 3).then(|| (v[0], v[1], v[2]))
}

/// 一个 INI 文件里某个分组的某个键。KDE 的键区分大小写。
fn ini_get<'a>(text: &'a str, section: &str, key: &str) -> Option<&'a str> {
    let mut current = "";
    for line in text.lines() {
        let line = line.trim();
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            current = name;
        } else if current == section {
            if let Some((k, v)) = line.split_once('=') {
                if k.trim() == key {
                    return Some(v.trim());
                }
            }
        }
    }
    None
}

/// 从 kdeglobals 读(窗口底色, 文字色, 强调色)和动画速度。
pub fn parse_kdeglobals(text: &str) -> (Option<(Rgb, Rgb, Rgb)>, Option<f64>) {
    let colors = (|| {
        let bg = parse_rgb(ini_get(text, "Colors:Window", "BackgroundNormal")?)?;
        let fg = parse_rgb(ini_get(text, "Colors:Window", "ForegroundNormal")?)?;
        let accent = ini_get(text, "General", "AccentColor")
            .and_then(parse_rgb)
            .or_else(|| ini_get(text, "Colors:Selection", "BackgroundNormal").and_then(parse_rgb))?;
        Some((bg, fg, accent))
    })();
    let factor = ini_get(text, "KDE", "AnimationDurationFactor").and_then(|v| v.parse::<f64>().ok()).filter(|v| v.is_finite()).map(|v| v.clamp(0.0, 4.0));
    (colors, factor)
}

/// fcitx5 classicui.conf 里的 `Font="Noto Sans CJK SC 15"`:字体名和磅数(限制在 12 到 18)。
pub fn parse_classicui_font(text: &str) -> Option<(String, f64)> {
    for line in text.lines() {
        let Some(value) = line.trim().strip_prefix("Font=") else { continue };
        let value = value.trim().trim_matches('"').trim();
        if value.is_empty() {
            continue;
        }
        let words: Vec<&str> = value.split_whitespace().collect();
        if words.len() > 1 {
            if let Ok(pt) = words[words.len() - 1].parse::<f64>() {
                return Some((words[..words.len() - 1].join(" "), pt.clamp(12.0, 18.0)));
            }
        }
        return Some((value.to_string(), 15.0));
    }
    None
}

fn config_home() -> PathBuf {
    match std::env::var_os("XDG_CONFIG_HOME") {
        Some(d) if !d.is_empty() => PathBuf::from(d),
        _ => std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")).unwrap_or_else(|| PathBuf::from(".config")),
    }
}

struct Source {
    path: PathBuf,
    stamp: Option<(SystemTime, u64)>,
}

impl Source {
    fn new(path: PathBuf) -> Source {
        Source { path, stamp: None }
    }

    /// 文件有变化(或第一次)时返回新内容(不存在返回 Some(None)),没变化返回 None。
    fn changed(&mut self) -> Option<Option<String>> {
        let stamp = std::fs::metadata(&self.path).ok().and_then(|m| Some((m.modified().ok()?, m.len())));
        if self.stamp.is_some() && self.stamp == stamp {
            return None;
        }
        self.stamp = stamp;
        Some(std::fs::read_to_string(&self.path).ok())
    }
}

/// 读取系统外观并按文件时间戳缓存:卡片每次出现时调用,文件没变就不重读。
pub struct Loader {
    kde: Source,
    classicui: Source,
    system: System,
    overrides: Overrides,
    last: Option<String>,
    /// 拼说的配置目录(`candidate-theme`、`candidate-scheme` 在这里);没有就不读,用系统配色。
    config: Option<PathBuf>,
}

impl Loader {
    pub fn new() -> Loader {
        let home = config_home();
        Loader {
            kde: Source::new(home.join("kdeglobals")),
            classicui: Source::new(home.join("fcitx5").join("conf").join("classicui.conf")),
            system: System::default(),
            overrides: Overrides::default(),
            last: None,
            config: crate::settings::config_dir(),
        }
    }

    pub fn set_overrides(&mut self, o: Overrides) {
        self.overrides = o;
    }

    /// 现在的外观(JSON)。系统文件按时间戳缓存,没变就不重读;设置里的两个小文件每次都读(几个字节),改了下一次就生效。
    /// 调用方各自拿它和自己上一次的结果比:候选卡片和工具栏共用一个加载器,谁先来都不会把变化"吃掉"。
    pub fn current(&mut self) -> String {
        if let Some(text) = self.kde.changed() {
            let (colors, factor) = text.as_deref().map(parse_kdeglobals).unwrap_or((None, None));
            self.system.colors = colors;
            self.system.factor = factor;
        }
        if let Some(text) = self.classicui.changed() {
            self.system.font = text.as_deref().and_then(parse_classicui_font);
        }
        let mut o = self.overrides.clone();
        o.card_theme = crate::settings::read_word(self.config.as_deref(), crate::settings::CARD_THEME_FILE).and_then(|w| card_theme(&w));
        o.card_scheme = crate::settings::read_word(self.config.as_deref(), crate::settings::CARD_SCHEME_FILE).and_then(|w| scheme_index(&w)).unwrap_or(0);
        compute(&self.system, &o).to_json()
    }

    /// 外观有变化时返回新的 JSON,没变化返回 None。
    pub fn refresh(&mut self) -> Option<String> {
        let json = self.current();
        if self.last.as_deref() == Some(json.as_str()) {
            return None;
        }
        self.last = Some(json.clone());
        Some(json)
    }

    /// 设置面板的主题样张(见 `card_theme_swatches`),颜色按现在的系统配色算。
    pub fn swatches(&mut self) -> serde_json::Value {
        self.current(); // 先把系统配色读进来
        card_theme_swatches(&self.system)
    }
}

/// 进程里的唯一加载器。界面协议的服务线程写覆盖项,Qt 主线程读。
pub static LOADER: Mutex<Option<Loader>> = Mutex::new(None);

pub fn with_loader<T>(f: impl FnOnce(&mut Loader) -> T) -> T {
    let mut guard = LOADER.lock().unwrap();
    f(guard.get_or_insert_with(Loader::new))
}

#[cfg(test)]
mod tests {
    use super::*;

    const KDEGLOBALS: &str = "[General]\nAccentColor=146,110,214\n\n[Colors:Window]\nBackgroundNormal=239,240,241\nForegroundNormal=35,38,39\n\n[Colors:Selection]\nBackgroundNormal=61,174,233\n\n[KDE]\nAnimationDurationFactor=0.5\n";

    #[test]
    fn kdeglobals_gives_window_text_accent_and_animation_factor() {
        let (colors, factor) = parse_kdeglobals(KDEGLOBALS);
        assert_eq!(colors, Some(((239.0, 240.0, 241.0), (35.0, 38.0, 39.0), (146.0, 110.0, 214.0))));
        assert_eq!(factor, Some(0.5));
    }

    #[test]
    fn accent_falls_back_to_the_selection_color() {
        let text = "[Colors:Window]\nBackgroundNormal=1,2,3\nForegroundNormal=4,5,6\n[Colors:Selection]\nBackgroundNormal=7,8,9\n";
        assert_eq!(parse_kdeglobals(text).0.unwrap().2, (7.0, 8.0, 9.0));
        assert_eq!(parse_kdeglobals("[General]\n").0, None, "没有窗口颜色就当读不到");
        assert_eq!(parse_kdeglobals("[KDE]\nAnimationDurationFactor=nope\n").1, None);
        assert_eq!(parse_kdeglobals("[KDE]\nAnimationDurationFactor=99\n").1, Some(4.0), "上限 4");
    }

    #[test]
    fn classicui_font_is_split_and_clamped() {
        assert_eq!(parse_classicui_font("Font=\"Noto Sans CJK SC 15\"\n"), Some(("Noto Sans CJK SC".into(), 15.0)));
        assert_eq!(parse_classicui_font("Vertical=False\nFont=Sans 30\n"), Some(("Sans".into(), 18.0)));
        assert_eq!(parse_classicui_font("Font=\"Sans 8\"\n"), Some(("Sans".into(), 12.0)));
        assert_eq!(parse_classicui_font("Font=\"JustAName\"\n"), Some(("JustAName".into(), 15.0)));
        assert_eq!(parse_classicui_font("Other=1\n"), None);
    }

    #[test]
    fn light_and_dark_follow_the_system_and_keep_text_readable() {
        let light = compute(&System { colors: parse_kdeglobals(KDEGLOBALS).0, ..System::default() }, &Overrides::default());
        assert!(!light.dark);
        let dark = compute(&System::default(), &Overrides::default());
        assert!(dark.dark, "读不到系统配色时用 Breeze 深色");
        for t in [&light, &dark] {
            let surface = parse_hex(&t.surface);
            assert!(contrast(parse_hex(&t.text), surface) >= 7.0, "文字对比度 {}", t.text);
            assert!(contrast(parse_hex(&t.mute), surface) >= 4.4, "次要文字对比度 {}", t.mute);
            assert!(contrast(parse_hex(&t.pending), surface) >= 4.4, "待确认文字对比度 {}", t.pending);
            assert!(contrast(parse_hex(&t.hl_text), parse_hex(&t.hl)) >= 7.0, "高亮行文字对比度");
        }
        assert_eq!(light.accent, "#926ed6", "强调色跟随系统");
    }

    #[test]
    fn user_settings_override_the_system() {
        let system = System { colors: parse_kdeglobals(KDEGLOBALS).0, font: Some(("Sans".into(), 15.0)), factor: Some(1.0) };
        let t = compute(&system, &Overrides { scheme: 2, font_family: Some("Serif".into()), font_pixel_size: Some(24), accent_rgb: Some(0xff8800), reduce_motion: Some(true), ..Overrides::default() });
        assert!(t.dark, "用户指定深色,不管系统");
        assert_eq!((t.family.as_str(), t.font_px, t.accent.as_str(), t.factor), ("Serif", 24.0, "#ff8800", 0.0));
        let t = compute(&system, &Overrides::default());
        assert_eq!((t.family.as_str(), t.font_px, t.factor), ("Sans", 20.0, 1.0), "磅数换算成像素");
    }

    #[test]
    fn json_has_every_key_the_qml_reads() {
        let v: serde_json::Value = serde_json::from_str(&compute(&System::default(), &Overrides::default()).to_json()).unwrap();
        for key in ["dark", "surface", "text", "mute", "accent", "onAccent", "hl", "hlText", "capBg", "capText", "fresh", "pending", "family", "fontPx", "factor"] {
            assert!(v.get(key).is_some(), "缺 {key}");
        }
    }

    #[test]
    fn loader_reports_only_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("kdeglobals");
        std::fs::write(&path, KDEGLOBALS).unwrap();
        let mut loader = Loader { kde: Source::new(path.clone()), classicui: Source::new(dir.path().join("none")), system: System::default(), overrides: Overrides::default(), last: None, config: None };
        let first = loader.refresh().expect("第一次总有结果");
        assert!(loader.refresh().is_none(), "文件没变就不重发");
        std::fs::write(&path, KDEGLOBALS.replace("146,110,214", "10,200,30")).unwrap();
        let second = loader.refresh().expect("文件变了");
        assert_ne!(first, second);
        loader.set_overrides(Overrides { scheme: 1, ..Overrides::default() });
        assert!(loader.refresh().is_some(), "覆盖项变了");
    }

    #[test]
    fn five_paired_themes_keep_every_role_readable_in_both_variants() {
        assert_eq!(CARD_THEMES.len(), 5);
        let ids: Vec<&str> = CARD_THEMES.iter().map(|t| t.id).collect();
        assert_eq!(ids.iter().collect::<std::collections::HashSet<_>>().len(), 5, "id 不重复");
        for t in &CARD_THEMES {
            for (scheme, dark) in [(2, true), (1, false)] {
                let c = compute(&System::default(), &Overrides { card_theme: Some(t), card_scheme: scheme, ..Overrides::default() });
                assert_eq!(c.dark, dark, "{} 的明暗版本对得上", t.id);
                let (surface, accent, hl) = (parse_hex(&c.surface), parse_hex(&c.accent), parse_hex(&c.hl));
                let what = format!("{} {}", t.id, if dark { "深色" } else { "浅色" });
                assert!(contrast(parse_hex(&c.text), surface) >= 7.0, "{what} 文字");
                assert!(contrast(parse_hex(&c.mute), surface) >= 4.5, "{what} 次要文字");
                assert!(contrast(parse_hex(&c.pending), surface) >= 4.5, "{what} 待确认文字");
                assert!(contrast(parse_hex(&c.fresh), surface) >= 3.0, "{what} 新上屏文字");
                assert!(contrast(parse_hex(&c.hl_text), hl) >= 7.0, "{what} 高亮行文字");
                assert!(contrast(parse_hex(&c.on_accent), accent) >= 4.5, "{what} 强调色上的字(序号徽标)");
                assert!(contrast(accent, surface) >= 4.5, "{what} 强调色对表面(高亮条、预编辑)");
                assert!(contrast(parse_hex(&c.cap_text), parse_hex(&c.cap_bg)) >= 4.5, "{what} 空格标签");
            }
        }
    }

    #[test]
    fn a_theme_pair_differs_only_by_variant_and_themes_differ_from_each_other() {
        let at = |t, scheme| compute(&System::default(), &Overrides { card_theme: Some(t), card_scheme: scheme, ..Overrides::default() });
        for t in &CARD_THEMES {
            assert_ne!(at(t, 2).surface, at(t, 1).surface, "{} 深浅两版不同", t.id);
        }
        for scheme in [1, 2] {
            let accents: std::collections::HashSet<String> = CARD_THEMES.iter().map(|t| at(t, scheme).accent).collect();
            let surfaces: std::collections::HashSet<String> = CARD_THEMES.iter().map(|t| at(t, scheme).surface).collect();
            assert_eq!((accents.len(), surfaces.len()), (5, 5), "五套主题的强调色和表面色互不相同");
        }
    }

    #[test]
    fn theme_scheme_precedence_is_settings_then_appearance_then_system() {
        let t = card_theme("indigo");
        let light_system = System { colors: parse_kdeglobals(KDEGLOBALS).0, ..System::default() };
        let run = |system: &System, scheme, card_scheme| compute(system, &Overrides { scheme, card_scheme, card_theme: t, ..Overrides::default() }).dark;
        assert!(!run(&light_system, 0, 0), "什么都没选:跟随系统(浅色)");
        assert!(run(&System::default(), 0, 0), "读不到系统配色:深色");
        assert!(run(&light_system, 2, 0), "Appearance 指定深色");
        assert!(!run(&light_system, 2, 1), "设置里选浅色盖过 Appearance");
        assert!(run(&light_system, 1, 2), "设置里选深色盖过 Appearance");
    }

    #[test]
    fn a_chosen_theme_owns_the_accent_but_system_theme_still_follows_appearance() {
        let o = Overrides { accent_rgb: Some(0xff8800), card_theme: card_theme("moss"), card_scheme: 2, ..Overrides::default() };
        assert_eq!(compute(&System::default(), &o).accent, hex(CARD_THEMES[4].dark.accent), "选了主题,Appearance 的强调色不再覆盖");
        let o = Overrides { accent_rgb: Some(0xff8800), ..Overrides::default() };
        assert_eq!(compute(&System::default(), &o).accent, "#ff8800", "跟随系统时 Appearance 的强调色照旧生效");
        let forced = Overrides { card_scheme: 1, ..Overrides::default() };
        assert!(!compute(&System::default(), &forced).dark, "跟随系统配色时也能单独选浅色");
    }

    #[test]
    fn theme_and_scheme_names_are_parsed_strictly() {
        assert!(card_theme("system").is_none() && card_theme("nope").is_none() && card_theme("").is_none());
        assert_eq!(card_theme("rouge").map(|t| t.name), Some("胭脂"));
        assert_eq!((scheme_index("auto"), scheme_index("light"), scheme_index("dark"), scheme_index("Dark")), (Some(0), Some(1), Some(2), None));
    }

    #[test]
    fn loader_reads_theme_and_scheme_from_the_settings_folder_and_both_consumers_see_a_change() {
        let dir = tempfile::tempdir().unwrap();
        let mut loader = Loader { kde: Source::new(dir.path().join("none")), classicui: Source::new(dir.path().join("none")), system: System::default(), overrides: Overrides::default(), last: None, config: Some(dir.path().to_path_buf()) };
        let base = loader.current();
        std::fs::write(dir.path().join("candidate-theme"), "amber\n").unwrap();
        std::fs::write(dir.path().join("candidate-scheme"), "light\n").unwrap();
        let after = loader.current();
        assert_ne!(base, after);
        let v: serde_json::Value = serde_json::from_str(&after).unwrap();
        assert_eq!((v["dark"].as_bool(), v["accent"].as_str()), (Some(false), Some(hex(CARD_THEMES[2].light.accent).as_str())));
        assert_eq!(loader.current(), after, "current 不吃掉变化:卡片和工具栏各自比较自己的上一次");
        std::fs::write(dir.path().join("candidate-theme"), "garbage\n").unwrap();
        assert_eq!(serde_json::from_str::<serde_json::Value>(&loader.current()).unwrap()["dark"], false, "认不出的主题按跟随系统,明暗仍按设置");
    }

    #[test]
    fn swatches_cover_system_plus_five_pairs_with_the_runtime_colors() {
        let v = card_theme_swatches(&System::default());
        let list = v.as_array().unwrap();
        assert_eq!(list.len(), 6);
        assert_eq!((list[0]["value"].as_str(), list[0]["single"].as_bool()), (Some("system"), Some(true)));
        for (item, t) in list[1..].iter().zip(&CARD_THEMES) {
            assert_eq!(item["value"], t.id);
            assert_eq!(item["dark"]["accent"], hex(t.dark.accent));
            assert_eq!(item["light"]["accent"], hex(t.light.accent));
            for key in ["surface", "text", "mute", "accent", "onAccent", "hl", "hlText"] {
                assert!(item["dark"].get(key).is_some() && item["light"].get(key).is_some(), "缺 {key}");
            }
        }
    }

    fn parse_hex(s: &str) -> Rgb {
        let v = |i: usize| u8::from_str_radix(&s[i..i + 2], 16).unwrap() as f64;
        (v(1), v(3), v(5))
    }
}
