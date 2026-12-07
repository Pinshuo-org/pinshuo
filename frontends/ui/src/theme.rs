//! 外观:配色、字体、动画速度,跟随这台机器。纯逻辑,不依赖 Qt,可以单独测试。
//!
//! 取自台阶输入法的候选卡片(`taijie-candidates` 的 `palette()`):
//! - 配色来自 KDE 的配色方案(`~/.config/kdeglobals`:窗口底色、文字色、强调色),浅色深色都能用,强调色跟着系统;
//!   文字和底色的对比度由 `ensure` 推到目标值之上。读不到时用 Breeze 的浅色或深色。
//! - 字体和字号来自 fcitx5 的 `classicui.conf`,这样卡片和输入法其他部分一致。
//! - 动画速度跟 KDE 的 `AnimationDurationFactor`(系统设置里的动画速度);0 表示减弱动效。
//! `Appearance`(界面协议)里用户明确设置过的项覆盖系统值:配色方案、字体、字号、减弱动效、强调色。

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
}

pub fn compute(system: &System, o: &Overrides) -> Theme {
    let (bg, fg, mut accent) = match o.scheme {
        1 => BREEZE_LIGHT,
        2 => BREEZE_DARK,
        _ => system.colors.unwrap_or(BREEZE_DARK),
    };
    if let Some(rgb) = o.accent_rgb {
        accent = (((rgb >> 16) & 0xff) as f64, ((rgb >> 8) & 0xff) as f64, (rgb & 0xff) as f64);
    }
    let dark = lum(bg) < 0.4;
    let surface = if dark { mix(bg, WHITE, 0.06) } else { mix(bg, WHITE, 0.72) };
    let text = ensure(fg, surface, 7.0);
    let mute = ensure(mix(text, surface, 0.45), surface, 4.5);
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
        hl_text: hex(ensure(text, hl, 7.0)),
        cap_bg: hex(cap_bg),
        cap_text: hex(ensure(mix(text, cap_bg, 0.3), cap_bg, 4.5)),
        fresh: hex(ensure(accent, surface, 3.0)),
        pending: hex(ensure(accent, surface, 4.5)),
        family,
        font_px,
        factor,
    }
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
        }
    }

    pub fn set_overrides(&mut self, o: Overrides) {
        self.overrides = o;
    }

    /// 外观有变化时返回新的 JSON,没变化返回 None。
    pub fn refresh(&mut self) -> Option<String> {
        if let Some(text) = self.kde.changed() {
            let (colors, factor) = text.as_deref().map(parse_kdeglobals).unwrap_or((None, None));
            self.system.colors = colors;
            self.system.factor = factor;
        }
        if let Some(text) = self.classicui.changed() {
            self.system.font = text.as_deref().and_then(parse_classicui_font);
        }
        let json = compute(&self.system, &self.overrides).to_json();
        if self.last.as_deref() == Some(json.as_str()) {
            return None;
        }
        self.last = Some(json.clone());
        Some(json)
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
        let t = compute(&system, &Overrides { scheme: 2, font_family: Some("Serif".into()), font_pixel_size: Some(24), accent_rgb: Some(0xff8800), reduce_motion: Some(true) });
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
        let mut loader = Loader { kde: Source::new(path.clone()), classicui: Source::new(dir.path().join("none")), system: System::default(), overrides: Overrides::default(), last: None };
        let first = loader.refresh().expect("第一次总有结果");
        assert!(loader.refresh().is_none(), "文件没变就不重发");
        std::fs::write(&path, KDEGLOBALS.replace("146,110,214", "10,200,30")).unwrap();
        let second = loader.refresh().expect("文件变了");
        assert_ne!(first, second);
        loader.set_overrides(Overrides { scheme: 1, ..Overrides::default() });
        assert!(loader.refresh().is_some(), "覆盖项变了");
    }

    fn parse_hex(s: &str) -> Rgb {
        let v = |i: usize| u8::from_str_radix(&s[i..i + 2], 16).unwrap() as f64;
        (v(1), v(3), v(5))
    }
}
