//! Floating toolbar: the small capsule that stays on screen while the input method is active (grip, logo, name, settings gear, close button); it can be dragged.
//! Ported from Taijie's `scripts/taijie-toolbar`; the UI is in `qml/Toolbar.qml`, `qml/ToolbarPill.qml` and `qml/ToolbarGhost.qml`.
//!
//! External interface:
//! - `apply(toolbar)`: the frontend's `Toolbar` message (whether the input method is active, the badge at the top right, the busy text). Callable from any thread.
//! - `set_enabled(on)`: the settings panel changed "show floating toolbar". Callable from any thread.
//! - `load_enabled(base)`, `save_enabled(base, on)`: the file for the `toolbar` setting (`~/.config/pinshuo/toolbar`, `on`/`off`; no file means on).
//! - `load_symbol_mode(base)`, `save_symbol_width`, `save_punct_style`: the setting files behind the two toggle buttons on the capsule (full/half width, Chinese/English punctuation),
//!   `symbol-width` and `punctuation`. The frontend (`frontends/core/src/symbol_settings.rs`) reads the same pair of files before converting each symbol, so a click takes effect on the next key.
//!   The conversion rules are in `crates/pinshuo-symbols`.
//! - `load_voice_suffix`, `toggle_voice_suffix`: the "tail" button, which temporarily turns the voice commit suffix on or off. It writes an override file in the runtime directory
//!   (`pinshuo_config::suffix_override`) and leaves the default `voice-suffix-enabled` setting alone; the frontend reads the same file before committing.
//!
//! - `load_translate`, `cycle_translate`: the translation button (decision 0066, plan step 5). It cycles `off` and the directions of `voice-translate-directions` and writes the persistent setting
//!   `voice-translate` (`pinshuo_config::settings`), not a temporary override: the choice survives a restart. The frontend reads the same file on every press. The button is shown only when the Gateway
//!   reports the translation step as configured (`apply_overview`, from the `ServiceOverview` the frontend sends).
//!
//! Shown = the frontend says the input method is active AND the user setting is on. The close button writes the setting as `off` (it can be turned back on in the settings panel).
//!
//! Position: while dragging, the position follows the pointer, at most once per frame, clamped to the screen it is on; past a screen edge it keeps following only if the other screen holds the capsule's center;
//! after release the capsule moves to the screen that holds its center. The position is saved on release to `~/.config/pinshuo/toolbar-pos` (`<screen name> <left> <top>`; the env var
//! `PINSHUO_TOOLBAR_POS` can change the path; the file is written to a temp file and then renamed). If no position was saved: 48 px from the right edge and 140 px from the bottom edge, avoiding the voice capsule and the candidate card.
//! The window covers only the capsule, so clicks outside the capsule fall through to the window below.
//!
//! Pure logic (position, screen, file, `Layout` state machine) does not depend on Qt and has unit tests; `ToolbarBridge` hands its effects to the overlay shim (`overlay.rs`).

use core::pin::Pin;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use cxx_qt::{CxxQtThread, CxxQtType, Threading};
use cxx_qt_lib::QString;
use pinshuo_proto::ui::{helper_message, HelperMessage, InputMode, ModePicked, Toolbar};
use pinshuo_config::settings::{Store, VOICE_TRANSLATE};
use pinshuo_config::suffix_override;
use pinshuo_config::translate as translation;
use pinshuo_symbols::{PunctStyle, SymbolMode, SymbolWidth, PUNCTUATION_FILE, SYMBOL_WIDTH_FILE};
use serde::Deserialize;

use crate::overlay;
use crate::settings;
use crate::theme;

/// Default position: distance from the right edge.
pub const MARGIN_RIGHT: i32 = 48;
/// Default position: distance from the bottom edge.
pub const MARGIN_BOTTOM: i32 = 140;

/// A screen in desktop pixels: its name (connector name, such as DP-1), top-left corner, and size.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Screen {
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

#[cfg(test)]
impl Screen {
    fn new(name: &str, x: i32, y: i32, w: i32, h: i32) -> Screen {
        Screen { name: name.to_owned(), x, y, w, h }
    }
}

/// The screen holding this point; if none, the nearest one. None when there are no screens.
pub fn screen_for_point(screens: &[Screen], px: i32, py: i32) -> Option<&Screen> {
    let mut best: Option<(i64, &Screen)> = None;
    for s in screens {
        if s.x <= px && px < s.x + s.w && s.y <= py && py < s.y + s.h {
            return Some(s);
        }
        let dx = (s.x - px).max(0).max(px - (s.x + s.w - 1)) as i64;
        let dy = (s.y - py).max(0).max(py - (s.y + s.h - 1)) as i64;
        let d = dx * dx + dy * dy;
        if best.is_none_or(|(b, _)| d < b) {
            best = Some((d, s));
        }
    }
    best.map(|(_, s)| s)
}

/// The point itself (if a screen holds it); otherwise the nearest point on the nearest screen. Returned unchanged when there are no screens.
pub fn point_on_screens(screens: &[Screen], px: i32, py: i32) -> (i32, i32) {
    match screen_for_point(screens, px, py) {
        None => (px, py),
        Some(s) => (px.clamp(s.x, s.x + s.w - 1), py.clamp(s.y, s.y + s.h - 1)),
    }
}

/// Which screen a dropped rectangle belongs to. Another screen it overlaps takes priority (the one with the largest overlap): if the capsule is pushed partly onto another screen, it goes there.
/// Otherwise the current screen (as long as it still overlaps), and otherwise the screen nearest the rectangle's center. None if there are no screens.
pub fn screen_for_rect<'a>(screens: &'a [Screen], x: i32, y: i32, w: i32, h: i32, current: Option<&str>) -> Option<&'a Screen> {
    let mut other: Option<(i64, &Screen)> = None;
    let mut here: Option<&Screen> = None;
    for s in screens {
        let ow = (x + w).min(s.x + s.w) - x.max(s.x);
        let oh = (y + h).min(s.y + s.h) - y.max(s.y);
        if ow <= 0 || oh <= 0 {
            continue;
        }
        if Some(s.name.as_str()) == current {
            here = Some(s);
        } else {
            let area = ow as i64 * oh as i64;
            if other.is_none_or(|(a, _)| area > a) {
                other = Some((area, s));
            }
        }
    }
    other.map(|(_, s)| s).or(here).or_else(|| screen_for_point(screens, x + w / 2, y + h / 2))
}

/// The nearest position that fits `size` pixels within `out` pixels; if size is larger than out, 0.
pub fn clamp_axis(pos: i32, out: i32, size: i32) -> i32 {
    pos.min(out - size).max(0)
}

pub fn clamp_position(x: i32, y: i32, out_w: i32, out_h: i32, w: i32, h: i32) -> (i32, i32) {
    (clamp_axis(x, out_w, w), clamp_axis(y, out_h, h))
}

pub fn default_position(out_w: i32, out_h: i32, w: i32, h: i32) -> (i32, i32) {
    clamp_position(out_w - w - MARGIN_RIGHT, out_h - h - MARGIN_BOTTOM, out_w, out_h, w, h)
}

/// Path of the position file: `PINSHUO_TOOLBAR_POS` (for tests) if non-empty, otherwise `~/.config/pinshuo/toolbar-pos`.
pub fn position_file(env: Option<&str>, base: Option<&Path>) -> Option<PathBuf> {
    match env {
        Some(p) if !p.is_empty() => Some(PathBuf::from(p)),
        _ => base.map(|b| b.join("toolbar-pos")),
    }
}

/// (screen name or None, left, top) from the file; no file, an unreadable file, or content that is not a position all give None.
/// The file is `<screen> <left> <top>`; files written before the screen was recorded are `<left> <top>`.
pub fn read_position(path: &Path) -> Option<(Option<String>, i32, i32)> {
    let text = std::fs::read_to_string(path).ok()?;
    let parts: Vec<&str> = text.split_whitespace().collect();
    match parts.as_slice() {
        [screen, left, top, ..] => Some((Some((*screen).to_owned()), left.parse().ok()?, top.parse().ok()?)),
        [left, top] => Some((None, left.parse().ok()?, top.parse().ok()?)),
        _ => None,
    }
}

