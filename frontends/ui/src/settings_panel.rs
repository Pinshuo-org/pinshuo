//! 设置面板:一个窗口装输入法的全部设置,界面在 `qml/SettingsPanel.qml`,这个文件是它的注册表、读写逻辑和桥(`SettingsBridge`)。
//! 移植自台阶的 `scripts/taijie-settings`:左边是页面列表和搜索,右边是当前页的若干组、每组一张卡片、每行一项设置;
//! 改动立即生效、立即写文件,右下角说一声"已保存"。
//!
//! 对外接口(别的模块只用这一个):
//! - `request_open(page)`:打开设置面板(来自前端的 `OpenSettings`,或工具栏的齿轮)。可从任意线程调用。页面 id 不认识就打开第一页。
//!
//! ## 页面和设置项(`pages()`)
//!
//! | 页面 | 设置项 | 存在哪里 |
//! | --- | --- | --- |
//! | `voice` 语音输入 | 面板大小、识别引擎(Gateway 里有语音能力的后端各一个开关,连不上 Gateway 时先显示六个常见的,见下)、位置、放在哪块屏(点屏幕图排优先顺序)、上屏后缀开关和内容、开始/完成提示音开关、提示音音色(九种)、音量(三档),音色和音量改了就试听 | `~/.config/pinshuo/` 里的设置文件,见 `settings.rs` 的表;环境变量优先 |
//! | `pinyin` 拼音输入 | 引擎方案(五个内置方案,一键换一组拼音引擎,卡片上写实验里的命中率、延迟和缺哪几路,链接到文档;决策 0039) | 写 `pinyin-engines` 文件(同下面的逐个开关),`profiles.rs` 是方案表 |
//! | | 拼音引擎(Gateway 里有拼音能力的后端各一个开关,至少留一个;改了下一段组合生效,决策 0025) | `pinyin-engines` 文件或 `PINSHUO_PINYIN_ENGINES`,写法同 `speech-engines` |
//! | | 输入方式:原位输入(默认)或面板输入(拼音自动切块,在卡片上点字修改,决策 0046) | `pinyin-input` 文件(`classic`/`panel`),前端每段组合开始前重读,下一段输入生效 |
//! | | 候选窗样式:拼说自己的候选卡片(默认)或系统自带的候选窗 | `candidate-ui` 文件(`custom`/`system`),前端每次发卡片前重读,下一次按键生效 |
//! | | 候选卡片配色:主题(跟随系统,或黛青、靛蓝、琥珀、胭脂、苔绿五套,每套深浅成对,样张点选)、明暗(跟随系统、浅色、深色) | `candidate-theme`、`candidate-scheme` 文件;辅助进程自己读(`theme.rs`),卡片每次出现时重读,下一次按键生效 |
//! | `vocabulary` 词表 | 语音热词(标签,可增删、批量添加、筛选)、语音术语(正确写法加几个误识别写法,可整条删或逐个删)、词表文件夹(只读) | 词表目录里的 `hotwords/*.txt`、`voice-terms/*.txt`(`PINSHUO_VOCABULARY_DIR` 或 `$XDG_DATA_HOME/pinshuo/vocabulary`,同 Gateway 和命令行);读写规则在 `pinshuo-config`,面板自己的整理在 `vocabulary_panel.rs`;不连 Gateway,Gateway 按修改时间重读,下一段语音生效(决策 0043) |
//! | `maintenance` 引擎维护 | 定时重启:重启时刻(本机时间 `HH:MM`,逗号分隔,最多四个,留空 = 不定时重启)、参与的引擎(留空 = 全部接入了监督程序的)。决策 0051 | `engine-restart-times`、`engine-restart-engines` 文件;Gateway 只读挂载配置目录,约十秒内重读,到点逐个重启 |
//! | `toolbar` 悬浮工具栏 | 显示悬浮工具栏 | `toolbar` 文件,改了立刻通知工具栏(`toolbar::set_enabled`) |
//! | `shortcuts` 快捷键 | "按住说话"的键可以从一组键里选(`VOICE_KEY_CHOICES`);Esc、多路识别选择卡的键、拼音的键、工具栏、设置窗口自己的键只读 | 按住说话的键写 `voice-key` 文件(前端每次按键最多隔一秒再读一次,改了不用重启);环境变量优先;其余不存 |
//! | `general` 通用 | 只读:配置文件夹、正在生效的环境变量覆盖 | 不存 |
//!
//! 识别引擎开关(`speech-engines` 文件或 `PINSHUO_SPEECH_ENGINES`)是拼说的写法:没有偏好时 Gateway 用它配置的全部引擎,
//! 关掉几个就只用剩下的,至少留一个;Gateway 的 `speech_engines` 里没写的引擎打开了也不会出现。
//! 开关列表来自前端发给辅助进程的 `ServiceOverview`(`apply_overview`):Gateway 在线时取其中声明了语音能力的后端,按 Gateway 的顺序;
//! Gateway 断开不会让开关消失(保留最后一次的列表),一次也没收到过就用固定的六个(`settings::SPEECH_ENGINE_IDS`)。
//! 文件里面板上没有的 id 保留在后面。注意:`ServiceOverview` 只发给报告了托盘功能的辅助进程(`HelperFeatures.tray`)。
//! 台阶有而这里没有的:English Practice、使用统计(拼说没有这两项功能)。见 `docs/ui-parity-taijie.md`。
//!
//! ## 结构
//!
//! - `pages()`:注册表(页面 → 组 → 项,控件种类 `choice` 分段选择、`switch` 开关、`screens` 屏幕图、`info` 只读文字、`shortcut` 键帽行),
//!   用 JSON 交给 QML。纯数据。
//! - `Model`:当前值、环境变量覆盖、屏幕列表、提示文字;读文件、校验、写文件。**不依赖 Qt**,有单元测试。
//!   写入以外的副作用(通知工具栏、试听、"已保存"闪一下)不在 `Model` 里做,而是作为 `Effect` 返回,桥来执行。
//! - `SettingsBridge`:把 `Model` 的状态以 JSON 属性交给 QML,把 QML 的操作(`setValue`、`toggleScreen`……)交给 `Model`。
//!
//! ## 快照模式(给测试和肉眼检查)
//!
//! `--settings-snapshot <目录>`(或环境变量 `PINSHUO_UI_SETTINGS_SNAPSHOT`):设置窗口自己显示出来,依次渲染每一页、搜索、一次改动,
//! 把 PNG 和每张图对应的状态(JSON)写进目录,最后写一个 `done` 文件。这个模式**不碰真实配置**:读写 `<目录>/config/`,不试听;
//! 环境变量覆盖照常看(可以测"来自环境变量"的提示)。`--sample-screens`(或 `PINSHUO_UI_SAMPLE_SCREENS`)用三块虚构的屏幕,
//! 在只有一块屏幕的机器上也能看到屏幕图。注意:没有 `--listen` 时辅助进程会占用真实的套接字,快照要和 `--listen <临时路径>` 一起用。

use core::pin::Pin;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use cxx_qt::{CxxQtThread, CxxQtType, Threading};
use cxx_qt_lib::QString;
use pinshuo_config::settings::{Store, ENGINE_RESTART_ENGINES, ENGINE_RESTART_TIMES, VOICE_SUFFIX_BLACKLIST, VOICE_SUFFIX_ENABLED, VOICE_SUFFIX_TEXT};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::engines;
use crate::profiles;
use crate::settings;
use crate::sound;
use crate::theme;
use crate::toolbar;
use crate::vocabulary_panel;

#[cxx_qt::bridge]
pub mod qobject {
    unsafe extern "C++" {
        include!("cxx-qt-lib/qstring.h");
        type QString = cxx_qt_lib::QString;
    }

    extern "RustQt" {
        #[qobject]
        #[qml_element]
        #[qproperty(bool, requested)]
        #[qproperty(QString, page)]
        #[qproperty(i32, open_count, cxx_name = "openCount")]
        #[qproperty(QString, pages_json, cxx_name = "pagesJson")]
        #[qproperty(QString, values_json, cxx_name = "valuesJson")]
        #[qproperty(QString, overrides_json, cxx_name = "overridesJson")]
        #[qproperty(QString, screens_json, cxx_name = "screensJson")]
        #[qproperty(QString, screen_order_json, cxx_name = "screenOrderJson")]
        #[qproperty(QString, notice)]
        #[qproperty(bool, failed)]
        #[qproperty(i32, applied_count, cxx_name = "appliedCount")]
        #[qproperty(QString, snapshot_dir, cxx_name = "snapshotDir")]
        type SettingsBridge = super::SettingsBridgeRust;

        /// QML 根对象创建完成后调用一次。
        #[qinvokable]
        fn start(self: Pin<&mut SettingsBridge>);

        /// 重新读文件、屏幕和提示(窗口每次打开时调用)。`screens` 是 QML 看到的屏幕:`[{name,x,y,width,height}]`。
        #[qinvokable]
        fn reload(self: Pin<&mut SettingsBridge>, screens: &QString);

        /// 用户改了一个开关或分段选择。
        #[qinvokable]
        #[cxx_name = "setValue"]
        fn set_value(self: Pin<&mut SettingsBridge>, key: &QString, value: &QString);

        /// 屏幕图上点了一块屏幕:加进优先顺序或拿出来。
        #[qinvokable]
        #[cxx_name = "toggleScreen"]
        fn toggle_screen(self: Pin<&mut SettingsBridge>, number: i32);

        /// 优先顺序里某一项上的 ✕。
        #[qinvokable]
        #[cxx_name = "removeScreenToken"]
        fn remove_screen_token(self: Pin<&mut SettingsBridge>, index: i32);

        /// 恢复默认:空的优先顺序,由系统决定。
        #[qinvokable]
        #[cxx_name = "clearScreens"]
        fn clear_screens(self: Pin<&mut SettingsBridge>);

        /// 词表页:往热词(`hotwords`)或术语(`terms`)里加一条。术语的 `first` 是正确写法、`second` 是误识别写法(几个用逗号或 | 分隔);热词只用 `first`。
        #[qinvokable]
        #[cxx_name = "vocabAdd"]
        fn vocab_add(self: Pin<&mut SettingsBridge>, key: &QString, first: &QString, second: &QString);

        /// 词表页:删一条。术语的 `sub` 非空时只删这个误识别写法,空就整条删。
        #[qinvokable]
        #[cxx_name = "vocabRemove"]
        fn vocab_remove(self: Pin<&mut SettingsBridge>, key: &QString, id: &QString, sub: &QString);

        /// 词表页:批量添加,一行一条;整体校验,有错就一条都不写。
        #[qinvokable]
        #[cxx_name = "vocabImport"]
        fn vocab_import(self: Pin<&mut SettingsBridge>, key: &QString, text: &QString);

        /// 快照模式:往快照目录写一个文件(名字不能带路径)。
        #[qinvokable]
        #[cxx_name = "writeSnapshotFile"]
        fn write_snapshot_file(self: &SettingsBridge, name: &QString, text: &QString);
    }

    impl cxx_qt::Threading for SettingsBridge {}
}

// ---------------------------------------------------------------------------------------------------------------------
// 注册表
// ---------------------------------------------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Control {
    Choice,
    Switch,
    Text,
    Screens,
    Info,
    Shortcut,
    /// 候选卡片的主题:一排样张(每套主题深浅各一张),点一张就选它。值是 `theme::CARD_THEMES` 的 id 或 `system`。
    Themes,
    /// 拼音引擎方案:一排卡片(名字、引擎、实验里测到的指标、缺哪几路),点一张就换成这一组引擎(`profiles.rs`)。
    /// 值是方案的 id,当前列表不是任何方案时是 `custom`;卡片数据在 `Entry::extra`。
    Profiles,
    /// 可增删的列表(词表页的热词和术语):输入框、添加、批量添加、筛选、每条带删除。值是 JSON 文本(`vocabulary_panel::lists_json`),
    /// 控件自己的文案在 `Entry::extra`。
    List,
}

impl Control {
    fn name(self) -> &'static str {
        match self {
            Control::Choice => "choice",
            Control::Switch => "switch",
            Control::Text => "text",
            Control::Screens => "screens",
            Control::Info => "info",
            Control::Shortcut => "shortcut",
            Control::Themes => "themes",
            Control::Profiles => "profiles",
            Control::List => "list",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub key: String,
    pub label: String,
    pub control: Control,
    /// 环境变量名(会覆盖文件里的值);空表示没有。
    pub env: &'static str,
    pub desc: String,
    /// 搜索用的关键词(中英文、同义词)。
    pub keywords: String,
    /// 选择下面的示意图:`voice-size`、`voice-position`,或空。
    pub preview: &'static str,
    pub choices: Vec<(String, String)>,
    /// 开关前的小圆点颜色(空表示没有)。
    pub color: &'static str,
    /// 控件自己的数据(JSON,`Null` 表示没有),原样交给 QML:`Profiles` 的方案卡片和文档链接。
    pub extra: Value,
}

#[derive(Clone, Debug)]
pub struct Group {
    pub title: String,
    /// 组名下面的说明(空表示没有)。
    pub note: String,
    pub entries: Vec<Entry>,
}

fn group(title: &str, entries: Vec<Entry>) -> Group {
    Group { title: title.into(), note: String::new(), entries }
}

#[derive(Clone, Debug)]
pub struct Page {
    pub id: &'static str,
    pub title: &'static str,
    pub summary: String,
    pub groups: Vec<Group>,
}

fn choices(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter().map(|(v, l)| (v.to_string(), l.to_string())).collect()
}

fn entry(key: &str, label: &str, control: Control, env: &'static str, desc: &str, keywords: &str) -> Entry {
    Entry { key: key.into(), label: label.into(), control, env, desc: desc.into(), keywords: keywords.into(), preview: "", choices: Vec::new(), color: "", extra: Value::Null }
}

/// 已知识别引擎的开关文案:(id, 名字, 搜索词, 说明)。固定列表(`settings::SPEECH_ENGINE_IDS`)里的 id 都在这里;
/// 其余能从 Gateway 的后端里认出的引擎(例如 sogou)也可以在这里写文案,没写的用 `engine_copy` 兜底。
const ENGINE_SWITCHES: [(&str, &str, &str, &str); 7] = [
    ("doubao", "豆包识别", "豆包 doubao", "语音识别用豆包。"),
    ("xunfei", "讯飞识别", "讯飞 xunfei", "语音识别用讯飞。"),
    ("sensevoice", "SenseVoice 识别", "本地 离线 local sensevoice cpu", "语音识别用本机 CPU 运行的 SenseVoice。"),
    ("azure", "Azure 识别", "azure 微软 云端 流式 microsoft", "语音识别用 Azure Speech 的流式识别。"),
    ("qwen", "Qwen3 识别", "qwen qwen3 千问 通义 本地 离线", "语音识别用 Qwen3-ASR。"),
    ("funasr", "Fun-ASR 识别", "funasr fun-asr 阿里 通义 本地 离线 cpu", "语音识别用阿里的 Fun-ASR-Nano，本机 CPU 运行。"),
    ("sogou", "搜狗识别", "搜狗 sogou 语音助手 云端 联网", "语音识别用搜狗语音助手，要联网做云端识别。"),
];

/// 一路引擎开关的文案:已知的用表里的,Gateway 里新登记的、表里没有的用 id 兜底(显示名和颜色同 `engines::describe`)。
fn engine_copy(id: &str) -> (String, String, String) {
    match ENGINE_SWITCHES.iter().find(|(known, ..)| *known == id) {
        Some((_, label, words, desc)) => (label.to_string(), words.to_string(), desc.to_string()),
        None => (format!("{} 识别", engines::describe(id).0), id.to_owned(), format!("语音识别用 {id}（Gateway 里登记的后端）。")),
    }
}

/// 没拿到 Gateway 的后端时面板显示的引擎:固定的六个。
fn fallback_engines() -> Vec<String> {
    settings::SPEECH_ENGINE_IDS.iter().map(|s| s.to_string()).collect()
}

/// 已知拼音后端的开关文案:(id, 名字, 搜索词, 说明)。没写的后端用 `pinyin_engine_copy` 兜底。
const PINYIN_ENGINE_SWITCHES: [(&str, &str, &str, &str); 4] = [
    ("doubao", "豆包拼音", "豆包 doubao", "拼音候选里用豆包。"),
    ("sogou", "搜狗拼音", "搜狗 sogou", "拼音候选里用搜狗。"),
    ("wanxiang", "万象拼音", "万象 wanxiang rime 本地 离线", "拼音候选里用万象（librime）。"),
    ("xunfei", "讯飞拼音", "讯飞 xunfei", "拼音候选里用讯飞。"),
];

fn pinyin_engine_copy(id: &str) -> (String, String, String) {
    match PINYIN_ENGINE_SWITCHES.iter().find(|(known, ..)| *known == id) {
        Some((_, label, words, desc)) => (label.to_string(), words.to_string(), desc.to_string()),
        None => (format!("{} 拼音", engines::describe(id).0), id.to_owned(), format!("拼音候选里用 {id}（Gateway 里登记的后端）。")),
    }
}

/// 没拿到 Gateway 的后端时面板显示的拼音后端。
fn fallback_pinyin_engines() -> Vec<String> {
    settings::PINYIN_ENGINE_IDS.iter().map(|s| s.to_string()).collect()
}

const PROFILE_GROUP_NOTE: &str = "每个方案是一组引擎，同时问它们、按简单多数投票合成候选。卡片上的数字来自公开语料上的实验（理想融合），不是线上实测；缺的引擎也能选，Gateway 只用已有的。";

const PINYIN_GROUP_NOTE: &str = "只用打开的后端出候选，至少留一个，改了下一段拼音组合就生效。Gateway 只配了一个后端、或没列出的后端，这里的开关不起作用；连不上 Gateway 时先显示常见的几个。";

const HOTWORDS_GROUP_NOTE: &str = "命令行 pinshuo voice-hotword 改的是同一份。拼音写在行尾也认得,但识别时只用词本身。";
/// 找不到词表目录时词表文件夹那一行写的话,以及添加、删除被拒绝时的原因。
const VOCAB_DIR_MISSING: &str = "（没有词表文件夹：设置环境变量 PINSHUO_VOCABULARY_DIR 指到一个文件夹）";
const TERMS_GROUP_NOTE: &str = "同一个误识别写法对应了两个不同的正确写法时,Gateway 对它不做替换,添加时会提醒。";

const ENGINE_GROUP_NOTE: &str = "只用打开的引擎识别，至少留一个。Gateway 配置里没列出的引擎，打开了也不会出现；连不上 Gateway 时先显示常见的几个。";

const SIZE_CHOICES: [(&str, &str); 3] =[("small", "小"), ("medium", "中"), ("large", "大")];
const POSITION_CHOICES: [(&str, &str); 3] = [("upper-middle", "中上"), ("middle", "居中"), ("lower-middle", "中下")];
/// 拼音输入方式:第一项是默认值。值与 `frontends/core/src/pinyin_input.rs` 认的一致(决策 0046)。
const PINYIN_INPUT_CHOICES: [(&str, &str); 2] = [("classic", "原位输入"), ("panel", "面板输入")];
/// 候选窗样式:第一项是默认值。值与 `frontends/core/src/candidate_ui.rs` 认的一致。
const CANDIDATE_UI_CHOICES: [(&str, &str); 2] = [("custom", "拼说自己的"), ("system", "系统自带")];
/// 候选卡片配色的明暗:第一项是默认值。
const CARD_SCHEME_CHOICES: [(&str, &str); 3] = [("auto", "跟随系统"), ("light", "浅色"), ("dark", "深色")];
const VOLUME_LABELS: [(&str, &str); 3] = [("low", "低"), ("medium", "中"), ("high", "高")];

/// "按住说话"键能选的键:(X11 键名,显示的名字)。键名就是写进 `voice-key` 文件、前端(fcitx5 的 `keySymFromString`、
/// IBus 的 `ibus_keyval_from_name`)认的名字;第一项是默认值。都是平时不单独用的键,不会和打字冲突;
/// 文件里手写别的有效键名也行,面板里显示原样的名字、不选中任何一项。
const VOICE_KEY_CHOICES: [(&str, &str); 8] = [
    ("Alt_R", "右 Alt"),
    ("Control_R", "右 Ctrl"),
    ("Shift_R", "右 Shift"),
    ("Super_R", "右 Super"),
    ("Menu", "菜单键"),
    ("Scroll_Lock", "ScrollLock"),
    ("Pause", "Pause"),
    ("F13", "F13"),
];

/// 快捷键页:(组名, [(键 id, 键帽文字, 名称, 说明)])。键帽文字里 `+` 连接组合键,` / ` 分隔可以互换的几个键。
/// 内容取自 `frontends/core` 的实际按键处理(`voice.rs`、`pinyin.rs`)。
type ShortcutRow = (&'static str, &'static str, &'static str, &'static str);
const SHORTCUTS: &[(&str, &[ShortcutRow])] = &[
    (
        "语音输入",
        &[
            ("voice_key", "右 Alt", "按住说话", "按住开始录音，松开后识别并上屏；很快点一下不算说话。默认是右 Alt，可以在下面换成别的键；换了以后下一次按键就生效，不用重启。环境变量 PINSHUO_VOICE_KEY 优先于这里的选择（它要重启输入法才变），键名写得不对就回到右 Alt。拼音组合中这个键不起作用。"),
            ("voice_cancel", "Esc", "取消这次语音输入", "录音或识别中按下，放弃这一次，什么也不输入。"),
        ],
    ),
    (
        "多路识别的选择卡",
        &[
            ("choice_digit", "1–9", "按数字选定", "几路识别的结果不一致时弹出选择卡，按数字键选第 n 项并上屏；小键盘的数字同样可以。"),
            ("choice_move", "↑ / ↓ / ← / → / Tab", "移动高亮", "↓ → Tab 往后，↑ ← Shift+Tab 往前，移到的那一项高亮。"),
            ("choice_confirm", "Enter", "确认高亮的一项", "小键盘的 Enter 同样可以。"),
            ("choice_cancel", "Esc", "放弃选择", "不选了，这一次语音输入作废。"),
        ],
    ),
    (
        "拼音输入",
        &[
            ("pinyin_letters", "A–Z", "开始组合", "拼说是当前输入法时，输入字母开始拼音组合。"),
            ("pinyin_space", "Space", "选高亮的候选", "组合中按空格，选中当前高亮的候选。"),
            ("pinyin_digit", "1–5", "按数字选候选", "选本页的第 n 个候选；本页没有第 n 个时按键被吞掉，组合不变。"),
            ("pinyin_move", "↑ / ↓", "移动高亮", "在候选之间移动，由 Gateway 决定高亮到哪一个。"),
            ("pinyin_page", "PgUp / PgDn", "翻页", "候选多于一页时翻页。"),
            ("pinyin_cancel", "Esc", "清空组合", "放弃正在输入的拼音。"),
        ],
    ),
    (
        "悬浮工具栏",
        &[
            ("toolbar_drag", "拖动", "移动工具栏", "按住工具栏的抓手拖到想要的位置，松手后记住；拖到另一块屏幕上就留在那块。"),
            ("toolbar_close", "✕", "关闭工具栏", "关掉以后可以在设置的“悬浮工具栏”页再打开。"),
        ],
    ),
    (
        "设置窗口",
        &[
            ("settings_search", "Ctrl+F / /", "搜索设置", "光标跳到左上角的搜索框。"),
            ("settings_escape", "Esc", "清除搜索，再按一次关闭", "有搜索词时先清掉搜索；没有时关闭窗口。"),
            ("settings_nav", "↑ / ↓", "切换页面", "焦点在左边的页面列表时，上下键换页。"),
        ],
    ),
];

/// 主题选择能选的值:`system` 在前,后面是五套主题的 id。
fn theme_ids() -> Vec<&'static str> {
    std::iter::once(theme::THEME_SYSTEM).chain(theme::CARD_THEMES.iter().map(|t| t.id)).collect()
}

