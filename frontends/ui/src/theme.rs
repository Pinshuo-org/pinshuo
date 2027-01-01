//! Appearance: colors, fonts and animation speed, following this machine. Pure logic, does not depend on Qt, and can be tested on its own.
//!
//! Taken from Taijie IME's candidate card (`palette()` in `taijie-candidates`):
//! - Colors come from the KDE color scheme (`~/.config/kdeglobals`: window background, text color, accent color), usable in light and dark, and the accent follows the system;
//!   the contrast between text and background is pushed above the target by `ensure`. When nothing can be read, Breeze light or dark is used.
//! - Font and size come from fcitx5's `classicui.conf`, so the card matches the rest of the input method.
//! - Animation speed follows KDE's `AnimationDurationFactor` (the animation speed in System Settings); 0 means reduced motion.
//! Items the user explicitly set in `Appearance` (interface protocol) override the system values: color scheme, font, size, reduced motion, accent color.
//!
//! Candidate card theme: `candidate-theme` (`system`, a built-in theme or a custom one) and `candidate-scheme` (`auto`, `light`, `dark`), chosen in the settings panel.
//! Themes are data, not code (decision 0073): the five built-in ones and the custom `<id>.json` files of `<config dir>/themes/` come from `pinshuo_config::themes`;
//! the loader rescans that folder each time a card appears (one directory listing when nothing changed), so a new or edited theme file is used at the next keypress without a restart.
//! Themes come in pairs: each has a dark and a light version, so changing light/dark does not change the theme, and changing the theme does not change light/dark. When a specific theme is chosen, its colors (including the accent) are set by the theme,
//! and the system colors and `Appearance`'s accent are no longer read. `system` (default) keeps the old behavior: colors follow the system. Priority for light/dark: setting > `Appearance` > system.
//! A theme file gives only surface, text and accent per variant; every other role is derived here with the same contrast rules, so a custom theme keeps text readable too.

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::SystemTime;

use pinshuo_config::themes::{self, Catalog};
use serde_json::json;

/// One theme (a dark and a light variant), as `pinshuo_config::themes` reads it from a built-in or custom file.
pub use pinshuo_config::themes::Theme as CardTheme;

type Rgb = (f64, f64, f64);

const WHITE: Rgb = (255.0, 255.0, 255.0);
const BLACK: Rgb = (0.0, 0.0, 0.0);
/// Breeze's two palettes (window background, text, accent), used when the system colors cannot be read or the user chose light or dark.
const BREEZE_DARK: (Rgb, Rgb, Rgb) = ((32.0, 35.0, 38.0), (252.0, 252.0, 252.0), (61.0, 174.0, 233.0));
const BREEZE_LIGHT: (Rgb, Rgb, Rgb) = ((239.0, 240.0, 241.0), (35.0, 38.0, 39.0), (61.0, 174.0, 233.0));

const fn rgb(v: u32) -> Rgb {
    (((v >> 16) & 0xff) as f64, ((v >> 8) & 0xff) as f64, (v & 0xff) as f64)
}

/// The setting value "follow system colors": no theme; colors are read from the system.
pub const THEME_SYSTEM: &str = themes::SYSTEM;

/// The built-in themes (`crates/pinshuo-config/themes/`). Hues are spread apart (teal, indigo, amber, rouge, moss); the dark version is a deep background of its own hue, and the light version a light background of the same hue, not inverses of each other;
/// accents are brightened in dark and deepened in light, so text on the accent, and the accent against the surface, both have enough contrast (checked per theme in the tests).
pub fn builtin_themes() -> Vec<CardTheme> {
    themes::builtin()
}

/// Finds a built-in theme by id; `system` and unrecognized ids give None. Custom themes are looked up in a `Catalog`.
#[cfg(test)]
pub fn builtin_theme(id: &str) -> Option<CardTheme> {
    themes::builtin().into_iter().find(|t| t.id == id)
}