/// A saved position clamped into the screen. With no file, an unreadable file, or a position saved for another screen (`screen` is the one in use now), the default position.
pub fn load_position(path: &Path, out_w: i32, out_h: i32, w: i32, h: i32, screen: Option<&str>) -> (i32, i32) {
    match read_position(path) {
        Some((saved, left, top)) if !(saved.is_some() && screen.is_some() && saved.as_deref() != screen) => {
            clamp_position(left, top, out_w, out_h, w, h)
        }
        _ => default_position(out_w, out_h, w, h),
    }
}

/// Writes `<screen> <left> <top>` (or `<left> <top>` when there is no screen name): temp file plus rename, so a crash never leaves a half-written file.
pub fn save_position(path: &Path, left: i32, top: i32, screen: Option<&str>) -> std::io::Result<()> {
    let line = match screen {
        Some(s) if !s.is_empty() => format!("{s} {left} {top}\n"),
        _ => format!("{left} {top}\n"),
    };
    settings::write_text_atomic(path, &line)
}

/// The `toolbar` setting: only a first word of `off` in the file means off; anything else (including no file) means on.
pub fn load_enabled(base: Option<&Path>) -> bool {
    !settings::read_word(base, "toolbar").is_some_and(|w| w.eq_ignore_ascii_case("off"))
}

pub fn save_enabled(base: Option<&Path>, on: bool) -> std::io::Result<()> {
    let Some(base) = base else { return Err(std::io::Error::other("no config directory")) };
    settings::write_text_atomic(&base.join("toolbar"), if on { "on\n" } else { "off\n" })
}

/// The two symbol switches' current settings; no file or unrecognized content gives the default (half width, English punctuation).
pub fn load_symbol_mode(base: Option<&Path>) -> SymbolMode {
    let read = |name: &str| base.and_then(|b| std::fs::read_to_string(b.join(name)).ok());
    SymbolMode::from_files(read(SYMBOL_WIDTH_FILE).as_deref(), read(PUNCTUATION_FILE).as_deref())
}

pub fn save_symbol_width(base: Option<&Path>, width: SymbolWidth) -> std::io::Result<()> {
    let Some(base) = base else { return Err(std::io::Error::other("no config directory")) };
    settings::write_text_atomic(&base.join(SYMBOL_WIDTH_FILE), &format!("{}\n", width.word()))
}

pub fn save_punct_style(base: Option<&Path>, style: PunctStyle) -> std::io::Result<()> {
    let Some(base) = base else { return Err(std::io::Error::other("no config directory")) };
    settings::write_text_atomic(&base.join(PUNCTUATION_FILE), &format!("{}\n", style.word()))
}

/// Whether the voice suffix is on right now: a temporary override (`override_path`) with a value wins; otherwise the `voice-suffix-enabled` setting (no file means off).
pub fn load_voice_suffix(base: Option<&Path>, override_path: Option<&Path>) -> bool {
    suffix_override::effective(suffix_setting_on(base), suffix_override::read_override(override_path))
}

fn suffix_setting_on(base: Option<&Path>) -> bool {
    settings::read_word(base, "voice-suffix-enabled").is_some_and(|w| w.eq_ignore_ascii_case("on"))
}

/// The "tail" button pressed once: flips the effective state and returns the state after the flip. With no runtime directory (Windows etc.) it errors and writes nothing.
pub fn toggle_voice_suffix(base: Option<&Path>, override_path: Option<&Path>) -> std::io::Result<bool> {
    let Some(path) = override_path else { return Err(std::io::Error::other("no runtime directory")) };
    suffix_override::toggle(path, suffix_setting_on(base)).map_err(std::io::Error::other)
}

/// What the state machine asks of the outside world, in the order it happens. `ToolbarBridge` executes it on the main thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fx {
    /// Move the window to (left, top) on the current screen.
    Place { left: i32, top: i32 },
    /// Move the window to another screen. The output change must happen after event handling: changing output first hides the window, which cannot happen while a press is being handled.
    /// After executing, hide the ghost and let the real capsule be drawn again.
    Relocate { screen: String, left: i32, top: i32 },
    /// While dragging across another screen, show the capsule's ghost there (the real capsule stays put because it holds the pointer).
    GhostShow { screen: String, left: i32, top: i32 },
    GhostPlace { left: i32, top: i32 },
    GhostHide,
    /// The real capsule draws nothing while the ghost is shown, but still holds the press.
    Away(bool),
}

/// The toolbar's position state machine: screens, dragging, saving and loading positions. Matches the same-named methods of Taijie's `Backend` one to one. Does not depend on Qt.
pub struct Layout {
    pub left: i32,
    pub top: i32,
    name: Option<String>,
    origin: (i32, i32),
    out: Option<(i32, i32)>,
    size: (i32, i32),
    virt: (i32, i32),
    ghost_screen: Option<String>,
    path: Option<PathBuf>,
    /// The window is placed by us (layer-shell or X11). Otherwise it is a plain window: dragging is left to the system and the position is not saved.
    layered: bool,
    /// There is a ghost window (only layer-shell needs one: an X11 window can be dragged straight across screen edges).
    ghost_available: bool,
    /// Still restoring the saved position: a layer-shell surface on its first show lands on the output the compositor picked, which is not necessarily the saved one,
    /// so until the user starts dragging, if the window reports an output that is not the saved one while the saved one is connected, carry it over there (at most once).
    restoring: bool,
    fx: Vec<Fx>,
}

impl Layout {
    pub fn new(path: Option<PathBuf>, layered: bool, ghost_available: bool) -> Layout {
        Layout {
            left: 0,
            top: 0,
            name: None,
            origin: (0, 0),
            out: None,
            size: (0, 0),
            virt: (0, 0),
            ghost_screen: None,
            path,
            layered,
            ghost_available,
            restoring: true,
            fx: Vec::new(),
        }
    }

    pub fn screen_name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    /// Takes the accumulated effects.
    pub fn take_fx(&mut self) -> Vec<Fx> {
        std::mem::take(&mut self.fx)
    }

    fn apply(&mut self) {
        if self.layered {
            self.fx.push(Fx::Place { left: self.left, top: self.top });
        }
    }

    fn set(&mut self, left: i32, top: i32) {
        let (mut left, mut top) = (left, top);
        if let Some((ow, oh)) = self.out {
            (left, top) = clamp_position(left, top, ow, oh, self.size.0, self.size.1);
        }
        self.left = left;
        self.top = top;
        self.apply();
    }