/// 全部页面。顺序就是左边页面列表的顺序。
pub fn pages() -> Vec<Page> {
    pages_for(&fallback_engines())
}

/// 注册表,识别引擎开关按 `engines` 生成(Gateway 里有语音能力的后端,或固定列表)。
pub fn pages_for(engines: &[String]) -> Vec<Page> {
    pages_with(engines, &fallback_pinyin_engines(), false)
}

/// 同上,拼音后端的开关也按 `pinyin_engines` 生成(Gateway 里有拼音能力的后端,或固定列表)。
/// `gateway_known` 是这份列表是否来自 Gateway:不是的话方案卡片不说"缺哪几路"(固定列表只是常见后端)。
pub fn pages_with(engines: &[String], pinyin_engines: &[String], gateway_known: bool) -> Vec<Page> {
    let mut voice_size = entry(
        "size",
        "面板大小",
        Control::Choice,
        "PINSHUO_VOICE_SIZE",
        "小是单行胶囊，中和大会在出字时展开成卡片，识别文字在下面自动换行。",
        "语音 面板 浮窗 胶囊 大小 小 中 大 voice size capsule",
    );
    voice_size.preview = "voice-size";
    voice_size.choices = choices(&SIZE_CHOICES);

    let mut position = entry(
        "position",
        "面板位置",
        Control::Choice,
        "PINSHUO_VOICE_POSITION",
        "语音面板在屏幕上方、正中或下方出现；展开的卡片朝远离屏幕边缘的方向长。下次语音输入时生效。",
        "语音 面板 位置 中上 居中 中下 voice position upper middle lower",
    );
    position.preview = "voice-position";
    position.choices = choices(&POSITION_CHOICES);

    let screens = entry(
        "screens",
        "面板屏幕",
        Control::Screens,
        "PINSHUO_VOICE_SCREENS",
        "按先后顺序点选屏幕，语音面板出现在已连接的第一块上；不选则由系统决定。",
        "语音 面板 屏幕 显示器 优先级 顺序 monitor screen display",
    );

    let suffix_enabled = entry(
        "suffix_enabled",
        "添加语音后缀",
        Control::Switch,
        "",
        "在语音识别结果末尾加上括号和说明。关闭后保留已填的内容。",
        "语音 识别 来源 说明 上屏 后缀 voice suffix",
    );
    let mut suffix_text = entry(
        "suffix_text",
        "后缀内容",
        Control::Text,
        "",
        "只填说明文字，不用加括号。留空时不添加后缀。",
        "语音 识别 来源 说明 上屏 后缀 voice suffix",
    );
    suffix_text.extra = json!({ "placeholder": "例如：这段信息来自于语音识别", "preview": true });
    let mut suffix_blacklist = entry(
        "suffix_blacklist",
        "不加后缀的程序",
        Control::Text,
        "",
        "填程序标识，多个用英文逗号隔开，例如：qq,telegram（逗号前后的空格会忽略，不分大小写）。这些程序里语音上屏不加后缀；留空时所有程序都加。程序标识是输入法框架报的名字，如 qq、org.kde.kate、brave-browser。",
        "语音 识别 后缀 黑名单 程序 应用 排除 不加 多个 逗号 qq voice suffix blacklist",
    );
    suffix_blacklist.extra = json!({ "placeholder": "例如：qq,telegram", "preview": false });

    let mut restart_times = entry(
        "restart_times",
        "重启时刻",
        Control::Text,
        "",
        "每天到这个时刻（本机时间），拼说把上游引擎重启一遍，让它们保持健康。写成 HH:MM，多个用英文逗号隔开，最多四个，例如：04:00 或 04:00,16:30。留空表示不定时重启。建议选夜里不用的时候：重启期间那一路引擎暂时不可用。",
        "引擎 定时 重启 维护 健康 时刻 每天 夜里 restart schedule engine maintenance",
    );
    restart_times.extra = json!({ "placeholder": "例如：04:00", "preview": false });
    let mut restart_engines = entry(
        "restart_engines",
        "参与的引擎",
        Control::Text,
        "",
        "填引擎 id，多个用英文逗号隔开，例如：wanxiang,sensevoice。留空时所有已接入监督程序的引擎都参与；还没接入的引擎（旧镜像）会被自动跳过。引擎一个接一个重启，上一个恢复了才轮到下一个。",
        "引擎 定时 重启 维护 参与 id wanxiang sensevoice restart engines",
    );
    restart_engines.extra = json!({ "placeholder": "留空 = 全部", "preview": false });

    let sound_start = entry(
        "sound_start",
        "开始录音提示音",
        Control::Switch,
        "PINSHUO_VOICE_SOUND",
        "按住说话、开始录音时响一声短促的提示音，默认开启。下次语音输入时生效。",
        "语音 提示音 声音 开始 录音 提示 响 静音 sound beep chime start record",
    );
    let sound_done = entry(
        "sound_done",
        "输入完成提示音",
        Control::Switch,
        "PINSHUO_VOICE_SOUND",
        "识别出的文字上屏后响一声提示音，默认开启；失败、取消和没听到都不响。下次语音输入时生效。",
        "语音 提示音 声音 完成 输入完 上屏 提示 响 静音 sound beep chime done finish commit",
    );
    let mut sound_style = entry(
        "sound_style",
        "提示音音色",
        Control::Choice,
        "",
        "开始和完成两个提示音共用的音色，默认木鱼；开始音都不超过 0.2 秒。点一下就能听到。",
        "语音 提示音 声音 音色 风格 木鱼 正弦 水滴 钟琴 气泡 马林巴 轻点 玻璃 五度 sound style tone voice woodblock bell marimba bubble glass tick",
    );
    sound_style.choices = sound::styles().map(|(name, label)| (name.to_owned(), label.to_owned())).collect();
    let mut sound_volume = entry(
        "sound_volume",
        "提示音音量",
        Control::Choice,
        "",
        "提示音自身的响度，和系统音量相乘，默认中。点一下就能听到。",
        "语音 提示音 声音 音量 响度 大声 小声 sound volume loud quiet level",
    );
    sound_volume.choices = choices(&VOLUME_LABELS);

    let mut pinyin_input = entry(
        "pinyin_input",
        "输入方式",
        Control::Choice,
        "",
        "“原位输入”是默认的：拼音直接显示在应用的输入位置。“面板输入”把拼音和汉字放在拼说的候选卡片里，拼音自动按音节切块，点一个字就能单独改它，不用退格删回去；卡片固定在屏幕下半部分、不跟光标。需要候选窗样式是“拼说自己的”，密码框里不生效。下一段输入开始时生效。",
        "拼音 输入方式 面板 面板输入 原位 流式 分段 切块 点击 修改 预编辑 panel classic streaming segment chunk preedit inline",
    );
    pinyin_input.choices = choices(&PINYIN_INPUT_CHOICES);

    let mut candidate_ui = entry(
        "candidate_ui",
        "候选窗样式",
        Control::Choice,
        "",
        "默认用拼说自己的候选卡片，它出现时系统自带的候选窗不再显示；选“系统自带”则只用输入法框架自带的预编辑和候选窗。下一次按键生效。",
        "拼音 候选 候选窗 候选卡片 样式 自定义 系统 自带 原生 默认 candidate window card custom system native default",
    );
    candidate_ui.choices = choices(&CANDIDATE_UI_CHOICES);

    let mut card_theme = entry(
        "candidate_theme",
        "配色主题",
        Control::Themes,
        "",
        "五套主题，每套都有深色和浅色两个版本，成对出现：换明暗不换主题。默认跟随系统配色。只对拼说自己的候选卡片有效。下一次按键生效。",
        "拼音 候选 候选窗 候选卡片 配色 主题 颜色 皮肤 黛青 靛蓝 琥珀 胭脂 苔绿 深色 浅色 theme color palette skin dark light",
    );
    card_theme.choices = std::iter::once((theme::THEME_SYSTEM.to_owned(), "跟随系统".to_owned())).chain(theme::CARD_THEMES.iter().map(|t| (t.id.to_owned(), t.name.to_owned()))).collect();
    let mut card_scheme = entry(
        "candidate_scheme",
        "明暗",
        Control::Choice,
        "",
        "选了深色或浅色就固定用它，不管系统；跟随系统时，系统是深色用深色版，是浅色用浅色版。下一次按键生效。",
        "拼音 候选 候选窗 候选卡片 明暗 深色 浅色 暗色 亮色 夜间 跟随系统 dark light auto scheme mode",
    );
    card_scheme.choices = choices(&CARD_SCHEME_CHOICES);

    let toolbar_switch = entry(
        "toolbar",
        "显示悬浮工具栏",
        Control::Switch,
        "",
        "切到拼说输入法时出现，可以拖到任意位置；也可以点工具栏上的 ✕ 关闭。",
        "工具栏 悬浮 待机 拖动 toolbar floating",
    );

    let mut shortcut_groups = Vec::new();
    for (title, rows) in SHORTCUTS {
        let entries = rows
            .iter()
            .map(|(key, keys, label, desc)| {
                let env = if *key == "voice_key" { "PINSHUO_VOICE_KEY" } else { "" };
                let mut e = entry(&format!("sc_{key}"), label, Control::Shortcut, env, desc, &format!("快捷键 按键 {keys} shortcut key"));
                if *key == "voice_key" {
                    e.choices = choices(&VOICE_KEY_CHOICES);
                    e.keywords.push_str(" 更换 修改 热键 语音 说话 hotkey voice change rebind");
                }
                e
            })
            .collect();
        shortcut_groups.push(group(title, entries));
    }

    let config_dir = entry("config_dir", "配置文件夹", Control::Info, "", "上面的设置都保存在这个文件夹里，可以选中后复制。", "配置 文件夹 路径 保存 config folder path");
    let overrides = entry("overrides", "正在生效的覆盖", Control::Info, "", "环境变量的优先级高于文件里的设置。", "环境变量 覆盖 env override");

    let engine_switches: Vec<Entry> = engines
        .iter()
        .map(|id| {
            let (label, words, desc) = engine_copy(id);
            let mut e = entry(&format!("engine_{id}"), &label, Control::Switch, settings::SPEECH_ENGINES_ENV, &desc, &format!("语音 识别 引擎 开关 多路 对比 {words} engine switch"));
            e.color = engines::describe(id).1; // 和多路识别的通道同一套颜色
            e
        })
        .collect();
    let mut engines_group = group("识别引擎", engine_switches);
    engines_group.note = ENGINE_GROUP_NOTE.into();

    let pinyin_switches: Vec<Entry> = pinyin_engines
        .iter()
        .map(|id| {
            let (label, words, desc) = pinyin_engine_copy(id);
            let mut e = entry(&format!("pinyin_engine_{id}"), &label, Control::Switch, settings::PINYIN_ENGINES_ENV, &desc, &format!("拼音 引擎 后端 开关 启用 禁用 多路 {words} pinyin engine switch"));
            e.color = engines::describe(id).1; // 和候选卡片里各路的颜色同一套
            e
        })
        .collect();
    let mut pinyin_group = group("拼音引擎", pinyin_switches);
    pinyin_group.note = PINYIN_GROUP_NOTE.into();

    let (docs_zh, docs_en) = profiles::docs_urls();
    let mut profile_entry = entry(
        "pinyin_profile",
        "引擎方案",
        Control::Profiles,
        settings::PINYIN_ENGINES_ENV,
        "点一张卡片，下面的拼音引擎开关就换成这一组。",
        "拼音 引擎 方案 预设 一键 切换 均衡 效果优先 首页优先 极速 单引擎 融合 投票 实验 延迟 命中率 文档 profile preset",
    );
    profile_entry.choices = profiles::PROFILES.iter().map(|p| (p.id.to_owned(), p.name.to_owned())).collect();
    profile_entry.extra = json!({
        "profiles": profiles::cards_json(pinyin_engines, gateway_known),
        "docs": { "zh": docs_zh, "en": docs_en },
    });
    let mut profile_group = group("方案", vec![profile_entry]);
    profile_group.note = PROFILE_GROUP_NOTE.into();

    let mut hotwords = entry(
        vocabulary_panel::HOTWORDS,
        "热词",
        Control::List,
        "",
        "说话时容易识别错的词(人名、产品名、术语),写进来识别时会偏向它们。一行一个词,不含空格。",
        "热词 语音 识别 偏向 词表 人名 专有名词 hotword vocabulary bias",
    );
    hotwords.extra = json!({
        "kind": vocabulary_panel::HOTWORDS,
        "placeholder": "输入一个词，回车添加",
        "bulkHint": "一行一个词，可以写 词 拼音；# 之后是注释",
        "bulkExample": "拼说\nHagiCode\n# 这一行是注释",
        "empty": "还没有热词",
    });
    let mut terms = entry(
        vocabulary_panel::TERMS,
        "术语",
        Control::List,
        "",
        "识别出来的文字里,把常被听错的写法换成正确的写法。例如 哈基code → HagiCode。",
        "术语 语音 替换 纠正 误识别 听错 词表 term correct replace",
    );
    terms.extra = json!({
        "kind": vocabulary_panel::TERMS,
        "placeholder": "正确写法",
        "placeholderSecond": "常被听成的写法，几个用逗号分隔",
        "bulkHint": "一行一条：正确写法 | 误识别写法 [| 另一种]；有一行不对就都不添加",
        "bulkExample": "HagiCode | 哈基code | hagi code\nGateway | 盖特维",
        "empty": "还没有术语",
    });
    let mut vocab_dir = entry(
        "vocab_dir",
        "词表文件夹",
        Control::Info,
        "PINSHUO_VOCABULARY_DIR",
        "热词和术语保存在这个文件夹里(hotwords、voice-terms 两个子文件夹),Gateway 和命令行 pinshuo 读写的是同一份。",
        "词表 文件夹 路径 保存 热词 术语 vocabulary folder path",
    );
    vocab_dir.keywords.push_str(" PINSHUO_VOCABULARY_DIR");
    let mut hotwords_group = group("语音热词", vec![hotwords]);
    hotwords_group.note = HOTWORDS_GROUP_NOTE.into();
    let mut terms_group = group("语音术语", vec![terms]);
    terms_group.note = TERMS_GROUP_NOTE.into();

    vec![
        Page {
            id: "voice",
            title: "语音输入",
            summary: "设置语音面板、识别引擎、上屏后缀和提示音。".into(),
            groups: vec![
                group("外观", vec![voice_size]),
                engines_group,
                group("位置", vec![position, screens]),
                group("上屏后缀", vec![suffix_enabled, suffix_text, suffix_blacklist]),
                group("提示音", vec![sound_start, sound_done, sound_style, sound_volume]),
            ],
        },
        Page {
            id: "pinyin",
            title: "拼音输入",
            summary: "用哪几路拼音引擎，打拼音时候选窗怎么显示、用什么配色。".into(),
            groups: vec![profile_group, pinyin_group, group("输入方式", vec![pinyin_input]), group("候选窗", vec![candidate_ui]), group("候选卡片配色", vec![card_theme, card_scheme])],
        },
        Page {
            id: "vocabulary",
            title: "词表",
            summary: "语音识别用的热词和术语。改了下一段语音就生效,不用重启。".into(),
            groups: vec![hotwords_group, terms_group, group("文件", vec![vocab_dir])],
        },
        Page {
            id: "maintenance",
            title: "引擎维护",
            summary: "定时重启上游引擎，让它们保持健康。到点由 Gateway 发起；改了不用重启 Gateway，约十秒内生效。".into(),
            groups: vec![group("定时重启", vec![restart_times, restart_engines])],
        },
        Page { id: "toolbar", title: "悬浮工具栏", summary: "待机时留在屏幕上的小工具栏。".into(), groups: vec![group("显示", vec![toolbar_switch])] },
        Page { id: "shortcuts", title: "快捷键", summary: "拼说用到的按键。“按住说话”的键可以更换，其余的只供查看。".into(), groups: shortcut_groups },
        Page {
            id: "general",
            title: "通用",
            summary: "不属于某一项功能的设置和信息。".into(),
            groups: vec![group("文件", vec![config_dir]), group("环境变量", vec![overrides])],
        },
    ]
}

/// 注册表的 JSON(QML 用)。
pub fn pages_json() -> Value {
    pages_json_for(&fallback_engines())
}

pub fn pages_json_for(engines: &[String]) -> Value {
    pages_json_with(engines, &fallback_pinyin_engines(), false)
}

pub fn pages_json_with(engines: &[String], pinyin_engines: &[String], gateway_known: bool) -> Value {
    Value::Array(
        pages_with(engines, pinyin_engines, gateway_known)
            .iter()
            .map(|p| {
                json!({
                    "id": p.id, "title": p.title, "summary": p.summary,
                    "groups": p.groups.iter().map(|g| json!({
                        "title": g.title, "note": g.note,
                        "entries": g.entries.iter().map(|e| json!({
                            "key": e.key, "label": e.label, "control": e.control.name(), "env": e.env, "desc": e.desc,
                            "keywords": e.keywords, "preview": e.preview, "color": e.color,
                            "swatches": if e.control == Control::Themes { crate::theme::with_loader(|l| l.swatches()) } else { Value::Null },
                            "extra": e.extra,
                            "choices": e.choices.iter().map(|(v, l)| json!({"value": v, "label": l})).collect::<Vec<_>>(),
                        })).collect::<Vec<_>>(),
                    })).collect::<Vec<_>>(),
                })
            })
            .collect(),
    )
}

fn all_entries(engines: &[String]) -> Vec<Entry> {
    all_entries_with(engines, &fallback_pinyin_engines(), false)
}

fn all_entries_with(engines: &[String], pinyin_engines: &[String], gateway_known: bool) -> Vec<Entry> {
    pages_with(engines, pinyin_engines, gateway_known).into_iter().flat_map(|p| p.groups).flat_map(|g| g.entries).collect()
}

// ---------------------------------------------------------------------------------------------------------------------
// 屏幕偏好
// ---------------------------------------------------------------------------------------------------------------------

/// 一块已连接的屏幕,编号从 1 起(与 `--list-screens` 同一套)。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScreenRow {
    pub number: usize,
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub primary: bool,
}

#[derive(Deserialize)]
struct RawScreen {
    name: String,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

/// QML 报来的屏幕(JSON),编号按给出的顺序,第一块是主屏。读不懂是空列表。
pub fn screens_from_json(text: &str) -> Vec<ScreenRow> {
    let raw: Vec<RawScreen> = serde_json::from_str(text).unwrap_or_default();
    raw.into_iter().enumerate().map(|(i, s)| ScreenRow { number: i + 1, name: s.name, x: s.x, y: s.y, width: s.width, height: s.height, primary: i == 0 }).collect()
}

/// 三块虚构的屏幕(与台阶的 `--sample-screens` 相同),在只有一块屏幕的机器上看屏幕图。
pub fn sample_screens() -> Vec<ScreenRow> {
    let mk = |number, name: &str, x, y, width, height| ScreenRow { number, name: name.into(), x, y, width, height, primary: number == 1 };
    vec![mk(1, "DP-1", 0, 0, 2560, 1440), mk(2, "HDMI-A-1", 2560, 180, 1920, 1080), mk(3, "eDP-1", -1920, 360, 1920, 1080)]
}

fn token_matches(token: &str, row: &ScreenRow) -> bool {
    token == row.name || (!token.is_empty() && token.bytes().all(|b| b.is_ascii_digit()) && token.parse::<usize>().ok() == Some(row.number))
}

/// {屏幕编号: 第一个点到它的偏好项的位置(从 1 起)};没人点到的屏幕不在里面。
pub fn screen_ranks(tokens: &[String], rows: &[ScreenRow]) -> HashMap<usize, usize> {
    let mut ranks = HashMap::new();
    for (i, token) in tokens.iter().enumerate() {
        for row in rows {
            if !ranks.contains_key(&row.number) && token_matches(token, row) {
                ranks.insert(row.number, i + 1);
            }
        }
    }
    ranks
}

/// 偏好里的每一项:下标、原文、有没有连着的屏幕对得上、显示的文字(对得上的显示屏幕名,所以数字读作 DP-1)。
pub fn preference_chips(tokens: &[String], rows: &[ScreenRow]) -> Vec<Value> {
    tokens
        .iter()
        .enumerate()
        .map(|(index, token)| {
            let row = rows.iter().find(|r| token_matches(token, r));
            let label = match row {
                Some(r) if !r.name.is_empty() => r.name.clone(),
                Some(r) => r.number.to_string(),
                None => token.clone(),
            };
            json!({"index": index, "token": token, "connected": row.is_some(), "label": label})
        })
        .collect()
}

/// 点了第 `number` 块屏幕之后的偏好文字:偏好里点到它的就拿出来(所有对得上的项),否则按名字加在最后(换了接口位置还是同一块)。
/// 对不上任何已连接屏幕的项原样保留。
pub fn toggle_screen(text: &str, rows: &[ScreenRow], number: usize) -> String {
    let Some(row) = rows.iter().find(|r| r.number == number) else { return text.to_owned() };
    let mut tokens = settings::parse_preference(text);
    if tokens.iter().any(|t| token_matches(t, row)) {
        tokens.retain(|t| !token_matches(t, row));
    } else {
        tokens.push(if row.name.is_empty() { row.number.to_string() } else { row.name.clone() });
    }
    tokens.join(",")
}

/// 去掉偏好里第 `index` 项后的文字(没有这一项就不变)。
pub fn remove_token(text: &str, index: usize) -> String {
    let mut tokens = settings::parse_preference(text);
    if index < tokens.len() {
        tokens.remove(index);
    }
    tokens.join(",")
}

// ---------------------------------------------------------------------------------------------------------------------
// 模型
// ---------------------------------------------------------------------------------------------------------------------

/// 环境变量(只取 `PINSHUO_` 开头的)。测试里传一张表,不碰进程环境。
pub type Env = HashMap<String, String>;

pub fn process_env() -> Env {
    std::env::vars().filter(|(k, _)| k.starts_with("PINSHUO_")).collect()
}

/// 改动之后要由调用方做的事。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    /// 闪一下"已保存"。
    Applied,
    /// 悬浮工具栏的开关变了。
    Toolbar(bool),
    /// 按当前的音色和音量试听。
    Preview,
}

