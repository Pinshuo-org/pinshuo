//! 悬浮工具栏:输入法处于活动时留在屏幕上的小胶囊(抓手、标志、名称、设置齿轮、关闭钮),可拖动。
//! 移植自台阶的 `scripts/taijie-toolbar`;界面在 `qml/Toolbar.qml`、`qml/ToolbarPill.qml`、`qml/ToolbarGhost.qml`。
//!
//! 对外接口:
//! - `apply(toolbar)`:前端的 `Toolbar` 消息(输入法是否活动、右上角标记、忙碌文字)。可从任意线程调用。
//! - `set_enabled(on)`:设置面板改了"显示悬浮工具栏"。可从任意线程调用。
//! - `load_enabled(base)`、`save_enabled(base, on)`:设置项 `toolbar` 的文件(`~/.config/pinshuo/toolbar`,`on`/`off`,没有文件是开)。
//! - `load_symbol_mode(base)`、`save_symbol_width`、`save_punct_style`:胶囊上两个切换钮(全角/半角、中文/英文标点)对应的设置文件
//!   `symbol-width`、`punctuation`。前端(`frontends/core/src/symbol_settings.rs`)在每次转换符号前读同一对文件,所以点一下,下一个键就生效。
//!   转换规则在 `crates/pinshuo-symbols`。
//! - `load_voice_suffix`、`toggle_voice_suffix`:"尾"钮,临时开或关语音上屏后缀。写运行时目录里的覆盖文件
//!   (`pinshuo_config::suffix_override`),不动设置里的默认值 `voice-suffix-enabled`;前端上屏前读同一个文件。
//!
//! 是否显示 = 前端说输入法活动 且 用户设置为开。关闭钮把设置写成 `off`(设置面板里能再打开)。
//!
//! 位置:拖动时位置跟着指针,至多每帧一次,夹在所在屏幕里;越过屏幕边缘后,只在另一块屏幕握着胶囊中心时才继续跟随;
//! 松手后胶囊移到握着它中心的屏幕。位置在松手时存进 `~/.config/pinshuo/toolbar-pos`(`<屏幕名> <左> <上>`,环境变量
//! `PINSHUO_TOOLBAR_POS` 可换路径;先写临时文件再改名)。没有存过位置时:距右边 48 像素、距底边 140 像素,避开语音胶囊和候选卡片。
//! 窗口只盖住胶囊,所以胶囊外的点击落到下面的窗口。
//!
//! 纯逻辑(位置、屏幕、文件、`Layout` 状态机)不依赖 Qt,有单元测试;`ToolbarBridge` 把它的效果交给覆盖层薄壳(`overlay.rs`)。

use core::pin::Pin;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use cxx_qt::{CxxQtThread, CxxQtType, Threading};
use cxx_qt_lib::QString;
use pinshuo_proto::ui::Toolbar;
use pinshuo_config::suffix_override;
use pinshuo_symbols::{PunctStyle, SymbolMode, SymbolWidth, PUNCTUATION_FILE, SYMBOL_WIDTH_FILE};
use serde::Deserialize;

use crate::overlay;
use crate::settings;
use crate::theme;

/// 默认位置:距右边缘的距离。
pub const MARGIN_RIGHT: i32 = 48;
/// 默认位置:距底边缘的距离。
pub const MARGIN_BOTTOM: i32 = 140;

/// 桌面像素里的一块屏幕:名字(连接器名,如 DP-1)、左上角、大小。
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

/// 握着这个点的屏幕;没有就是最近的一块。没有屏幕时是 None。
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

/// 点本身(有屏幕握着它时);否则是最近那块屏幕上最近的点。没有屏幕就原样返回。
pub fn point_on_screens(screens: &[Screen], px: i32, py: i32) -> (i32, i32) {
    match screen_for_point(screens, px, py) {
        None => (px, py),
        Some(s) => (px.clamp(s.x, s.x + s.w - 1), py.clamp(s.y, s.y + s.h - 1)),
    }
}

/// 放下的矩形归哪块屏幕。与它重叠的另一块屏幕优先(重叠最多的那块):胶囊被推到别的屏幕上一部分就去那里。
/// 否则是当前屏幕(只要还重叠),再否则是离矩形中心最近的屏幕。没有屏幕是 None。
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

/// 让 `size` 个像素落在 `out` 个像素里的最近位置;size 比 out 还大时在 0。
pub fn clamp_axis(pos: i32, out: i32, size: i32) -> i32 {
    pos.min(out - size).max(0)
}