    fn find<'a>(screens: &'a [Screen], name: &str) -> Option<&'a Screen> {
        screens.iter().find(|s| s.name == name)
    }

    /// The capsule now belongs to `screen`, at (left, top) on it.
    fn relocate(&mut self, screen: &Screen, left: i32, top: i32) {
        self.name = Some(screen.name.clone());
        self.origin = (screen.x, screen.y);
        self.out = Some((screen.w, screen.h));
        (self.left, self.top) = clamp_position(left, top, screen.w, screen.h, self.size.0, self.size.1);
        self.ghost_screen = None;
        if self.layered {
            self.fx.push(Fx::Relocate { screen: screen.name.clone(), left: self.left, top: self.top });
        }
    }

    fn hide_ghost(&mut self) {
        if self.ghost_available && self.ghost_screen.is_some() {
            self.fx.push(Fx::GhostHide);
            self.fx.push(Fx::Away(false));
        }
        self.ghost_screen = None;
    }

    fn update_ghost(&mut self, screens: &[Screen]) {
        if !self.ghost_available {
            return;
        }
        let (w, h) = self.size;
        let target = screen_for_rect(screens, self.virt.0, self.virt.1, w, h, self.name.as_deref());
        let Some(target) = target.filter(|t| Some(t.name.as_str()) != self.name.as_deref()).cloned() else {
            self.hide_ghost();
            return;
        };
        let (left, top) = clamp_position(self.virt.0 - target.x, self.virt.1 - target.y, target.w, target.h, w, h);
        if self.ghost_screen.as_deref() != Some(target.name.as_str()) {
            self.fx.push(Fx::GhostShow { screen: target.name.clone(), left, top });
            self.fx.push(Fx::Away(true));
            self.ghost_screen = Some(target.name);
        } else {
            self.fx.push(Fx::GhostPlace { left, top });
        }
    }

    /// QML reports the output the window is on (name and size) and the capsule's size. An output change not caused here reads that output's saved position; none means the default position.
    /// On the first report, a position saved on another connected screen takes the capsule there.
    pub fn set_output(&mut self, name: &str, out_w: i32, out_h: i32, w: i32, h: i32, screens: &[Screen]) {
        self.size = (w, h);
        if self.name.as_deref() == Some(name) {
            self.out = Some((out_w, out_h));
            self.set(self.left, self.top);
            return;
        }
        self.name = Some(name.to_owned());
        self.origin = Self::find(screens, name).map_or((0, 0), |s| (s.x, s.y));
        self.out = Some((out_w, out_h));
        if self.restoring {
            if let Some((Some(saved), left, top)) = self.path.as_deref().and_then(read_position) {
                if saved != name {
                    if let Some(target) = Self::find(screens, &saved).cloned() {
                        self.restoring = false;
                        self.relocate(&target, left, top);
                        return;
                    }
                }
            }
        }
        let (left, top) = match &self.path {
            Some(path) => load_position(path, out_w, out_h, w, h, Some(name)),
            None => default_position(out_w, out_h, w, h),
        };
        self.set(left, top);
    }

    pub fn drag_begin(&mut self) {
        self.restoring = false;
        self.virt = (self.origin.0 + self.left, self.origin.1 + self.top);
    }

    /// One drag step from the grip (pixels). The capsule's position on the desktop follows the pointer; the drawn one is clamped to its output; past an output edge,
    /// it keeps moving only if another screen holds the capsule's center, so releasing (`drag_end`) can move it across.
    pub fn drag(&mut self, dx: i32, dy: i32, screens: &[Screen]) {
        let (w, h) = self.size;
        let (x, y) = (self.virt.0 + dx, self.virt.1 + dy);
        let (cx, cy) = point_on_screens(screens, x + w / 2, y + h / 2);
        self.virt = (cx - w / 2, cy - h / 2);
        self.set(self.virt.0 - self.origin.0, self.virt.1 - self.origin.1);
        self.update_ghost(screens);
    }

    pub fn drag_end(&mut self, screens: &[Screen]) {
        if !self.layered {
            return;
        }
        let (w, h) = self.size;
        let target = screen_for_rect(screens, self.virt.0, self.virt.1, w, h, self.name.as_deref()).cloned();
        match target {
            Some(t) if Some(t.name.as_str()) != self.name.as_deref() => self.relocate(&t, self.virt.0 - t.x, self.virt.1 - t.y),
            _ => self.hide_ghost(),
        }
        if let Some(path) = &self.path {
            if let Err(e) = save_position(path, self.left, self.top, self.name.as_deref()) {
                eprintln!("pinshuo-ui: could not save the toolbar position: {e}");
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Qt side
// ---------------------------------------------------------------------------

/// The short label of a direction for the capsule: `zh-en` is `中→英`. A code this build does not know is shown as it is.
pub fn direction_label(code: &str) -> String {
    code.split('-').map(|part| match part { "zh" => "中", "en" => "英", other => other }).collect::<Vec<_>>().join("→")
}

/// What the translation button cycles through, in order: `off`, then the directions of the list (`voice-translate-directions`).
fn translate_cycle(store: &Store) -> Vec<String> {
    let list = store.get(&pinshuo_config::settings::VOICE_TRANSLATE_DIRECTIONS).map(|v| v.value).unwrap_or_else(|_| translation::DEFAULT_DIRECTIONS.to_owned());
    let mut cycle = vec![translation::OFF.to_owned()];
    cycle.extend(translation::parse_directions(&list).0.iter().map(|d| d.code()));
    cycle
}

/// The direction the setting holds right now: `off`, or a code from the list (a choice that left the list counts as off, as everywhere else).
pub fn load_translate(base: Option<&Path>) -> String {
    let Some(base) = base else { return translation::OFF.to_owned() };
    Store::new(base).translate_direction().ok().flatten().map_or_else(|| translation::OFF.to_owned(), |d| d.code())
}

/// The direction one click would choose: the entry after the current one, wrapping to `off` after the last.
pub fn next_translate(base: Option<&Path>) -> String {
    let Some(base) = base else { return translation::OFF.to_owned() };
    let cycle = translate_cycle(&Store::new(base));
    let current = load_translate(Some(base));
    let at = cycle.iter().position(|entry| *entry == current).unwrap_or(0);
    cycle[(at + 1) % cycle.len()].clone()
}

/// The translation button pressed once: writes the next direction to `voice-translate` and returns it. With no config directory it errors and writes nothing.
pub fn cycle_translate(base: Option<&Path>) -> std::io::Result<String> {
    let Some(base) = base else { return Err(std::io::Error::other("no config directory")) };
    let next = next_translate(Some(base));
    Store::new(base).set(&VOICE_TRANSLATE, &next).map_err(std::io::Error::other)
}

/// Whether the Gateway has voice translation configured, from the overview the frontend sent. `None` when the link is not up: the answer then says nothing and the button stays as it was, so a
/// Gateway restart does not make it flicker.
pub fn translate_available(overview: &pinshuo_proto::ui::ServiceOverview) -> Option<bool> {
    if overview.gateway != pinshuo_proto::ui::GatewayLink::Connected as i32 {
        return None;
    }
    Some(overview.lifecycle_hooks.as_ref().is_some_and(|hooks| hooks.voice_translate_configured))
}

#[cxx_qt::bridge]
pub mod qobject {
    unsafe extern "C++" {
        include!("cxx-qt-lib/qstring.h");
        type QString = cxx_qt_lib::QString;
    }

    extern "RustQt" {
        /// Singleton: Toolbar.qml (the real capsule) and ToolbarGhost.qml (the ghost) share one state.
        #[qobject]
        #[qml_element]
        #[qml_singleton]
        #[qproperty(bool, active)]
        #[qproperty(bool, enabled)]
        #[qproperty(bool, full_width, cxx_name = "fullWidth")]
        #[qproperty(bool, chinese_punct, cxx_name = "chinesePunct")]
        #[qproperty(bool, voice_suffix, cxx_name = "voiceSuffix")]
        #[qproperty(bool, translate_available, cxx_name = "translateAvailable")]
        #[qproperty(QString, translate_label, cxx_name = "translateLabel")]
        #[qproperty(QString, translate_next, cxx_name = "translateNext")]
        #[qproperty(i32, input_mode, cxx_name = "inputMode")]
        #[qproperty(QString, badge)]
        #[qproperty(QString, busy_label, cxx_name = "busyLabel")]
        #[qproperty(QString, theme)]
        #[qproperty(bool, layered)]
        #[qproperty(i32, mode)]
        #[qproperty(i32, left)]
        #[qproperty(i32, top)]
        #[qproperty(i32, tick)]
        #[qproperty(bool, away)]
        #[qproperty(QString, snapshot_dir, cxx_name = "snapshotDir")]
        #[qproperty(i32, snapshot_delay, cxx_name = "snapshotDelay")]
        type ToolbarBridge = super::ToolbarBridgeRust;

        /// Called once after the QML root object is created (the window of the real capsule).
        #[qinvokable]
        fn start(self: Pin<&mut ToolbarBridge>);

        /// The output the window is on and the capsule's size; `screens` is the Qt screen list (JSON).
        #[qinvokable]
        #[cxx_name = "setOutput"]
        fn set_output(self: Pin<&mut ToolbarBridge>, name: &QString, out_w: i32, out_h: i32, w: i32, h: i32, screens: &QString);

        #[qinvokable]
        #[cxx_name = "dragBegin"]
        fn drag_begin(self: Pin<&mut ToolbarBridge>);

        #[qinvokable]
        fn drag(self: Pin<&mut ToolbarBridge>, dx: i32, dy: i32, screens: &QString);

        #[qinvokable]
        #[cxx_name = "dragEnd"]
        fn drag_end(self: Pin<&mut ToolbarBridge>, screens: &QString);

        /// For tests: writes the UI's current state (JSON) to `toolbar-state.json` in the snapshot directory. Does nothing if no snapshot directory is set.
        #[qinvokable]
        #[cxx_name = "writeState"]
        fn write_state(self: &ToolbarBridge, json: &QString);

        /// Close button: writes the setting as off; the toolbar collapses.
        #[qinvokable]
        #[cxx_name = "reportClosed"]
        fn report_closed(self: Pin<&mut ToolbarBridge>);

        /// Full/half width button: toggles and writes to the setting file; the frontend takes effect from the next symbol key.
        #[qinvokable]
        #[cxx_name = "toggleWidth"]
        fn toggle_width(self: Pin<&mut ToolbarBridge>);

        /// Chinese/English punctuation button.
        #[qinvokable]
        #[cxx_name = "togglePunct"]
        fn toggle_punct(self: Pin<&mut ToolbarBridge>);

        /// "Tail" button: temporarily turns the voice commit suffix on or off. Writes the override file in the runtime directory, does not change settings, cleared at logout; takes effect from the next voice commit.
        #[qinvokable]
        #[cxx_name = "toggleVoiceSuffix"]
        fn toggle_voice_suffix(self: Pin<&mut ToolbarBridge>);

        /// Translation button: chooses the next direction (`off`, then the list) and writes the persistent `voice-translate` setting; takes effect from the next press.
        #[qinvokable]
        #[cxx_name = "cycleTranslate"]
        fn cycle_translate(self: Pin<&mut ToolbarBridge>);

        /// "中" / "英" button: asks the frontend for the other mode. The button changes when the frontend sends the next Toolbar.
        #[qinvokable]
        #[cxx_name = "pickMode"]
        fn pick_mode(self: &ToolbarBridge);

        /// Gear: opens the settings panel. The toolbar stays where it is.
        #[qinvokable]
        #[cxx_name = "reportSettings"]
        fn report_settings(self: &ToolbarBridge);
    }

    impl cxx_qt::Threading for ToolbarBridge {}
}

pub struct ToolbarBridgeRust {
    active: bool,
    enabled: bool,
    full_width: bool,
    chinese_punct: bool,
    voice_suffix: bool,
    translate_available: bool,
    translate_label: QString,
    translate_next: QString,
    input_mode: i32,
    badge: QString,
    busy_label: QString,
    theme: QString,
    layered: bool,
    mode: i32,
    left: i32,
    top: i32,
    tick: i32,
    away: bool,
    snapshot_dir: QString,
    snapshot_delay: i32,
    layout: Layout,
    started: bool,
}

impl Default for ToolbarBridgeRust {
    fn default() -> Self {
        Self {
            active: false,
            enabled: true,
            full_width: false,
            chinese_punct: false,
            voice_suffix: false,
            translate_available: false,
            translate_label: QString::default(),
            translate_next: QString::default(),
            input_mode: 0,
            badge: QString::default(),
            busy_label: QString::default(),
            theme: QString::default(),
            layered: false,
            mode: 0,
            left: 0,
            top: 0,
            tick: 0,
            away: false,
            snapshot_dir: QString::default(),
            snapshot_delay: 650,
            layout: Layout::new(None, false, false),
            started: false,
        }
    }
}

/// Whether the Gateway has translation configured, as last reported by `apply_overview`; read at `start()` because the first overview may arrive before QML is up.
static TRANSLATE_AVAILABLE: AtomicBool = AtomicBool::new(false);

static HANDLE: OnceLock<Mutex<CxxQtThread<qobject::ToolbarBridge>>> = OnceLock::new();
/// The most recent `Toolbar`. The frontend sends one as soon as it connects, when the toolbar's QML may not have finished `start()` yet (the helper process starts listening before loading QML),
/// so it is recorded first and applied at `start()`.
static LATEST: Mutex<Option<Toolbar>> = Mutex::new(None);

fn parse_screens(json: &QString) -> Vec<Screen> {
    serde_json::from_str(&json.to_string()).unwrap_or_default()
}

fn clean_badge(text: &str) -> String {
    text.chars().take(4).collect()
}

impl qobject::ToolbarBridge {
    pub fn start(mut self: Pin<&mut Self>) {
        if self.rust().started {
            return;
        }
        let mode = crate::bridge::CONFIG.get().map_or(overlay::Mode::None, |c| c.overlay);
        let base = settings::config_dir();
        let path = position_file(std::env::var("PINSHUO_TOOLBAR_POS").ok().as_deref(), base.as_deref());
        let layered = mode.can_overlay();
        let ghost = mode == overlay::Mode::LayerShell;
        {
            let mut rust = self.as_mut().rust_mut();
            rust.started = true;
            rust.layout = Layout::new(path, layered, ghost);
        }
        self.as_mut().set_mode(mode as i32);
        self.as_mut().set_layered(layered);
        self.as_mut().set_enabled(load_enabled(base.as_deref()));
        self.as_mut().refresh_symbol_mode();
        self.as_mut().refresh_translate();
        self.as_mut().set_translate_available(TRANSLATE_AVAILABLE.load(Ordering::SeqCst));
        if let Some(config) = crate::bridge::CONFIG.get() {
            self.as_mut().set_snapshot_delay(config.snapshot_delay_ms);
            if let Some(dir) = &config.snapshot_dir {
                self.as_mut().set_snapshot_dir(QString::from(dir.to_string_lossy().as_ref()));
            }
        }
        self.as_mut().refresh_theme();
        overlay::panel_attach(overlay::TOOLBAR);
        if ghost {
            overlay::panel_attach(overlay::GHOST);
        }
        let _ = HANDLE.set(Mutex::new(self.qt_thread()));
        // Set the handle first, then take the most recent one: a Toolbar arriving between these two steps is either already recorded (filled in here) or visible through the handle (queued by itself); applying twice is harmless.
        if let Some(latest) = LATEST.lock().unwrap().clone() {
            self.as_mut().apply_toolbar(&latest);
        }
    }

    fn apply_toolbar(mut self: Pin<&mut Self>, toolbar: &Toolbar) {
        self.as_mut().set_input_mode(toolbar.input_mode);
        self.as_mut().set_badge(QString::from(clean_badge(&toolbar.badge).as_str()));
        self.as_mut().set_busy_label(QString::from(toolbar.busy_label.as_str()));
        self.as_mut().refresh_theme();
        self.as_mut().refresh_symbol_mode(); // the setting files may have been changed elsewhere (settings panel, by hand): reread once each time the frontend resends its state
        self.as_mut().refresh_voice_suffix();
        self.as_mut().refresh_translate();
        self.as_mut().set_active(toolbar.active);
    }

    /// Rereads the two symbol switches from the setting files; writes the properties only if they changed.
    fn refresh_symbol_mode(mut self: Pin<&mut Self>) {
        let mode = load_symbol_mode(settings::config_dir().as_deref());
        let (full, chinese) = (mode.width == SymbolWidth::Full, mode.punct == PunctStyle::Chinese);
        if *self.full_width() != full {
            self.as_mut().set_full_width(full);
        }
        if *self.chinese_punct() != chinese {
            self.as_mut().set_chinese_punct(chinese);
        }
    }

    /// Rereads the "tail" button from the setting and the temporary override; writes the property only if it changed.
    fn refresh_voice_suffix(mut self: Pin<&mut Self>) {
        let on = load_voice_suffix(settings::config_dir().as_deref(), suffix_override::override_path().as_deref());
        if *self.voice_suffix() != on {
            self.as_mut().set_voice_suffix(on);
        }
    }

    /// Rereads the translation direction (`voice-translate`, which the settings page or a hand edit may have changed) and the one a click would choose; writes a property only if it changed.
    fn refresh_translate(mut self: Pin<&mut Self>) {
        let base = settings::config_dir();
        let current = load_translate(base.as_deref());
        let label = if current == translation::OFF { String::new() } else { direction_label(&current) };
        let next = next_translate(base.as_deref());
        let next_label = if next == translation::OFF { String::new() } else { direction_label(&next) };
        if String::from(self.translate_label()) != label {
            self.as_mut().set_translate_label(QString::from(label.as_str()));
        }
        if String::from(self.translate_next()) != next_label {
            self.as_mut().set_translate_next(QString::from(next_label.as_str()));
        }
    }

    pub fn cycle_translate(mut self: Pin<&mut Self>) {
        if let Err(e) = cycle_translate(settings::config_dir().as_deref()) {
            eprintln!("pinshuo-ui: could not write the voice translation setting: {e}");
        }
        self.as_mut().refresh_translate();
    }

    pub fn toggle_voice_suffix(mut self: Pin<&mut Self>) {
        match toggle_voice_suffix(settings::config_dir().as_deref(), suffix_override::override_path().as_deref()) {
            Ok(on) => self.as_mut().set_voice_suffix(on),
            Err(e) => eprintln!("pinshuo-ui: could not write the temporary voice suffix switch: {e}"),
        }
    }

    pub fn toggle_width(mut self: Pin<&mut Self>) {
        let base = settings::config_dir();
        let next = load_symbol_mode(base.as_deref()).width.toggled();
        match save_symbol_width(base.as_deref(), next) {
            Ok(()) => self.as_mut().set_full_width(next == SymbolWidth::Full),
            Err(e) => eprintln!("pinshuo-ui: could not write the full/half width setting: {e}"),
        }
    }

    pub fn toggle_punct(mut self: Pin<&mut Self>) {
        let base = settings::config_dir();
        let next = load_symbol_mode(base.as_deref()).punct.toggled();
        match save_punct_style(base.as_deref(), next) {
            Ok(()) => self.as_mut().set_chinese_punct(next == PunctStyle::Chinese),
            Err(e) => eprintln!("pinshuo-ui: could not write the Chinese/English punctuation setting: {e}"),
        }
    }

    fn refresh_theme(mut self: Pin<&mut Self>) {
        let json = theme::with_loader(|l| l.current());
        if String::from(self.theme()) != json {
            self.as_mut().set_theme(QString::from(json.as_str()));
        }
    }

    /// Executes the effects the state machine accumulated, then syncs the position to QML.
    fn flush(mut self: Pin<&mut Self>) {
        let fx = self.as_mut().rust_mut().layout.take_fx();
        let screen = self.rust().layout.screen_name().map(str::to_owned);
        for effect in fx {
            match effect {
                Fx::Place { left, top } => {
                    if let Some(s) = &screen {
                        overlay::panel_place(overlay::TOOLBAR, s, left, top);
                    }
                    self.as_mut().bump_tick();
                }
                Fx::Relocate { screen, left, top } => {
                    // Change the output only after event handling: the ghost is hidden after handling, so the real capsule draws again.
                    let Some(handle) = HANDLE.get() else { continue };
                    let _ = handle.lock().unwrap().queue(move |mut obj| {
                        overlay::panel_place(overlay::TOOLBAR, &screen, left, top);
                        overlay::panel_hide(overlay::GHOST);
                        obj.as_mut().set_away(false);
                        obj.as_mut().bump_tick();
                    });
                }
                Fx::GhostShow { screen, left, top } => {
                    overlay::panel_hide(overlay::GHOST);
                    overlay::panel_place(overlay::GHOST, &screen, left, top);
                    overlay::panel_show(overlay::GHOST);
                    self.as_mut().set_away(false);
                }
                Fx::GhostPlace { left, top } => {
                    if let Some(s) = self.rust().layout.ghost_target_name() {
                        overlay::panel_place(overlay::GHOST, &s, left, top);
                    }
                }
                Fx::GhostHide => overlay::panel_hide(overlay::GHOST),
                Fx::Away(on) => {
                    self.as_mut().set_away(on);
                    self.as_mut().bump_tick();
                }
            }
        }
        let (left, top) = (self.rust().layout.left, self.rust().layout.top);
        if *self.left() != left {
            self.as_mut().set_left(left);
        }
        if *self.top() != top {
            self.as_mut().set_top(top);
        }
    }

    /// Placement only reaches the compositor at the next committed frame, and a still UI draws no frames: flip the opacity of an invisible rectangle to make the scene dirty.
    fn bump_tick(mut self: Pin<&mut Self>) {
        let n = *self.tick() + 1;
        self.as_mut().set_tick(n);
        overlay::panel_request_update(overlay::TOOLBAR);
        overlay::panel_request_update(overlay::GHOST);
    }

    pub fn set_output(mut self: Pin<&mut Self>, name: &QString, out_w: i32, out_h: i32, w: i32, h: i32, screens: &QString) {
        let screens = parse_screens(screens);
        self.as_mut().rust_mut().layout.set_output(&name.to_string(), out_w, out_h, w, h, &screens);
        self.flush();
    }

    pub fn drag_begin(mut self: Pin<&mut Self>) {
        self.as_mut().rust_mut().layout.drag_begin();
    }

    pub fn drag(mut self: Pin<&mut Self>, dx: i32, dy: i32, screens: &QString) {
        let screens = parse_screens(screens);
        self.as_mut().rust_mut().layout.drag(dx, dy, &screens);
        self.flush();
    }

    pub fn drag_end(mut self: Pin<&mut Self>, screens: &QString) {
        let screens = parse_screens(screens);
        self.as_mut().rust_mut().layout.drag_end(&screens);
        self.flush();
    }

    pub fn report_closed(mut self: Pin<&mut Self>) {
        if let Err(e) = save_enabled(settings::config_dir().as_deref(), false) {
            eprintln!("pinshuo-ui: could not write the toolbar switch: {e}");
        }
        self.as_mut().set_enabled(false);
    }

    pub fn write_state(&self, json: &QString) {
        let dir = self.snapshot_dir().to_string();
        if !dir.is_empty() {
            let _ = std::fs::write(Path::new(&dir).join("toolbar-state.json"), json.to_string());
        }
    }

    pub fn pick_mode(&self) {
        let next = if *self.input_mode() == InputMode::English as i32 { InputMode::Chinese } else { InputMode::English };
        if let Some(outbox) = crate::bridge::OUTBOX.get() {
            outbox.send(HelperMessage { message: Some(helper_message::Message::ModePicked(ModePicked { mode: next as i32 })) });
        }
    }

    pub fn report_settings(&self) {
        crate::settings_panel::request_open(String::new());
    }
}

impl Layout {
    /// Which screen the ghost is on now.
    pub fn ghost_target_name(&self) -> Option<String> {
        self.ghost_screen.clone()
    }
}

pub fn apply(toolbar: Toolbar) {
    *LATEST.lock().unwrap() = Some(toolbar.clone());
    let Some(handle) = HANDLE.get() else { return };
    let _ = handle.lock().unwrap().queue(move |mut obj| obj.as_mut().apply_toolbar(&toolbar));
}

/// The overview the frontend sent: shows or hides the translation button. Callable from any thread.
pub fn apply_overview(overview: &pinshuo_proto::ui::ServiceOverview) {
    let Some(available) = translate_available(overview) else { return };
    TRANSLATE_AVAILABLE.store(available, Ordering::SeqCst);
    let Some(handle) = HANDLE.get() else { return };
    let _ = handle.lock().unwrap().queue(move |mut obj| {
        if *obj.translate_available() != available {
            obj.as_mut().set_translate_available(available);
        }
    });
}

pub fn set_enabled(on: bool) {
    let Some(handle) = HANDLE.get() else { return };
    let _ = handle.lock().unwrap().queue(move |mut obj| obj.as_mut().set_enabled(on));
}

#[cfg(test)]
mod tests {
    use super::*;

    const OUT_W: i32 = 1920;
    const OUT_H: i32 = 1080;
    const W: i32 = 220;
    const H: i32 = 52;

    fn a() -> Screen {
        Screen::new("DP-1", 0, 0, 1920, 1080)
    }
    fn b() -> Screen {
        Screen::new("DP-2", 1920, 0, 2560, 1440)
    }

    // ---- clamping and default position ----
    #[test]
    fn inside_the_screen_is_unchanged() {
        assert_eq!(clamp_position(300, 400, OUT_W, OUT_H, W, H), (300, 400));
    }

    #[test]
    fn each_edge_pulls_the_toolbar_back_inside() {
        let clamp = |x, y| clamp_position(x, y, OUT_W, OUT_H, W, H);
        assert_eq!(clamp(-50, 400), (0, 400));
        assert_eq!(clamp(OUT_W, 400), (OUT_W - W, 400));
        assert_eq!(clamp(300, -20), (300, 0));
        assert_eq!(clamp(300, OUT_H + 9), (300, OUT_H - H));
    }

    #[test]
    fn a_toolbar_larger_than_a_tiny_output_sits_at_the_origin() {
        assert_eq!(clamp_position(30, 30, 100, 40, 220, 52), (0, 0));
        assert_eq!(clamp_position(-5, 500, 100, 40, 220, 52), (0, 0));
    }

    #[test]
    fn default_is_near_the_bottom_right() {
        assert_eq!(default_position(OUT_W, OUT_H, W, H), (OUT_W - W - 48, OUT_H - H - 140));
    }

    // ---- position file ----
    fn pos_path(d: &tempfile::TempDir) -> PathBuf {
        d.path().join("pinshuo").join("toolbar-pos")
    }

    #[test]
    fn the_position_file_follows_the_override_then_the_config_dir() {
        assert_eq!(position_file(Some("/x/pos"), Some(Path::new("/c"))), Some(PathBuf::from("/x/pos")));
        assert_eq!(position_file(Some(""), Some(Path::new("/c"))), Some(PathBuf::from("/c/toolbar-pos")));
        assert_eq!(position_file(None, None), None);
    }

    #[test]
    fn round_trip_without_a_screen() {
        let d = tempfile::tempdir().unwrap();
        let p = pos_path(&d);
        save_position(&p, 700, 250, None).unwrap();
        assert_eq!(load_position(&p, OUT_W, OUT_H, W, H, None), (700, 250));
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "700 250\n");
    }

    #[test]
    fn a_missing_file_loads_the_default() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(load_position(&pos_path(&d), OUT_W, OUT_H, W, H, None), default_position(OUT_W, OUT_H, W, H));
    }

    #[test]
    fn an_off_screen_value_is_clamped_on_load() {
        let d = tempfile::tempdir().unwrap();
        let p = pos_path(&d);
        save_position(&p, 5000, -300, None).unwrap();
        assert_eq!(load_position(&p, OUT_W, OUT_H, W, H, None), (OUT_W - W, 0));
    }

    #[test]
    fn garbage_loads_the_default_and_is_not_a_position() {
        let d = tempfile::tempdir().unwrap();
        let p = pos_path(&d);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        for text in ["", "12", "DP-1 x y", "not a position"] {
            std::fs::write(&p, text).unwrap();
            assert_eq!(read_position(&p), None, "{text:?}");
            assert_eq!(load_position(&p, OUT_W, OUT_H, W, H, None), default_position(OUT_W, OUT_H, W, H));
        }
        assert_eq!(read_position(&d.path().join("missing")), None);
    }

    #[test]
    fn saving_leaves_no_temporary_file_behind() {
        let d = tempfile::tempdir().unwrap();
        let p = pos_path(&d);
        save_position(&p, 10, 20, None).unwrap();
        let names: Vec<_> = std::fs::read_dir(p.parent().unwrap()).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        assert_eq!(names, vec!["toolbar-pos"]);
    }

    #[test]
    fn a_named_position_round_trips_and_applies_on_its_own_screen_only() {
        let d = tempfile::tempdir().unwrap();
        let p = pos_path(&d);
        save_position(&p, 700, 250, Some("DP-2")).unwrap();
        assert_eq!(read_position(&p), Some((Some("DP-2".into()), 700, 250)));
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "DP-2 700 250\n");
        assert_eq!(load_position(&p, 2560, 1440, W, H, Some("DP-2")), (700, 250));
        assert_eq!(load_position(&p, 2560, 1440, W, H, Some("DP-1")), default_position(2560, 1440, W, H), "on another screen: the default position for this screen");
        assert_eq!(load_position(&p, 2560, 1440, W, H, None), (700, 250), "no screen named, so the name is not checked");
    }

    #[test]
    fn a_legacy_position_applies_on_any_screen() {
        let d = tempfile::tempdir().unwrap();
        let p = pos_path(&d);
        save_position(&p, 700, 250, None).unwrap();
        assert_eq!(read_position(&p), Some((None, 700, 250)));
        assert_eq!(load_position(&p, 2560, 1440, W, H, Some("DP-1")), (700, 250));
    }

    // ---- screens ----
    #[test]
    fn a_point_on_a_screen_is_its_own_screen() {
        let s = [a(), b()];
        assert_eq!(screen_for_point(&s, 2000, 10).unwrap().name, "DP-2");
        assert_eq!(point_on_screens(&s, 100, 100), (100, 100));
    }

    #[test]
    fn a_point_off_every_screen_goes_to_the_nearest_one() {
        assert_eq!(screen_for_point(&[a(), b()], 5000, 100).unwrap().name, "DP-2");
        assert_eq!(point_on_screens(&[a()], -50, 500), (0, 500));
        assert_eq!(point_on_screens(&[a()], 2000, 1200), (1919, 1079));
    }

    #[test]
    fn no_screens_means_no_screen_and_no_change() {
        assert!(screen_for_point(&[], 10, 10).is_none());
        assert_eq!(point_on_screens(&[], 10, 10), (10, 10));
    }

    #[test]
    fn a_drop_partly_on_another_screen_goes_there() {
        // 12 px on the second screen (1932 - 1920) and 208 px on the first: overlap with another screen is what counts, so it belongs to whichever one it overlaps most.
        assert_eq!(screen_for_rect(&[a(), b()], 1712, 888, 220, 52, Some("DP-1")).unwrap().name, "DP-2");
    }

    #[test]
    fn a_drop_fully_on_the_current_screen_stays() {
        assert_eq!(screen_for_rect(&[a(), b()], 1682, 888, 220, 52, Some("DP-1")).unwrap().name, "DP-1");
    }

    #[test]
    fn a_drop_in_a_gap_goes_to_the_nearest_screen() {
        assert_eq!(screen_for_rect(&[a(), b()], -400, 100, 220, 52, Some("DP-2")).unwrap().name, "DP-1");
    }

    // ---- drag across screens (Taijie's ScreenMoveTest) ----
    const DEFAULT_A: (i32, i32) = (1920 - 220 - 48, 1080 - 52 - 140); // (1652, 888)

    fn layout(dir: &tempfile::TempDir, ghost: bool) -> (Layout, Vec<Screen>) {
        let screens = vec![a(), b()];
        let mut l = Layout::new(Some(pos_path(dir)), true, ghost);
        l.set_output("DP-1", 1920, 1080, W, H, &screens);
        l.take_fx();
        (l, screens)
    }

    fn drag(l: &mut Layout, screens: &[Screen], dx: i32, dy: i32, steps: usize) {
        for _ in 0..steps {
            l.drag(dx, dy, screens);
        }
    }

    #[test]
    fn the_default_is_on_the_first_screen() {
        let d = tempfile::tempdir().unwrap();
        let (l, _) = layout(&d, true);
        assert_eq!((l.left, l.top), DEFAULT_A);
    }

    #[test]
    fn a_drag_within_the_screen_never_shows_the_ghost() {
        let d = tempfile::tempdir().unwrap();
        let (mut l, s) = layout(&d, true);
        l.drag_begin();
        drag(&mut l, &s, -100, 0, 2);
        assert!(!l.take_fx().iter().any(|f| matches!(f, Fx::GhostShow { .. } | Fx::GhostPlace { .. } | Fx::GhostHide | Fx::Away(_))));
    }

    #[test]
    fn the_ghost_follows_the_pointer_over_the_other_screen_while_the_toolbar_stays_put() {
        let d = tempfile::tempdir().unwrap();
        let (mut l, s) = layout(&d, true);
        l.drag_begin();
        l.drag(60, 0, &s); // 12 px onto the second screen: the ghost appears there, the real capsule draws nothing
        let fx = l.take_fx();
        assert_eq!(&fx[fx.len() - 2..], &[Fx::GhostShow { screen: "DP-2".into(), left: 0, top: 888 }, Fx::Away(true)]);
        l.drag(300, 0, &s); // virtual left 2012: 92 px into the second screen
        let fx = l.take_fx();
        assert_eq!(fx.last(), Some(&Fx::GhostPlace { left: 92, top: 888 }));
        assert!(!fx.iter().any(|f| matches!(f, Fx::Relocate { .. })), "the real window does not change output while dragging");
    }

    #[test]
    fn the_ghost_goes_away_when_the_toolbar_is_back_on_its_screen() {
        let d = tempfile::tempdir().unwrap();
        let (mut l, s) = layout(&d, true);
        l.drag_begin();
        l.drag(60, 0, &s);
        l.take_fx();
        l.drag(-100, 0, &s); // virtual left 1612: no longer over the second screen
        let fx = l.take_fx();
        assert_eq!(&fx[fx.len() - 2..], &[Fx::GhostHide, Fx::Away(false)]);
    }

    #[test]
    fn release_over_the_other_screen_relocates_and_saves() {
        let d = tempfile::tempdir().unwrap();
        let (mut l, s) = layout(&d, true);
        l.drag_begin();
        l.drag(60, 0, &s);
        l.drag(300, 0, &s);
        l.take_fx();
        l.drag_end(&s);
        let fx = l.take_fx();
        assert_eq!(fx, vec![Fx::Relocate { screen: "DP-2".into(), left: 92, top: 888 }], "the ghost is hidden by the side that executes Relocate");
        assert_eq!(read_position(&pos_path(&d)), Some((Some("DP-2".into()), 92, 888)));
        assert_eq!(l.screen_name(), Some("DP-2"));
    }

    #[test]
    fn dragged_across_the_edge_it_is_pinned_until_release_and_then_moves() {
        let d = tempfile::tempdir().unwrap();
        let (mut l, s) = layout(&d, true);
        l.drag_begin();
        drag(&mut l, &s, 20, 0, 10); // center 200 px right of the default position: already on the second screen
        assert_eq!((l.left, l.top), (1920 - 220, 888), "drawn at the edge");
        assert!(!l.take_fx().iter().any(|f| matches!(f, Fx::Relocate { .. })));
        l.drag_end(&s);
        // left edge at desktop 1652 + 200 = 1852: 68 px into the second screen's left, so it is pulled to its edge
        assert!(l.take_fx().contains(&Fx::Relocate { screen: "DP-2".into(), left: 0, top: 888 }));
        assert_eq!(read_position(&pos_path(&d)), Some((Some("DP-2".into()), 0, 888)));
    }

    #[test]
    fn a_drag_within_the_screen_only_saves_the_position() {
        let d = tempfile::tempdir().unwrap();
        let (mut l, s) = layout(&d, true);
        l.drag_begin();
        drag(&mut l, &s, -100, 0, 2);
        l.drag_end(&s);
        assert!(!l.take_fx().iter().any(|f| matches!(f, Fx::Relocate { .. })));
        assert_eq!(read_position(&pos_path(&d)), Some((Some("DP-1".into()), DEFAULT_A.0 - 200, 888)));
    }

    #[test]
    fn a_small_push_over_the_edge_moves_it_to_the_screen_it_overlaps() {
        let d = tempfile::tempdir().unwrap();
        let (mut l, s) = layout(&d, true);
        l.drag_begin();
        l.drag(60, 0, &s); // capsule 220 wide, left at 1652: moving right 60 overlaps the second screen by 12 px
        assert_eq!(l.left, 1920 - 220, "still drawn at the edge of the first screen");
        l.drag_end(&s);
        assert!(l.take_fx().contains(&Fx::Relocate { screen: "DP-2".into(), left: 0, top: 888 }));
        assert_eq!(read_position(&pos_path(&d)), Some((Some("DP-2".into()), 0, 888)));
    }

    #[test]
    fn a_push_that_does_not_reach_the_second_screen_stays() {
        let d = tempfile::tempdir().unwrap();
        let (mut l, s) = layout(&d, true);
        l.drag_begin();
        l.drag(30, 0, &s); // 1682 + 220 = 1902: 18 px short of the second screen
        l.drag_end(&s);
        assert!(!l.take_fx().iter().any(|f| matches!(f, Fx::Relocate { .. })));
        assert_eq!(read_position(&pos_path(&d)), Some((Some("DP-1".into()), 1682, 888)));
    }

    #[test]
    fn a_pointer_beyond_every_screen_stays_on_the_nearest_one() {
        let d = tempfile::tempdir().unwrap();
        let (mut l, s) = layout(&d, true);
        l.drag_begin();
        l.drag(5000, 0, &s);
        l.drag_end(&s);
        // center left on the right edge of the second screen (x = 4479); left edge 110 px before it
        assert!(l.take_fx().contains(&Fx::Relocate { screen: "DP-2".into(), left: 2560 - 220, top: 888 }));
    }

    #[test]
    fn the_saved_screen_is_used_when_the_toolbar_is_placed() {
        let d = tempfile::tempdir().unwrap();
        save_position(&pos_path(&d), 300, 400, Some("DP-2")).unwrap();
        let screens = [a(), b()];
        let mut l = Layout::new(Some(pos_path(&d)), true, true);
        l.set_output("DP-1", 1920, 1080, W, H, &screens); // first report from QML
        assert_eq!(l.take_fx(), vec![Fx::Relocate { screen: "DP-2".into(), left: 300, top: 400 }]);
        assert_eq!((l.screen_name(), l.left, l.top), (Some("DP-2"), 300, 400));
    }

    #[test]
    fn a_surface_the_compositor_put_elsewhere_is_brought_to_the_saved_screen() {
        let d = tempfile::tempdir().unwrap();
        save_position(&pos_path(&d), 100, 200, Some("DP-2")).unwrap();
        let screens = [a(), b()];
        let mut l = Layout::new(Some(pos_path(&d)), true, true);
        // Qt reports the screen before it is shown (exactly the saved one); after the surface shows, the compositor puts it on another one.
        l.set_output("DP-2", 2560, 1440, W, H, &screens);
        assert_eq!((l.screen_name(), l.left, l.top), (Some("DP-2"), 100, 200));
        l.take_fx();
        l.set_output("DP-1", 1920, 1080, W, H, &screens);
        assert_eq!(l.take_fx(), vec![Fx::Relocate { screen: "DP-2".into(), left: 100, top: 200 }]);
        // Carry it over only once: later reports of other screens (e.g. unplugged) are not pulled back.
        l.set_output("DP-1", 1920, 1080, W, H, &screens);
        assert!(!l.take_fx().iter().any(|f| matches!(f, Fx::Relocate { .. })));
    }

    #[test]
    fn once_the_user_drags_the_saved_screen_no_longer_pulls_it_back() {
        let d = tempfile::tempdir().unwrap();
        save_position(&pos_path(&d), 100, 200, Some("DP-2")).unwrap();
        let screens = [a(), b()];
        let mut l = Layout::new(Some(pos_path(&d)), true, true);
        l.drag_begin();
        l.set_output("DP-1", 1920, 1080, W, H, &screens);
        assert!(!l.take_fx().iter().any(|f| matches!(f, Fx::Relocate { .. })));
    }

    #[test]
    fn a_saved_screen_that_is_gone_gives_the_default_on_this_one() {
        let d = tempfile::tempdir().unwrap();
        save_position(&pos_path(&d), 300, 400, Some("DP-9")).unwrap();
        let mut l = Layout::new(Some(pos_path(&d)), true, true);
        l.set_output("DP-1", 1920, 1080, W, H, &[a(), b()]);
        assert_eq!((l.screen_name(), l.left, l.top), (Some("DP-1"), DEFAULT_A.0, DEFAULT_A.1));
    }

    #[test]
    fn without_a_ghost_surface_a_drag_never_asks_for_one() {
        let d = tempfile::tempdir().unwrap();
        let (mut l, s) = layout(&d, false); // X11
        l.drag_begin();
        l.drag(60, 0, &s);
        assert!(!l.take_fx().iter().any(|f| matches!(f, Fx::GhostShow { .. } | Fx::Away(_))));
    }

    #[test]
    fn a_plain_window_is_never_placed_and_never_saved() {
        let d = tempfile::tempdir().unwrap();
        let mut l = Layout::new(Some(pos_path(&d)), false, false);
        l.set_output("DP-1", 1920, 1080, W, H, &[a(), b()]);
        l.drag_begin();
        l.drag(-100, 0, &[a(), b()]);
        l.drag_end(&[a(), b()]);
        assert!(l.take_fx().is_empty());
        assert!(!pos_path(&d).exists());
    }

    // ---- the translation button ----
    #[test]
    fn the_translation_button_cycles_off_then_the_list_and_writes_the_persistent_setting() {
        let d = tempfile::tempdir().unwrap();
        let base = Some(d.path());
        assert_eq!(load_translate(base), "off", "off by default");
        assert_eq!(next_translate(base), "zh-en");
        assert_eq!(cycle_translate(base).unwrap(), "zh-en");
        assert_eq!(std::fs::read_to_string(d.path().join("voice-translate")).unwrap(), "zh-en\n", "the persistent setting, not a runtime override");
        assert_eq!(load_translate(base), "zh-en");
        assert_eq!(cycle_translate(base).unwrap(), "en-zh");
        assert_eq!(next_translate(base), "off", "after the last direction the cycle wraps to off");
        assert_eq!(cycle_translate(base).unwrap(), "off");
        assert_eq!(load_translate(base), "off");
    }

    #[test]
    fn the_cycle_follows_the_list_in_its_order_and_a_direction_that_left_it_counts_as_off() {
        let d = tempfile::tempdir().unwrap();
        let base = Some(d.path());
        std::fs::write(d.path().join("voice-translate-directions"), "en-zh,zh-en\n").unwrap();
        assert_eq!(cycle_translate(base).unwrap(), "en-zh");
        assert_eq!(cycle_translate(base).unwrap(), "zh-en");
        std::fs::write(d.path().join("voice-translate-directions"), "en-zh\n").unwrap();
        assert_eq!(load_translate(base), "off", "zh-en was cut out of the list");
        assert_eq!(cycle_translate(base).unwrap(), "en-zh", "from a choice that is not in the list the click goes to the first entry");
    }

    #[test]
    fn a_list_with_one_direction_is_a_plain_switch() {
        let d = tempfile::tempdir().unwrap();
        let base = Some(d.path());
        std::fs::write(d.path().join("voice-translate-directions"), "zh-en\n").unwrap();
        assert_eq!(cycle_translate(base).unwrap(), "zh-en");
        assert_eq!(cycle_translate(base).unwrap(), "off");
        assert_eq!(cycle_translate(base).unwrap(), "zh-en");
    }

    #[test]
    fn with_no_config_directory_nothing_is_written() {
        assert!(cycle_translate(None).is_err());
        assert_eq!(load_translate(None), "off");
        assert_eq!(next_translate(None), "off");
    }

    #[test]
    fn the_labels_are_short_and_an_unknown_code_is_shown_as_it_is() {
        assert_eq!(direction_label("zh-en"), "中→英");
        assert_eq!(direction_label("en-zh"), "英→中");
        assert_eq!(direction_label("fr-en"), "fr→英");
    }

    #[test]
    fn the_button_follows_the_gateway_and_does_not_flicker_when_the_link_is_down() {
        use pinshuo_proto::client::LifecycleHooksStatus;
        use pinshuo_proto::ui::{GatewayLink, ServiceOverview};
        let hooks = |configured| Some(LifecycleHooksStatus { voice_translate_configured: configured, ..Default::default() });
        let overview = |link: GatewayLink, lifecycle_hooks| ServiceOverview { gateway: link as i32, lifecycle_hooks, ..Default::default() };
        assert_eq!(translate_available(&overview(GatewayLink::Connected, hooks(true))), Some(true));
        assert_eq!(translate_available(&overview(GatewayLink::Connected, hooks(false))), Some(false), "the hook is not configured: no button");
        assert_eq!(translate_available(&overview(GatewayLink::Connected, None)), Some(false), "an older Gateway has no such hook");
        assert_eq!(translate_available(&overview(GatewayLink::Unreachable, hooks(true))), None, "no answer while the link is down");
        assert_eq!(translate_available(&overview(GatewayLink::Unspecified, None)), None);
    }

    // ---- switches and badge ----
    #[test]
    fn the_switch_is_on_unless_the_file_says_off() {
        let d = tempfile::tempdir().unwrap();
        assert!(load_enabled(Some(d.path())));
        assert!(load_enabled(None));
        save_enabled(Some(d.path()), false).unwrap();
        assert!(!load_enabled(Some(d.path())));
        assert_eq!(std::fs::read_to_string(d.path().join("toolbar")).unwrap(), "off\n");
        save_enabled(Some(d.path()), true).unwrap();
        assert!(load_enabled(Some(d.path())));
        std::fs::write(d.path().join("toolbar"), "garbage").unwrap();
        assert!(load_enabled(Some(d.path())), "only off turns it off");
        assert!(save_enabled(None, true).is_err());
    }

    #[test]
    fn the_suffix_button_overrides_the_setting_without_touching_it() {
        let cfg = tempfile::tempdir().unwrap();
        let run = tempfile::tempdir().unwrap();
        let over = run.path().join("pinshuo").join("voice-suffix-override");
        let (base, over) = (Some(cfg.path()), Some(over.as_path()));
        assert!(!load_voice_suffix(base, over), "no setting and no override: off");
        assert!(toggle_voice_suffix(base, over).unwrap(), "click once: temporarily on");
        assert!(load_voice_suffix(base, over));
        assert!(!cfg.path().join("voice-suffix-enabled").exists(), "the setting file was not written");
        assert!(!toggle_voice_suffix(base, over).unwrap(), "click again: back to off, the override file is deleted");
        assert!(!over.unwrap().exists());
        // The setting is on: click to turn it off temporarily; the setting file stays as it is.
        std::fs::write(cfg.path().join("voice-suffix-enabled"), "on\n").unwrap();
        assert!(load_voice_suffix(base, over));
        assert!(!toggle_voice_suffix(base, over).unwrap());
        assert_eq!(std::fs::read_to_string(cfg.path().join("voice-suffix-enabled")).unwrap(), "on\n");
        assert!(toggle_voice_suffix(None, None).is_err(), "no runtime directory: error, nothing written");
    }

    #[test]
    fn the_symbol_switches_default_to_half_width_english_punctuation() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(load_symbol_mode(Some(d.path())), SymbolMode::default());
        assert_eq!(load_symbol_mode(None), SymbolMode::default());
    }

    #[test]
    fn the_symbol_switches_round_trip_through_their_files() {
        let d = tempfile::tempdir().unwrap();
        save_symbol_width(Some(d.path()), SymbolWidth::Full).unwrap();
        assert_eq!(std::fs::read_to_string(d.path().join("symbol-width")).unwrap(), "full\n");
        assert_eq!(load_symbol_mode(Some(d.path())), SymbolMode { width: SymbolWidth::Full, punct: PunctStyle::English });
        save_punct_style(Some(d.path()), PunctStyle::Chinese).unwrap();
        assert_eq!(std::fs::read_to_string(d.path().join("punctuation")).unwrap(), "chinese\n");
        assert_eq!(load_symbol_mode(Some(d.path())), SymbolMode { width: SymbolWidth::Full, punct: PunctStyle::Chinese });
        save_symbol_width(Some(d.path()), SymbolWidth::Half).unwrap();
        assert_eq!(load_symbol_mode(Some(d.path())), SymbolMode { width: SymbolWidth::Half, punct: PunctStyle::Chinese }, "the two switches do not affect each other");
        assert!(save_symbol_width(None, SymbolWidth::Full).is_err());
        assert!(save_punct_style(None, PunctStyle::Chinese).is_err());
    }

    #[test]
    fn the_badge_is_cut_to_four_characters() {
        assert_eq!(clean_badge("EN"), "EN");
        assert_eq!(clean_badge("语音输入法"), "语音输入");
        assert_eq!(clean_badge(""), "");
    }
}