fn display_path(path: &Path) -> String {
    let text = path.to_string_lossy().into_owned();
    match std::env::var("HOME") {
        Ok(home) if !home.is_empty() && (text == home || text.starts_with(&format!("{home}/"))) => format!("~{}", &text[home.len()..]),
        _ => text,
    }
}

pub struct Model {
    base: Option<PathBuf>,
    /// 词表目录(热词、语音术语);`None` 是找不到(Windows 上没设 `PINSHUO_VOCABULARY_DIR`),词表页只读。
    vocabulary: Option<PathBuf>,
    env: Env,
    /// 用虚构的屏幕(`--sample-screens`);这时 QML 报来的屏幕被忽略。
    sample: bool,
    entries: Vec<Entry>,
    /// 面板上显示开关的识别引擎,按显示顺序:Gateway 里有语音能力的后端,或固定列表。
    engines: Vec<String>,
    /// 面板上显示开关的拼音后端,按显示顺序:Gateway 里有拼音能力的后端,或固定列表。
    pinyin_engines: Vec<String>,
    /// `pinyin_engines` 是不是来自 Gateway(false 是固定列表,方案卡片不据此说缺哪几路)。
    pinyin_known: bool,
    values: BTreeMap<String, String>,
    overrides: BTreeMap<String, String>,
    connected: Vec<ScreenRow>,
    notice: String,
    /// 上一次改动失败或被拒绝(决定状态条是红的,直到下一次改动成功)。
    failed: bool,
}

impl Model {
    /// 没有词表目录的模型(测试用;词表页的测试用 `with_vocabulary`)。
    #[cfg(test)]
    pub fn new(base: Option<PathBuf>, env: Env, sample: bool) -> Model {
        Model::with_vocabulary(base, None, env, sample)
    }

    pub fn with_vocabulary(base: Option<PathBuf>, vocabulary: Option<PathBuf>, env: Env, sample: bool) -> Model {
        let mut model = Model {
            base,
            vocabulary,
            env,
            sample,
            entries: all_entries(&fallback_engines()),
            engines: fallback_engines(),
            pinyin_engines: fallback_pinyin_engines(),
            pinyin_known: false,
            values: BTreeMap::new(),
            overrides: BTreeMap::new(),
            connected: Vec::new(),
            notice: String::new(),
            failed: false,
        };
        model.reload();
        model
    }

    /// 换一份识别引擎列表(Gateway 的后端变了)。列表没变返回 false;变了就重建设置项、重读值,返回 true。
    pub fn set_engines(&mut self, engines: Vec<String>) -> bool {
        if engines.is_empty() || engines == self.engines {
            return false;
        }
        self.entries = all_entries_with(&engines, &self.pinyin_engines, self.pinyin_known);
        self.engines = engines;
        self.reload();
        true
    }

    /// 换一份拼音后端列表(Gateway 的后端变了),规则同 `set_engines`。
    pub fn set_pinyin_engines(&mut self, pinyin_engines: Vec<String>) -> bool {
        if pinyin_engines.is_empty() || (self.pinyin_known && pinyin_engines == self.pinyin_engines) {
            return false;
        }
        self.entries = all_entries_with(&self.engines, &pinyin_engines, true);
        self.pinyin_engines = pinyin_engines;
        self.pinyin_known = true;
        self.reload();
        true
    }

    /// 面板的页面注册表(识别引擎和拼音后端的开关都按当前列表)。
    pub fn pages_json(&self) -> Value {
        pages_json_with(&self.engines, &self.pinyin_engines, self.pinyin_known)
    }

    /// 拼音后端的偏好,规则同 `engine_preference`(环境变量 `PINSHUO_PINYIN_ENGINES` 优先,否则 `pinyin-engines` 文件)。
    fn pinyin_preference(&self) -> (Option<Vec<String>>, bool) {
        match self.env_var(settings::PINYIN_ENGINES_ENV).map(settings::parse_pinyin_engines).filter(|list| !list.is_empty()) {
            Some(list) => (Some(list), true),
            None => (settings::pinyin_engines_file(self.base.as_deref()), false),
        }
    }

    /// 识别引擎的偏好:环境变量(解析后不空才算)优先,否则文件;都没有是 None(= Gateway 配置的全部引擎)。
    /// 第二项是它是不是来自环境变量。
    fn engine_preference(&self) -> (Option<Vec<String>>, bool) {
        match self.env_var(settings::SPEECH_ENGINES_ENV).map(settings::parse_speech_engines).filter(|list| !list.is_empty()) {
            Some(list) => (Some(list), true),
            None => (settings::speech_engines_file(self.base.as_deref()), false),
        }
    }

    fn env_var(&self, name: &str) -> Option<&str> {
        self.env.get(name).map(String::as_str)
    }

    /// 一项的当前值和它是不是被环境变量覆盖着。
    fn load(&self, entry: &Entry) -> (String, bool) {
        let base = self.base.as_deref();
        let env_set = !entry.env.is_empty() && self.env_var(entry.env).is_some_and(|v| !v.trim().is_empty());
        match entry.key.as_str() {
            "size" => {
                let from_env = self.env_var("PINSHUO_VOICE_SIZE").and_then(settings::size_index).is_some();
                let index = settings::voice_size(self.env_var("PINSHUO_VOICE_SIZE"), base) as usize;
                (SIZE_CHOICES[index.min(2)].0.to_owned(), from_env)
            }
            "position" => {
                let env = self.env_var("PINSHUO_VOICE_POSITION");
                let from_env = env.and_then(settings::position_index).is_some();
                let name = match settings::voice_position(env, base) {
                    2 => "middle",
                    3 => "lower-middle",
                    _ => "upper-middle",
                };
                (name.to_owned(), from_env)
            }
            "screens" => (settings::voice_screens(self.env_var("PINSHUO_VOICE_SCREENS"), base), env_set),
            "suffix_enabled" | "suffix_text" | "suffix_blacklist" => {
                let setting = match entry.key.as_str() {
                    "suffix_enabled" => VOICE_SUFFIX_ENABLED,
                    "suffix_text" => VOICE_SUFFIX_TEXT,
                    _ => VOICE_SUFFIX_BLACKLIST,
                };
                let value = base.and_then(|dir| Store::new(dir).get(&setting).ok()).map(|v| v.value);
                (value.unwrap_or_else(|| setting.default_value().to_owned()), false)
            }
            "restart_times" | "restart_engines" => {
                let setting = if entry.key == "restart_times" { ENGINE_RESTART_TIMES } else { ENGINE_RESTART_ENGINES };
                let value = base.and_then(|dir| Store::new(dir).get(&setting).ok()).map(|v| v.value);
                (value.unwrap_or_else(|| setting.default_value().to_owned()), false)
            }
            "sound_start" | "sound_done" => {
                let setting = settings::sound_setting(self.env_var("PINSHUO_VOICE_SOUND"), base);
                let kind = if entry.key == "sound_start" { sound::Kind::Start } else { sound::Kind::Done };
                let on = sound::enabled(kind, setting.as_deref());
                ((if on { "on" } else { "off" }).to_owned(), env_set)
            }
            "sound_style" => (settings::choice_word(base, "voice-sound-style", &sound::styles().map(|(n, _)| n).collect::<Vec<_>>(), sound::DEFAULT_STYLE), false),
            "sound_volume" => (settings::choice_word(base, "voice-sound-volume", &sound::VOLUMES.map(|(n, _)| n), sound::DEFAULT_VOLUME), false),
            "pinyin_input" => (settings::choice_word(base, settings::PINYIN_INPUT_FILE, &PINYIN_INPUT_CHOICES.map(|(n, _)| n), PINYIN_INPUT_CHOICES[0].0), false),
            "candidate_ui" => (settings::choice_word(base, settings::CANDIDATE_UI_FILE, &CANDIDATE_UI_CHOICES.map(|(n, _)| n), CANDIDATE_UI_CHOICES[0].0), false),
            "candidate_theme" => (settings::choice_word(base, settings::CARD_THEME_FILE, &theme_ids(), theme::THEME_SYSTEM), false),
            "candidate_scheme" => (settings::choice_word(base, settings::CARD_SCHEME_FILE, &CARD_SCHEME_CHOICES.map(|(n, _)| n), CARD_SCHEME_CHOICES[0].0), false),
            "toolbar" => ((if toolbar::load_enabled(base) { "on" } else { "off" }).to_owned(), false),
            "pinyin_profile" => {
                let (list, from_env) = self.pinyin_preference();
                (list.as_deref().and_then(profiles::matching).map_or(profiles::CUSTOM, |p| p.id).to_owned(), from_env)
            }
            key if key.starts_with("pinyin_engine_") => {
                let (list, from_env) = self.pinyin_preference();
                let id = &key["pinyin_engine_".len()..];
                let on = list.map_or(true, |list| list.iter().any(|x| x == id));
                ((if on { "on" } else { "off" }).to_owned(), from_env)
            }
            key if key.starts_with("engine_") => {
                let (list, from_env) = self.engine_preference();
                let id = &key["engine_".len()..];
                let on = list.map_or(true, |list| list.iter().any(|x| x == id));
                ((if on { "on" } else { "off" }).to_owned(), from_env)
            }
            "sc_voice_key" => settings::voice_key(self.env_var(settings::VOICE_KEY_ENV), base),
            "config_dir" => (base.map(display_path).unwrap_or_else(|| "（没有配置文件夹）".into()), false),
            "vocab_dir" => (self.vocabulary.as_deref().map(display_path).unwrap_or_else(|| VOCAB_DIR_MISSING.into()), env_set),
            key @ (vocabulary_panel::HOTWORDS | vocabulary_panel::TERMS) => {
                let (hotwords, terms) = self.vocabulary_lists();
                ((if key == vocabulary_panel::HOTWORDS { hotwords } else { terms }).to_string(), false)
            }
            "overrides" => (self.overrides_text(), false),
            key if key.starts_with("sc_") => {
                let id = &key[3..];
                let text = SHORTCUTS.iter().flat_map(|(_, rows)| rows.iter()).find(|r| r.0 == id).map(|r| r.1).unwrap_or("");
                (text.to_owned(), false)
            }
            _ => (String::new(), false),
        }
    }

    /// 环境变量覆盖着的项,一行一个 `名字=值`(同一个变量只列一次);一个也没有是"没有"。
    fn overrides_text(&self) -> String {
        let mut lines: Vec<String> = Vec::new();
        for entry in &self.entries {
            if entry.env.is_empty() || entry.key == "overrides" {
                continue;
            }
            // "是否覆盖着"和各项自己的 load 一致:无效的值(比如大小写成 huge)不算覆盖。
            let active = self.load(entry).1;
            if active {
                let line = format!("{}={}", entry.env, self.env_var(entry.env).unwrap_or("").trim());
                if !lines.contains(&line) {
                    lines.push(line);
                }
            }
        }
        if lines.is_empty() {
            "没有".to_owned()
        } else {
            lines.join("\n")
        }
    }

    /// 重新读文件和屏幕,清掉提示。
    pub fn reload(&mut self) {
        self.notice.clear();
        self.failed = false;
        if self.sample {
            self.connected = sample_screens();
        }
        let mut values = BTreeMap::new();
        let mut overrides = BTreeMap::new();
        // "overrides" 要看别的项的覆盖情况,所以放在最后算。
        let entries = self.entries.clone();
        for entry in entries.iter().filter(|e| e.key != "overrides") {
            let (value, from_env) = self.load(entry);
            if from_env {
                overrides.insert(entry.key.clone(), value.clone());
            }
            values.insert(entry.key.clone(), value);
        }
        values.insert("overrides".into(), self.overrides_text());
        self.values = values;
        self.overrides = overrides;
    }

    /// QML 看到的屏幕变了(或第一次报来)。用虚构屏幕时忽略。
    pub fn set_connected_screens(&mut self, rows: Vec<ScreenRow>) {
        if !self.sample {
            self.connected = rows;
        }
    }

    pub fn value(&self, key: &str) -> Option<&str> {
        self.values.get(key).map(String::as_str)
    }

    #[cfg(test)]
    pub fn is_overridden(&self, key: &str) -> bool {
        self.overrides.contains_key(key)
    }

    pub fn notice(&self) -> &str {
        &self.notice
    }

    pub fn failed(&self) -> bool {
        self.failed
    }

    /// 当前屏幕的优先顺序文字。
    fn preference_text(&self) -> String {
        self.values.get("screens").cloned().unwrap_or_default()
    }

    pub fn values_json(&self) -> Value {
        json!(self.values)
    }

    pub fn overrides_json(&self) -> Value {
        json!(self.overrides)
    }

    pub fn screens_json(&self) -> Value {
        let ranks = screen_ranks(&settings::parse_preference(&self.preference_text()), &self.connected);
        Value::Array(
            self.connected
                .iter()
                .map(|r| {
                    let mark = if r.primary { "  （主屏）" } else { "" };
                    json!({
                        "number": r.number, "name": r.name, "x": r.x, "y": r.y, "width": r.width, "height": r.height, "primary": r.primary,
                        "label": format!("{}  {}  {}×{}{}", r.number, r.name, r.width, r.height, mark),
                        "rank": ranks.get(&r.number).copied().unwrap_or(0),
                    })
                })
                .collect(),
        )
    }

    pub fn screen_order_json(&self) -> Value {
        Value::Array(preference_chips(&settings::parse_preference(&self.preference_text()), &self.connected))
    }

    fn fail(&mut self, key: &str, e: impl std::fmt::Display) -> Vec<Effect> {
        self.notice = format!("保存失败：{e}");
        self.failed = true;
        eprintln!("pinshuo-ui: 设置 {key} 保存失败: {e}");
        Vec::new()
    }

    /// 这次改动不能做(不是写文件失败):什么也不写,状态条说明原因。
    fn refuse(&mut self, why: &str) -> Vec<Effect> {
        self.notice = why.to_owned();
        self.failed = true;
        Vec::new()
    }

    /// 一路识别引擎的开关。文件里的列表(没有文件就是面板上显示的全部引擎)加上或去掉这一路,按固定顺序写回去,未知 id 保留在后面。
    /// 环境变量设着时不写(开关显示环境变量的值);去掉以后一路都不剩就拒绝。
    fn set_engine(&mut self, id: &str, on: bool) -> Vec<Effect> {
        if self.engine_preference().1 {
            return self.refuse("识别引擎由环境变量 PINSHUO_SPEECH_ENGINES 决定，这里改不了；去掉环境变量后再改");
        }
        let mut list = settings::speech_engines_file(self.base.as_deref()).unwrap_or_else(|| self.engines.clone());
        list.retain(|x| x.as_str() != id);
        if on {
            list.push(id.to_owned());
        }
        if list.is_empty() {
            return self.refuse("至少留一路识别引擎；要关掉这一路，先打开别的");
        }
        let text = settings::format_speech_engines(&list, &self.engines);
        match self.write_file(settings::SPEECH_ENGINES_FILE, &format!("{text}\n")) {
            Err(e) => self.fail("engines", e),
            Ok(()) => {
                self.notice = "已保存".into();
                self.failed = false;
                for known in &self.engines {
                    let on = list.iter().any(|x| x == known);
                    self.values.insert(format!("engine_{known}"), (if on { "on" } else { "off" }).to_owned());
                }
                vec![Effect::Applied]
            }
        }
    }

    /// 一路拼音后端的开关:规则同 `set_engine`,写的是 `pinyin-engines`。下一段拼音组合就生效(前端每个按键都重读)。
    fn set_pinyin_engine(&mut self, id: &str, on: bool) -> Vec<Effect> {
        if self.pinyin_preference().1 {
            return self.refuse("拼音后端由环境变量 PINSHUO_PINYIN_ENGINES 决定，这里改不了；去掉环境变量后再改");
        }
        let mut list = settings::pinyin_engines_file(self.base.as_deref()).unwrap_or_else(|| self.pinyin_engines.clone());
        list.retain(|x| x.as_str() != id);
        if on {
            list.push(id.to_owned());
        }
        if list.is_empty() {
            return self.refuse("至少留一路拼音后端；要关掉这一路，先打开别的");
        }
        self.save_pinyin_engines(&list)
    }

    /// 把拼音后端列表写进文件,再同步各开关和方案卡片的当前值。
    fn save_pinyin_engines(&mut self, list: &[String]) -> Vec<Effect> {
        let text = settings::format_pinyin_engines(list, &self.pinyin_engines);
        match self.write_file(settings::PINYIN_ENGINES_FILE, &format!("{text}\n")) {
            Err(e) => self.fail("pinyin_engines", e),
            Ok(()) => {
                self.notice = "已保存".into();
                self.failed = false;
                for known in &self.pinyin_engines {
                    let on = list.iter().any(|x| x == known);
                    self.values.insert(format!("pinyin_engine_{known}"), (if on { "on" } else { "off" }).to_owned());
                }
                let profile = profiles::matching(list).map_or(profiles::CUSTOM, |p| p.id);
                self.values.insert("pinyin_profile".into(), profile.to_owned());
                vec![Effect::Applied]
            }
        }
    }

    /// 选一个内置方案:把方案的引擎列表整个写进 `pinyin-engines`(原来的列表不保留)。方案里的引擎 Gateway 没有登记也照写:
    /// Gateway 只用偏好与已登记后端的交集,交集为空或全连不上时忽略偏好,所以不会打不出字;缺哪几路卡片上写明。
    /// 环境变量设着时不写。
    fn set_pinyin_profile(&mut self, id: &str) -> Vec<Effect> {
        let Some(profile) = profiles::find(id) else { return Vec::new() };
        if self.pinyin_preference().1 {
            return self.refuse("拼音后端由环境变量 PINSHUO_PINYIN_ENGINES 决定，这里改不了；去掉环境变量后再改");
        }
        self.save_pinyin_engines(&profile.engine_list())
    }

    /// 词表页的两份列表(JSON)。没有词表目录或读不了是两份空的(读不了的原因写进标准错误,不进界面:名字是用户的数据,错误里没有词)。
    fn vocabulary_lists(&self) -> (Value, Value) {
        let Some(dir) = &self.vocabulary else { return (json!([]), json!([])) };
        let (hotwords, terms, error) = vocabulary_panel::lists_json(&pinshuo_config::vocabulary::Vocabulary::new(dir));
        if let Some(error) = error {
            eprintln!("pinshuo-ui: 读词表失败: {error}");
        }
        (hotwords, terms)
    }

    /// 词表页上的一次写操作:没有词表目录就拒绝,否则交给 `vocabulary_panel`,再按结果更新状态条和两份列表。
    fn vocabulary_edit(&mut self, op: impl FnOnce(&pinshuo_config::vocabulary::Vocabulary) -> vocabulary_panel::Outcome) -> Vec<Effect> {
        let Some(dir) = self.vocabulary.clone() else { return self.refuse(VOCAB_DIR_MISSING) };
        let outcome = op(&pinshuo_config::vocabulary::Vocabulary::new(dir));
        // 不管成没成功都重读:删除时别处已经改过、批量添加写了一半,面板都该显示文件里现在的样子。
        let (hotwords, terms) = self.vocabulary_lists();
        self.values.insert(vocabulary_panel::HOTWORDS.into(), hotwords.to_string());
        self.values.insert(vocabulary_panel::TERMS.into(), terms.to_string());
        match outcome.message {
            None => {
                self.notice = "已保存".into();
                self.failed = false;
            }
            Some(message) => {
                self.notice = message;
                self.failed = true;
            }
        }
        if outcome.saved {
            vec![Effect::Applied]
        } else {
            Vec::new()
        }
    }

    /// 词表页添加一条:热词用 `first`;术语 `first` 是正确写法、`second` 是误识别写法。不认识的键什么也不做。
    pub fn vocab_add(&mut self, key: &str, first: &str, second: &str) -> Vec<Effect> {
        match key {
            vocabulary_panel::HOTWORDS => self.vocabulary_edit(|v| vocabulary_panel::add_hotword(v, first)),
            vocabulary_panel::TERMS => self.vocabulary_edit(|v| vocabulary_panel::add_term(v, first, second)),
            _ => Vec::new(),
        }
    }

    /// 词表页删一条:热词按词;术语按正确写法,`sub` 非空只删这个误识别写法。
    pub fn vocab_remove(&mut self, key: &str, id: &str, sub: &str) -> Vec<Effect> {
        match key {
            vocabulary_panel::HOTWORDS => self.vocabulary_edit(|v| vocabulary_panel::remove_hotword(v, id)),
            vocabulary_panel::TERMS => self.vocabulary_edit(|v| vocabulary_panel::remove_term(v, id, (!sub.is_empty()).then_some(sub))),
            _ => Vec::new(),
        }
    }

    /// 词表页批量添加:整体校验,有错就一条都不写。
    pub fn vocab_import(&mut self, key: &str, text: &str) -> Vec<Effect> {
        if key != vocabulary_panel::HOTWORDS && key != vocabulary_panel::TERMS {
            return Vec::new();
        }
        self.vocabulary_edit(|v| vocabulary_panel::import(v, key, text))
    }

    fn write_file(&self, name: &str, text: &str) -> Result<(), String> {
        let base = self.base.as_deref().ok_or("没有配置文件夹")?;
        settings::write_text_atomic(&base.join(name), text).map_err(|e| e.to_string())
    }