pub fn clamp_position(x: i32, y: i32, out_w: i32, out_h: i32, w: i32, h: i32) -> (i32, i32) {
    (clamp_axis(x, out_w, w), clamp_axis(y, out_h, h))
}

pub fn default_position(out_w: i32, out_h: i32, w: i32, h: i32) -> (i32, i32) {
    clamp_position(out_w - w - MARGIN_RIGHT, out_h - h - MARGIN_BOTTOM, out_w, out_h, w, h)
}

/// 位置文件的路径:`PINSHUO_TOOLBAR_POS`(测试用)非空就用它,否则 `~/.config/pinshuo/toolbar-pos`。
pub fn position_file(env: Option<&str>, base: Option<&Path>) -> Option<PathBuf> {
    match env {
        Some(p) if !p.is_empty() => Some(PathBuf::from(p)),
        _ => base.map(|b| b.join("toolbar-pos")),
    }
}

/// 文件里的 (屏幕名或 None, 左, 上);没有文件、读不了、不是位置都是 None。
/// 文件是 `<屏幕> <左> <上>`;记录屏幕之前写的文件是 `<左> <上>`。
pub fn read_position(path: &Path) -> Option<(Option<String>, i32, i32)> {
    let text = std::fs::read_to_string(path).ok()?;
    let parts: Vec<&str> = text.split_whitespace().collect();
    match parts.as_slice() {
        [screen, left, top, ..] => Some((Some((*screen).to_owned()), left.parse().ok()?, top.parse().ok()?)),
        [left, top] => Some((None, left.parse().ok()?, top.parse().ok()?)),
        _ => None,
    }
}

/// 存下的位置夹进屏幕。没有文件、读不了、或存的是另一块屏幕(`screen` 是现在用的那块)时是默认位置。
pub fn load_position(path: &Path, out_w: i32, out_h: i32, w: i32, h: i32, screen: Option<&str>) -> (i32, i32) {
    match read_position(path) {
        Some((saved, left, top)) if !(saved.is_some() && screen.is_some() && saved.as_deref() != screen) => {
            clamp_position(left, top, out_w, out_h, w, h)
        }
        _ => default_position(out_w, out_h, w, h),
    }
}

/// 写 `<屏幕> <左> <上>`(没有屏幕名时 `<左> <上>`):临时文件加改名,崩溃时不会留下写了一半的文件。
pub fn save_position(path: &Path, left: i32, top: i32, screen: Option<&str>) -> std::io::Result<()> {
    let line = match screen {
        Some(s) if !s.is_empty() => format!("{s} {left} {top}\n"),
        _ => format!("{left} {top}\n"),
    };
    settings::write_text_atomic(path, &line)
}

/// 设置项 `toolbar`:文件的第一个词是 `off` 才是关,其余(含没有文件)是开。
pub fn load_enabled(base: Option<&Path>) -> bool {
    !settings::read_word(base, "toolbar").is_some_and(|w| w.eq_ignore_ascii_case("off"))
}

pub fn save_enabled(base: Option<&Path>, on: bool) -> std::io::Result<()> {
    let Some(base) = base else { return Err(std::io::Error::other("没有配置目录")) };
    settings::write_text_atomic(&base.join("toolbar"), if on { "on\n" } else { "off\n" })
}

/// 两个符号开关此刻的设置;没有文件、认不出的内容都是默认(半角、英文标点)。
pub fn load_symbol_mode(base: Option<&Path>) -> SymbolMode {
    let read = |name: &str| base.and_then(|b| std::fs::read_to_string(b.join(name)).ok());
    SymbolMode::from_files(read(SYMBOL_WIDTH_FILE).as_deref(), read(PUNCTUATION_FILE).as_deref())
}

pub fn save_symbol_width(base: Option<&Path>, width: SymbolWidth) -> std::io::Result<()> {
    let Some(base) = base else { return Err(std::io::Error::other("没有配置目录")) };
    settings::write_text_atomic(&base.join(SYMBOL_WIDTH_FILE), &format!("{}\n", width.word()))
}

pub fn save_punct_style(base: Option<&Path>, style: PunctStyle) -> std::io::Result<()> {
    let Some(base) = base else { return Err(std::io::Error::other("没有配置目录")) };
    settings::write_text_atomic(&base.join(PUNCTUATION_FILE), &format!("{}\n", style.word()))
}