/// The light/dark setting values: `auto` is 0, `light` is 1, `dark` is 2 (same numbering as `Appearance.color_scheme`); unrecognized gives None.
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

/// Pushes fg away from bg (toward white on dark backgrounds, toward black on light ones) until the contrast reaches the target.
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
    /// Pixel size of the candidate text (= pt * 4/3).
    pub font_px: f64,
    /// Multiplier for animation durations; 0 means reduced motion (no animation plays).
    pub factor: f64,
}

/// What was read from the system colors.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct System {
    pub colors: Option<(Rgb, Rgb, Rgb)>,
    pub font: Option<(String, f64)>,
    pub factor: Option<f64>,
}

/// Items the user explicitly set in `Appearance`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Overrides {
    /// 1 light, 2 dark, anything else follows the system.
    pub scheme: i32,
    pub font_family: Option<String>,
    pub font_pixel_size: Option<u32>,
    pub reduce_motion: Option<bool>,
    pub accent_rgb: Option<u32>,
    /// The candidate card theme chosen in settings; None means follow the system colors.
    pub card_theme: Option<CardTheme>,
    /// The light/dark chosen in settings: 1 light, 2 dark, 0 unspecified (use `scheme`, then the system).
    pub card_scheme: i32,
}

pub fn compute(system: &System, o: &Overrides) -> Theme {
    // Light/dark: setting > Appearance > system.
    let scheme = if o.card_scheme != 0 { o.card_scheme } else { o.scheme };
    let (surface, fg, accent) = match &o.card_theme {
        Some(t) => {
            let dark = match scheme {
                1 => false,
                2 => true,
                _ => lum(system.colors.map_or(BREEZE_DARK.0, |c| c.0)) < 0.4,
            };
            let v = if dark { &t.dark } else { &t.light };
            (rgb(v.surface), rgb(v.text), rgb(v.accent))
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

/// Derives all roles from the surface, text and accent colors. Contrast is guaranteed: text ≥ 7, secondary and pending text ≥ 4.5, freshly committed text ≥ 3, highlighted row text ≥ 7.
fn build(system: &System, o: &Overrides, surface: Rgb, fg: Rgb, accent: Rgb) -> Theme {
    let dark = lum(surface) < 0.4;
    // The target is slightly above the standard: rounding colors to hex loses a fraction of a point of contrast, so a color sitting exactly on the line would fall below the standard.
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

/// Swatches the settings panel's theme picker draws: both dark and light versions of each theme. The colors are the ones used at runtime (same `compute`), so what you see is what you get.
/// The first item is "follow system colors" (`system`), with one version only; its colors are the system's current ones. Then the given themes in order; custom ones carry `"custom": true`.
pub fn card_theme_swatches(system: &System, list: &[CardTheme]) -> serde_json::Value {
    let swatch = |t: &Theme| json!({"surface": t.surface, "text": t.text, "mute": t.mute, "accent": t.accent, "onAccent": t.on_accent, "hl": t.hl, "hlText": t.hl_text});
    let pair = |theme: &CardTheme| {
        let at = |scheme| swatch(&compute(system, &Overrides { card_theme: Some(theme.clone()), card_scheme: scheme, ..Overrides::default() }));
        (at(2), at(1))
    };
    let mut out = Vec::new();
    for t in list {
        let (dark, light) = pair(t);
        out.push(json!({"value": t.id, "label": t.name, "dark": dark, "light": light, "custom": !t.is_builtin()}));
    }
    let system_now = swatch(&compute(system, &Overrides::default()));
    out.insert(0, json!({"value": THEME_SYSTEM, "label": "跟随系统", "dark": system_now, "light": system_now, "single": true}));
    serde_json::Value::Array(out)
}

fn rgb_of_hex(s: &str) -> Rgb {
    let v = |i: usize| s.get(i..i + 2).and_then(|h| u8::from_str_radix(h, 16).ok()).unwrap_or(0) as f64;
    (v(1), v(3), v(5))
}

/// The settings panel's colors, derived from a computed theme so the panel follows the same theme and light/dark choice as the candidate card and the toolbar.
/// The card's surface is the panel's page; the other neutral layers are the surface nudged toward the text color, so they work in light and dark alike.
/// `ink` is also the fill of a selected chip or an "on" switch, so `onInk` (text on that fill) and `inkMute` (quiet text on it) are given too.
/// Contrast: `ink` ≥ 7 on every layer it sits on, `mute` ≥ 4.5 on the darkest/lightest layer (`well`), `inkMute` ≥ 4.5 on `ink`, `faint` (borders and the knob of an off switch) ≥ 3 on `card`.
pub fn panel_palette(t: &Theme) -> serde_json::Value {
    let surface = rgb_of_hex(&t.surface);
    let text = rgb_of_hex(&t.text);
    let dark = t.dark;
    let side = mix(surface, text, 0.05);
    let well = mix(surface, text, 0.09);
    let card = if dark { mix(surface, WHITE, 0.07) } else { mix(surface, WHITE, 0.65) };
    let ink = ensure(text, well, 7.1);
    let mute = ensure(mix(ink, surface, 0.45), well, 4.6);
    let on_ink = ensure(surface, ink, 7.1);
    let ink_mute = ensure(mix(surface, ink, 0.2), ink, 4.6);
    let faint = ensure(mix(surface, ink, 0.55), card, 3.1);
    let good = ensure((110.0, 224.0, 160.0), card, 3.1);
    let hover = mix(surface, ink, 0.11);
    // The error color has to read on the hover layer too, which sits further from the surface than the well does.
    let bad = ensure(ensure((179.0, 56.0, 44.0), well, 4.6), hover, 4.6);
    json!({
        "dark": dark,
        "paper": hex(surface), "side": hex(side), "well": hex(well), "card": hex(card),
        "line": hex(mix(surface, ink, 0.16)), "hover": hex(hover),
        "ink": hex(ink), "mute": hex(mute), "onInk": hex(on_ink), "inkMute": hex(ink_mute), "faint": hex(faint),
        "good": hex(good), "bad": hex(bad), "live": "#ff6a55",
        "accent": t.accent, "onAccent": t.on_accent,
    })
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

/// A key in a group of an INI file. KDE keys are case-sensitive.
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

/// Reads (window background, text color, accent color) and the animation speed from kdeglobals.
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

/// fcitx5 classicui.conf: `Font="Noto Sans CJK SC 15"` gives the font name and point size (point size clamped to 12 to 18).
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

/// macOS has no kdeglobals: light or dark comes from the global preference `AppleInterfaceStyle`, which is set (to "Dark") only in dark mode.
/// Asked through CoreFoundation, which is cheap enough to do each time a card appears and sees a switch made while the helper runs.
#[cfg(target_os = "macos")]
fn macos_is_dark() -> bool {
    use std::ffi::{c_char, c_void};
    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFPreferencesCurrentApplication: *const c_void;
        fn CFStringCreateWithCString(alloc: *const c_void, text: *const c_char, encoding: u32) -> *const c_void;
        fn CFPreferencesAppSynchronize(application: *const c_void) -> u8;
        fn CFPreferencesCopyAppValue(key: *const c_void, application: *const c_void) -> *const c_void;
        fn CFRelease(object: *const c_void);
    }
    const UTF8: u32 = 0x0800_0100;
    // SAFETY: the key is a NUL-terminated literal, the application id is the system's constant, and both objects we own (Create, Copy) are released.
    unsafe {
        let key = CFStringCreateWithCString(std::ptr::null(), c"AppleInterfaceStyle".as_ptr(), UTF8);
        if key.is_null() {
            return true;
        }
        CFPreferencesAppSynchronize(kCFPreferencesCurrentApplication);
        let value = CFPreferencesCopyAppValue(key, kCFPreferencesCurrentApplication);
        CFRelease(key);
        if !value.is_null() {
            CFRelease(value);
        }
        !value.is_null()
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

    /// Returns new content when the file has changed (or on the first read; a missing file gives Some(None)), and None if unchanged.
    fn changed(&mut self) -> Option<Option<String>> {
        let stamp = std::fs::metadata(&self.path).ok().and_then(|m| Some((m.modified().ok()?, m.len())));
        if self.stamp.is_some() && self.stamp == stamp {
            return None;
        }
        self.stamp = stamp;
        Some(std::fs::read_to_string(&self.path).ok())
    }
}

/// Reads the system appearance and caches it by file timestamp: called each time a card appears; unchanged files are not reread.
pub struct Loader {
    kde: Source,
    classicui: Source,
    system: System,
    overrides: Overrides,
    last: Option<String>,
    /// Pinshuo's config dir (`candidate-theme` and `candidate-scheme` are here); if absent, nothing is read and system colors are used.
    config: Option<PathBuf>,
    /// Built-in themes plus the files in `<config>/themes/`, rescanned in `current`.
    themes: Catalog,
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
            themes: Catalog::new(crate::settings::config_dir().as_deref()),
            config: crate::settings::config_dir(),
        }
    }

    pub fn set_overrides(&mut self, o: Overrides) {
        self.overrides = o;
    }

    /// Current appearance (JSON). System files are cached by timestamp and not reread if unchanged; the two small settings files are read each time (a few bytes), so a change takes effect next time.
    /// Each caller compares it with its own previous result: the candidate card and the toolbar share one loader, so whichever asks first never swallows a change.
    pub fn current(&mut self) -> String {
        if let Some(text) = self.kde.changed() {
            let (colors, factor) = text.as_deref().map(parse_kdeglobals).unwrap_or((None, None));
            self.system.colors = colors;
            self.system.factor = factor;
        }
        // A missing kdeglobals counts as changed every time, so this is asked again on each call.
        #[cfg(target_os = "macos")]
        if self.system.colors.is_none() {
            self.system.colors = Some(if macos_is_dark() { BREEZE_DARK } else { BREEZE_LIGHT });
        }
        if let Some(text) = self.classicui.changed() {
            self.system.font = text.as_deref().and_then(parse_classicui_font);
        }
        self.themes.refresh();
        let mut o = self.overrides.clone();
        o.card_theme = crate::settings::read_word(self.config.as_deref(), crate::settings::CARD_THEME_FILE).and_then(|w| self.themes.get(&w).cloned());
        o.card_scheme = crate::settings::read_word(self.config.as_deref(), crate::settings::CARD_SCHEME_FILE).and_then(|w| scheme_index(&w)).unwrap_or(0);
        compute(&self.system, &o).to_json()
    }

    /// Returns new JSON when the appearance has changed; None when unchanged.
    pub fn refresh(&mut self) -> Option<String> {
        let json = self.current();
        if self.last.as_deref() == Some(json.as_str()) {
            return None;
        }
        self.last = Some(json.clone());
        Some(json)
    }

    /// The settings panel's own colors (JSON, see `panel_palette`) for the given theme (None: follow the system) and light/dark word (`auto`, `light`, `dark`).
    /// The panel passes what its own settings and its own theme catalog say instead of the loader reading the files, because snapshot mode keeps its settings in a different folder than the process's; the system colors and Appearance are the loader's.
    pub fn panel_palette(&mut self, theme: Option<&CardTheme>, scheme_word: &str) -> String {
        self.current(); // read the system colors in first
        let o = Overrides { card_theme: theme.cloned(), card_scheme: scheme_index(scheme_word).unwrap_or(0), ..self.overrides.clone() };
        panel_palette(&compute(&self.system, &o)).to_string()
    }

    /// Theme swatches for the settings panel (see `card_theme_swatches`) for the given themes; colors are computed from the current system colors.
    pub fn swatches(&mut self, list: &[CardTheme]) -> serde_json::Value {
        self.current(); // read the system colors in first
        card_theme_swatches(&self.system, list)
    }
}

/// The one loader in the process. The interface protocol's service thread writes overrides; the Qt main thread reads them.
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
        assert_eq!(parse_kdeglobals("[General]\n").0, None, "no window color counts as unreadable");
        assert_eq!(parse_kdeglobals("[KDE]\nAnimationDurationFactor=nope\n").1, None);
        assert_eq!(parse_kdeglobals("[KDE]\nAnimationDurationFactor=99\n").1, Some(4.0), "capped at 4");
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
        assert!(dark.dark, "use Breeze dark when system colors cannot be read");
        for t in [&light, &dark] {
            let surface = parse_hex(&t.surface);
            assert!(contrast(parse_hex(&t.text), surface) >= 7.0, "text contrast {}", t.text);
            assert!(contrast(parse_hex(&t.mute), surface) >= 4.4, "secondary text contrast {}", t.mute);
            assert!(contrast(parse_hex(&t.pending), surface) >= 4.4, "pending text contrast {}", t.pending);
            assert!(contrast(parse_hex(&t.hl_text), parse_hex(&t.hl)) >= 7.0, "highlighted row text contrast");
        }
        assert_eq!(light.accent, "#926ed6", "accent follows the system");
    }

    #[test]
    fn user_settings_override_the_system() {
        let system = System { colors: parse_kdeglobals(KDEGLOBALS).0, font: Some(("Sans".into(), 15.0)), factor: Some(1.0) };
        let t = compute(&system, &Overrides { scheme: 2, font_family: Some("Serif".into()), font_pixel_size: Some(24), accent_rgb: Some(0xff8800), reduce_motion: Some(true), ..Overrides::default() });
        assert!(t.dark, "the user chose dark, regardless of the system");
        assert_eq!((t.family.as_str(), t.font_px, t.accent.as_str(), t.factor), ("Serif", 24.0, "#ff8800", 0.0));
        let t = compute(&system, &Overrides::default());
        assert_eq!((t.family.as_str(), t.font_px, t.factor), ("Sans", 20.0, 1.0), "point size converted to pixels");
    }

    #[test]
    fn json_has_every_key_the_qml_reads() {
        let v: serde_json::Value = serde_json::from_str(&compute(&System::default(), &Overrides::default()).to_json()).unwrap();
        for key in ["dark", "surface", "text", "mute", "accent", "onAccent", "hl", "hlText", "capBg", "capText", "fresh", "pending", "family", "fontPx", "factor"] {
            assert!(v.get(key).is_some(), "missing {key}");
        }
    }

    #[test]
    fn loader_reports_only_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("kdeglobals");
        std::fs::write(&path, KDEGLOBALS).unwrap();
        let mut loader = Loader { kde: Source::new(path.clone()), classicui: Source::new(dir.path().join("none")), system: System::default(), overrides: Overrides::default(), last: None, config: None, themes: Catalog::new(None) };
        let first = loader.refresh().expect("the first read always has a result");
        assert!(loader.refresh().is_none(), "an unchanged file is not resent");
        std::fs::write(&path, KDEGLOBALS.replace("146,110,214", "10,200,30")).unwrap();
        let second = loader.refresh().expect("file changed");
        assert_ne!(first, second);
        loader.set_overrides(Overrides { scheme: 1, ..Overrides::default() });
        assert!(loader.refresh().is_some(), "override changed");
    }

    fn hexv(v: u32) -> String {
        hex(rgb(v))
    }

    #[test]
    fn five_paired_themes_keep_every_role_readable_in_both_variants() {
        let list = builtin_themes();
        assert_eq!(list.len(), 5);
        let ids: Vec<&str> = list.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids.iter().collect::<std::collections::HashSet<_>>().len(), 5, "ids are not duplicated");
        for t in &list {
            for (scheme, dark) in [(2, true), (1, false)] {
                let c = compute(&System::default(), &Overrides { card_theme: Some(t.clone()), card_scheme: scheme, ..Overrides::default() });
                assert_eq!(c.dark, dark, "{}'s light and dark versions match", t.id);
                let (surface, accent, hl) = (parse_hex(&c.surface), parse_hex(&c.accent), parse_hex(&c.hl));
                let what = format!("{} {}", t.id, if dark { "dark" } else { "light" });
                assert!(contrast(parse_hex(&c.text), surface) >= 7.0, "{what} text");
                assert!(contrast(parse_hex(&c.mute), surface) >= 4.5, "{what} secondary text");
                assert!(contrast(parse_hex(&c.pending), surface) >= 4.5, "{what} pending text");
                assert!(contrast(parse_hex(&c.fresh), surface) >= 3.0, "{what} fresh text");
                assert!(contrast(parse_hex(&c.hl_text), hl) >= 7.0, "{what} highlighted row text");
                assert!(contrast(parse_hex(&c.on_accent), accent) >= 4.5, "{what} text on accent (index badge)");
                assert!(contrast(accent, surface) >= 4.5, "{what} accent against surface (highlight bar, preedit)");
                assert!(contrast(parse_hex(&c.cap_text), parse_hex(&c.cap_bg)) >= 4.5, "{what} space label");
            }
        }
    }

    #[test]
    fn a_theme_pair_differs_only_by_variant_and_themes_differ_from_each_other() {
        let list = builtin_themes();
        let at = |t: &CardTheme, scheme| compute(&System::default(), &Overrides { card_theme: Some(t.clone()), card_scheme: scheme, ..Overrides::default() });
        for t in &list {
            assert_ne!(at(t, 2).surface, at(t, 1).surface, "{}'s dark and light versions differ", t.id);
        }
        for scheme in [1, 2] {
            let accents: std::collections::HashSet<String> = list.iter().map(|t| at(t, scheme).accent).collect();
            let surfaces: std::collections::HashSet<String> = list.iter().map(|t| at(t, scheme).surface).collect();
            assert_eq!((accents.len(), surfaces.len()), (5, 5), "the five themes have distinct accent and surface colors");
        }
    }

    #[test]
    fn theme_scheme_precedence_is_settings_then_appearance_then_system() {
        let t = builtin_theme("indigo");
        let light_system = System { colors: parse_kdeglobals(KDEGLOBALS).0, ..System::default() };
        let run = |system: &System, scheme, card_scheme| compute(system, &Overrides { scheme, card_scheme, card_theme: t.clone(), ..Overrides::default() }).dark;
        assert!(!run(&light_system, 0, 0), "nothing selected: follow the system (light)");
        assert!(run(&System::default(), 0, 0), "system colors unreadable: dark");
        assert!(run(&light_system, 2, 0), "Appearance sets dark");
        assert!(!run(&light_system, 2, 1), "light chosen in settings overrides Appearance");
        assert!(run(&light_system, 1, 2), "dark chosen in settings overrides Appearance");
    }

    #[test]
    fn a_chosen_theme_owns_the_accent_but_system_theme_still_follows_appearance() {
        let o = Overrides { accent_rgb: Some(0xff8800), card_theme: builtin_theme("moss"), card_scheme: 2, ..Overrides::default() };
        assert_eq!(compute(&System::default(), &o).accent, hexv(builtin_themes()[4].dark.accent), "a theme is chosen; Appearance's accent no longer overrides");
        let o = Overrides { accent_rgb: Some(0xff8800), ..Overrides::default() };
        assert_eq!(compute(&System::default(), &o).accent, "#ff8800", "when following the system, Appearance's accent still applies");
        let forced = Overrides { card_scheme: 1, ..Overrides::default() };
        assert!(!compute(&System::default(), &forced).dark, "light can be chosen on its own even when following system colors");
    }

    #[test]
    fn theme_and_scheme_names_are_parsed_strictly() {
        assert!(builtin_theme("system").is_none() && builtin_theme("nope").is_none() && builtin_theme("").is_none());
        assert_eq!(builtin_theme("rouge").map(|t| t.name), Some("胭脂".to_string()));
        assert_eq!((scheme_index("auto"), scheme_index("light"), scheme_index("dark"), scheme_index("Dark")), (Some(0), Some(1), Some(2), None));
    }

    #[test]
    fn loader_reads_theme_and_scheme_from_the_settings_folder_and_both_consumers_see_a_change() {
        let dir = tempfile::tempdir().unwrap();
        let mut loader = Loader { kde: Source::new(dir.path().join("none")), classicui: Source::new(dir.path().join("none")), system: System::default(), overrides: Overrides::default(), last: None, config: Some(dir.path().to_path_buf()), themes: Catalog::new(Some(dir.path())) };
        let base = loader.current();
        std::fs::write(dir.path().join("candidate-theme"), "amber\n").unwrap();
        std::fs::write(dir.path().join("candidate-scheme"), "light\n").unwrap();
        let after = loader.current();
        assert_ne!(base, after);
        let v: serde_json::Value = serde_json::from_str(&after).unwrap();
        assert_eq!((v["dark"].as_bool(), v["accent"].as_str()), (Some(false), Some(hexv(builtin_themes()[2].light.accent).as_str())));
        assert_eq!(loader.current(), after, "current does not swallow a change: the card and the toolbar each compare their own previous result");
        std::fs::write(dir.path().join("candidate-theme"), "garbage\n").unwrap();
        assert_eq!(serde_json::from_str::<serde_json::Value>(&loader.current()).unwrap()["dark"], false, "an unrecognized theme follows the system; light/dark still follows the setting");
    }

    const NORD: &str = r##"{"name": "北极", "dark": {"surface": "#2e3440", "text": "#eceff4", "accent": "#88c0d0"}, "light": {"surface": "#eceff4", "text": "#2e3440", "accent": "#5e81ac"}}"##;

    #[test]
    fn a_custom_theme_file_is_picked_up_without_a_restart_and_falls_back_to_the_system_when_removed() {
        // Decision 0073: the card's loader rescans <config>/themes/ each time; no restart, no settings panel needed.
        let dir = tempfile::tempdir().unwrap();
        let mut loader = Loader { kde: Source::new(dir.path().join("none")), classicui: Source::new(dir.path().join("none")), system: System::default(), overrides: Overrides::default(), last: None, config: Some(dir.path().to_path_buf()), themes: Catalog::new(Some(dir.path())) };
        std::fs::write(dir.path().join("candidate-theme"), "nord\n").unwrap();
        std::fs::write(dir.path().join("candidate-scheme"), "dark\n").unwrap();
        let system = loader.current();
        let folder = themes::themes_dir(dir.path());
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("nord.json"), NORD).unwrap();
        let v: serde_json::Value = serde_json::from_str(&loader.current()).unwrap();
        assert_eq!((v["surface"].as_str(), v["accent"].as_str()), (Some("#2e3440"), Some("#88c0d0")), "the new file is used at once");
        let surface = parse_hex(v["surface"].as_str().unwrap());
        assert!(contrast(parse_hex(v["text"].as_str().unwrap()), surface) >= 7.0, "derived roles keep the contrast rules");
        std::fs::write(folder.join("nord.json"), NORD.replace("#88c0d0", "#a3be8c")).unwrap();
        let v: serde_json::Value = serde_json::from_str(&loader.current()).unwrap();
        assert_eq!(v["accent"], "#a3be8c", "an edit is used at once");
        std::fs::remove_file(folder.join("nord.json")).unwrap();
        assert_eq!(loader.current(), system, "a removed theme follows the system again");
    }

    #[test]
    fn swatches_cover_system_plus_five_pairs_with_the_runtime_colors() {
        let themes = builtin_themes();
        let v = card_theme_swatches(&System::default(), &themes);
        let list = v.as_array().unwrap();
        assert_eq!(list.len(), 6);
        assert_eq!((list[0]["value"].as_str(), list[0]["single"].as_bool()), (Some("system"), Some(true)));
        for (item, t) in list[1..].iter().zip(&themes) {
            assert_eq!(item["value"], t.id.as_str());
            assert_eq!(item["custom"], false);
            assert_eq!(item["dark"]["accent"], hexv(t.dark.accent));
            assert_eq!(item["light"]["accent"], hexv(t.light.accent));
            for key in ["surface", "text", "mute", "accent", "onAccent", "hl", "hlText"] {
                assert!(item["dark"].get(key).is_some() && item["light"].get(key).is_some(), "missing {key}");
            }
        }
    }

    #[test]
    fn panel_palette_keeps_every_text_role_readable_on_its_layers_in_all_themes_and_both_variants() {
        let mut combos: Vec<(Option<CardTheme>, i32)> = Vec::new();
        for scheme in [1, 2] {
            combos.push((None, scheme));
            for t in builtin_themes() {
                combos.push((Some(t), scheme));
            }
        }
        for (theme, scheme) in combos {
            let name = theme.as_ref().map_or("system".to_string(), |t| t.id.clone());
            let t = compute(&System::default(), &Overrides { card_theme: theme, card_scheme: scheme, ..Overrides::default() });
            let p = panel_palette(&t);
            let c = |k: &str| parse_hex(p[k].as_str().unwrap());
            assert_eq!(p["dark"].as_bool(), Some(scheme == 2), "{name}/{scheme}: the palette is in the variant that was asked for");
            assert_eq!(p["paper"], t.surface, "{name}: the page is the same surface the card is drawn on");
            for layer in ["paper", "side", "well", "card", "hover"] {
                assert!(contrast(c("ink"), c(layer)) >= 6.9, "{name}/{scheme}: ink on {layer} is {}", contrast(c("ink"), c(layer)));
                assert!(contrast(c("mute"), c(layer)) >= 4.4, "{name}/{scheme}: mute on {layer} is {}", contrast(c("mute"), c(layer)));
                assert!(contrast(c("bad"), c(layer)) >= 4.4, "{name}/{scheme}: bad on {layer} is {}", contrast(c("bad"), c(layer)));
            }
            assert!(contrast(c("onInk"), c("ink")) >= 7.0, "{name}/{scheme}: text on an ink fill");
            assert!(contrast(c("inkMute"), c("ink")) >= 4.5, "{name}/{scheme}: quiet text on an ink fill");
            assert!(contrast(c("faint"), c("card")) >= 3.0, "{name}/{scheme}: borders and the off-switch knob");
            assert!(contrast(c("good"), c("card")) >= 3.0, "{name}/{scheme}: status dot");
            assert_ne!(p["paper"], p["side"], "{name}/{scheme}: the layers are told apart");
        }
    }

    #[test]
    fn loader_panel_palette_follows_the_ids_it_is_given_and_garbage_follows_the_system() {
        let dir = tempfile::tempdir().unwrap();
        let mut loader = Loader { kde: Source::new(dir.path().join("none")), classicui: Source::new(dir.path().join("none")), system: System::default(), overrides: Overrides::default(), last: None, config: None, themes: Catalog::new(None) };
        let at = |l: &mut Loader, theme: &str, scheme: &str| serde_json::from_str::<serde_json::Value>(&l.panel_palette(builtin_theme(theme).as_ref(), scheme)).unwrap();
        let amber = at(&mut loader, "amber", "light");
        assert_eq!((amber["dark"].as_bool(), amber["accent"].as_str()), (Some(false), Some(hexv(builtin_themes()[2].light.accent).as_str())));
        assert_eq!(at(&mut loader, "amber", "dark")["dark"], true);
        assert_ne!(at(&mut loader, "moss", "dark")["paper"], at(&mut loader, "rouge", "dark")["paper"]);
        let system = at(&mut loader, "system", "auto");
        assert_eq!(at(&mut loader, "garbage", "nope"), system, "an unknown theme and an unknown light/dark word follow the system");
    }

    fn parse_hex(s: &str) -> Rgb {
        let v = |i: usize| u8::from_str_radix(&s[i..i + 2], 16).unwrap() as f64;
        (v(1), v(3), v(5))
    }
}