    /// 用户改了一个设置。不认识的键、选项里没有的值都不处理(什么也不写)。
    pub fn set_value(&mut self, key: &str, value: &str) -> Vec<Effect> {
        let Some(entry) = self.entries.iter().find(|e| e.key == key) else { return Vec::new() };
        let valid = match entry.control {
            Control::Choice | Control::Themes | Control::Profiles => entry.choices.iter().any(|(v, _)| v == value),
            Control::Switch => value == "on" || value == "off",
            Control::Text => true,
            // 快捷键行只有带选项的(按住说话)才能改。
            Control::Shortcut => entry.choices.iter().any(|(v, _)| v == value),
            _ => false,
        };
        if !valid {
            return Vec::new();
        }
        if key == "pinyin_profile" {
            return self.set_pinyin_profile(value);
        }
        if let Some(id) = key.strip_prefix("pinyin_engine_") {
            return self.set_pinyin_engine(id, value == "on");
        }
        if let Some(id) = key.strip_prefix("engine_") {
            return self.set_engine(id, value == "on");
        }
        let mut effects = Vec::new();
        let mut voice_key_notice = false;
        let value = if entry.control == Control::Text { value.trim() } else { value };
        let saved = match key {
            "size" => self.write_file("voice-size", &format!("{value}\n")),
            "position" => self.write_file("voice-position", &format!("{value}\n")),
            "suffix_enabled" | "suffix_text" | "suffix_blacklist" => {
                let Some(base) = &self.base else { return self.fail(key, "没有配置文件夹") };
                let store = Store::new(base);
                let result = if key == "suffix_enabled" {
                    store.set(&VOICE_SUFFIX_ENABLED, value).map(|_| ())
                } else {
                    let setting = if key == "suffix_text" { VOICE_SUFFIX_TEXT } else { VOICE_SUFFIX_BLACKLIST };
                    if value.is_empty() {
                        store.unset(&setting).map(|_| ())
                    } else {
                        store.set(&setting, value).map(|_| ())
                    }
                };
                match result {
                    Err(pinshuo_config::ConfigError::InvalidValue { .. }) => {
                        return self.refuse(if key == "suffix_blacklist" { "程序标识只能填写一行，用逗号分隔" } else { "后缀只能填写单行文字" })
                    }
                    other => other.map_err(|e| e.to_string()),
                }
            }
            "restart_times" | "restart_engines" => {
                let Some(base) = &self.base else { return self.fail(key, "没有配置文件夹") };
                let store = Store::new(base);
                let setting = if key == "restart_times" { ENGINE_RESTART_TIMES } else { ENGINE_RESTART_ENGINES };
                let result = if value.is_empty() { store.unset(&setting).map(|_| ()) } else { store.set(&setting, value).map(|_| ()) };
                match result {
                    Err(pinshuo_config::ConfigError::InvalidValue { .. }) => {
                        return self.refuse(if key == "restart_times" {
                            "时刻要写成 HH:MM（本机时间），多个用逗号隔开，最多四个"
                        } else {
                            "引擎 id 只能含字母、数字、下划线和短横线，多个用逗号隔开"
                        })
                    }
                    other => other.map_err(|e| e.to_string()),
                }
            }
            "sound_start" => self.write_file("voice-sound-start", &format!("{value}\n")),
            "sound_done" => self.write_file("voice-sound-done", &format!("{value}\n")),
            "sound_style" => {
                effects.push(Effect::Preview);
                self.write_file("voice-sound-style", &format!("{value}\n"))
            }
            "sound_volume" => {
                effects.push(Effect::Preview);
                self.write_file("voice-sound-volume", &format!("{value}\n"))
            }
            "pinyin_input" => self.write_file(settings::PINYIN_INPUT_FILE, &format!("{value}\n")),
            "candidate_ui" => self.write_file(settings::CANDIDATE_UI_FILE, &format!("{value}\n")),
            "candidate_theme" => self.write_file(settings::CARD_THEME_FILE, &format!("{value}\n")),
            "candidate_scheme" => self.write_file(settings::CARD_SCHEME_FILE, &format!("{value}\n")),
            "sc_voice_key" => {
                let result = self.write_file(settings::VOICE_KEY_FILE, &format!("{value}\n"));
                if result.is_ok() {
                    // 前端每次按键最多隔一秒再读这个键,所以要说清什么时候生效。
                    voice_key_notice = true;
                }
                result
            }
            "toolbar" => {
                effects.push(Effect::Toolbar(value == "on"));
                toolbar::save_enabled(self.base.as_deref(), value == "on").map_err(|e| e.to_string())
            }
            _ => return Vec::new(),
        };
        match saved {
            Err(e) => self.fail(key, e),
            Ok(()) => {
                self.notice = if voice_key_notice { "已保存，下一次按键就生效".into() } else { "已保存".into() };
                self.failed = false;
                if !self.overrides.contains_key(key) {
                    // 环境变量覆盖着的项,生效的值还是环境变量的。
                    self.values.insert(key.to_owned(), value.to_owned());
                }
                let mut all = vec![Effect::Applied];
                all.extend(effects);
                all
            }
        }
    }

    /// 屏幕偏好存成 `text`;环境变量覆盖着时生效的值不变。空文字就删掉文件(回到由系统决定)。
    fn save_screens(&mut self, text: &str) -> Vec<Effect> {
        let result = match self.base.as_deref() {
            None => Err("没有配置文件夹".to_owned()),
            Some(base) if text.is_empty() => match std::fs::remove_file(base.join("voice-screen")) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(e.to_string()),
            },
            Some(_) => self.write_file("voice-screen", &format!("{text}\n")),
        };
        match result {
            Err(e) => self.fail("screens", e),
            Ok(()) => {
                self.notice = "已保存".into();
                self.failed = false;
                if !self.overrides.contains_key("screens") {
                    self.values.insert("screens".into(), text.to_owned());
                }
                vec![Effect::Applied]
            }
        }
    }

    /// 屏幕图上点了一块屏幕。环境变量覆盖着时忽略。
    pub fn toggle_screen(&mut self, number: usize) -> Vec<Effect> {
        if self.overrides.contains_key("screens") {
            return Vec::new();
        }
        let text = toggle_screen(&self.preference_text(), &self.connected, number);
        self.save_screens(&text)
    }

    pub fn remove_screen_token(&mut self, index: usize) -> Vec<Effect> {
        if self.overrides.contains_key("screens") {
            return Vec::new();
        }
        let text = remove_token(&self.preference_text(), index);
        self.save_screens(&text)
    }

    pub fn clear_screens(&mut self) -> Vec<Effect> {
        if self.overrides.contains_key("screens") {
            return Vec::new();
        }
        self.save_screens("")
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// 快照模式的参数
// ---------------------------------------------------------------------------------------------------------------------

/// `--settings-snapshot <目录>`、`--settings-snapshot=<目录>`,或环境变量 `PINSHUO_UI_SETTINGS_SNAPSHOT`(参数优先);空串不算。
pub fn snapshot_dir_from(args: &[String], env: Option<&str>) -> Option<PathBuf> {
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        if arg == "--settings-snapshot" {
            return it.next().filter(|d| !d.is_empty()).map(PathBuf::from);
        }
        if let Some(dir) = arg.strip_prefix("--settings-snapshot=") {
            return (!dir.is_empty()).then(|| PathBuf::from(dir));
        }
    }
    env.filter(|d| !d.is_empty()).map(PathBuf::from)
}

/// `--sample-screens` 或环境变量 `PINSHUO_UI_SAMPLE_SCREENS` 非空。
pub fn sample_screens_from(args: &[String], env: Option<&str>) -> bool {
    args.iter().any(|a| a == "--sample-screens") || env.is_some_and(|v| !v.is_empty())
}

// ---------------------------------------------------------------------------------------------------------------------
// 桥
// ---------------------------------------------------------------------------------------------------------------------

pub struct SettingsBridgeRust {
    requested: bool,
    page: QString,
    open_count: i32,
    pages_json: QString,
    values_json: QString,
    overrides_json: QString,
    screens_json: QString,
    screen_order_json: QString,
    notice: QString,
    failed: bool,
    applied_count: i32,
    snapshot_dir: QString,
    model: Model,
    preview: Option<sound::Preview>,
    snapshot: Option<PathBuf>,
}

impl Default for SettingsBridgeRust {
    fn default() -> Self {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let snapshot = snapshot_dir_from(&args, std::env::var("PINSHUO_UI_SETTINGS_SNAPSHOT").ok().as_deref());
        let sample = sample_screens_from(&args, std::env::var("PINSHUO_UI_SAMPLE_SCREENS").ok().as_deref());
        // 快照模式不碰真实配置:读写快照目录里的 config/,也不试听。
        let base = match &snapshot {
            Some(dir) => {
                let base = dir.join("config");
                let _ = std::fs::create_dir_all(&base);
                Some(base)
            }
            None => settings::config_dir(),
        };
        // 词表目录:快照模式读写快照目录里的 vocabulary/,否则同 Gateway 和命令行(`PINSHUO_VOCABULARY_DIR`、XDG 数据目录)。
        let vocabulary = match &snapshot {
            Some(dir) => Some(dir.join("vocabulary")),
            None => pinshuo_config::paths::vocabulary_dir(),
        };
        let mut model = Model::with_vocabulary(base, vocabulary, process_env(), sample);
        // 辅助进程先收到过 Gateway 的状态、面板后创建:直接用已知的后端。
        if let Some(engines) = gateway_engines() {
            model.set_engines(engines);
        }
        if let Some(engines) = gateway_pinyin_engines() {
            model.set_pinyin_engines(engines);
        }
        // 快照模式没有 Gateway:用环境变量给一份虚构的拼音后端列表,方案卡片才能画出"缺哪几路"。
        if snapshot.is_some() {
            if let Some(list) = std::env::var(SAMPLE_PINYIN_BACKENDS_ENV).ok().map(|v| settings::parse_pinyin_engines(&v)).filter(|l| !l.is_empty()) {
                model.set_pinyin_engines(list);
            }
        }
        let q = |v: Value| QString::from(v.to_string().as_str());
        SettingsBridgeRust {
            requested: false,
            page: QString::default(),
            open_count: 0,
            pages_json: q(model.pages_json()),
            values_json: q(model.values_json()),
            overrides_json: q(model.overrides_json()),
            screens_json: q(model.screens_json()),
            screen_order_json: q(model.screen_order_json()),
            notice: QString::default(),
            failed: false,
            applied_count: 0,
            snapshot_dir: snapshot.as_ref().map(|d| QString::from(d.to_string_lossy().as_ref())).unwrap_or_default(),
            preview: snapshot.is_none().then(|| sound::Player::from_env().preview()),
            snapshot,
            model,
        }
    }
}

static HANDLE: OnceLock<Mutex<CxxQtThread<qobject::SettingsBridge>>> = OnceLock::new();

impl qobject::SettingsBridge {
    pub fn start(mut self: Pin<&mut Self>) {
        let _ = HANDLE.set(Mutex::new(self.qt_thread()));
        // 补上"对象已创建、HANDLE 还没设"这段时间里到的 Gateway 状态:辅助进程刚启动时前端马上推状态,
        // 那一次 `apply_overview` 只记进静态变量、没有句柄可排队,之后列表不变就不会再通知,面板会一直停在固定列表上。
        // 先设句柄、后读静态变量,与 `apply_overview` 的"先写静态变量、后取句柄"配对,两种先后都不会漏。
        if let Some(engines) = gateway_engines() {
            self.as_mut().set_engines(engines);
        }
        if let Some(engines) = gateway_pinyin_engines() {
            self.as_mut().set_pinyin_engines(engines);
        }
        // 面板还没起来时到的请求(辅助进程刚启动、前端马上发了 OpenSettings)留在 PENDING 里,现在补上。
        deliver_pending();
    }

    /// 把模型的状态交给 QML。
    fn publish(mut self: Pin<&mut Self>) {
        let q = |v: Value| QString::from(v.to_string().as_str());
        let (values, overrides, screens, order, notice, failed) = {
            let m = &self.rust().model;
            (q(m.values_json()), q(m.overrides_json()), q(m.screens_json()), q(m.screen_order_json()), QString::from(m.notice()), m.failed())
        };
        self.as_mut().set_values_json(values);
        self.as_mut().set_overrides_json(overrides);
        self.as_mut().set_screens_json(screens);
        self.as_mut().set_screen_order_json(order);
        self.as_mut().set_notice(notice);
        self.as_mut().set_failed(failed);
    }

    /// 执行 `Model` 返回的副作用,然后把状态交给 QML。
    fn apply(mut self: Pin<&mut Self>, effects: Vec<Effect>) {
        for effect in effects {
            match effect {
                Effect::Applied => {
                    let n = *self.applied_count() + 1;
                    self.as_mut().set_applied_count(n);
                }
                Effect::Toolbar(on) => toolbar::set_enabled(on),
                Effect::Preview => {
                    let m = &self.rust().model;
                    if let Some(preview) = &self.rust().preview {
                        preview.play(m.value("sound_style").unwrap_or(sound::DEFAULT_STYLE), m.value("sound_volume").unwrap_or(sound::DEFAULT_VOLUME));
                    }
                }
            }
        }
        self.publish();
    }

    /// Gateway 的语音后端变了:重建识别引擎开关(列表真变了才动),把页面和值交给 QML。
    fn set_engines(mut self: Pin<&mut Self>, engines: Vec<String>) {
        let changed = self.as_mut().rust_mut().model.set_engines(engines);
        if changed {
            let pages = QString::from(self.rust().model.pages_json().to_string().as_str());
            self.as_mut().set_pages_json(pages);
            self.publish();
        }
    }

    /// Gateway 的拼音后端变了:重建拼音引擎开关,规则同 `set_engines`。
    fn set_pinyin_engines(mut self: Pin<&mut Self>, engines: Vec<String>) {
        let changed = self.as_mut().rust_mut().model.set_pinyin_engines(engines);
        if changed {
            let pages = QString::from(self.rust().model.pages_json().to_string().as_str());
            self.as_mut().set_pages_json(pages);
            self.publish();
        }
    }

    pub fn reload(mut self: Pin<&mut Self>, screens: &QString) {
        let rows = screens_from_json(&screens.to_string());
        {
            let mut rust = self.as_mut().rust_mut();
            rust.model.set_connected_screens(rows);
            rust.model.reload();
        }
        self.publish();
    }

    pub fn set_value(mut self: Pin<&mut Self>, key: &QString, value: &QString) {
        let effects = self.as_mut().rust_mut().model.set_value(&key.to_string(), &value.to_string());
        self.apply(effects);
    }

    pub fn toggle_screen(mut self: Pin<&mut Self>, number: i32) {
        let effects = self.as_mut().rust_mut().model.toggle_screen(number.max(0) as usize);
        self.apply(effects);
    }

    pub fn remove_screen_token(mut self: Pin<&mut Self>, index: i32) {
        let effects = self.as_mut().rust_mut().model.remove_screen_token(index.max(0) as usize);
        self.apply(effects);
    }

    pub fn clear_screens(mut self: Pin<&mut Self>) {
        let effects = self.as_mut().rust_mut().model.clear_screens();
        self.apply(effects);
    }

    pub fn vocab_add(mut self: Pin<&mut Self>, key: &QString, first: &QString, second: &QString) {
        let effects = self.as_mut().rust_mut().model.vocab_add(&key.to_string(), &first.to_string(), &second.to_string());
        self.apply(effects);
    }

    pub fn vocab_remove(mut self: Pin<&mut Self>, key: &QString, id: &QString, sub: &QString) {
        let effects = self.as_mut().rust_mut().model.vocab_remove(&key.to_string(), &id.to_string(), &sub.to_string());
        self.apply(effects);
    }

    pub fn vocab_import(mut self: Pin<&mut Self>, key: &QString, text: &QString) {
        let effects = self.as_mut().rust_mut().model.vocab_import(&key.to_string(), &text.to_string());
        self.apply(effects);
    }

    pub fn write_snapshot_file(&self, name: &QString, text: &QString) {
        let Some(dir) = &self.rust().snapshot else { return };
        let name = name.to_string();
        if name.is_empty() || name.contains('/') || name.contains("..") {
            return;
        }
        let _ = std::fs::write(dir.join(name), text.to_string());
    }
}

/// 最近一次从 Gateway 得到的、有语音能力的后端(按 Gateway 配置的顺序)。没有收到过就是 None,面板用固定列表。
/// 只在 Gateway 在线且报了至少一个语音后端时更新:Gateway 暂时断开不会让开关消失。
static GATEWAY_ENGINES: Mutex<Option<Vec<String>>> = Mutex::new(None);

fn gateway_engines() -> Option<Vec<String>> {
    GATEWAY_ENGINES.lock().unwrap().clone()
}

/// 同上,有拼音能力的后端。
static GATEWAY_PINYIN_ENGINES: Mutex<Option<Vec<String>>> = Mutex::new(None);

fn gateway_pinyin_engines() -> Option<Vec<String>> {
    GATEWAY_PINYIN_ENGINES.lock().unwrap().clone()
}

/// 从 `ServiceOverview` 里取有语音能力的后端 id,Gateway 的顺序,去重。Gateway 不在线、没有后端列表(老的 Gateway)
/// 或没有语音后端时返回 None,表示"这份状态说明不了什么,保持原样"。
pub fn speech_backends(overview: &pinshuo_proto::ui::ServiceOverview) -> Option<Vec<String>> {
    backends_with(overview, pinshuo_proto::client::Capability::Speech)
}

/// 同上,有拼音能力的后端。
pub fn pinyin_backends(overview: &pinshuo_proto::ui::ServiceOverview) -> Option<Vec<String>> {
    backends_with(overview, pinshuo_proto::client::Capability::Pinyin)
}

fn backends_with(overview: &pinshuo_proto::ui::ServiceOverview, capability: pinshuo_proto::client::Capability) -> Option<Vec<String>> {
    use pinshuo_proto::ui::GatewayLink;
    if overview.gateway != GatewayLink::Connected as i32 {
        return None;
    }
    let mut ids: Vec<String> = Vec::new();
    for backend in overview.backends.iter().filter(|b| b.capabilities.contains(&(capability as i32))) {
        let id = if backend.backend_id.is_empty() { backend.engine_id.as_str() } else { backend.backend_id.as_str() };
        // 与 `speech-engines` 文件认的写法一致:只有字母、数字、`_`、`-` 的 id 才能写进去。
        let valid = !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        if valid && !ids.iter().any(|x| x == id) {
            ids.push(id.to_owned());
        }
    }
    (!ids.is_empty()).then_some(ids)
}

/// 快照模式用的虚构拼音后端列表(逗号分隔),写法同 `PINSHUO_PINYIN_ENGINES`。只在 `--settings-snapshot` 时读。
const SAMPLE_PINYIN_BACKENDS_ENV: &str = "PINSHUO_UI_SAMPLE_PINYIN_BACKENDS";

/// 前端发来的 Gateway 状态:语音后端有变化就让设置面板重建识别引擎开关。可从任意线程调用。
pub fn apply_overview(overview: &pinshuo_proto::ui::ServiceOverview) {
    if let Some(engines) = speech_backends(overview) {
        let changed = {
            let mut known = GATEWAY_ENGINES.lock().unwrap();
            let changed = known.as_ref() != Some(&engines);
            if changed {
                *known = Some(engines.clone());
            }
            changed
        };
        // 面板还没起来:创建时从 GATEWAY_ENGINES 取
        if let (true, Some(handle)) = (changed, HANDLE.get()) {
            let _ = handle.lock().unwrap().queue(move |obj| obj.set_engines(engines));
        }
    }
    if let Some(engines) = pinyin_backends(overview) {
        let changed = {
            let mut known = GATEWAY_PINYIN_ENGINES.lock().unwrap();
            let changed = known.as_ref() != Some(&engines);
            if changed {
                *known = Some(engines.clone());
            }
            changed
        };
        if let (true, Some(handle)) = (changed, HANDLE.get()) {
            let _ = handle.lock().unwrap().queue(move |obj| obj.set_pinyin_engines(engines));
        }
    }
}

/// 打开设置面板;`page` 是页面 id,空表示上次的或第一页。面板已开则带到前面。
pub fn request_open(page: String) {
    *PENDING.lock().unwrap() = Some(page);
    deliver_pending();
}

/// 还没交出去的打开请求(最后一个有效)。`start` 和 `request_open` 谁先看到谁交,`take` 保证只交一次。
static PENDING: Mutex<Option<String>> = Mutex::new(None);