/// 语音后缀此刻开不开:临时覆盖(`override_path`)有值就用它,否则看设置里的 `voice-suffix-enabled`(没有文件是关)。
pub fn load_voice_suffix(base: Option<&Path>, override_path: Option<&Path>) -> bool {
    suffix_override::effective(suffix_setting_on(base), suffix_override::read_override(override_path))
}

fn suffix_setting_on(base: Option<&Path>) -> bool {
    settings::read_word(base, "voice-suffix-enabled").is_some_and(|w| w.eq_ignore_ascii_case("on"))
}

/// "尾"钮点一下:把有效状态翻过来,返回翻过之后的状态。没有运行时目录(Windows 等)时报错,什么也不写。
pub fn toggle_voice_suffix(base: Option<&Path>, override_path: Option<&Path>) -> std::io::Result<bool> {
    let Some(path) = override_path else { return Err(std::io::Error::other("没有运行时目录")) };
    suffix_override::toggle(path, suffix_setting_on(base)).map_err(std::io::Error::other)
}

/// 状态机对外部世界的要求,按发生的顺序。由 `ToolbarBridge` 在主线程上执行。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fx {
    /// 把窗口摆到当前屏幕的 (left, top)。
    Place { left: i32, top: i32 },
    /// 窗口改到另一块屏幕(换输出要在事件处理之后做:换输出会先收起窗口,不能在处理按下的时候发生)。
    /// 执行完之后要收起幽灵并让胶囊重新画出来。
    Relocate { screen: String, left: i32, top: i32 },
    /// 拖动经过另一块屏幕时,在那里显示胶囊的幽灵(真的胶囊留在原处,因为它握着指针)。
    GhostShow { screen: String, left: i32, top: i32 },
    GhostPlace { left: i32, top: i32 },
    GhostHide,
    /// 真的胶囊在幽灵显示期间什么也不画,但仍握着按下。
    Away(bool),
}

/// 工具栏的位置状态机:屏幕、拖动、存取位置。与台阶 `Backend` 的同名方法一一对应。不依赖 Qt。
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
    /// 窗口由我们摆放(layer-shell 或 X11)。否则是普通窗口,拖动交给系统,位置不存。
    layered: bool,
    /// 有幽灵窗口(只有 layer-shell 需要:X11 的窗口可以直接拖过屏幕边缘)。
    ghost_available: bool,
    /// 还在把存下的位置还原:layer-shell 表面第一次显示时落在合成器挑的输出上,不一定是存下的那块,
    /// 所以在用户动手拖之前,窗口报告的输出不是存下的那块、而那块连着时,把它带过去(最多一次)。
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

    /// 取走累积的效果。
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

    /// 胶囊现在属于 `screen`,在它上面的 (left, top)。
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

    /// QML 报告窗口所在的输出(名字和大小)和胶囊的大小。不是这里引起的输出变化会读该输出的存档位置,没有就是默认位置。
    /// 第一次报告时,存在另一块已连接屏幕上的位置会把胶囊带到那里。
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

    /// 抓手上的一步拖动(像素)。胶囊在桌面上的位置跟着指针;画出来的夹在它的输出里;越过输出边缘后,
    /// 只在另一块屏幕握着胶囊中心时才继续动,这样松手(`drag_end`)能把它移过去。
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
                eprintln!("pinshuo-ui: 没能存下工具栏的位置: {e}");
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Qt 一侧
// ---------------------------------------------------------------------------

#[cxx_qt::bridge]
pub mod qobject {
    unsafe extern "C++" {
        include!("cxx-qt-lib/qstring.h");
        type QString = cxx_qt_lib::QString;
    }