fn deliver_pending() {
    let Some(handle) = HANDLE.get() else { return };
    let Some(page) = PENDING.lock().unwrap().take() else { return };
    let _ = handle.lock().unwrap().queue(move |mut obj| {
        obj.as_mut().set_page(QString::from(page.as_str()));
        let n = *obj.open_count() + 1;
        obj.as_mut().set_open_count(n); // 每次请求加一:QML 监听它,面板已开时也能再次带到前面
        obj.as_mut().set_requested(true);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> Env {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    fn model_in(dir: &Path, pairs: &[(&str, &str)]) -> Model {
        Model::new(Some(dir.to_path_buf()), env(pairs), true)
    }

    fn file(dir: &Path, name: &str) -> Option<String> {
        std::fs::read_to_string(dir.join(name)).ok()
    }

    #[test]
    fn registry_has_the_seven_pages_unique_keys_and_valid_controls() {
        let pages = pages();
        assert_eq!(pages.iter().map(|p| p.id).collect::<Vec<_>>(), ["voice", "pinyin", "vocabulary", "maintenance", "toolbar", "shortcuts", "general"], "与 protocol/ui 里 OpenSettings 的页面 id 一致");
        let entries = all_entries(&fallback_engines());
        let mut keys: Vec<&str> = entries.iter().map(|e| e.key.as_str()).collect();
        keys.sort_unstable();
        let n = keys.len();
        keys.dedup();
        assert_eq!(keys.len(), n, "键不能重复");
        for e in &entries {
            assert!(!e.label.is_empty() && !e.desc.is_empty() && !e.keywords.is_empty(), "{}", e.key);
            match e.control {
                Control::Choice => assert!(e.choices.len() >= 2, "{}：分段选择至少两项", e.key),
                Control::Themes => assert_eq!(e.choices.len(), 6, "{}：跟随系统加五套主题", e.key),
                Control::Profiles => assert_eq!(e.choices.len(), profiles::PROFILES.len(), "{}：每个内置方案一项", e.key),
                // 快捷键行只有"按住说话"带选项(换键用)。
                Control::Shortcut if e.key == "sc_voice_key" => assert_eq!(e.choices.len(), VOICE_KEY_CHOICES.len(), "{}", e.key),
                _ => assert!(e.choices.is_empty(), "{}", e.key),
            }
            assert!(matches!(e.preview, "" | "voice-size" | "voice-position"));
        }
        // 大小、位置各三档,音色九种,音量三档。
        let find = |k: &str| entries.iter().find(|e| e.key == k).unwrap();
        assert_eq!(find("size").choices.len(), 3);
        assert_eq!(find("position").choices.len(), 3);
        assert_eq!(find("sound_style").choices.len(), 9);
        assert_eq!(find("sound_volume").choices.iter().map(|c| c.0.as_str()).collect::<Vec<_>>(), ["low", "medium", "high"]);
        assert_eq!(find("size").preview, "voice-size");
        assert_eq!(find("position").preview, "voice-position");
    }

    // ---- 词表页 ----

    fn vocab_model(dir: &Path, pairs: &[(&str, &str)]) -> Model {
        Model::with_vocabulary(Some(dir.join("config")), Some(dir.join("vocabulary")), env(pairs), true)
    }

    fn items(m: &Model, key: &str) -> Vec<Value> {
        serde_json::from_str(m.value(key).unwrap()).unwrap()
    }

    fn texts(m: &Model, key: &str) -> Vec<String> {
        items(m, key).iter().map(|i| i["text"].as_str().unwrap().to_owned()).collect()
    }

    #[test]
    fn the_vocabulary_page_has_two_lists_and_the_folder() {
        let pages = pages();
        let page = pages.iter().find(|p| p.id == "vocabulary").unwrap();
        let groups: Vec<(&str, Vec<(&str, Control)>)> = page.groups.iter().map(|g| (g.title.as_str(), g.entries.iter().map(|e| (e.key.as_str(), e.control)).collect())).collect();
        assert_eq!(
            groups,
            [("语音热词", vec![("hotwords", Control::List)]), ("语音术语", vec![("terms", Control::List)]), ("文件", vec![("vocab_dir", Control::Info)])]
        );
        let json = pages_json();
        let hot = &json[2]["groups"][0]["entries"][0];
        assert_eq!((hot["control"].as_str(), hot["extra"]["kind"].as_str()), (Some("list"), Some("hotwords")));
        for key in ["placeholder", "bulkHint", "bulkExample", "empty"] {
            assert!(!hot["extra"][key].as_str().unwrap_or("").is_empty(), "热词：{key}");
        }
        let terms = &json[2]["groups"][1]["entries"][0];
        for key in ["placeholder", "placeholderSecond", "bulkHint", "bulkExample", "empty"] {
            assert!(!terms["extra"][key].as_str().unwrap_or("").is_empty(), "术语：{key}");
        }
        // 搜得到:热词、术语、词表文件夹各有搜索词。
        for word in ["热词", "术语", "词表"] {
            assert!(all_entries(&fallback_engines()).iter().any(|e| e.control == Control::List && format!("{} {} {}", e.label, e.desc, e.keywords).contains(word)), "{word}");
        }
    }

    #[test]
    fn the_lists_start_empty_and_read_what_the_files_hold() {
        let dir = tempfile::tempdir().unwrap();
        let m = vocab_model(dir.path(), &[]);
        assert_eq!((m.value("hotwords"), m.value("terms")), (Some("[]"), Some("[]")), "文件夹还没有:两份空列表");
        assert!(m.value("vocab_dir").unwrap().ends_with("vocabulary"));
        let vocab = dir.path().join("vocabulary");
        std::fs::create_dir_all(vocab.join("hotwords")).unwrap();
        std::fs::create_dir_all(vocab.join("voice-terms")).unwrap();
        std::fs::write(vocab.join("hotwords/a.txt"), "拼说 pin shuo\n万象\n").unwrap();
        std::fs::write(vocab.join("voice-terms/a.txt"), "HagiCode | 哈基code\n").unwrap();
        let m = vocab_model(dir.path(), &[]);
        assert_eq!(texts(&m, "hotwords"), ["万象", "拼说"]);
        assert_eq!(items(&m, "hotwords")[1]["sub"], "pin shuo");
        assert_eq!(items(&m, "terms")[0]["wrongs"], json!(["哈基code"]));
    }

    #[test]
    fn adding_and_removing_write_the_vocabulary_files_and_report_saved() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = vocab_model(dir.path(), &[]);
        let vocab = dir.path().join("vocabulary");
        assert_eq!(m.vocab_add("hotwords", " 拼说 ", ""), [Effect::Applied]);
        assert_eq!((m.notice(), m.failed()), ("已保存", false));
        assert_eq!(texts(&m, "hotwords"), ["拼说"], "加完列表就是新的");
        assert_eq!(std::fs::read_to_string(vocab.join("hotwords/cli.txt")).unwrap(), "拼说\n");
        assert_eq!(m.vocab_add("terms", "HagiCode", "哈基code，hagi code"), [Effect::Applied]);
        assert_eq!(items(&m, "terms")[0]["wrongs"], json!(["哈基code", "hagi code"]));
        assert_eq!(m.vocab_remove("terms", "HagiCode", "hagi code"), [Effect::Applied]);
        assert_eq!(items(&m, "terms")[0]["wrongs"], json!(["哈基code"]), "只删了一个误识别写法");
        assert_eq!(m.vocab_remove("terms", "HagiCode", ""), [Effect::Applied]);
        assert!(items(&m, "terms").is_empty(), "整条删掉");
        assert_eq!(m.vocab_remove("hotwords", "拼说", ""), [Effect::Applied]);
        assert!(items(&m, "hotwords").is_empty());
        // 命令行用的是同一个库:面板写的文件它读得到,别的行没被动过。
        assert_eq!(std::fs::read_to_string(vocab.join("hotwords/cli.txt")).unwrap(), "");
        assert!(!dir.path().join("config").join("hotwords").exists(), "词表不写进配置目录");
    }

    #[test]
    fn a_refused_edit_writes_nothing_says_why_and_reads_the_files_again() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = vocab_model(dir.path(), &[]);
        assert_eq!(m.vocab_add("hotwords", "拼说", ""), [Effect::Applied]);
        // 每一次都在下一次之前检查:状态条只留最近一次的话。
        macro_rules! refused {
            ($why:expr, $call:expr) => {
                assert!($call.is_empty(), "{}", $why);
                assert!(m.failed() && m.notice().contains($why), "{}:{}", $why, m.notice());
            };
        }
        refused!("已经在热词里", m.vocab_add("hotwords", "拼说", ""));
        refused!("空白", m.vocab_add("hotwords", "拼 说", ""));
        refused!("至少给一个", m.vocab_add("terms", "拼说", ""));
        refused!("没有「没有的词」", m.vocab_remove("hotwords", "没有的词", ""));
        refused!("第 1 行", m.vocab_import("terms", "坏的一行\n"));
        assert_eq!(texts(&m, "hotwords"), ["拼说"]);
        // 下一次成功就把红色的状态条换回"已保存"。
        assert_eq!(m.vocab_add("hotwords", "万象", ""), [Effect::Applied]);
        assert_eq!((m.notice(), m.failed()), ("已保存", false));
        // 别处(命令行)改了文件:失败的那次也会让面板显示文件现在的样子。
        std::fs::write(dir.path().join("vocabulary/hotwords/cli.txt"), "拼说\n万象\n台阶\n").unwrap();
        assert!(m.vocab_add("hotwords", "台阶", "").is_empty());
        assert_eq!(texts(&m, "hotwords"), ["台阶", "万象", "拼说"]);
    }

    #[test]
    fn a_warning_after_a_save_is_shown_in_the_red_bar_but_still_counts_as_saved() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = vocab_model(dir.path(), &[]);
        assert_eq!(m.vocab_add("terms", "HagiCode", "hagi code"), [Effect::Applied]);
        assert_eq!(m.vocab_add("terms", "Hagicode", "hagi code"), [Effect::Applied], "写了");
        assert!(m.failed() && m.notice().contains("也对应「HagiCode」"), "{}", m.notice());
        assert_eq!(texts(&m, "terms"), ["Hagicode", "HagiCode"]);
    }

    #[test]
    fn a_batch_with_a_bad_line_changes_nothing_and_a_good_one_adds_every_line() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = vocab_model(dir.path(), &[]);
        assert!(m.vocab_import("terms", "A | b\n坏\n").is_empty());
        assert!(m.notice().contains("一条都没有写入"));
        assert!(!dir.path().join("vocabulary/voice-terms/cli.txt").exists());
        assert_eq!(m.vocab_import("terms", "A | b\nC | d | e\n"), [Effect::Applied]);
        assert_eq!(texts(&m, "terms"), ["C", "A"]);
        assert_eq!(m.vocab_import("hotwords", "拼说 pin shuo\n万象\n# 注释\n"), [Effect::Applied]);
        assert_eq!(texts(&m, "hotwords"), ["万象", "拼说"]);
    }

    #[test]
    fn without_a_vocabulary_folder_the_page_is_read_only_and_says_how_to_fix_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[]);
        assert_eq!((m.value("hotwords"), m.value("terms")), (Some("[]"), Some("[]")));
        assert!(m.value("vocab_dir").unwrap().contains("PINSHUO_VOCABULARY_DIR"));
        for effects in [m.vocab_add("hotwords", "拼说", ""), m.vocab_remove("hotwords", "拼说", ""), m.vocab_import("hotwords", "拼说")] {
            assert!(effects.is_empty());
            assert!(m.failed() && m.notice().contains("PINSHUO_VOCABULARY_DIR"));
        }
        assert!(m.vocab_add("lexicon", "x", "y").is_empty(), "不认识的词表什么也不做");
    }

    #[test]
    fn the_vocabulary_folder_override_is_listed_with_the_other_overrides() {
        let dir = tempfile::tempdir().unwrap();
        let m = vocab_model(dir.path(), &[("PINSHUO_VOCABULARY_DIR", "/somewhere/vocab")]);
        assert!(m.is_overridden("vocab_dir"));
        assert!(m.value("overrides").unwrap().contains("PINSHUO_VOCABULARY_DIR=/somewhere/vocab"));
        assert!(!vocab_model(dir.path(), &[]).is_overridden("vocab_dir"));
    }

    #[test]
    fn panel_choices_and_defaults_agree_with_the_shared_settings_table() {
        // 取值表在 pinshuo-config 里是命令行和前端核心用的那份;面板的选项和读取的默认值要和它一致,不然面板能写出命令行拒绝的值。
        use pinshuo_config::settings::{find, Kind};
        let entries = all_entries(&fallback_engines());
        let panel_values = |key: &str| entries.iter().find(|e| e.key == key).unwrap().choices.iter().map(|c| c.0.clone()).collect::<Vec<_>>();
        for (panel_key, setting_key) in [
            ("size", "voice-size"),
            ("position", "voice-position"),
            ("sound_style", "voice-sound-style"),
            ("sound_volume", "voice-sound-volume"),
            ("pinyin_input", "pinyin-input"),
            ("candidate_ui", "candidate-ui"),
            ("candidate_theme", "candidate-theme"),
            ("candidate_scheme", "candidate-scheme"),
        ] {
            let Kind::Choice { choices, .. } = find(setting_key).unwrap().kind else { panic!("{setting_key} 不是选择项") };
            let mut shared: Vec<String> = choices.iter().map(|c| c.to_string()).collect();
            let mut shown = panel_values(panel_key);
            shared.sort();
            shown.sort();
            assert_eq!(shown, shared, "{panel_key} ↔ {setting_key}");
        }
        // 默认值:什么文件都没有时面板读出来的,就是共用表里的默认值。
        let dir = tempfile::tempdir().unwrap();
        let m = model_in(dir.path(), &[]);
        for (panel_key, setting_key) in [
            ("size", "voice-size"),
            ("position", "voice-position"),
            ("sound_style", "voice-sound-style"),
            ("sound_volume", "voice-sound-volume"),
            ("pinyin_input", "pinyin-input"),
            ("candidate_ui", "candidate-ui"),
            ("candidate_theme", "candidate-theme"),
            ("candidate_scheme", "candidate-scheme"),
            ("toolbar", "toolbar"),
            ("suffix_enabled", "voice-suffix-enabled"),
            ("suffix_text", "voice-suffix-text"),
            ("suffix_blacklist", "voice-suffix-blacklist"),
            ("sound_start", "voice-sound-start"),
            ("sound_done", "voice-sound-done"),
        ] {
            assert_eq!(m.value(panel_key), Some(find(setting_key).unwrap().default_value()), "{panel_key} 的默认值");
        }
        assert_eq!(m.value("sc_voice_key"), Some(find("voice-key").unwrap().default_value()));
        // 开关写的文件名、值也在共用表里:面板写 voice-sound-start 的 on/off,命令行认。
        for setting_key in ["voice-sound-start", "voice-sound-done", "voice-suffix-enabled", "toolbar"] {
            let Kind::Choice { choices, .. } = find(setting_key).unwrap().kind else { panic!() };
            assert_eq!(choices, ["on", "off"], "{setting_key}");
        }
        // 引擎偏好的文件名和环境变量。
        assert_eq!(find("speech-engines").unwrap().key, settings::SPEECH_ENGINES_FILE);
        assert_eq!(find("speech-engines").unwrap().env, Some(settings::SPEECH_ENGINES_ENV));
        assert_eq!(find("pinyin-engines").unwrap().key, settings::PINYIN_ENGINES_FILE);
        assert_eq!(find("pinyin-engines").unwrap().env, Some(settings::PINYIN_ENGINES_ENV));
        assert_eq!(find("voice-key").unwrap().key, settings::VOICE_KEY_FILE);
        assert_eq!(find("voice-key").unwrap().env, Some(settings::VOICE_KEY_ENV));
        assert_eq!(find("pinyin-input").unwrap().key, settings::PINYIN_INPUT_FILE);
        assert_eq!(find("candidate-ui").unwrap().key, settings::CANDIDATE_UI_FILE);
        assert_eq!(find("candidate-theme").unwrap().key, settings::CARD_THEME_FILE);
        assert_eq!(find("candidate-scheme").unwrap().key, settings::CARD_SCHEME_FILE);
        // 面板写的引擎列表,命令行也认:固定顺序的已知 id 和面板写的格式一样。
        let written = settings::format_speech_engines(&["funasr".into(), "doubao".into()], &fallback_engines());
        assert_eq!(find("speech-engines").unwrap().normalize(&written).unwrap(), written);
    }

    #[test]
    fn every_registry_choice_is_understood_by_the_readers() {
        // 设置面板写下的每个选项,settings.rs 和 sound.rs 都认得。
        for (value, _) in &find_choices("size") {
            assert!(settings::size_index(value).is_some(), "{value}");
        }
        for (value, _) in &find_choices("position") {
            assert!(settings::position_index(value).is_some(), "{value}");
        }
        for (value, _) in &find_choices("sound_style") {
            assert!(sound::styles().any(|(n, _)| n == value), "{value}");
        }
        for (value, _) in &find_choices("sound_volume") {
            assert!(sound::volume_level(value).is_some(), "{value}");
        }
    }

    fn find_choices(key: &str) -> Vec<(String, String)> {
        all_entries(&fallback_engines()).into_iter().find(|e| e.key == key).unwrap().choices
    }

    #[test]
    fn json_shape_for_qml() {
        let v = pages_json();
        let pages = v.as_array().unwrap();
        assert_eq!(pages.len(), 7);
        let voice = &pages[0];
        assert_eq!(voice["id"], "voice");
        let groups = voice["groups"].as_array().unwrap();
        assert_eq!(groups.iter().map(|g| g["title"].as_str().unwrap()).collect::<Vec<_>>(), ["外观", "识别引擎", "位置", "上屏后缀", "提示音"]);
        let size = &groups[0]["entries"][0];
        assert_eq!(size["key"], "size");
        assert_eq!(size["control"], "choice");
        assert_eq!(size["choices"][2], json!({"value": "large", "label": "大"}));
        assert!(groups[1]["note"].as_str().unwrap().contains("至少留一个"));
        assert_eq!(groups[1]["entries"][0]["control"], "switch");
        assert_eq!(groups[1]["entries"][0]["color"], engines::describe("doubao").1, "豆包的颜色，和多路识别的通道一致");
        assert_eq!(groups[2]["entries"][1]["control"], "screens");
        assert_eq!(groups[3]["entries"][0]["control"], "switch");
        assert_eq!(groups[3]["entries"][1]["control"], "text");
        assert!(serde_json::from_str::<Value>(&v.to_string()).is_ok());
    }

    #[test]
    fn defaults_when_nothing_is_set() {
        let dir = tempfile::tempdir().unwrap();
        let m = model_in(dir.path(), &[]);
        for (key, want) in [("size", "small"), ("position", "upper-middle"), ("screens", ""), ("sound_start", "on"), ("sound_done", "on"), ("sound_style", "woodblock"), ("sound_volume", "medium"), ("toolbar", "on"), ("pinyin_input", "classic"), ("candidate_ui", "custom"), ("candidate_theme", "system"), ("candidate_scheme", "auto")] {
            assert_eq!(m.value(key), Some(want), "{key}");
            assert!(!m.is_overridden(key), "{key}");
        }
        assert_eq!(m.value("overrides"), Some("没有"));
        assert_eq!(m.value("sc_voice_key"), Some("Alt_R"));
        assert!(!m.failed());
        assert_eq!(m.notice(), "");
    }

    #[test]
    fn reads_the_files() {
        let dir = tempfile::tempdir().unwrap();
        for (name, text) in [
            ("voice-size", "large\n"),
            ("voice-position", "lower-middle\n"),
            ("voice-screen", "HDMI-A-1, 1\n"),
            ("voice-sound-start", "off\n"),
            ("voice-sound-style", "bell\n"),
            ("voice-sound-volume", "high\n"),
            ("toolbar", "off\n"),
        ] {
            std::fs::write(dir.path().join(name), text).unwrap();
        }
        let m = model_in(dir.path(), &[]);
        for (key, want) in [("size", "large"), ("position", "lower-middle"), ("screens", "HDMI-A-1, 1"), ("sound_start", "off"), ("sound_done", "on"), ("sound_style", "bell"), ("sound_volume", "high"), ("toolbar", "off")] {
            assert_eq!(m.value(key), Some(want), "{key}");
        }
    }

    #[test]
    fn unknown_file_contents_fall_back_to_the_defaults() {
        let dir = tempfile::tempdir().unwrap();
        for (name, text) in [("voice-size", "huge"), ("voice-position", "left"), ("voice-sound-style", "nonsense"), ("voice-sound-volume", "11")] {
            std::fs::write(dir.path().join(name), text).unwrap();
        }
        let m = model_in(dir.path(), &[]);
        assert_eq!((m.value("size"), m.value("position"), m.value("sound_style"), m.value("sound_volume")), (Some("small"), Some("upper-middle"), Some("woodblock"), Some("medium")));
    }

    #[test]
    fn environment_overrides_win_and_are_listed() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("voice-size"), "small\n").unwrap();
        std::fs::write(dir.path().join("voice-position"), "middle\n").unwrap();
        let m = model_in(dir.path(), &[("PINSHUO_VOICE_SIZE", "large"), ("PINSHUO_VOICE_POSITION", "lower-middle"), ("PINSHUO_VOICE_SCREENS", "DP-1"), ("PINSHUO_VOICE_SOUND", "done"), ("PINSHUO_VOICE_KEY", "Shift_R")]);
        assert_eq!((m.value("size"), m.value("position"), m.value("screens")), (Some("large"), Some("lower-middle"), Some("DP-1")));
        assert_eq!((m.value("sound_start"), m.value("sound_done")), (Some("off"), Some("on")), "PINSHUO_VOICE_SOUND=done 只留完成音");
        assert_eq!(m.value("sc_voice_key"), Some("Shift_R"));
        for key in ["size", "position", "screens", "sound_start", "sound_done", "sc_voice_key"] {
            assert!(m.is_overridden(key), "{key}");
        }
        assert!(!m.is_overridden("sound_style"));
        let listed: Vec<&str> = m.value("overrides").unwrap().lines().collect();
        assert_eq!(listed.len(), 5, "PINSHUO_VOICE_SOUND 只列一次：{listed:?}");
        for line in ["PINSHUO_VOICE_SIZE=large", "PINSHUO_VOICE_POSITION=lower-middle", "PINSHUO_VOICE_SCREENS=DP-1", "PINSHUO_VOICE_SOUND=done", "PINSHUO_VOICE_KEY=Shift_R"] {
            assert!(listed.contains(&line), "{line} 不在 {listed:?}");
        }
    }

    #[test]
    fn an_invalid_environment_value_is_not_an_override() {
        let dir = tempfile::tempdir().unwrap();
        let m = model_in(dir.path(), &[("PINSHUO_VOICE_SIZE", "huge"), ("PINSHUO_VOICE_POSITION", "left"), ("PINSHUO_VOICE_SCREENS", "  ")]);
        assert!(!m.is_overridden("size") && !m.is_overridden("position") && !m.is_overridden("screens"));
        assert_eq!(m.value("overrides"), Some("没有"));
    }

    #[test]
    fn voice_suffix_can_be_disabled_without_forgetting_the_text() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[]);
        assert_eq!(m.set_value("suffix_text", "  语音, Pinshuo  "), [Effect::Applied]);
        assert_eq!(m.set_value("suffix_enabled", "on"), [Effect::Applied]);
        let mut again = model_in(dir.path(), &[]);
        assert_eq!(again.value("suffix_enabled"), Some("on"));
        assert_eq!(again.value("suffix_text"), Some("语音, Pinshuo"));
        assert!(again.set_value("suffix_text", "两\n行").is_empty());
        assert!(again.failed());
        assert_eq!(again.set_value("suffix_enabled", "off"), [Effect::Applied]);
        assert_eq!(file(dir.path(), "voice-suffix-text").as_deref(), Some("语音, Pinshuo\n"));
        assert_eq!(again.set_value("suffix_text", "　 "), [Effect::Applied]);
        assert_eq!(again.value("suffix_text"), Some(""));
        assert!(file(dir.path(), "voice-suffix-text").is_none());
    }

    #[test]
    fn voice_suffix_blacklist_is_stored_normalized_and_cleared_by_blank() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[]);
        assert_eq!(m.value("suffix_blacklist"), Some(""));
        assert_eq!(m.set_value("suffix_blacklist", "  qq , Telegram ,"), [Effect::Applied]);
        assert_eq!(file(dir.path(), "voice-suffix-blacklist").as_deref(), Some("qq,Telegram\n"));
        let mut again = model_in(dir.path(), &[]);
        assert_eq!(again.value("suffix_blacklist"), Some("qq,Telegram"));
        assert!(again.set_value("suffix_blacklist", "qq\nwechat").is_empty());
        assert!(again.failed());
        assert_eq!(again.set_value("suffix_blacklist", "　 "), [Effect::Applied]);
        assert!(file(dir.path(), "voice-suffix-blacklist").is_none());
    }

    #[test]
    fn engine_restart_schedule_is_stored_in_the_shared_files_and_cleared_by_blank() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[]);
        assert_eq!((m.value("restart_times"), m.value("restart_engines")), (Some(""), Some("")));
        // 写进文件的是共用设置库的规范写法:补零、升序、去重。
        assert_eq!(m.set_value("restart_times", " 16:30, 4:00 ,04:00"), [Effect::Applied]);
        assert_eq!(file(dir.path(), "engine-restart-times").as_deref(), Some("04:00,16:30\n"));
        assert_eq!(m.set_value("restart_engines", "wanxiang + sensevoice"), [Effect::Applied]);
        assert_eq!(file(dir.path(), "engine-restart-engines").as_deref(), Some("wanxiang,sensevoice\n"));
        let mut again = model_in(dir.path(), &[]);
        assert_eq!((again.value("restart_times"), again.value("restart_engines")), (Some("04:00,16:30"), Some("wanxiang,sensevoice")));
        // 不合法的值拒绝、不动文件。
        for bad in ["25:00", "noon", "01:00,02:00,03:00,04:00,05:00"] {
            assert!(again.set_value("restart_times", bad).is_empty(), "{bad}");
            assert!(again.failed());
        }
        assert!(again.set_value("restart_engines", "bad!").is_empty());
        assert_eq!(file(dir.path(), "engine-restart-times").as_deref(), Some("04:00,16:30\n"));
        // 留空 = 关闭:删文件。
        assert_eq!(again.set_value("restart_times", "  "), [Effect::Applied]);
        assert!(file(dir.path(), "engine-restart-times").is_none());
    }

    #[test]
    fn set_value_writes_the_one_word_file_and_reports_saved() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[]);
        assert_eq!(m.set_value("size", "large"), vec![Effect::Applied]);
        assert_eq!(file(dir.path(), "voice-size").as_deref(), Some("large\n"));
        assert_eq!(m.value("size"), Some("large"));
        assert_eq!(m.notice(), "已保存");
        assert!(!m.failed());
        m.set_value("position", "middle");
        m.set_value("sound_start", "off");
        m.set_value("sound_done", "off");
        assert_eq!(file(dir.path(), "voice-position").as_deref(), Some("middle\n"));
        assert_eq!(file(dir.path(), "voice-sound-start").as_deref(), Some("off\n"));
        assert_eq!(file(dir.path(), "voice-sound-done").as_deref(), Some("off\n"));
        // 下一次读(新的模型)和 sound.rs 的读法一致。
        let again = model_in(dir.path(), &[]);
        assert_eq!((again.value("size"), again.value("position"), again.value("sound_start"), again.value("sound_done")), (Some("large"), Some("middle"), Some("off"), Some("off")));
        assert_eq!(settings::sound_setting(None, Some(dir.path())).as_deref(), Some("off"));
        assert_eq!(settings::voice_size(None, Some(dir.path())), 2);
        assert_eq!(settings::voice_position(None, Some(dir.path())), 2);
    }

    #[test]
    fn sound_style_and_volume_ask_for_a_preview_and_are_read_by_the_player() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[]);
        assert_eq!(m.set_value("sound_style", "glass"), vec![Effect::Applied, Effect::Preview]);
        assert_eq!(m.set_value("sound_volume", "low"), vec![Effect::Applied, Effect::Preview]);
        assert_eq!(settings::choice_word(Some(dir.path()), "voice-sound-style", &["glass"], "woodblock"), "glass");
        assert_eq!(m.value("sound_style"), Some("glass"));
        assert_eq!(m.value("sound_volume"), Some("low"));
        // 开关和别的选项不试听。
        assert_eq!(m.set_value("sound_start", "off"), vec![Effect::Applied]);
        assert_eq!(m.set_value("size", "medium"), vec![Effect::Applied]);
    }

    #[test]
    fn candidate_theme_and_scheme_write_the_files_the_card_reads() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[]);
        assert_eq!(m.set_value("candidate_theme", "rouge"), vec![Effect::Applied]);
        assert_eq!(file(dir.path(), "candidate-theme").as_deref(), Some("rouge\n"));
        assert_eq!(m.value("candidate_theme"), Some("rouge"));
        assert_eq!(m.set_value("candidate_scheme", "dark"), vec![Effect::Applied]);
        assert_eq!(file(dir.path(), "candidate-scheme").as_deref(), Some("dark\n"));
        for id in theme::CARD_THEMES.iter().map(|t| t.id).chain([theme::THEME_SYSTEM]) {
            assert_eq!(m.set_value("candidate_theme", id), vec![Effect::Applied], "{id}");
        }
        assert!(m.set_value("candidate_theme", "neon").is_empty(), "不认识的主题什么也不写");
        assert!(m.set_value("candidate_scheme", "sepia").is_empty());
        assert_eq!(file(dir.path(), "candidate-theme").as_deref(), Some("system\n"));
        assert_eq!(file(dir.path(), "candidate-scheme").as_deref(), Some("dark\n"));
        std::fs::write(dir.path().join("candidate-theme"), "garbage\n").unwrap();
        assert_eq!(model_in(dir.path(), &[]).value("candidate_theme"), Some("system"), "认不出按跟随系统");
        std::fs::write(dir.path().join("candidate-theme"), "moss\n").unwrap();
        assert_eq!(model_in(dir.path(), &[]).value("candidate_theme"), Some("moss"));
    }

    #[test]
    fn theme_entry_carries_swatches_for_every_theme_in_the_json() {
        let v = pages_json();
        let groups = v[1]["groups"].as_array().unwrap();
        let group = groups.iter().find(|g| g["title"] == "候选卡片配色").expect("拼音页有配色组");
        let e = &group["entries"][0];
        assert_eq!((e["key"].as_str(), e["control"].as_str()), (Some("candidate_theme"), Some("themes")));
        let sw = e["swatches"].as_array().unwrap();
        assert_eq!(sw.len(), 6);
        assert_eq!(sw.iter().map(|x| x["value"].as_str().unwrap()).collect::<Vec<_>>(), ["system", "dai", "indigo", "amber", "rouge", "moss"]);
        let other = groups.iter().find(|g| g["title"] == "候选窗").expect("拼音页有候选窗组");
        assert!(other["entries"][0]["swatches"].is_null(), "别的项没有样张");
        assert_eq!(group["entries"][1]["choices"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn pinyin_input_defaults_to_classic_and_writes_the_file_the_frontend_reads() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[]);
        assert_eq!(m.value("pinyin_input"), Some("classic"), "没有文件:原位输入");
        assert_eq!(m.set_value("pinyin_input", "panel"), vec![Effect::Applied]);
        assert_eq!(file(dir.path(), "pinyin-input").as_deref(), Some("panel\n"));
        assert_eq!(m.value("pinyin_input"), Some("panel"));
        assert_eq!(m.set_value("pinyin_input", "classic"), vec![Effect::Applied]);
        assert_eq!(file(dir.path(), "pinyin-input").as_deref(), Some("classic\n"));
        assert!(m.set_value("pinyin_input", "streaming").is_empty(), "不认识的值什么也不写");
        assert_eq!(file(dir.path(), "pinyin-input").as_deref(), Some("classic\n"));
        std::fs::write(dir.path().join("pinyin-input"), "garbage\n").unwrap();
        assert_eq!(model_in(dir.path(), &[]).value("pinyin_input"), Some("classic"));
        std::fs::write(dir.path().join("pinyin-input"), "panel\n").unwrap();
        assert_eq!(model_in(dir.path(), &[]).value("pinyin_input"), Some("panel"));
    }

    #[test]
    fn candidate_ui_defaults_to_custom_and_writes_the_file_the_frontend_reads() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[]);
        assert_eq!(m.value("candidate_ui"), Some("custom"), "没有文件：拼说自己的候选卡片");
        assert_eq!(m.set_value("candidate_ui", "system"), vec![Effect::Applied]);
        assert_eq!(file(dir.path(), "candidate-ui").as_deref(), Some("system\n"));
        assert_eq!(m.value("candidate_ui"), Some("system"));
        assert_eq!(m.set_value("candidate_ui", "custom"), vec![Effect::Applied]);
        assert_eq!(file(dir.path(), "candidate-ui").as_deref(), Some("custom\n"));
        assert!(m.set_value("candidate_ui", "native").is_empty(), "不认识的值什么也不写");
        assert_eq!(file(dir.path(), "candidate-ui").as_deref(), Some("custom\n"));
        // 文件里是认不出的内容:按默认。
        std::fs::write(dir.path().join("candidate-ui"), "garbage\n").unwrap();
        assert_eq!(model_in(dir.path(), &[]).value("candidate_ui"), Some("custom"));
        std::fs::write(dir.path().join("candidate-ui"), "system\n").unwrap();
        assert_eq!(model_in(dir.path(), &[]).value("candidate_ui"), Some("system"));
    }

    #[test]
    fn voice_key_is_chosen_from_the_list_and_written_where_the_frontends_read_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[]);
        assert_eq!(m.value("sc_voice_key"), Some("Alt_R"));
        assert_eq!(m.set_value("sc_voice_key", "Pause"), vec![Effect::Applied]);
        assert_eq!(file(dir.path(), "voice-key").as_deref(), Some("Pause\n"), "前端读的文件");
        assert_eq!(m.value("sc_voice_key"), Some("Pause"));
        assert_eq!(m.notice(), "已保存，下一次按键就生效", "前端隔一秒再读键，要说清楚");
        assert!(!m.failed());
        assert_eq!(model_in(dir.path(), &[]).value("sc_voice_key"), Some("Pause"), "重新打开面板还是它");
        // 每个可选的键都能存,而且都是前端认得的写法(无空白)。
        for (name, label) in VOICE_KEY_CHOICES {
            assert!(!name.contains(char::is_whitespace) && !label.is_empty());
            assert_eq!(m.set_value("sc_voice_key", name), vec![Effect::Applied], "{name}");
            assert_eq!(file(dir.path(), "voice-key"), Some(format!("{name}\n")));
        }
        // 文件里手写的别的键:原样显示,选了一项就换掉。
        std::fs::write(dir.path().join("voice-key"), "F14\n").unwrap();
        assert_eq!(model_in(dir.path(), &[]).value("sc_voice_key"), Some("F14"));
        // 其余快捷键只读。
        assert!(m.set_value("sc_voice_cancel", "Esc").is_empty());
    }

    #[test]
    fn voice_key_environment_variable_wins_over_the_chosen_key() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[("PINSHUO_VOICE_KEY", "Shift_R")]);
        assert_eq!(m.set_value("sc_voice_key", "Pause"), vec![Effect::Applied]);
        assert_eq!(file(dir.path(), "voice-key").as_deref(), Some("Pause\n"), "文件照写");
        assert_eq!(m.value("sc_voice_key"), Some("Shift_R"), "生效的还是环境变量");
        assert!(m.is_overridden("sc_voice_key"));
    }

    #[test]
    fn toolbar_switch_writes_the_file_the_toolbar_reads_and_asks_to_tell_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[]);
        assert_eq!(m.set_value("toolbar", "off"), vec![Effect::Applied, Effect::Toolbar(false)]);
        assert!(!toolbar::load_enabled(Some(dir.path())));
        assert_eq!(m.value("toolbar"), Some("off"));
        assert_eq!(m.set_value("toolbar", "on"), vec![Effect::Applied, Effect::Toolbar(true)]);
        assert!(toolbar::load_enabled(Some(dir.path())));
    }

    #[test]
    fn refused_values_write_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[]);
        for (key, value) in [
            ("size", "huge"),
            ("size", ""),
            ("position", "left"),
            ("sound_style", "../../etc/passwd"),
            ("sound_volume", "11"),
            ("sound_start", "maybe"),
            ("toolbar", "1"),
            ("nope", "on"),
            ("config_dir", "/tmp"),   // 只读
            ("overrides", "x"),       // 只读
            ("sc_voice_key", "Esc"),  // 不在可选的键里
            ("sc_voice_key", "../x"),
            ("sc_voice_cancel", "Esc"),   // 别的快捷键只读
            ("screens", "DP-1"),      // 屏幕走自己的接口
        ] {
            assert_eq!(m.set_value(key, value), Vec::<Effect>::new(), "{key}={value}");
        }
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "什么也没写");
        assert_eq!(m.notice(), "");
    }

    #[test]
    fn a_saved_value_does_not_replace_an_overriding_environment_value() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[("PINSHUO_VOICE_SIZE", "large")]);
        assert_eq!(m.set_value("size", "small"), vec![Effect::Applied]);
        assert_eq!(file(dir.path(), "voice-size").as_deref(), Some("small\n"), "文件照写");
        assert_eq!(m.value("size"), Some("large"), "生效的还是环境变量");
        assert!(m.is_overridden("size"));
    }

    #[test]
    fn a_failed_write_says_so_and_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("file");
        std::fs::write(&blocker, "x").unwrap();
        let mut m = Model::new(Some(blocker.join("sub")), Env::new(), true); // 配置文件夹的父路径是个文件:建不了
        assert_eq!(m.set_value("size", "large"), Vec::<Effect>::new());
        assert!(m.failed());
        assert!(m.notice().starts_with("保存失败："), "{}", m.notice());
        assert_eq!(m.value("size"), Some("small"), "值不变");
        // 没有配置文件夹同样如此。
        let mut none = Model::new(None, Env::new(), true);
        assert!(none.set_value("position", "middle").is_empty());
        assert!(none.failed());
        // 下一次成功,提示恢复。
        let ok = tempfile::tempdir().unwrap();
        let mut good = Model::new(Some(ok.path().to_path_buf()), Env::new(), true);
        good.set_value("size", "medium");
        assert!(!good.failed());
    }

    #[test]
    fn reload_clears_the_notice_and_rereads_the_files() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[]);
        m.set_value("size", "large");
        assert_eq!(m.notice(), "已保存");
        std::fs::write(dir.path().join("voice-size"), "medium\n").unwrap(); // 别的地方改了
        m.reload();
        assert_eq!(m.notice(), "");
        assert_eq!(m.value("size"), Some("medium"));
    }

    fn pinyin_on(m: &Model) -> Vec<&'static str> {
        settings::PINYIN_ENGINE_IDS.iter().copied().filter(|id| m.value(&format!("pinyin_engine_{id}")) == Some("on")).collect()
    }

    #[test]
    fn pinyin_engine_switches_sit_in_the_pinyin_page_and_are_all_on_without_a_preference() {
        let dir = tempfile::tempdir().unwrap();
        let m = model_in(dir.path(), &[]);
        let page = pages().into_iter().find(|p| p.id == "pinyin").unwrap();
        let group = page.groups.iter().find(|g| g.title == "拼音引擎").expect("拼音页有\"拼音引擎\"组");
        let keys: Vec<&str> = group.entries.iter().map(|e| e.key.as_str()).collect();
        assert_eq!(keys, ["pinyin_engine_doubao", "pinyin_engine_sogou", "pinyin_engine_wanxiang", "pinyin_engine_xunfei"]);
        assert!(group.entries.iter().all(|e| e.control == Control::Switch && e.env == "PINSHUO_PINYIN_ENGINES"));
        assert_eq!(pinyin_on(&m), settings::PINYIN_ENGINE_IDS);
        // 语音的开关不受影响:键不同,文件不同。
        assert_eq!(engines_on(&m), settings::SPEECH_ENGINE_IDS);
    }

    #[test]
    fn turning_a_pinyin_engine_off_writes_its_own_file_and_leaves_the_speech_file_alone() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[]);
        assert_eq!(m.set_value("pinyin_engine_sogou", "off"), vec![Effect::Applied]);
        assert_eq!(file(dir.path(), "pinyin-engines").as_deref(), Some("doubao,wanxiang,xunfei\n"));
        assert!(file(dir.path(), "speech-engines").is_none());
        assert_eq!(pinyin_on(&m), ["doubao", "wanxiang", "xunfei"]);
        assert_eq!(pinyin_on(&model_in(dir.path(), &[])), ["doubao", "wanxiang", "xunfei"], "读回来一样");
        assert_eq!(m.set_value("pinyin_engine_sogou", "on"), vec![Effect::Applied]);
        assert_eq!(file(dir.path(), "pinyin-engines").as_deref(), Some("doubao,sogou,wanxiang,xunfei\n"));
    }

    #[test]
    fn the_last_pinyin_engine_stays_on_and_the_environment_wins() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("pinyin-engines"), "wanxiang\n").unwrap();
        let mut m = model_in(dir.path(), &[]);
        assert!(m.set_value("pinyin_engine_wanxiang", "off").is_empty(), "一路都不剩，拒绝");
        assert!(m.failed());
        assert_eq!(file(dir.path(), "pinyin-engines").as_deref(), Some("wanxiang\n"));
        let mut env = model_in(dir.path(), &[("PINSHUO_PINYIN_ENGINES", "doubao+sogou")]);
        assert_eq!(pinyin_on(&env), ["doubao", "sogou"]);
        assert!(env.is_overridden("pinyin_engine_doubao"));
        assert!(env.set_value("pinyin_engine_xunfei", "on").is_empty(), "环境变量设着时不写");
        assert!(env.notice().contains("PINSHUO_PINYIN_ENGINES"));
    }

    /// 拼音页里方案卡片的 JSON(`pages_json` 里的 `pinyin_profile` 项)。
    fn profile_cards(m: &Model) -> Vec<Value> {
        let pages = m.pages_json();
        let entry = pages
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|p| p["groups"].as_array().unwrap())
            .flat_map(|g| g["entries"].as_array().unwrap())
            .find(|e| e["key"] == "pinyin_profile")
            .expect("拼音页有方案项")
            .clone();
        assert_eq!(entry["control"], "profiles");
        entry["extra"]["profiles"].as_array().unwrap().clone()
    }

    #[test]
    fn the_profile_group_comes_first_on_the_pinyin_page_and_starts_as_custom() {
        let dir = tempfile::tempdir().unwrap();
        let m = model_in(dir.path(), &[]);
        let page = pages().into_iter().find(|p| p.id == "pinyin").unwrap();
        assert_eq!(page.groups[0].title, "方案");
        assert_eq!(page.groups[0].entries[0].key, "pinyin_profile");
        assert_eq!(page.groups[1].title, "拼音引擎", "方案在引擎开关上面");
        let choices: Vec<&str> = page.groups[0].entries[0].choices.iter().map(|(v, _)| v.as_str()).collect();
        assert_eq!(choices, ["balanced", "quality", "page", "fast", "single"]);
        // 没有偏好(= Gateway 用全部引擎):不是任何方案。
        assert_eq!(m.value("pinyin_profile"), Some("custom"));
    }

    #[test]
    fn choosing_a_profile_writes_its_engines_and_moves_the_switches_even_when_gateway_lacks_some() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[]);
        // Gateway 只登记了豆包和万象:均衡方案里的三路一路都没有,照样允许选。
        assert!(m.set_pinyin_engines(ids(&["doubao", "wanxiang"])));
        assert_eq!(m.set_value("pinyin_profile", "balanced"), vec![Effect::Applied]);
        assert_eq!(file(dir.path(), "pinyin-engines").as_deref(), Some("rime-frost,libime,qqpinyin\n"));
        assert_eq!(m.value("pinyin_profile"), Some("balanced"));
        assert_eq!(m.value("pinyin_engine_doubao"), Some("off"));
        assert_eq!(m.value("pinyin_engine_wanxiang"), Some("off"));
        assert_eq!(m.notice(), "已保存");
        assert!(!m.failed());
        assert_eq!(model_in(dir.path(), &[]).value("pinyin_profile"), Some("balanced"), "读回来一样");

        // 换一个:整个列表换掉,原来的不保留。
        assert_eq!(m.set_value("pinyin_profile", "single"), vec![Effect::Applied]);
        assert_eq!(file(dir.path(), "pinyin-engines").as_deref(), Some("wanxiang\n"));
        assert_eq!(m.value("pinyin_engine_wanxiang"), Some("on"));
        assert_eq!(m.value("pinyin_profile"), Some("single"));
    }

    #[test]
    fn a_single_switch_after_a_profile_makes_it_custom_and_putting_it_back_selects_the_profile_again() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[]);
        assert!(m.set_pinyin_engines(ids(&["rime-frost", "libime", "qqpinyin", "wanxiang"])));
        m.set_value("pinyin_profile", "balanced");
        assert_eq!(m.set_value("pinyin_engine_wanxiang", "on"), vec![Effect::Applied]);
        assert_eq!(m.value("pinyin_profile"), Some("quality"), "加上万象正好是效果优先");
        m.set_value("pinyin_engine_libime", "off");
        assert_eq!(m.value("pinyin_profile"), Some("custom"));
        m.set_value("pinyin_engine_libime", "on");
        assert_eq!(m.value("pinyin_profile"), Some("quality"));
    }

    #[test]
    fn the_environment_decides_over_a_profile_and_unknown_profiles_write_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mut env = model_in(dir.path(), &[("PINSHUO_PINYIN_ENGINES", "libime+rime-frost+qqpinyin")]);
        assert_eq!(env.value("pinyin_profile"), Some("balanced"), "环境变量的列表也认");
        assert!(env.is_overridden("pinyin_profile"));
        assert!(env.set_value("pinyin_profile", "fast").is_empty());
        assert!(env.failed());
        assert!(env.notice().contains("PINSHUO_PINYIN_ENGINES"));
        assert!(file(dir.path(), "pinyin-engines").is_none());

        let mut m = model_in(dir.path(), &[]);
        assert!(m.set_value("pinyin_profile", "nonexistent").is_empty());
        assert!(m.set_value("pinyin_profile", "custom").is_empty(), "custom 只是显示值，不能选");
        assert!(file(dir.path(), "pinyin-engines").is_none());
    }

    #[test]
    fn cards_name_the_missing_engines_only_after_the_gateway_has_reported_its_backends() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[]);
        let before = profile_cards(&m);
        assert!(before.iter().all(|c| c["status"] == "unknown"), "还没连上 Gateway:不知道缺不缺");

        m.set_pinyin_engines(ids(&["rime-frost", "libime", "wanxiang"]));
        let after = profile_cards(&m);
        let card = |id: &str| after.iter().find(|c| c["id"] == id).unwrap();
        assert_eq!(card("balanced")["status"], "missing");
        assert_eq!(card("balanced")["missing"], json!(["QQ拼音"]));
        assert_eq!(card("single")["status"], "ready");
        assert_eq!(card("quality")["overLimit"], true);

        // Gateway 报来的列表碰巧和固定列表一样,也要把"已连上"记下来。
        let mut fresh = model_in(dir.path(), &[]);
        assert!(fresh.set_pinyin_engines(fallback_pinyin_engines()));
        assert!(profile_cards(&fresh).iter().all(|c| c["status"] == "missing" || c["status"] == "ready"));
    }

    #[test]
    fn the_pinyin_switches_follow_the_gateways_pinyin_backends() {
        use pinshuo_proto::client::Capability::{Pinyin, Speech};
        use pinshuo_proto::ui::GatewayLink::{Connected, Unreachable};
        let o = overview(Connected, vec![backend("doubao", &[Pinyin, Speech]), backend("sensevoice", &[Speech]), backend("mystery", &[Pinyin])]);
        assert_eq!(pinyin_backends(&o), Some(ids(&["doubao", "mystery"])));
        assert_eq!(speech_backends(&o), Some(ids(&["doubao", "sensevoice"])));
        assert_eq!(pinyin_backends(&overview(Unreachable, vec![backend("doubao", &[Pinyin])])), None);
        assert_eq!(pinyin_backends(&overview(Connected, vec![backend("sensevoice", &[Speech])])), None);

        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[]);
        assert!(!m.set_pinyin_engines(vec![]), "空列表不换");
        assert!(m.set_pinyin_engines(ids(&["doubao", "mystery"])));
        assert!(!m.set_pinyin_engines(ids(&["doubao", "mystery"])), "没变就不重建");
        let keys: Vec<&str> = m.entries.iter().filter(|e| e.key.starts_with("pinyin_engine_")).map(|e| e.key.as_str()).collect();
        assert_eq!(keys, ["pinyin_engine_doubao", "pinyin_engine_mystery"]);
        assert_eq!(m.value("pinyin_engine_sogou"), None, "Gateway 里没有的后端没有开关");
        assert_eq!(m.value("engine_sensevoice"), Some("on"), "语音的开关还在");
        std::fs::write(dir.path().join("pinyin-engines"), "doubao,ghost\n").unwrap();
        m.reload();
        m.set_value("pinyin_engine_mystery", "on");
        assert_eq!(file(dir.path(), "pinyin-engines").as_deref(), Some("doubao,mystery,ghost\n"), "不认识的 id 留在后面");
        let json = m.pages_json();
        let text = json.to_string();
        assert!(text.contains("pinyin_engine_mystery") && text.contains("mystery 拼音"), "{text}");
    }

    fn rows() -> Vec<ScreenRow> {
        sample_screens()
    }

    fn tokens(text: &str) -> Vec<String> {
        settings::parse_preference(text)
    }

    #[test]
    fn screen_toggle_remove_and_ranks() {
        let rows = rows();
        assert_eq!(toggle_screen("", &rows, 2), "HDMI-A-1", "按名字加，换了接口位置还是同一块");
        assert_eq!(toggle_screen("HDMI-A-1", &rows, 1), "HDMI-A-1,DP-1");
        assert_eq!(toggle_screen("HDMI-A-1,DP-1", &rows, 2), "DP-1", "点已选的就拿出来");
        assert_eq!(toggle_screen("2,3", &rows, 2), "3", "数字写法也算点到它");
        assert_eq!(toggle_screen("gone,DP-1", &rows, 3), "gone,DP-1,eDP-1", "对不上的项保留");
        assert_eq!(toggle_screen("DP-1", &rows, 9), "DP-1", "没有这块屏幕：不变");
        assert_eq!(remove_token("a,b,c", 1), "a,c");
        assert_eq!(remove_token("a,b", 5), "a,b");
        let ranks = screen_ranks(&tokens("HDMI-A-1, 1, HDMI-A-1"), &rows);
        assert_eq!((ranks.get(&2), ranks.get(&1), ranks.get(&3)), (Some(&1), Some(&2), None), "取第一个点到它的位置");
    }

    #[test]
    fn preference_chips_show_names_and_mark_missing_screens() {
        let chips = preference_chips(&tokens("2, ghost, DP-1"), &rows());
        assert_eq!(chips[0], json!({"index": 0, "token": "2", "connected": true, "label": "HDMI-A-1"}), "数字读作屏幕名");
        assert_eq!(chips[1], json!({"index": 1, "token": "ghost", "connected": false, "label": "ghost"}));
        assert_eq!(chips[2]["connected"], true);
    }

    #[test]
    fn screens_are_saved_through_the_model_and_cleared_by_removing_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[]);
        assert_eq!(m.toggle_screen(2), vec![Effect::Applied]);
        assert_eq!(file(dir.path(), "voice-screen").as_deref(), Some("HDMI-A-1\n"));
        m.toggle_screen(1);
        assert_eq!(m.value("screens"), Some("HDMI-A-1,DP-1"));
        let screens = m.screens_json();
        let rank = |n: usize| screens.as_array().unwrap().iter().find(|s| s["number"] == n).unwrap()["rank"].clone();
        assert_eq!((rank(1), rank(2), rank(3)), (json!(2), json!(1), json!(0)));
        assert_eq!(m.screen_order_json().as_array().unwrap().len(), 2);
        m.remove_screen_token(0);
        assert_eq!(m.value("screens"), Some("DP-1"));
        assert_eq!(file(dir.path(), "voice-screen").as_deref(), Some("DP-1\n"));
        assert_eq!(m.clear_screens(), vec![Effect::Applied]);
        assert!(!dir.path().join("voice-screen").exists(), "恢复默认：删掉文件");
        assert_eq!(m.value("screens"), Some(""));
        // 语音面板读到的是同一份。
        m.toggle_screen(3);
        assert_eq!(settings::voice_screens(None, Some(dir.path())), "eDP-1");
        assert_eq!(settings::choose_screen(&tokens("eDP-1"), &["DP-1".into(), "HDMI-A-1".into(), "eDP-1".into()]), Some(2));
    }

    #[test]
    fn screens_are_locked_by_the_environment() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[("PINSHUO_VOICE_SCREENS", "DP-1")]);
        assert!(m.toggle_screen(2).is_empty());
        assert!(m.remove_screen_token(0).is_empty());
        assert!(m.clear_screens().is_empty());
        assert_eq!(m.value("screens"), Some("DP-1"));
        assert!(!dir.path().join("voice-screen").exists());
    }

    #[test]
    fn real_screens_come_from_qml_and_sample_screens_ignore_them() {
        let json = r#"[{"name":"eDP-1","x":0,"y":0,"width":1920,"height":1080},{"name":"DP-2","x":1920,"y":0,"width":2560,"height":1440}]"#;
        let rows = screens_from_json(json);
        assert_eq!(rows.len(), 2);
        assert_eq!((rows[0].number, rows[0].primary, rows[1].number, rows[1].primary), (1, true, 2, false));
        assert!(screens_from_json("not json").is_empty());
        let dir = tempfile::tempdir().unwrap();
        let mut real = Model::new(Some(dir.path().to_path_buf()), Env::new(), false);
        assert_eq!(real.screens_json(), json!([]), "还没报来：没有屏幕");
        real.set_connected_screens(rows.clone());
        assert_eq!(real.screens_json().as_array().unwrap().len(), 2);
        assert_eq!(real.screens_json()[1]["label"], "2  DP-2  2560×1440");
        assert_eq!(real.screens_json()[0]["label"], "1  eDP-1  1920×1080  （主屏）");
        let mut sample = Model::new(Some(dir.path().to_path_buf()), Env::new(), true);
        sample.set_connected_screens(rows);
        assert_eq!(sample.screens_json().as_array().unwrap().len(), 3, "虚构的三块屏");
    }

    fn backend(id: &str, caps: &[pinshuo_proto::client::Capability]) -> pinshuo_proto::client::BackendStatus {
        pinshuo_proto::client::BackendStatus { backend_id: id.into(), engine_id: id.into(), capabilities: caps.iter().map(|c| *c as i32).collect(), connected: true, ..Default::default() }
    }

    fn overview(link: pinshuo_proto::ui::GatewayLink, backends: Vec<pinshuo_proto::client::BackendStatus>) -> pinshuo_proto::ui::ServiceOverview {
        pinshuo_proto::ui::ServiceOverview { gateway: link as i32, backends, ..Default::default() }
    }

    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_engine_list_is_the_speech_backends_of_a_connected_gateway_in_its_order() {
        use pinshuo_proto::client::Capability::{Pinyin, Speech};
        use pinshuo_proto::ui::GatewayLink::{Connected, Unreachable};
        let backends = vec![backend("doubao", &[Pinyin, Speech]), backend("wanxiang", &[Pinyin]), backend("sogou", &[Pinyin, Speech]), backend("doubao", &[Speech]), backend("bad id", &[Speech])];
        assert_eq!(speech_backends(&overview(Connected, backends.clone())), Some(ids(&["doubao", "sogou"])), "只要有语音能力的，去重，不合格的 id 丢掉");
        assert_eq!(speech_backends(&overview(Unreachable, backends)), None, "Gateway 不在线：说明不了什么");
        assert_eq!(speech_backends(&overview(Connected, vec![])), None, "老的 Gateway 没有后端列表");
        assert_eq!(speech_backends(&overview(Connected, vec![backend("wanxiang", &[Pinyin])])), None, "没有语音后端");
        let mut by_engine = backend("", &[Speech]);
        by_engine.engine_id = "qwen".into();
        assert_eq!(speech_backends(&overview(Connected, vec![by_engine])), Some(ids(&["qwen"])), "没有后端 id 就用引擎标识");
    }

    #[test]
    fn the_engine_switches_follow_the_gateway_and_keep_the_preference_file_intact() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[]);
        assert!(!m.set_engines(vec![]), "空列表不换");
        assert!(m.set_engines(ids(&["doubao", "sogou", "mystery"])));
        assert!(!m.set_engines(ids(&["doubao", "sogou", "mystery"])), "没变就不重建");
        let keys: Vec<&str> = m.entries.iter().filter(|e| e.key.starts_with("engine_")).map(|e| e.key.as_str()).collect();
        assert_eq!(keys, ["engine_doubao", "engine_sogou", "engine_mystery"]);
        assert_eq!(m.value("engine_sogou"), Some("on"), "没有偏好：都开着");
        assert_eq!(m.value("engine_xunfei"), None, "Gateway 里没有的引擎没有开关");
        assert!(m.set_value("engine_xunfei", "on").is_empty(), "没有的开关不处理");
        assert!(file(dir.path(), "speech-engines").is_none());

        // 用户已有的偏好文件(旧名字 local = sensevoice)里没有 sogou:面板上 sogou 是关的,打开后写回去,别的 id 原样保留。
        std::fs::write(dir.path().join("speech-engines"), "doubao,local,azure,funasr\n").unwrap();
        assert!(m.set_engines(ids(&["doubao", "sensevoice", "sogou"])));
        assert_eq!(m.value("engine_sogou"), Some("off"));
        assert_eq!(m.value("engine_sensevoice"), Some("on"));
        m.set_value("engine_sogou", "on");
        assert_eq!(file(dir.path(), "speech-engines").as_deref(), Some("doubao,sensevoice,sogou,azure,funasr\n"));
        assert_eq!(m.value("engine_sogou"), Some("on"));
    }

    #[test]
    fn the_pages_json_has_switches_for_the_given_engines_with_a_fallback_copy_for_new_ones() {
        let v = pages_json_for(&ids(&["sogou", "mystery"]));
        let entries: Vec<&Value> = v.as_array().unwrap().iter().flat_map(|p| p["groups"].as_array().unwrap()).flat_map(|g| g["entries"].as_array().unwrap()).filter(|e| e["key"].as_str().unwrap().starts_with("engine_")).collect();
        assert_eq!(entries.iter().map(|e| e["key"].as_str().unwrap()).collect::<Vec<_>>(), ["engine_sogou", "engine_mystery"]);
        assert_eq!(entries[0]["label"], "搜狗识别");
        assert_eq!(entries[0]["color"], engines::describe("sogou").1);
        assert_eq!(entries[1]["label"], "mystery 识别");
        assert_eq!(entries[1]["color"], engines::describe("mystery").1, "新登记的引擎也按名称哈希从 20 色色板取色");
        assert!(engines::PALETTE.contains(&entries[1]["color"].as_str().unwrap()));
    }

    #[test]
    fn shortcuts_are_listed_read_only_with_keys_from_the_frontends() {
        let dir = tempfile::tempdir().unwrap();
        let m = model_in(dir.path(), &[]);
        let page = pages().into_iter().find(|p| p.id == "shortcuts").unwrap();
        assert_eq!(page.groups.iter().map(|g| g.title.as_str()).collect::<Vec<_>>(), ["语音输入", "多路识别的选择卡", "拼音输入", "悬浮工具栏", "设置窗口"]);
        for g in &page.groups {
            for e in &g.entries {
                assert_eq!(e.control, Control::Shortcut);
                assert!(!m.value(&e.key).unwrap().is_empty(), "{}", e.key);
            }
        }
        assert_eq!(m.value("sc_voice_cancel"), Some("Esc"));
        assert_eq!(m.value("sc_choice_digit"), Some("1–9"));
        assert_eq!(m.value("sc_pinyin_digit"), Some("1–5"), "拼音选词是 1 到 5（页大小 5）");
        assert_eq!(m.value("sc_settings_search"), Some("Ctrl+F / /"));
        // 只有"按住说话"能换键:别的行没有选项。
        let with_choices: Vec<&str> = page.groups.iter().flat_map(|g| &g.entries).filter(|e| !e.choices.is_empty()).map(|e| e.key.as_str()).collect();
        assert_eq!(with_choices, ["sc_voice_key"]);
    }

    #[cfg(unix)]
    #[test]
    fn config_dir_is_shown_with_home_as_tilde() {
        let home = std::env::var("HOME").unwrap_or_default();
        if home.is_empty() {
            return;
        }
        let m = Model::new(Some(PathBuf::from(&home).join(".config/pinshuo")), Env::new(), true);
        assert_eq!(m.value("config_dir"), Some("~/.config/pinshuo"));
        let other = Model::new(Some(PathBuf::from("/etc/pinshuo")), Env::new(), true);
        assert_eq!(other.value("config_dir"), Some("/etc/pinshuo"));
        assert_eq!(Model::new(None, Env::new(), true).value("config_dir"), Some("（没有配置文件夹）"));
    }

    #[test]
    fn snapshot_arguments() {
        let args = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(snapshot_dir_from(&args(&["--listen", "/s", "--settings-snapshot", "/out"]), None), Some(PathBuf::from("/out")));
        assert_eq!(snapshot_dir_from(&args(&["--settings-snapshot=/out2"]), Some("/env")), Some(PathBuf::from("/out2")), "参数优先");
        assert_eq!(snapshot_dir_from(&args(&[]), Some("/env")), Some(PathBuf::from("/env")));
        assert_eq!(snapshot_dir_from(&args(&[]), Some("")), None);
        assert_eq!(snapshot_dir_from(&args(&["--settings-snapshot"]), None), None, "缺目录不算");
        assert_eq!(snapshot_dir_from(&args(&["--list-screens"]), None), None);
        assert!(sample_screens_from(&args(&["--sample-screens"]), None));
        assert!(sample_screens_from(&args(&[]), Some("1")));
        assert!(!sample_screens_from(&args(&[]), Some("")));
        assert!(!sample_screens_from(&args(&[]), None));
    }

    // ---- 识别引擎开关 ----

    /// 当前打开的引擎开关(按固定顺序)。
    fn engines_on(m: &Model) -> Vec<&'static str> {
        settings::SPEECH_ENGINE_IDS.iter().copied().filter(|id| m.value(&format!("engine_{id}")) == Some("on")).collect()
    }

    fn engine_file(dir: &Path) -> Option<String> {
        file(dir, "speech-engines")
    }

    #[test]
    fn engine_switches_sit_in_their_own_group_with_the_engine_colors() {
        let voice = pages().into_iter().find(|p| p.id == "voice").unwrap();
        let group = voice.groups.iter().find(|g| g.title == "识别引擎").expect("语音页有 识别引擎 组");
        assert_eq!(voice.groups.iter().map(|g| g.title.as_str()).collect::<Vec<_>>(), ["外观", "识别引擎", "位置", "上屏后缀", "提示音"]);
        assert!(group.note.contains("至少留一个") && group.note.contains("没列出的引擎，打开了也不会出现") && group.note.contains("连不上 Gateway 时"));
        let ids: Vec<&str> = group.entries.iter().map(|e| e.key.strip_prefix("engine_").unwrap()).collect();
        assert_eq!(ids, settings::SPEECH_ENGINE_IDS, "没有 Gateway 的后端时：六个开关，固定顺序");
        for e in &group.entries {
            let id = e.key.strip_prefix("engine_").unwrap();
            assert_eq!((e.control, e.env), (Control::Switch, "PINSHUO_SPEECH_ENGINES"), "{}", e.key);
            assert_eq!(e.color, engines::describe(id).1, "{id}：颜色取自 engines.rs（多路识别的通道）");
            assert_ne!(e.color, engines::NEUTRAL, "{id} 应有预设色板颜色，不是中性灰");
        }
    }

    #[test]
    fn with_no_preference_every_engine_switch_is_on_and_nothing_is_overridden() {
        let dir = tempfile::tempdir().unwrap();
        let m = model_in(dir.path(), &[]);
        assert_eq!(engines_on(&m), settings::SPEECH_ENGINE_IDS);
        assert!(settings::SPEECH_ENGINE_IDS.iter().all(|id| !m.is_overridden(&format!("engine_{id}"))));
        assert_eq!(m.value("overrides"), Some("没有"));
    }

    #[test]
    fn the_file_decides_which_switches_are_on_and_unknown_ids_get_no_switch() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("speech-engines"), "doubao+sensevoice, ghost\n").unwrap();
        let m = model_in(dir.path(), &[]);
        assert_eq!(engines_on(&m), ["doubao", "sensevoice"]);
        assert_eq!(m.value("engine_ghost"), None, "未知的 id 没有开关");
        assert!(!m.is_overridden("engine_doubao"));
    }

    #[test]
    fn turning_one_off_from_the_all_on_default_writes_the_rest_and_back_on_writes_all_six() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[]);
        assert_eq!(m.set_value("engine_xunfei", "off"), vec![Effect::Applied]);
        assert_eq!(engine_file(dir.path()).as_deref(), Some("doubao,sensevoice,azure,qwen,funasr\n"));
        assert_eq!(engines_on(&m), ["doubao", "sensevoice", "azure", "qwen", "funasr"]);
        assert_eq!((m.notice(), m.failed()), ("已保存", false));
        assert_eq!(m.set_value("engine_xunfei", "on"), vec![Effect::Applied]);
        assert_eq!(engine_file(dir.path()).as_deref(), Some("doubao,xunfei,sensevoice,azure,qwen,funasr\n"), "全部打开也写下来，和没有偏好等价");
        assert_eq!(engines_on(&model_in(dir.path(), &[])), settings::SPEECH_ENGINE_IDS, "读回来一样");
    }

    #[test]
    fn switches_add_and_remove_in_the_fixed_order() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("speech-engines"), "funasr\n").unwrap();
        let mut m = model_in(dir.path(), &[]);
        m.set_value("engine_doubao", "on");
        assert_eq!(engine_file(dir.path()).as_deref(), Some("doubao,funasr\n"), "写的时候按固定顺序排");
        m.set_value("engine_funasr", "off");
        assert_eq!(engine_file(dir.path()).as_deref(), Some("doubao\n"));
        assert_eq!(engines_on(&m), ["doubao"]);
    }

    #[test]
    fn the_last_engine_cannot_be_turned_off() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("speech-engines"), "doubao\n").unwrap();
        let mut m = model_in(dir.path(), &[]);
        assert!(m.set_value("engine_doubao", "off").is_empty(), "一路都不剩，拒绝");
        assert!(m.failed());
        assert_eq!(m.notice(), "至少留一路识别引擎；要关掉这一路，先打开别的");
        assert_eq!(engine_file(dir.path()).as_deref(), Some("doubao\n"), "文件不变");
        assert_eq!(engines_on(&m), ["doubao"], "开关还是开着");
        // 先打开别的,就能关它;拒绝之后的成功改动清掉红色状态
        assert_eq!(m.set_value("engine_sensevoice", "on"), vec![Effect::Applied]);
        assert!(!m.failed());
        assert_eq!(m.set_value("engine_doubao", "off"), vec![Effect::Applied]);
        assert_eq!(engine_file(dir.path()).as_deref(), Some("sensevoice\n"));
    }

    #[test]
    fn from_the_default_the_sixth_switch_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[]);
        for id in &settings::SPEECH_ENGINE_IDS[1..] {
            assert_eq!(m.set_value(&format!("engine_{id}"), "off"), vec![Effect::Applied], "{id}");
        }
        assert_eq!(engines_on(&m), ["doubao"]);
        assert!(m.set_value("engine_doubao", "off").is_empty());
        assert!(m.failed());
        assert_eq!(engine_file(dir.path()).as_deref(), Some("doubao\n"));
    }

    #[test]
    fn unknown_engine_ids_survive_every_toggle_and_go_after_the_known_ones() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("speech-engines"), "ghost,sensevoice,other\n").unwrap();
        let mut m = model_in(dir.path(), &[]);
        m.set_value("engine_doubao", "on");
        assert_eq!(engine_file(dir.path()).as_deref(), Some("doubao,sensevoice,ghost,other\n"));
        m.set_value("engine_sensevoice", "off");
        assert_eq!(engine_file(dir.path()).as_deref(), Some("doubao,ghost,other\n"));
        m.set_value("engine_xunfei", "on");
        assert_eq!(engine_file(dir.path()).as_deref(), Some("doubao,xunfei,ghost,other\n"));
        assert_eq!(engines_on(&m), ["doubao", "xunfei"]);
    }

    #[test]
    fn an_unknown_id_counts_as_an_engine_that_is_on_for_the_last_one_rule() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("speech-engines"), "doubao,ghost\n").unwrap();
        let mut m = model_in(dir.path(), &[]);
        assert_eq!(m.set_value("engine_doubao", "off"), vec![Effect::Applied], "ghost 还在，列表不空");
        assert_eq!(engine_file(dir.path()).as_deref(), Some("ghost\n"));
        assert!(engines_on(&m).is_empty(), "没有已知的开关是开着的");
    }

    #[test]
    fn the_environment_decides_the_engines_and_the_switches_say_so() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("speech-engines"), "doubao\n").unwrap();
        let mut m = model_in(dir.path(), &[("PINSHUO_SPEECH_ENGINES", " sensevoice+azure ")]);
        assert_eq!(engines_on(&m), ["sensevoice", "azure"], "文件被环境变量盖住");
        for id in settings::SPEECH_ENGINE_IDS {
            assert!(m.is_overridden(&format!("engine_{id}")), "{id} 显示来自环境变量");
        }
        assert_eq!(m.value("overrides"), Some("PINSHUO_SPEECH_ENGINES=sensevoice+azure"), "同一个变量只列一行");
        assert!(m.set_value("engine_qwen", "on").is_empty(), "环境变量设着时不写");
        assert!(m.failed());
        assert!(m.notice().contains("PINSHUO_SPEECH_ENGINES"), "{}", m.notice());
        assert_eq!(engine_file(dir.path()).as_deref(), Some("doubao\n"));
        assert_eq!(engines_on(&m), ["sensevoice", "azure"]);
    }

    #[test]
    fn an_environment_value_with_no_engine_in_it_is_not_an_override() {
        let dir = tempfile::tempdir().unwrap();
        let m = model_in(dir.path(), &[("PINSHUO_SPEECH_ENGINES", " , + ")]);
        assert!(!m.is_overridden("engine_doubao"));
        assert_eq!(engines_on(&m), settings::SPEECH_ENGINE_IDS);
    }

    #[test]
    fn an_environment_list_of_unknown_ids_only_switches_every_known_engine_off() {
        let dir = tempfile::tempdir().unwrap();
        let m = model_in(dir.path(), &[("PINSHUO_SPEECH_ENGINES", "ghost")]);
        assert!(engines_on(&m).is_empty());
        assert!(m.is_overridden("engine_doubao"));
    }

    #[test]
    fn the_engine_file_is_written_atomically_into_a_folder_that_may_not_exist_yet() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("pinshuo");
        let mut m = Model::new(Some(base.clone()), Env::new(), true);
        m.set_value("engine_funasr", "off");
        assert_eq!(std::fs::read_to_string(base.join("speech-engines")).unwrap(), "doubao,xunfei,sensevoice,azure,qwen\n");
        assert_eq!(std::fs::read_dir(&base).unwrap().count(), 1, "没有留下临时文件");
    }

    #[test]
    fn a_failed_engine_write_leaves_the_switch_where_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("file");
        std::fs::write(&blocker, "x").unwrap();
        let mut m = Model::new(Some(blocker.join("sub")), Env::new(), true);
        assert!(m.set_value("engine_xunfei", "off").is_empty());
        assert!(m.failed());
        assert!(m.notice().starts_with("保存失败："), "{}", m.notice());
        assert_eq!(m.value("engine_xunfei"), Some("on"), "值不变");
    }
}