    extern "RustQt" {
        /// 单例:Toolbar.qml(真的胶囊)和 ToolbarGhost.qml(幽灵)共用同一份状态。
        #[qobject]
        #[qml_element]
        #[qml_singleton]
        #[qproperty(bool, active)]
        #[qproperty(bool, enabled)]
        #[qproperty(bool, full_width, cxx_name = "fullWidth")]
        #[qproperty(bool, chinese_punct, cxx_name = "chinesePunct")]
        #[qproperty(bool, voice_suffix, cxx_name = "voiceSuffix")]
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

        /// QML 根对象创建完成后调用一次(真的胶囊的窗口)。
        #[qinvokable]
        fn start(self: Pin<&mut ToolbarBridge>);

        /// 窗口所在的输出和胶囊的大小;`screens` 是 Qt 的屏幕列表(JSON)。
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

        /// 测试用:把界面此刻的状态(JSON)写进快照目录的 `toolbar-state.json`。没设快照目录时什么也不做。
        #[qinvokable]
        #[cxx_name = "writeState"]
        fn write_state(self: &ToolbarBridge, json: &QString);

        /// 关闭钮:把设置写成 off,工具栏收起。
        #[qinvokable]
        #[cxx_name = "reportClosed"]
        fn report_closed(self: Pin<&mut ToolbarBridge>);

        /// 全角/半角按钮:切换并写进设置文件,前端下一个符号键起生效。
        #[qinvokable]
        #[cxx_name = "toggleWidth"]
        fn toggle_width(self: Pin<&mut ToolbarBridge>);

        /// 中文/英文标点按钮。
        #[qinvokable]
        #[cxx_name = "togglePunct"]
        fn toggle_punct(self: Pin<&mut ToolbarBridge>);

        /// "尾"钮:临时开或关语音上屏后缀。写运行时目录里的覆盖文件,不改设置,登出即清;下一次语音上屏起生效。
        #[qinvokable]
        #[cxx_name = "toggleVoiceSuffix"]
        fn toggle_voice_suffix(self: Pin<&mut ToolbarBridge>);

        /// 齿轮:打开设置面板。工具栏留在原处。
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

static HANDLE: OnceLock<Mutex<CxxQtThread<qobject::ToolbarBridge>>> = OnceLock::new();
/// 最近一条 `Toolbar`。前端一连上就发,这时工具栏的 QML 可能还没跑完 `start()`(辅助进程先开始监听、再加载 QML),
/// 所以先记下来,`start()` 时补上。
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
        // 先设句柄、再取最近一条:这之间到达的 Toolbar 要么已被记下(这里补上),要么看得到句柄(自己排队),重复应用无害。
        if let Some(latest) = LATEST.lock().unwrap().clone() {
            self.as_mut().apply_toolbar(&latest);
        }
    }

    fn apply_toolbar(mut self: Pin<&mut Self>, toolbar: &Toolbar) {
        self.as_mut().set_badge(QString::from(clean_badge(&toolbar.badge).as_str()));
        self.as_mut().set_busy_label(QString::from(toolbar.busy_label.as_str()));
        self.as_mut().refresh_theme();
        self.as_mut().refresh_symbol_mode(); // 设置文件可能被别处改过(设置面板、手工):每次前端重发状态时对一次
        self.as_mut().refresh_voice_suffix();
        self.as_mut().set_active(toolbar.active);
    }

    /// 两个符号开关按设置文件重新读一遍,变了才写属性。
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

    /// "尾"钮按设置和临时覆盖重新读一遍,变了才写属性。
    fn refresh_voice_suffix(mut self: Pin<&mut Self>) {
        let on = load_voice_suffix(settings::config_dir().as_deref(), suffix_override::override_path().as_deref());
        if *self.voice_suffix() != on {
            self.as_mut().set_voice_suffix(on);
        }
    }

    pub fn toggle_voice_suffix(mut self: Pin<&mut Self>) {
        match toggle_voice_suffix(settings::config_dir().as_deref(), suffix_override::override_path().as_deref()) {
            Ok(on) => self.as_mut().set_voice_suffix(on),
            Err(e) => eprintln!("pinshuo-ui: 没能写下语音后缀的临时开关: {e}"),
        }
    }

    pub fn toggle_width(mut self: Pin<&mut Self>) {
        let base = settings::config_dir();
        let next = load_symbol_mode(base.as_deref()).width.toggled();
        match save_symbol_width(base.as_deref(), next) {
            Ok(()) => self.as_mut().set_full_width(next == SymbolWidth::Full),
            Err(e) => eprintln!("pinshuo-ui: 没能写下全角/半角的设置: {e}"),
        }
    }

    pub fn toggle_punct(mut self: Pin<&mut Self>) {
        let base = settings::config_dir();
        let next = load_symbol_mode(base.as_deref()).punct.toggled();
        match save_punct_style(base.as_deref(), next) {
            Ok(()) => self.as_mut().set_chinese_punct(next == PunctStyle::Chinese),
            Err(e) => eprintln!("pinshuo-ui: 没能写下中文/英文标点的设置: {e}"),
        }
    }

    fn refresh_theme(mut self: Pin<&mut Self>) {
        let json = theme::with_loader(|l| l.current());
        if String::from(self.theme()) != json {
            self.as_mut().set_theme(QString::from(json.as_str()));
        }
    }