/// 快照模式的端到端测试:真的启动辅助进程(offscreen、软件渲染),`--settings-snapshot` 让设置窗口渲染每一页、搜索和一次改动,
/// 检查写出的状态(JSON)、PNG 和落到文件里的设置。设置 PINSHUO_UI_TEST_SHOTS 时 PNG 留在 `$PINSHUO_UI_TEST_SHOTS/settings/`(`run-in-container.sh shots`)。
/// 被测的可执行文件是 target/debug/pinshuo-ui,所以先 cargo build 再 cargo test。
#[cfg(test)]
mod snapshot_tests {
    use super::*;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    /// 辅助进程的监听地址:Unix 上是临时目录里的 socket 文件;Windows 上是带进程号的命名管道名。
    fn listen_address(dir: &Path) -> PathBuf {
        if cfg!(windows) {
            PathBuf::from(format!(r"\\.\pipe\pinshuo-ui-settings-test-{}", std::process::id()))
        } else {
            dir.join("ui.sock")
        }
    }

    fn app_binary() -> PathBuf {
        let target = std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from).unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("target"));
        let path = target.join("debug").join(if cfg!(windows) { "pinshuo-ui.exe" } else { "pinshuo-ui" });
        assert!(path.exists(), "找不到 {}；请先 cargo build", path.display());
        path
    }

    /// (宽, 高, 每像素字节数, 像素)。
    fn decode(path: &Path) -> (usize, usize, usize, Vec<u8>) {
        let decoder = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(path).unwrap()));
        let mut reader = decoder.read_info().unwrap();
        let mut buf = vec![0; reader.output_buffer_size()];
        let info = reader.next_frame(&mut buf).unwrap();
        buf.truncate(info.buffer_size());
        (info.width as usize, info.height as usize, info.color_type.samples(), buf)
    }

    fn near(px: &[u8], rgb: (u8, u8, u8)) -> bool {
        px[0].abs_diff(rgb.0) < 4 && px[1].abs_diff(rgb.1) < 4 && px[2].abs_diff(rgb.2) < 4
    }

    /// 图里符合某个颜色的像素数,限定在 x < x_max 的区域。
    fn count(path: &Path, rgb: (u8, u8, u8), x_max: usize) -> usize {
        let (w, _h, ch, bytes) = decode(path);
        bytes.chunks(ch).enumerate().filter(|(i, px)| i % w < x_max && near(px, rgb)).count()
    }

    fn pixel(path: &Path, x: usize, y: usize) -> Vec<u8> {
        let (w, _h, ch, bytes) = decode(path);
        bytes[(y * w + x) * ch..(y * w + x + 1) * ch].to_vec()
    }

    const INK: (u8, u8, u8) = (0x17, 0x19, 0x1d);
    const PAPER: (u8, u8, u8) = (0xf2, 0xf0, 0xea);
    const SIDE: (u8, u8, u8) = (0xe8, 0xe5, 0xdb);
    const CARD: (u8, u8, u8) = (0xff, 0xfd, 0xf8);

    fn state(dir: &Path, name: &str) -> Value {
        let text = std::fs::read_to_string(dir.join(format!("{name}.json"))).unwrap_or_else(|e| panic!("没有 {name}.json:{e}"));
        serde_json::from_str(&text).unwrap()
    }

    fn group_titles(v: &Value) -> Vec<String> {
        v["groups"].as_array().unwrap().iter().map(|g| g["title"].as_str().unwrap().to_owned()).collect()
    }

    fn rows(v: &Value) -> Vec<String> {
        v["groups"].as_array().unwrap().iter().flat_map(|g| g["rows"].as_array().unwrap().iter().map(|r| r.as_str().unwrap().to_owned())).collect()
    }

    #[test]
    fn the_settings_window_renders_every_page_and_an_edit_writes_the_files() {
        let tmp = tempfile::tempdir().unwrap();
        let out = match std::env::var_os("PINSHUO_UI_TEST_SHOTS") {
            Some(d) => PathBuf::from(d).join("settings"),
            None => tmp.path().join("shots"),
        };
        // 先清空:留着上次的图会让"已渲染"的检查不等本次渲染就通过。
        let _ = std::fs::remove_dir_all(&out);
        let cfg = out.join("config");
        std::fs::create_dir_all(&cfg).unwrap();
        // 引擎:豆包和 Azure 开着,讯飞等关着,文件里还有一个 Gateway 配的未知 id(只保留,不给开关)
        for (name, text) in [("voice-position", "lower-middle\n"), ("voice-screen", "HDMI-A-1,ghost\n"), ("voice-sound-style", "bell\n"), ("voice-sound-volume", "high\n"), ("voice-sound-done", "off\n"), ("speech-engines", "doubao,azure,ghost\n")] {
            std::fs::write(cfg.join(name), text).unwrap();
        }
        // 词表:快照模式读写 <快照目录>/vocabulary/。台阶写的热词(带拼音)、两个文件里的术语,面板都要读出来。
        let vocab = out.join("vocabulary");
        for (name, text) in [
            ("hotwords/taijie.txt", "# 台阶\n拼说 pin shuo\n万象 wan xiang\n"),
            ("hotwords/cli.txt", "台阶\n雾凇\n"),
            ("voice-terms/taijie.txt", "拼说 | 品说 | 拼硕\n"),
            ("voice-terms/cli.txt", "HagiCode | 哈基code | hagi code\n"),
        ] {
            std::fs::create_dir_all(vocab.join(name).parent().unwrap()).unwrap();
            std::fs::write(vocab.join(name), text).unwrap();
        }
        let xdg = tmp.path().join("xdg"); // 辅助进程的其他部分(工具栏)读的配置目录,与真实的隔开
        let log = std::fs::File::create(out.join("stderr.log")).unwrap();
        let mut child = Command::new(app_binary())
            .arg("--listen")
            .arg(listen_address(tmp.path()))
            .arg("--settings-snapshot")
            .arg(&out)
            .arg("--sample-screens")
            .env("XDG_CONFIG_HOME", &xdg)
            .env("APPDATA", &xdg)
            .env("PINSHUO_VOICE_SIZE", "medium") // 一个环境变量覆盖:"来自环境变量"的提示
            .env_remove("PINSHUO_VOICE_SOUND")
            .env_remove("PINSHUO_VOICE_POSITION")
            .env_remove("PINSHUO_VOICE_SCREENS")
            .env_remove("PINSHUO_VOICE_KEY")
            .env_remove("PINSHUO_SPEECH_ENGINES")
            .env_remove("PINSHUO_PINYIN_ENGINES")
            .env_remove("PINSHUO_VOCABULARY_DIR")
            .env("PINSHUO_UI_SAMPLE_PINYIN_BACKENDS", "doubao,wanxiang,rime-frost,libime") // Gateway 只登记了这四路,缺 QQ拼音
            .stdin(Stdio::null())
            .stderr(log)
            .spawn()
            .expect("无法启动 pinshuo-ui");
        let deadline = Instant::now() + Duration::from_secs(90);
        let done = out.join("done");
        while !done.exists() {
            if let Some(status) = child.try_wait().unwrap() {
                panic!("辅助进程提前退出了（{status}）：{}", std::fs::read_to_string(out.join("stderr.log")).unwrap_or_default());
            }
            assert!(Instant::now() < deadline, "90 秒内快照没有做完：{:?}", std::fs::read_dir(&out).unwrap().map(|e| e.unwrap().file_name()).collect::<Vec<_>>());
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = child.kill();
        let _ = child.wait();

        // QML 没有出错:绑定循环、类型错误、未定义的名字……都会以文件名和行号出现在日志里。
        let stderr = std::fs::read_to_string(out.join("stderr.log")).unwrap_or_default();
        let bad: Vec<&str> = stderr.lines().filter(|l| l.contains("SettingsPanel.qml")).collect();
        assert!(bad.is_empty(), "设置面板的 QML 有警告或错误：\n{}", bad.join("\n"));

        // 每一步都有 PNG 和状态。
        let steps = ["settings", "settings-pinyin", "settings-vocabulary", "settings-toolbar", "settings-shortcuts", "settings-general", "settings-voice-position", "settings-voice-sound", "settings-voice-full", "settings-shortcuts-full", "settings-pinyin-full", "settings-pinyin-profile", "settings-search", "settings-empty", "settings-edited", "settings-vocabulary-full", "settings-vocabulary-edited", "settings-vocabulary-refused", "settings-vocabulary-bulk"];
        for name in steps {
            let png = out.join(format!("{name}.png"));
            let (w, h, ch, bytes) = decode(&png);
            let st = state(&out, name);
            assert_eq!((w as u64, h as u64), (st["width"].as_u64().unwrap(), st["height"].as_u64().unwrap()), "{name}：图的大小就是窗口的大小");
            assert!(w >= 780 && h >= 620, "{name}:{w}x{h}");
            // 左边是侧栏的颜色,右边卡片外的空白是页面底色,不是一张空白或全黑的图。
            assert!(near(&pixel(&png, 4, 4), SIDE), "{name}：侧栏底色 {:?}", pixel(&png, 4, 4));
            assert!(near(&pixel(&png, w - 16, 4), PAPER), "{name}：页面底色（卡片右边的空白） {:?}", pixel(&png, w - 16, 4));
            let distinct: std::collections::HashSet<&[u8]> = bytes.chunks(ch).collect();
            assert!(distinct.len() > 20, "{name}：颜色太少，像是空白图（{}）", distinct.len());
        }

        // 第一页:语音输入。
        let first = state(&out, "settings");
        assert_eq!(first["page"], "voice");
        assert_eq!(group_titles(&first), ["外观", "识别引擎", "位置", "上屏后缀", "提示音"]);
        assert_eq!(
            rows(&first),
            ["size", "engine_doubao", "engine_xunfei", "engine_sensevoice", "engine_azure", "engine_qwen", "engine_funasr", "position", "screens", "suffix_enabled", "suffix_text", "suffix_blacklist", "sound_start", "sound_done", "sound_style", "sound_volume"]
        );
        let v = &first["values"];
        assert_eq!((v["size"].as_str(), v["position"].as_str(), v["sound_style"].as_str(), v["sound_volume"].as_str()), (Some("medium"), Some("lower-middle"), Some("bell"), Some("high")), "文件和环境变量读出来的值");
        assert_eq!((v["sound_start"].as_str(), v["sound_done"].as_str()), (Some("on"), Some("off")));
        let engines_on: Vec<&str> = ["doubao", "xunfei", "sensevoice", "azure", "qwen", "funasr"].into_iter().filter(|id| v[format!("engine_{id}")] == "on").collect();
        assert_eq!(engines_on, ["doubao", "azure"], "speech-engines 文件：豆包和 Azure 开着，ghost 没有开关");
        assert!(first["overrides"].get("engine_doubao").is_none(), "文件设的，不是环境变量");
        assert!(first["overrides"].get("size").is_some() && first["overrides"].get("position").is_none(), "只有环境变量设了的才是覆盖");
        let screens = first["screens"].as_array().unwrap();
        assert_eq!(screens.iter().map(|s| s["name"].as_str().unwrap()).collect::<Vec<_>>(), ["DP-1", "HDMI-A-1", "eDP-1"], "虚构的三块屏");
        assert_eq!(screens.iter().map(|s| s["rank"].as_u64().unwrap()).collect::<Vec<_>>(), [0, 1, 0], "HDMI-A-1 在优先顺序里排第一");
        assert_eq!(first["screenOrder"][0]["label"], "HDMI-A-1");
        assert_eq!(first["screenOrder"][1]["connected"], false, "没连着的项还留着，可以移出");
        assert!(first["contentHeight"].as_f64().unwrap() > first["viewHeight"].as_f64().unwrap(), "语音页比窗口高，要滚动");
        // 选中的页面在侧栏里是一块墨色;搜索时没有选中的页面。
        let ink_selected = count(&out.join("settings.png"), INK, 188);
        let ink_searching = count(&out.join("settings-search.png"), INK, 188);
        assert!(ink_selected > ink_searching + 4000, "侧栏墨色像素：选中 {ink_selected}，搜索 {ink_searching}");
        // 页面里有卡片(白底)。
        assert!(count(&out.join("settings.png"), CARD, 100_000) > 20_000, "卡片的底色");

        // 滚动:位置页和提示音页看到的内容不同。
        let (a, b) = (state(&out, "settings-voice-position"), state(&out, "settings-voice-sound"));
        assert!(a["contentY"].as_f64().unwrap() > 50.0 && b["contentY"].as_f64().unwrap() > a["contentY"].as_f64().unwrap(), "两张滚到不同位置");
        // 高窗口里整页可见:不用滚动。
        let full = state(&out, "settings-voice-full");
        assert!(full["contentHeight"].as_f64().unwrap() <= full["viewHeight"].as_f64().unwrap() + 1.0, "整页在高窗口里放得下：{full}");

        // 拼音页:方案在最上面,没有偏好时是"自定义";缺 QQ拼音的均衡方案照样选得上,文件写的是方案的整个列表。
        let pinyin = state(&out, "settings-pinyin-full");
        assert_eq!(group_titles(&pinyin), ["方案", "拼音引擎", "输入方式", "候选窗", "候选卡片配色"]);
        assert_eq!(rows(&pinyin)[0], "pinyin_profile");
        assert_eq!(pinyin["values"]["pinyin_profile"], "custom");
        assert!(pinyin["contentHeight"].as_f64().unwrap() <= pinyin["viewHeight"].as_f64().unwrap() + 1.0, "拼音页整页放得下：{pinyin}");
        let chosen = state(&out, "settings-pinyin-profile");
        assert_eq!(chosen["values"]["pinyin_profile"], "balanced");
        assert_eq!(chosen["values"]["pinyin_engine_doubao"], "off");
        assert_eq!(chosen["notice"], "已保存");
        assert_eq!(std::fs::read_to_string(cfg.join("pinyin-engines")).unwrap(), "rime-frost,libime,qqpinyin\n");

        // 其他页面。
        let toolbar = state(&out, "settings-toolbar");
        assert_eq!((toolbar["page"].as_str(), group_titles(&toolbar), rows(&toolbar)), (Some("toolbar"), vec!["显示".to_owned()], vec!["toolbar".to_owned()]));
        assert_eq!(toolbar["values"]["toolbar"], "on");
        let shortcuts = state(&out, "settings-shortcuts-full");
        assert_eq!(group_titles(&shortcuts), ["语音输入", "多路识别的选择卡", "拼音输入", "悬浮工具栏", "设置窗口"]);
        assert_eq!(rows(&shortcuts).len(), 17);
        assert!(shortcuts["contentHeight"].as_f64().unwrap() <= shortcuts["viewHeight"].as_f64().unwrap() + 1.0, "快捷键页整页放得下：{shortcuts}");
        let general = state(&out, "settings-general");
        assert_eq!(rows(&general), ["config_dir", "overrides"]);
        assert_eq!(general["values"]["overrides"], "PINSHUO_VOICE_SIZE=medium");
        assert!(general["values"]["config_dir"].as_str().unwrap().replace('\\', "/").ends_with("/config"), "快照模式用快照目录里的 config:{}", general["values"]["config_dir"]);

        // 搜索:"屏幕" 命中屏幕和位置等,组名带页名;没有结果的搜索显示空状态。
        let search = state(&out, "settings-search");
        assert_eq!((search["searching"].as_bool(), search["query"].as_str()), (Some(true), Some("屏幕")));
        let found = rows(&search);
        assert!(found.contains(&"screens".to_owned()) && found.contains(&"position".to_owned()), "{found:?}");
        assert!(group_titles(&search).iter().all(|t| t.contains(" · ")), "{:?}", group_titles(&search));
        let empty = state(&out, "settings-empty");
        assert!(empty["groups"].as_array().unwrap().is_empty());
        let empty_png = out.join("settings-empty.png");
        let page_cards = count(&empty_png, CARD, 100_000) - count(&empty_png, CARD, 188); // 侧栏里的搜索框也是卡片色
        assert!(page_cards < 200, "没有结果时页面里没有卡片：{page_cards}");

        // 改动:音色换成玻璃、点了第三块屏幕、大小改成大(环境变量覆盖着,所以生效的还是中)。
        let edited = state(&out, "settings-edited");
        assert_eq!(edited["values"]["sound_style"], "glass");
        assert_eq!(edited["values"]["size"], "medium", "环境变量仍然覆盖");
        assert_eq!(edited["notice"], "已保存");
        assert_eq!(edited["failed"], false);
        assert!(edited["applied"].as_u64().unwrap() >= 6, "六次改动：{}", edited["applied"]);
        assert_eq!(edited["values"]["suffix_enabled"], "on");
        assert_eq!(edited["values"]["suffix_text"], "这段信息来自于语音识别");
        assert_eq!(edited["values"]["engine_qwen"], "on", "打开 Qwen3 识别");
        assert_eq!(std::fs::read_to_string(cfg.join("speech-engines")).unwrap(), "doubao,azure,qwen,ghost\n", "固定顺序，ghost 留在后面");
        assert_eq!(edited["screens"][2]["rank"], 3, "eDP-1 加在优先顺序的最后");
        assert_eq!(std::fs::read_to_string(cfg.join("voice-sound-style")).unwrap(), "glass\n");
        assert_eq!(std::fs::read_to_string(cfg.join("voice-size")).unwrap(), "large\n", "文件照写");
        assert_eq!(std::fs::read_to_string(cfg.join("voice-screen")).unwrap(), "HDMI-A-1,ghost,eDP-1\n");
        assert!(!xdg.join("pinshuo").join("voice-sound-style").exists(), "快照模式不碰真实的配置目录");

        // 词表页:两组加文件夹,热词和术语从快照目录的词表文件夹里读出来(最近的在前,术语按正确写法合并)。
        let vocabulary = state(&out, "settings-vocabulary-full");
        assert_eq!(vocabulary["page"], "vocabulary");
        assert_eq!(group_titles(&vocabulary), ["语音热词", "语音术语", "文件"]);
        assert_eq!(rows(&vocabulary), ["hotwords", "terms", "vocab_dir"]);
        assert!(vocabulary["contentHeight"].as_f64().unwrap() <= vocabulary["viewHeight"].as_f64().unwrap() + 1.0, "词表页整页放得下：{vocabulary}");
        let list = |st: &Value, key: &str| -> Vec<Value> { serde_json::from_str(st["values"][key].as_str().unwrap()).unwrap() };
        let texts = |items: &[Value]| items.iter().map(|i| i["text"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
        assert_eq!(texts(&list(&vocabulary, "hotwords")), ["雾凇", "台阶", "万象", "拼说"]);
        assert_eq!(texts(&list(&vocabulary, "terms")), ["HagiCode", "拼说"]);
        assert!(vocabulary["values"]["vocab_dir"].as_str().unwrap().replace('\\', "/").ends_with("/vocabulary"), "快照模式用快照目录里的 vocabulary:{}", vocabulary["values"]["vocab_dir"]);
        assert!(vocabulary["overrides"].get("vocab_dir").is_none());
        // 页面里有可见的内容:卡片、墨色的"添加"按钮(每组一个,至少几百像素)。
        assert!(count(&out.join("settings-vocabulary-full.png"), CARD, 100_000) > 20_000, "卡片的底色");
        assert!(count(&out.join("settings-vocabulary-full.png"), INK, 100_000) - count(&out.join("settings-vocabulary-full.png"), INK, 188) > 1500, "两个添加按钮是墨色的");

        // 添加和删除:写的是词表目录里的文件,别的行原样保留;成功是"已保存"。
        let edited = state(&out, "settings-vocabulary-edited");
        assert_eq!((edited["notice"].as_str(), edited["failed"].as_bool()), (Some("已保存"), Some(false)), "{edited}");
        assert_eq!(texts(&list(&edited, "hotwords")), ["HagiCode", "雾凇", "台阶", "拼说"], "加了 HagiCode、删了万象");
        // (后面的"很长的列表"步骤还会往 cli.txt 里追加,所以这两处只比开头)
        assert!(std::fs::read_to_string(vocab.join("hotwords/cli.txt")).unwrap().starts_with("台阶\n雾凇\nHagiCode\n"));
        assert_eq!(std::fs::read_to_string(vocab.join("hotwords/taijie.txt")).unwrap(), "# 台阶\n拼说 pin shuo\n", "删万象只删它那一行");
        let terms = list(&edited, "terms");
        assert_eq!(texts(&terms), ["Gateway", "HagiCode", "拼说"], "加了 Gateway;拼说两个误识别写法删了一个,条目还在");
        assert_eq!(terms[0]["wrongs"], json!(["盖特维", "盖特威"]));
        assert!(std::fs::read_to_string(vocab.join("voice-terms/cli.txt")).unwrap().starts_with("HagiCode | 哈基code | hagi code\nGateway | 盖特维 | 盖特威\n"));
        assert_eq!(std::fs::read_to_string(vocab.join("voice-terms/taijie.txt")).unwrap(), "拼说 | 拼硕\n");
        // 批量添加里有一行不对:一条都不写,状态条是红的,列表和文件都没变。
        let refused = state(&out, "settings-vocabulary-refused");
        assert_eq!(refused["failed"], true);
        assert!(refused["notice"].as_str().unwrap().contains("第 2 行") && refused["notice"].as_str().unwrap().contains("一条都没有写入"), "{}", refused["notice"]);
        assert_eq!(texts(&list(&refused, "terms")), ["Gateway", "HagiCode", "拼说"]);
        assert!(!std::fs::read_to_string(vocab.join("voice-terms/cli.txt")).unwrap().contains("好的"));
        assert!(!cfg.join("hotwords").exists() && !cfg.join("voice-terms").exists(), "词表不写进配置目录");
        // 批量添加区展开的那张图比没展开的高亮处更多(多了一个输入框和按钮):内容更高。
        let bulk = state(&out, "settings-vocabulary-bulk");
        assert!(bulk["contentHeight"].as_f64().unwrap() > refused["contentHeight"].as_f64().unwrap() + 100.0, "展开批量添加后页面变高：{} → {}", refused["contentHeight"], bulk["contentHeight"]);

        // 很长的列表(300 条热词、80 条术语):页面不跟着变长,每个列表在自己固定高度的框里滚;滚到底再显示下一批。
        let many = state(&out, "settings-vocabulary-many");
        assert_eq!(list(&many, "hotwords").len(), 300 + 4, "300 条都写进了文件和列表");
        assert_eq!(list(&many, "terms").len(), 80 + 3);
        let f = |v: &Value| v.as_f64().unwrap();
        assert!(f(&many["contentHeight"]) < 1500.0, "列表很长,页面高度仍有上限:{}", many["contentHeight"]);
        for key in ["hotwords", "terms"] {
            let l = &many["lists"][key];
            assert!(f(&l["height"]) <= 240.0 + 1.0, "{key} 的列表框最高 240 像素:{l}");
            assert!(f(&l["contentHeight"]) > f(&l["height"]) + 50.0, "{key} 在框里滚动:{l}");
        }
        let scrolled = state(&out, "settings-vocabulary-many-scrolled");
        assert!(f(&scrolled["lists"]["hotwords"]["contentY"]) > 0.0, "热词列表滚到了底:{}", scrolled["lists"]["hotwords"]);
        assert!(f(&scrolled["lists"]["hotwords"]["contentHeight"]) > f(&many["lists"]["hotwords"]["contentHeight"]) + 100.0, "滚到底后显示了下一批:{} → {}", many["lists"]["hotwords"], scrolled["lists"]["hotwords"]);
        assert!(f(&scrolled["lists"]["terms"]["contentY"]) > 100.0, "术语列表滚到了中间:{}", scrolled["lists"]["terms"]);
        assert!((f(&scrolled["contentHeight"]) - f(&many["contentHeight"])).abs() < 60.0, "列表里滚动不改变页面高度:{} → {}", many["contentHeight"], scrolled["contentHeight"]);
    }
}