    /// 执行状态机攒下的效果,再把位置同步给 QML。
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
                    // 事件处理完之后再换输出,处理完才收起幽灵,让真的胶囊重新画出来。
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

    /// 摆放只有在下一帧提交时才到合成器那里,而静止的界面不画帧:翻转一个看不见的矩形的透明度,让场景变脏。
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
            eprintln!("pinshuo-ui: 没能写下工具栏的开关: {e}");
        }
        self.as_mut().set_enabled(false);
    }

    pub fn write_state(&self, json: &QString) {
        let dir = self.snapshot_dir().to_string();
        if !dir.is_empty() {
            let _ = std::fs::write(Path::new(&dir).join("toolbar-state.json"), json.to_string());
        }
    }

    pub fn report_settings(&self) {
        crate::settings_panel::request_open(String::new());
    }
}

impl Layout {
    /// 幽灵现在在哪块屏幕上。
    pub fn ghost_target_name(&self) -> Option<String> {
        self.ghost_screen.clone()
    }
}

pub fn apply(toolbar: Toolbar) {
    *LATEST.lock().unwrap() = Some(toolbar.clone());
    let Some(handle) = HANDLE.get() else { return };
    let _ = handle.lock().unwrap().queue(move |mut obj| obj.as_mut().apply_toolbar(&toolbar));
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

    // ---- 夹取与默认位置 ----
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

    // ---- 位置文件 ----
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
        assert_eq!(load_position(&p, 2560, 1440, W, H, Some("DP-1")), default_position(2560, 1440, W, H), "存在另一块屏幕上：给这块屏幕的默认位置");
        assert_eq!(load_position(&p, 2560, 1440, W, H, None), (700, 250), "没说屏幕就不检查名字");
    }

    #[test]
    fn a_legacy_position_applies_on_any_screen() {
        let d = tempfile::tempdir().unwrap();
        let p = pos_path(&d);
        save_position(&p, 700, 250, None).unwrap();
        assert_eq!(read_position(&p), Some((None, 700, 250)));
        assert_eq!(load_position(&p, 2560, 1440, W, H, Some("DP-1")), (700, 250));
    }

    // ---- 屏幕 ----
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
        // 1932 - 1920 = 12 像素在第二块屏幕上,208 像素在第一块:只要和另一块重叠就算它的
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

    // ---- 跨屏拖动(台阶的 ScreenMoveTest) ----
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
        l.drag(60, 0, &s); // 在第二块屏幕上 12 像素:幽灵出现在那里,真的胶囊什么也不画
        let fx = l.take_fx();
        assert_eq!(&fx[fx.len() - 2..], &[Fx::GhostShow { screen: "DP-2".into(), left: 0, top: 888 }, Fx::Away(true)]);
        l.drag(300, 0, &s); // 虚拟左边 2012:进了第二块屏幕 92 像素
        let fx = l.take_fx();
        assert_eq!(fx.last(), Some(&Fx::GhostPlace { left: 92, top: 888 }));
        assert!(!fx.iter().any(|f| matches!(f, Fx::Relocate { .. })), "拖动中真的窗口不换输出");
    }

    #[test]
    fn the_ghost_goes_away_when_the_toolbar_is_back_on_its_screen() {
        let d = tempfile::tempdir().unwrap();
        let (mut l, s) = layout(&d, true);
        l.drag_begin();
        l.drag(60, 0, &s);
        l.take_fx();
        l.drag(-100, 0, &s); // 虚拟左边 1612:不再压在第二块屏幕上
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
        assert_eq!(fx, vec![Fx::Relocate { screen: "DP-2".into(), left: 92, top: 888 }], "幽灵由执行 Relocate 的一侧收起");
        assert_eq!(read_position(&pos_path(&d)), Some((Some("DP-2".into()), 92, 888)));
        assert_eq!(l.screen_name(), Some("DP-2"));
    }

    #[test]
    fn dragged_across_the_edge_it_is_pinned_until_release_and_then_moves() {
        let d = tempfile::tempdir().unwrap();
        let (mut l, s) = layout(&d, true);
        l.drag_begin();
        drag(&mut l, &s, 20, 0, 10); // 中心比默认位置靠右 200 像素:已在第二块屏幕上
        assert_eq!((l.left, l.top), (1920 - 220, 888), "画在边缘");
        assert!(!l.take_fx().iter().any(|f| matches!(f, Fx::Relocate { .. })));
        l.drag_end(&s);
        // 左边缘在桌面的 1652 + 200 = 1852:在第二块屏幕左边 68 像素,所以被拉到它的边缘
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
        l.drag(60, 0, &s); // 胶囊 220 宽,左边在 1652:右移 60 就和第二块屏幕重叠 12 像素
        assert_eq!(l.left, 1920 - 220, "仍画在第一块屏幕的边缘");
        l.drag_end(&s);
        assert!(l.take_fx().contains(&Fx::Relocate { screen: "DP-2".into(), left: 0, top: 888 }));
        assert_eq!(read_position(&pos_path(&d)), Some((Some("DP-2".into()), 0, 888)));
    }

    #[test]
    fn a_push_that_does_not_reach_the_second_screen_stays() {
        let d = tempfile::tempdir().unwrap();
        let (mut l, s) = layout(&d, true);
        l.drag_begin();
        l.drag(30, 0, &s); // 1682 + 220 = 1902:离第二块屏幕还差 18 像素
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
        // 中心被留在第二块屏幕的右边缘(x = 4479);左边缘在它之前 110 像素
        assert!(l.take_fx().contains(&Fx::Relocate { screen: "DP-2".into(), left: 2560 - 220, top: 888 }));
    }

    #[test]
    fn the_saved_screen_is_used_when_the_toolbar_is_placed() {
        let d = tempfile::tempdir().unwrap();
        save_position(&pos_path(&d), 300, 400, Some("DP-2")).unwrap();
        let screens = [a(), b()];
        let mut l = Layout::new(Some(pos_path(&d)), true, true);
        l.set_output("DP-1", 1920, 1080, W, H, &screens); // 来自 QML 的第一次报告
        assert_eq!(l.take_fx(), vec![Fx::Relocate { screen: "DP-2".into(), left: 300, top: 400 }]);
        assert_eq!((l.screen_name(), l.left, l.top), (Some("DP-2"), 300, 400));
    }

    #[test]
    fn a_surface_the_compositor_put_elsewhere_is_brought_to_the_saved_screen() {
        let d = tempfile::tempdir().unwrap();
        save_position(&pos_path(&d), 100, 200, Some("DP-2")).unwrap();
        let screens = [a(), b()];
        let mut l = Layout::new(Some(pos_path(&d)), true, true);
        // Qt 先报告还没显示时的屏幕(恰好是存下的那块),表面显示后合成器把它放在另一块上。
        l.set_output("DP-2", 2560, 1440, W, H, &screens);
        assert_eq!((l.screen_name(), l.left, l.top), (Some("DP-2"), 100, 200));
        l.take_fx();
        l.set_output("DP-1", 1920, 1080, W, H, &screens);
        assert_eq!(l.take_fx(), vec![Fx::Relocate { screen: "DP-2".into(), left: 100, top: 200 }]);
        // 带过去只试一次:之后窗口报告别的屏幕(比如被拔掉)不再被拉回。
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

    // ---- 开关与标记 ----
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
        assert!(load_enabled(Some(d.path())), "只有 off 是关");
        assert!(save_enabled(None, true).is_err());
    }

    #[test]
    fn the_suffix_button_overrides_the_setting_without_touching_it() {
        let cfg = tempfile::tempdir().unwrap();
        let run = tempfile::tempdir().unwrap();
        let over = run.path().join("pinshuo").join("voice-suffix-override");
        let (base, over) = (Some(cfg.path()), Some(over.as_path()));
        assert!(!load_voice_suffix(base, over), "没有设置也没有覆盖:关");
        assert!(toggle_voice_suffix(base, over).unwrap(), "点一下:临时开");
        assert!(load_voice_suffix(base, over));
        assert!(!cfg.path().join("voice-suffix-enabled").exists(), "设置文件没被写");
        assert!(!toggle_voice_suffix(base, over).unwrap(), "再点:回到关,覆盖文件删掉");
        assert!(!over.unwrap().exists());
        // 设置里是开:点一下临时关,设置文件原样。
        std::fs::write(cfg.path().join("voice-suffix-enabled"), "on\n").unwrap();
        assert!(load_voice_suffix(base, over));
        assert!(!toggle_voice_suffix(base, over).unwrap());
        assert_eq!(std::fs::read_to_string(cfg.path().join("voice-suffix-enabled")).unwrap(), "on\n");
        assert!(toggle_voice_suffix(None, None).is_err(), "没有运行时目录:报错,不写");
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
        assert_eq!(load_symbol_mode(Some(d.path())), SymbolMode { width: SymbolWidth::Half, punct: PunctStyle::Chinese }, "两个开关互不影响");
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
