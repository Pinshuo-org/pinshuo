//! Settings panel: one window holds all of the input method's settings. The UI is in `qml/SettingsPanel.qml`; this file is its registry, read/write logic and bridge (`SettingsBridge`).
//! Ported from Taijie's `scripts/taijie-settings`: the left side is the page list and search; the right side holds the current page's groups, one card per group, one setting per row;
//! changes take effect and are written to file at once; a "已保存" (saved) note appears at the bottom right.
//!
//! External interface (other modules use only this one):
//! - `request_open(page)`: opens the settings panel (from the frontend's `OpenSettings`, or the toolbar's gear). Can be called from any thread. An unknown page id opens the first page.
//!
//! ## Pages and settings (`pages()`)
//!
//! | Page | Settings | Where it is stored |
//! | --- | --- | --- |
//! | `voice` Voice input | Panel size; speech engines (one switch per backend with speech capability in the Gateway; when the Gateway is unreachable, the six common ones are shown first, see below); position; which screen (click the screen map to set the priority order); commit-suffix switch and content; start/done sound switches; sound timbre (nine kinds); volume (three levels); changing timbre or volume plays a preview | Settings files in `~/.config/pinshuo/`, see the table in `settings.rs`; environment variables take precedence |
//! | `pinyin` Pinyin input | Engine profiles (five built-in profiles; one click swaps in a whole set of pinyin engines; cards show the hit rate and latency from experiments, which engines are missing, and a link to the docs; decision 0039) | Writes the `pinyin-engines` file (same as the per-engine switches below); `profiles.rs` is the profile table |
//! | | Pinyin engines (one switch per backend with pinyin capability in the Gateway; at least one must stay on; changes take effect at the next composition, decision 0025) | `pinyin-engines` file or `PINSHUO_PINYIN_ENGINES`, same format as `speech-engines` |
//! | | Candidate shaping (decision 0072, `composing` stage, after the engine switches): fusion strategy (`coverage-majority` default, `rrf`, `anchor`, `majority`), personal lexicon on/off, lexicon injection (`off`/`full`/`prefix`), context rerank on/off, sentence correction on/off, in the order the Gateway runs them; the steps cannot be reordered; nothing acts with a single pinyin backend; a change applies from the next composition | `pinyin-fusion`, `pinyin-lexicon`, `pinyin-lexicon-inject`, `pinyin-context-rerank`, `pinyin-lexicon-correct` files through the shared store (no environment variables); an unwritten row shows the table default, the Gateway then follows `gateway.toml` |
//! | | Candidate window style: Pinshuo's own candidate card (default) or the system's candidate window | `candidate-ui` file (`custom`/`system`); the frontend rereads it before each card is sent, taking effect at the next keypress |
//! | | Pinyin lifecycle (decision 0071): the page is a timeline like the voice one. `composing` holds the profile, the engine switches and the candidate window; `committed` holds a note on the undo window and the two taps (decision export, outcome statistics), which are the voice settings under the row keys `pinyin_tap_*` | `tap-decision-log`, `tap-outcome-stats` (same files as the voice taps; either row changes both); the ending chips show the pinyin totals |
//! | `images` Images (gallery) | Offer pictures while typing pinyin (switch, default off); the key that starts the number list (`#` by default); keyword matching on or off; how many pictures a keyword adds (1 to 5). Then the gallery itself: thumbnail grid, filter, sort, add (drop files, paste paths, paste the clipboard picture), and an editor for the selected picture (title, fixed number, keywords with their pinyin, delete) | `images`, `images-prefix`, `images-keywords`, `images-max` files (`pinshuo-config` `Store`); the pictures live in the gallery directory (`PINSHUO_IMAGES_DIR` or `$XDG_DATA_HOME/pinshuo/images`, same as the command line `pinshuo image`), and the read/write rules are in `pinshuo-config` (`gallery`), the panel's own tidying in `gallery_panel.rs`, the editor in `qml/GalleryEditor.qml`; the Gateway side (matching while typing) is decision 0067 step 3 |
//! | `vocabulary` Vocabulary | Voice hotwords (tags; add, remove, batch add, filter), voice terms (a correct spelling plus several misrecognized spellings; delete a whole entry or one spelling at a time), vocabulary folder (read-only) | `hotwords/*.txt` and `voice-terms/*.txt` in the vocabulary directory (`PINSHUO_VOCABULARY_DIR` or `$XDG_DATA_HOME/pinshuo/vocabulary`, same as the Gateway and command line); read/write rules are in `pinshuo-config`, the panel's own tidying is in `vocabulary_panel.rs`; does not connect to the Gateway, which rereads on modification time, taking effect at the next voice input (decision 0043) |
//! | `maintenance` Engine maintenance | Scheduled restarts: restart times (local time `HH:MM`, comma-separated, at most four; empty = no scheduled restart), participating engines (empty = all engines wired to the supervisor). Decision 0051 | `engine-restart-times` and `engine-restart-engines` files; the Gateway mounts the config directory read-only and rereads it within about ten seconds, restarting engines one by one at the scheduled time |
//! | | Deployment (Linux only, decision 0076): whether the Gateway and the Wanxiang backend run in containers or as systemd user services, and a button that opens a terminal running `pinshuo-install install --mode <other> --with-ui` (sudo asks for the password there); no button without the install script's copy | Not stored by the panel: the mode is the `MODE=` line of the install script's config (`~/.config/pinshuo-install/config`), reread each time the panel opens; `deployment_panel.rs` |
//! | `toolbar` Floating toolbar | Show the floating toolbar | `toolbar` file; the toolbar is notified at once on change (`toolbar::set_enabled`) |
//! | `shortcuts` Shortcuts | The "hold to talk" key can be chosen from a set of keys (`VOICE_KEY_CHOICES`) here (`sc_voice_key_ref`) and on the lifecycle page, stage Captured (`sc_voice_key`): the same editable row over the same file, so a change on either page shows on both; Esc, the multi-engine choice card's keys, the pinyin keys, the toolbar and the settings window's own keys are read-only | The hold-to-talk key is written to the `voice-key` file (the frontend rereads it at most one second after each keypress, so no restart is needed); environment variables take precedence; the rest are not stored |
//! | `general` General | Colors: theme (follow system, one of the five built-in themes 黛青, 靛蓝, 琥珀, 胭脂, 苔绿, or a custom theme file from the `themes` folder of the config directory; each with a light and dark pair, picked from swatches; decision 0073) and light/dark mode (follow system, light, dark); used by the candidate card, the floating toolbar and this panel. Read-only: config folder, environment variable overrides currently in effect | `candidate-theme` and `candidate-scheme` files, theme files `<config>/themes/<id>.json` (`pinshuo_config::themes`); the helper process reads them itself (`theme.rs`), rereading and rescanning each time a card appears, taking effect at the next keypress; this panel rescans the folder each time it opens and recolors at once (`SettingsBridge.panelTheme`, `theme::panel_palette`) |
//!
//! Speech engine switches (the `speech-engines` file or `PINSHUO_SPEECH_ENGINES`) follow Pinshuo's convention: with no preference, the Gateway uses all the engines it is configured with,
//! turning some off leaves only the rest, and at least one must stay on; an engine not listed in the Gateway's `speech_engines` will not appear even if turned on.
//! The switch list comes from the `ServiceOverview` the frontend sends the helper process (`apply_overview`): while the Gateway is online, it takes the backends that declare speech capability, in the Gateway's order;
//! a Gateway disconnect does not make the switches disappear (the last list is kept); if none has ever been received, the fixed six (`settings::SPEECH_ENGINE_IDS`) are used.
//! IDs in the file that are not on the panel are kept at the end. Note: `ServiceOverview` is only sent to helper processes that report the tray feature (`HelperFeatures.tray`).
//! Features Taijie has but this panel does not: English Practice and usage statistics (Pinshuo has neither). See `docs/ui-parity-taijie.md`.
//!
//! ## Structure
//!
//! - `pages()`: the registry (page → group → item; control kinds `choice` segmented choice, `switch` toggle, `screens` screen map, `info` read-only text, `shortcut` key-cap row),
//!   handed to QML as JSON. Pure data.
//! - `Model`: current values, environment variable overrides, screen list, hint text; reads files, validates, writes files. **Does not depend on Qt**; has unit tests.
//!   Side effects other than writing (notifying the toolbar, previewing a sound, flashing "已保存") are not done in `Model`; they are returned as `Effect` values for the bridge to run.
//! - `SettingsBridge`: passes `Model`'s state to QML as JSON properties, and passes QML's actions (`setValue`, `toggleScreen`, ...) to `Model`.
//!
//! ## Snapshot mode (for tests and visual checks)
//!
//! `--settings-snapshot <dir>` (or the environment variable `PINSHUO_UI_SETTINGS_SNAPSHOT`): the settings window shows itself, rendering each page, a search and one change in turn,
//! writing the PNGs and the state for each image (JSON) into the directory, and finally a `done` file. This mode **does not touch the real config**: it reads and writes `<dir>/config/` and does not preview sounds;
//! environment variable overrides still show (so the "from environment variable" hint can be tested). `--sample-screens` (or `PINSHUO_UI_SAMPLE_SCREENS`) uses three made-up screens,
//! so the screen map can be seen on a machine with only one screen. Note: without `--listen` the helper process takes over the real socket, so snapshots must be used together with `--listen <temp path>`.

use core::pin::Pin;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use cxx_qt::{CxxQtThread, CxxQtType, Threading};
use cxx_qt_lib::QString;
use pinshuo_config::settings::{
    OTEL_ENABLED, OTEL_ENDPOINT, OTEL_HEADERS,
    AUDIO_INPUT_DEVICE, Store, ENGINE_RESTART_ENGINES, ENGINE_RESTART_TIMES, TAP_AUDIO_RETENTION, TAP_DECISION_LOG, TAP_EVAL_CORPUS, TAP_OUTCOME_STATS, VOICE_POSTPROCESS, VOICE_POSTPROCESS_FILLERS,
    VOICE_POSTPROCESS_NUMBERS, VOICE_POSTPROCESS_SPACING, VOICE_COMMIT_OPTION_SUFFIX, VOICE_COMMIT_OPTION_TRANSLATE, VOICE_SUFFIX_BLACKLIST, VOICE_SUFFIX_ENABLED, VOICE_SUFFIX_TEXT, VOICE_TRANSLATE, VOICE_TRANSLATE_AZURE_KEY, VOICE_TRANSLATE_AZURE_REGION, VOICE_TRANSLATE_DIRECTIONS,
    VOICE_TRANSLATE_AZURE_ENDPOINT, VOICE_TRANSLATE_ENABLED, VOICE_TRANSLATE_GOOGLE_ENDPOINT, VOICE_TRANSLATE_PROVIDER, MAX_STOP_KEYS, NO_KEYS, VOICE_STOP_KEYS,
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::audio_devices;
use crate::deployment_panel;
use crate::engines;
use crate::gallery_panel;
use crate::profiles;
use crate::settings;
use crate::sound;
use crate::theme;
use crate::theme_store_panel;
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
        #[qproperty(QString, hooks_json, cxx_name = "hooksJson")]
        #[qproperty(QString, panel_theme, cxx_name = "panelTheme")]
        #[qproperty(QString, notice)]
        #[qproperty(bool, failed)]
        #[qproperty(i32, applied_count, cxx_name = "appliedCount")]
        #[qproperty(QString, snapshot_dir, cxx_name = "snapshotDir")]
        type SettingsBridge = super::SettingsBridgeRust;

        /// Called once after the QML root object is created.
        #[qinvokable]
        fn start(self: Pin<&mut SettingsBridge>);

        /// Rereads files, screens and hints (called each time the window opens). `screens` is the screens as QML sees them: `[{name,x,y,width,height}]`.
        #[qinvokable]
        fn reload(self: Pin<&mut SettingsBridge>, screens: &QString);

        /// The user changed a switch or segmented choice.
        #[qinvokable]
        #[cxx_name = "setValue"]
        fn set_value(self: Pin<&mut SettingsBridge>, key: &QString, value: &QString);

        /// A screen was clicked on the screen map: add it to the priority order, or remove it.
        #[qinvokable]
        #[cxx_name = "toggleScreen"]
        fn toggle_screen(self: Pin<&mut SettingsBridge>, number: i32);

        /// The ✕ on one item in the priority order.
        #[qinvokable]
        #[cxx_name = "removeScreenToken"]
        fn remove_screen_token(self: Pin<&mut SettingsBridge>, index: i32);

        /// Restore the default: an empty priority order, left to the system.
        #[qinvokable]
        #[cxx_name = "clearScreens"]
        fn clear_screens(self: Pin<&mut SettingsBridge>);

        /// Vocabulary page: add an entry to hotwords (`hotwords`) or terms (`terms`). For a term, `first` is the correct spelling and `second` the misrecognized spellings (several, separated by commas or |); a hotword uses only `first`.
        #[qinvokable]
        #[cxx_name = "vocabAdd"]
        fn vocab_add(self: Pin<&mut SettingsBridge>, key: &QString, first: &QString, second: &QString);

        /// Vocabulary page: delete an entry. For a term, if `sub` is non-empty only that misrecognized spelling is deleted; if empty, the whole entry is deleted.
        #[qinvokable]
        #[cxx_name = "vocabRemove"]
        fn vocab_remove(self: Pin<&mut SettingsBridge>, key: &QString, id: &QString, sub: &QString);

        /// Vocabulary page: batch add, one entry per line; validated as a whole, and if any line is wrong, nothing is written.
        #[qinvokable]
        #[cxx_name = "vocabImport"]
        fn vocab_import(self: Pin<&mut SettingsBridge>, key: &QString, text: &QString);

        /// Gallery page: add the pictures named by `text` (paths or `file://` URLs, one per line; what was dropped onto the page or typed into the box).
        #[qinvokable]
        #[cxx_name = "galleryAdd"]
        fn gallery_add(self: Pin<&mut SettingsBridge>, text: &QString);

        /// Gallery page: add what is on the system clipboard (a picture, or copied picture files).
        #[qinvokable]
        #[cxx_name = "galleryPasteImage"]
        fn gallery_paste_image(self: Pin<&mut SettingsBridge>);

        /// Gallery page: change one field of a picture. `field` is `title`, `number` or `keywords` (a JSON array of `word` or `word=spelling`).
        #[qinvokable]
        #[cxx_name = "galleryEdit"]
        fn gallery_edit(self: Pin<&mut SettingsBridge>, id: &QString, field: &QString, value: &QString);

        /// Gallery page: exchange the numbers of two pictures.
        #[qinvokable]
        #[cxx_name = "gallerySwap"]
        fn gallery_swap(self: Pin<&mut SettingsBridge>, first: &QString, second: &QString);

        /// Gallery page: delete a picture and its files.
        #[qinvokable]
        #[cxx_name = "galleryRemove"]
        fn gallery_remove(self: Pin<&mut SettingsBridge>, id: &QString);

        /// Theme library (decision 0075): download the theme site's index (`PINSHUO_THEME_INDEX_URL` or the site), on a thread of its own.
        #[qinvokable]
        #[cxx_name = "themeStoreLoad"]
        fn theme_store_load(self: Pin<&mut SettingsBridge>);

        /// Theme library: filter the downloaded themes (words in the name, English name or colour family, such as 绿).
        #[qinvokable]
        #[cxx_name = "themeStoreSearch"]
        fn theme_store_search(self: Pin<&mut SettingsBridge>, query: &QString);

        /// Theme library: install a theme; with `use_it` also make it the candidate card's theme.
        #[qinvokable]
        #[cxx_name = "themeStoreInstall"]
        fn theme_store_install(self: Pin<&mut SettingsBridge>, id: &QString, use_it: bool);

        /// Theme library: delete an installed theme file.
        #[qinvokable]
        #[cxx_name = "themeStoreRemove"]
        fn theme_store_remove(self: Pin<&mut SettingsBridge>, id: &QString);

        /// Deployment row (decision 0076): open a terminal that runs the install script with `--mode <target>` (`container` or `host`).
        #[qinvokable]
        #[cxx_name = "deploymentSwitch"]
        fn deployment_switch(self: Pin<&mut SettingsBridge>, target: &QString);

        /// Snapshot mode: writes a file into the snapshot directory (the name must not contain a path).
        #[qinvokable]
        #[cxx_name = "writeSnapshotFile"]
        fn write_snapshot_file(self: &SettingsBridge, name: &QString, text: &QString);
    }

    impl cxx_qt::Threading for SettingsBridge {}
}

// ---------------------------------------------------------------------------------------------------------------------
// Registry
// ---------------------------------------------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Control {
    Choice,
    Switch,
    Text,
    Screens,
    Info,
    Shortcut,
    /// The further stop keys of continuous recording (decision 0081): chips that are switched on and off. The value is the whole list as the file holds it.
    Keys,
    /// Candidate card theme: a row of swatches (one light and one dark per theme); click one to pick it. The value is `system` or the id of a built-in or custom theme (`pinshuo_config::themes::Catalog`).
    Themes,
    /// Pinyin engine profile: a row of cards (name, engines, metrics measured in experiments, which are missing); click one to switch to that set of engines (`profiles.rs`).
    /// The value is the profile's id; when the current list matches no profile it is `custom`; card data is in `Entry::extra`.
    Profiles,
    /// Add/remove list (the hotwords and terms on the vocabulary page): input box, add, batch add, filter, and a delete on each row. The value is JSON text (`vocabulary_panel::lists_json`),
    /// the control's own text is in `Entry::extra`.
    List,
    /// The picture gallery (the images page): a grid of thumbnails with an editor for the selected picture. The value is JSON text (`gallery_panel::gallery_json`).
    Gallery,
    /// The theme library (decision 0075): a button that downloads the theme site's index, a search box and one tile per theme with install / use / remove.
    /// The value is JSON text (`theme_store_panel::Store::json`).
    ThemeStore,
    /// How the Gateway and the Wanxiang backend run (decision 0076, Linux only): the current mode and a button that opens a terminal switching to the other.
    /// The value is JSON text (`deployment_panel::State::json`).
    Deployment,
    /// The microphone (decision 0083, Linux only): one row per capture device, "follow the system" first. The value is JSON text (`audio_devices::value`).
    Devices,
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
            Control::Keys => "keys",
            Control::Themes => "themes",
            Control::Profiles => "profiles",
            Control::List => "list",
            Control::Gallery => "gallery",
            Control::ThemeStore => "themeStore",
            Control::Deployment => "deployment",
            Control::Devices => "devices",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub key: String,
    pub label: String,
    pub control: Control,
    /// Environment variable name (overrides the value in the file); empty means none.
    pub env: &'static str,
    pub desc: String,
    /// Search keywords (Chinese and English, synonyms).
    pub keywords: String,
    /// Which diagram to show below the choice: `voice-size`, `voice-position`, or empty.
    pub preview: &'static str,
    pub choices: Vec<(String, String)>,
    /// Color of the small dot before the switch (empty means none).
    pub color: &'static str,
    /// The control's own data (JSON; `Null` means none), passed to QML as-is: the `Profiles` profile cards and documentation links.
    pub extra: Value,
}

#[derive(Clone, Debug)]
pub struct Group {
    pub title: String,
    /// Note under the group name (empty means none).
    pub note: String,
    /// Lifecycle stage id this group belongs to (`captured`, `recognizing`, `merging`, `selecting`, `finalizing`, `committed`, `appearance`), or empty for non-lifecycle pages.
    pub stage: &'static str,
    /// Timeline node of the lifecycle page this group is the settings page of (a hook or tap id from `lifecycle_metadata().nodes`); empty means the stage's own settings.
    pub node: &'static str,
    pub entries: Vec<Entry>,
}

fn group(title: &str, entries: Vec<Entry>) -> Group {
    Group { title: title.into(), note: String::new(), stage: "", node: "", entries }
}

fn stage_group(stage: &'static str, title: &str, entries: Vec<Entry>) -> Group {
    Group { title: title.into(), note: String::new(), stage, node: "", entries }
}

/// The settings of one hook or tap on the lifecycle timeline: shown when its position on the timeline is picked.
fn node_group(stage: &'static str, node: &'static str, title: &str, entries: Vec<Entry>) -> Group {
    Group { title: title.into(), note: String::new(), stage, node, entries }
}

#[derive(Clone, Debug)]
pub struct Page {
    pub id: &'static str,
    pub title: &'static str,
    pub summary: String,
    pub groups: Vec<Group>,
    /// Lifecycle graph metadata (stages, skip edges, outcomes, taps), populated only on the `lifecycle` page.
    pub lifecycle: Value,
}

/// Maps legacy `OpenSettings` page ids onto the consolidated `lifecycle` page and initial stage.
pub fn resolve_page_alias(page: &str) -> (&str, &'static str) {
    match page {
        "voice" => ("lifecycle", "overview"),
        "vocabulary" => ("lifecycle", "vocab"),
        "lifecycle" => ("lifecycle", "overview"),
        other => (other, ""),
    }
}

/// Canonical metadata for the voice utterance lifecycle rail (mirrors `crates/pinshuo-chain/src/lifecycle.rs` and `docs/decisions/0064-utterance-lifecycle-and-hooks.md`).
fn lifecycle_metadata() -> Value {
    json!({
        // Which running totals the ending chips show (`voice` or `pinyin`), the extra view after the timeline (only the voice page has one) and the shortcuts through the stages the overview lists.
        "counts": "voice",
        "appearance": { "label": "外观与提示音", "hint": "不在语音输入里" },
        "skipPaths": ["按住点选某路（Captured → Finalizing）", "单引擎（Recognizing → Finalizing）", "多路一致（Merging → Finalizing）"],
        "stages": [
            { "id": "captured", "name": "采集", "eng": "Captured", "side": "gateway", "summary": "长按语音键采集音频；按住期间点选某路候选可直接跳到 Finalizing。", "skipTo": ["finalizing"], "outcomes": ["cancelled", "lost", "missed", "failed"] },
            { "id": "recognizing", "name": "识别", "eng": "Recognizing", "side": "gateway", "summary": "启用的语音后端并行识别；单引擎路径会跳过归并和选择。", "skipTo": ["finalizing"], "outcomes": ["cancelled", "lost", "missed", "failed"] },
            { "id": "merging", "name": "归并投票", "eng": "Merging", "side": "gateway", "summary": "多路结果做读音归并、槽位对齐与投票；多路一致时跳过选择。", "skipTo": ["finalizing"], "outcomes": ["cancelled", "lost", "missed", "failed"] },
            { "id": "selecting", "name": "选择", "eng": "Selecting", "side": "gateway", "summary": "多路不一致时弹出选择卡，由倒计时或人工选定；重开选择卡会创建同 utterance_id 的新生命周期。", "skipTo": [], "outcomes": ["cancelled", "lost", "failed"] },
            { "id": "finalizing", "name": "定稿", "eng": "Finalizing", "side": "gateway", "summary": "先做精确/模糊词表替换，再串行执行 Gateway Inline 后处理链，翻译（开了才有）是链的最后一步；发出 SpeechFinal 后不可取消。", "skipTo": [], "outcomes": ["failed"] },
            { "id": "committed", "name": "上屏", "eng": "Committed", "side": "frontend", "summary": "前端串行执行链尾语音后缀并写入目标应用，同时记入提交账本。", "skipTo": [], "outcomes": ["undone", "settled"] }
        ],
        "outcomes": [
            { "id": "cancelled", "name": "已取消", "eng": "Cancelled", "unreached": false, "note": "用户主动取消（Esc）。" },
            { "id": "lost", "name": "已丢失", "eng": "Lost", "unreached": false, "note": "失焦、事件流或会话中断，不计为用户主动放弃。" },
            { "id": "missed", "name": "未出字", "eng": "Missed", "unreached": false, "note": "没声音或识别为空（ADR 0053）。" },
            { "id": "failed", "name": "失败", "eng": "Failed", "unreached": false, "note": "引擎或传输错误。" },
            { "id": "undone", "name": "已撤销", "eng": "Undone", "unreached": false, "note": "语音上屏后的第一个按键是退格（沿用 ADR 0037 的“上屏后立刻删除”）。只表示人开始删，不读应用里的文字。累计数由「结局统计」钩子计数。" },
            { "id": "settled", "name": "已落定", "eng": "Settled", "unreached": false, "note": "上屏后 5 秒内没有撤销；或先出现了别的按键、失焦、光标移动、新的上屏；或账本没有记录这次上屏（无从撤销）。累计数由「结局统计」钩子计数。" }
        ],
        "taps": [
            { "id": "audio-retention", "name": "音频留存", "stage": "captured", "edge": "离开 Captured", "egress": "本机", "textKept": false, "settingKey": "tap_audio_retention" },
            { "id": "decision-log", "name": "决策导出", "stage": "selecting", "edge": "离开 Selecting / Missed / Rechosen", "egress": "可离机", "textKept": true, "settingKey": "tap_decision_log" },
            { "id": "eval-corpus", "name": "评测语料", "stage": "selecting", "edge": "离开 Selecting（仅人工确认）", "egress": "本机", "textKept": true, "settingKey": "tap_eval_corpus" },
            { "id": "outcome-stats", "name": "结局统计", "stage": "committed", "edge": "进入 Settled / Undone", "egress": "本机", "textKept": false, "settingKey": "tap_outcome_stats" }
        ],
        // The vertical timeline, top to bottom in the order one utterance really passes them (checked against `gateway/src/frontend/speech*.rs` and `frontends/core/src/voice.rs`).
        // `stage` nodes are the stages above; `inline` nodes change the text and sit on the line; `tap` nodes only watch and branch off it; `boundary` is where `SpeechFinal` leaves the Gateway.
        // `toggle` names the setting its switch flips: on means a value other than `off`, and `onFrom` names the setting whose first item is the value to switch on with.
        // `requires` names a master switch: while it is not on, the node's switch shows off and cannot be flipped.
        "nodes": [
            { "id": "captured", "kind": "stage" },
            { "id": "audio-retention", "kind": "tap", "stage": "captured", "side": "gateway", "name": "音频留存", "sub": "旁路 · 本机", "egress": "本机", "resource": "speech_audio_retain_dir", "toggle": { "key": "tap_audio_retention", "off": "off" },
              "summary": "离开 Captured 后，把这句话的音频存成本机文件。只旁观，不改任何文字。" },
            { "id": "recognizing", "kind": "stage" },
            { "id": "merging", "kind": "stage" },
            { "id": "vocab", "kind": "inline", "stage": "merging", "side": "gateway", "name": "词表替换", "sub": "内置 · 热词与术语", "egress": "本机",
              "summary": "每一路识别的最终文字先做精确替换，多路到齐后再做读音（模糊）替换，然后才进入选择或定稿；选择卡、决策导出和评测语料看到的都是替换后的文字。" },
            { "id": "selecting", "kind": "stage" },
            { "id": "decision-log", "kind": "tap", "stage": "selecting", "side": "gateway", "name": "决策导出", "sub": "旁路 · 可离机", "egress": "可离机（拉取）", "resource": "export_listen", "toggle": { "key": "tap_decision_log", "off": "off" },
              "summary": "离开 Selecting（以及未出字、重选）时，把这次决策写进内存缓冲，由收集服务来拉取。只旁观，含识别文字。" },
            { "id": "eval-corpus", "kind": "tap", "stage": "selecting", "side": "gateway", "name": "评测语料", "sub": "旁路 · 本机", "egress": "本机", "resource": "speech_corpus", "toggle": { "key": "tap_eval_corpus", "off": "off" },
              "summary": "只在人工确认选择卡时，把各路结果和确认的文字追加到本机文件，用来比较引擎。含识别文字。" },
            { "id": "finalizing", "kind": "stage" },
            { "id": "postprocess", "kind": "inline", "stage": "finalizing", "side": "gateway", "name": "后处理链", "sub": "Inline · 50 ms/规则", "egress": "本机", "toggle": { "key": "postprocess_enabled", "off": "off" },
              "summary": "定稿的第一步：按 中英文间距、数字规范化、语气词清理 的顺序串行跑，重复到文字不再变化；任何一步超时或出错，就用原文字。" },
            { "id": "translate", "kind": "inline", "stage": "finalizing", "side": "gateway", "name": "语音翻译", "sub": "Inline · 链尾 · 离机", "egress": "可离机", "toggle": { "key": "translate_direction", "off": "off", "onFrom": "translate_directions", "requires": "translate_enabled" },
              "summary": "后处理链之后、SpeechFinal 之前的最后一步：把文字发给在线翻译服务，失败或超时就上屏原文。关闭时不翻译。" },
            { "id": "boundary", "kind": "boundary", "name": "SpeechFinal 发出", "sub": "之后不可取消" },
            { "id": "committed", "kind": "stage" },
            { "id": "suffix", "kind": "inline", "stage": "committed", "side": "frontend", "name": "上屏小尾巴", "sub": "Inline · 链尾 · 100 ms", "egress": "本机", "toggle": { "key": "suffix_enabled", "off": "off" },
              "summary": "前端链的最后一个钩子：在文字后面接上「（小尾巴）」再写进应用；黑名单里的程序不加。" },
            { "id": "outcome-stats", "kind": "tap", "stage": "committed", "side": "frontend", "name": "结局统计", "sub": "旁路 · 本机", "egress": "本机", "toggle": { "key": "tap_outcome_stats", "off": "off" },
              "summary": "上屏后进入 Settled 或 Undone 时，只在 Gateway 内存里把两个数加一，不记文字。" }
        ]
    })
}

/// The pinyin lifecycle (decision 0071, `crates/pinshuo-chain/src/pinyin.rs`) in the same shape as the voice one, so the pinyin page draws the same timeline: one lifecycle per commit attempt, two stages;
/// the frontend core owns it, the Gateway only counts the two endings after the commit. The counts come from the same outcome-statistics tap as the voice ones (`pinyinSettledTotal`,
/// `pinyinUndoneTotal`); no text or pinyin is ever shown here. The two taps are the voice ones with the same files (the node switches use the voice keys, the pane rows use `pinyin_tap_*`).
fn pinyin_lifecycle_metadata() -> Value {
    json!({
        "counts": "pinyin",
        "appearance": Value::Null,
        "skipPaths": [],
        "stages": [
            { "id": "composing", "name": "编辑", "eng": "Composing", "side": "frontend", "summary": "敲字母、翻页、选候选；选了一部分时剩下的字母继续留在这里。候选来自 Gateway 的各路拼音引擎，用哪几路、候选窗怎么显示，在这一阶段设置。", "skipTo": [], "outcomes": ["cancelled", "lost", "failed"] },
            { "id": "committed", "name": "上屏", "eng": "Committed", "side": "frontend", "summary": "文字已写进应用；5 秒内第一个按键是退格就算撤销，否则落定。", "skipTo": [], "outcomes": ["undone", "settled"] }
        ],
        "outcomes": [
            { "id": "cancelled", "name": "已取消", "eng": "Cancelled", "unreached": false, "note": "编辑时按了 Esc 或退格删光了字母。" },
            { "id": "lost", "name": "已丢失", "eng": "Lost", "unreached": false, "note": "失焦、切换输入法或会话中断时，编辑中的内容被丢掉。" },
            { "id": "failed", "name": "失败", "eng": "Failed", "unreached": false, "note": "向 Gateway 取候选或上屏的调用出错。" },
            { "id": "undone", "name": "已撤销", "eng": "Undone", "unreached": false, "note": "上屏后 5 秒内的第一个按键是退格。只表示人开始删，不读应用里的文字；Gateway 靠它撤销个人词库的那次计数。" },
            { "id": "settled", "name": "已落定", "eng": "Settled", "unreached": false, "note": "5 秒内没有撤销；或先出现了别的按键、失焦。图片上屏和密码框里的上屏不上报。" }
        ],
        "taps": [
            { "id": "decision-log", "name": "决策导出", "stage": "committed", "edge": "上屏、撤销时（沿用同一个开关）", "egress": "可离机", "textKept": true, "settingKey": "tap_decision_log" },
            { "id": "outcome-stats", "name": "结局统计", "stage": "committed", "edge": "进入 Settled / Undone", "egress": "本机", "textKept": false, "settingKey": "tap_outcome_stats" }
        ],
        // Top to bottom in the order one commit attempt passes them. The taps are the ones voice has (one switch each, shared); pinyin has no inline hook of its own.
        "nodes": [
            { "id": "composing", "kind": "stage" },
            { "id": "committed", "kind": "stage" },
            { "id": "decision-log", "kind": "tap", "stage": "committed", "side": "gateway", "name": "决策导出", "sub": "旁路 · 可离机", "egress": "可离机（拉取）", "resource": "export_listen", "toggle": { "key": "tap_decision_log", "off": "off" },
              "summary": "上屏和撤销时，把这次决策写进内存缓冲，由收集服务来拉取。只旁观，含上屏的文字；开关和语音共用同一个。" },
            { "id": "outcome-stats", "kind": "tap", "stage": "committed", "side": "frontend", "name": "结局统计", "sub": "旁路 · 本机", "egress": "本机", "toggle": { "key": "tap_outcome_stats", "off": "off" },
              "summary": "上屏后进入 Settled 或 Undone 时，只在 Gateway 内存里把两个数加一，不记文字；开关和语音共用同一个，拼音单独计数。" }
        ]
    })
}

/// The translation direction (decision 0066): `off` or one of the two directions the first version has. A direction that is not in the list below cannot be chosen (the store refuses it).
const TRANSLATE_DIRECTION_CHOICES: [(&str, &str); 3] = [("off", "关闭"), ("zh-en", "中文 → 英文"), ("en-zh", "英文 → 中文")];

/// The list the toolbar button cycles through, in order. With two possible directions these four are all there is: both in either order, or one of them.
const TRANSLATE_DIRECTIONS_CHOICES: [(&str, &str); 4] =
    [("zh-en,en-zh", "双向 中先"), ("en-zh,zh-en", "双向 英先"), ("zh-en", "仅中→英"), ("en-zh", "仅英→中")];

/// The online service that translates (decision 0068). The first, empty one is "not chosen": no file, and `gateway.toml` decides; there is no default service, naming one is the consent that the text goes there.
const TRANSLATE_PROVIDER_CHOICES: [(&str, &str); 3] = [("", "未选择"), ("azure", "Azure 翻译"), ("google", "谷歌网页接口")];

/// The settings page's rows of the translation service, and the setting each one is.
fn translate_service_setting(key: &str) -> Option<pinshuo_config::settings::Setting> {
    Some(match key {
        "translate_provider" => VOICE_TRANSLATE_PROVIDER,
        "translate_azure_endpoint" => VOICE_TRANSLATE_AZURE_ENDPOINT,
        "translate_google_endpoint" => VOICE_TRANSLATE_GOOGLE_ENDPOINT,
        "translate_azure_region" => VOICE_TRANSLATE_AZURE_REGION,
        "translate_azure_key" => VOICE_TRANSLATE_AZURE_KEY,
        _ => return None,
    })
}

/// The rows of the metrics export (decision 0087), and the setting each one is.
fn otel_setting(key: &str) -> Option<pinshuo_config::settings::Setting> {
    Some(match key {
        "otel_enabled" => OTEL_ENABLED,
        "otel_endpoint" => OTEL_ENDPOINT,
        "otel_headers" => OTEL_HEADERS,
        _ => return None,
    })
}

const MACOS: bool = cfg!(target_os = "macos");
/// The row and the settings file of Apple's recognizer (macOS only, decision 0093).
const APPLE_VOICE_KEY: &str = "apple_voice";
const APPLE_VOICE_FILE: &str = "mac-voice-engine";

/// Key names as a Mac keyboard labels them. The tables and descriptions here are written with PC names; on macOS they are rewritten
/// where the panel builds its text. Only display text goes through this, never the key names written to files.
fn key_names(text: &str) -> String {
    if !MACOS {
        return text.to_owned();
    }
    [
        ("右 Alt", "右 ⌥ Option"),
        ("右 Ctrl", "右 ⌃ Control"),
        ("右 Shift", "右 ⇧ Shift"),
        ("右 Super", "右 ⌘ Command"),
        ("Ctrl+F", "⌘+F"),
        ("Ctrl+V", "⌘V"),
        ("Shift+Tab", "⇧Tab"),
        ("PgUp / PgDn", "fn ↑ / fn ↓"),
    ]
    .iter()
    .fold(text.to_owned(), |text, (pc, mac)| text.replace(pc, mac))
}

/// Whether this platform's frontend reads the key: the macOS app takes the voice key from modifier events only
/// (`voice_modifier` in `frontends/macos/logic`), so the other keys would silently fall back to right Option there.
fn voice_key_offered(name: &str) -> bool {
    !MACOS || matches!(name, "Alt_R" | "Control_R" | "Shift_R" | "Super_R")
}

fn choices(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter().map(|(v, l)| (v.to_string(), key_names(l))).collect()
}

fn entry(key: &str, label: &str, control: Control, env: &'static str, desc: &str, keywords: &str) -> Entry {
    Entry { key: key.into(), label: key_names(label), control, env, desc: key_names(desc), keywords: keywords.into(), preview: "", choices: Vec::new(), color: "", extra: Value::Null }
}

/// Switch text for known speech engines: (id, name, search terms, description). Every id in the fixed list (`settings::SPEECH_ENGINE_IDS`) is here;
/// other engines recognized among the Gateway's backends (e.g. sogou) may also have text here; those without fall back to `engine_copy`.
const ENGINE_SWITCHES: [(&str, &str, &str, &str); 8] = [
    ("doubao", "豆包识别", "豆包 doubao", "语音识别用豆包。"),
    ("xunfei", "讯飞识别", "讯飞 xunfei", "语音识别用讯飞。"),
    ("sensevoice", "SenseVoice 识别", "本地 离线 local sensevoice cpu", "语音识别用本机 CPU 运行的 SenseVoice。"),
    ("azure", "Azure 识别", "azure 微软 云端 流式 microsoft", "语音识别用 Azure Speech 的流式识别。"),
    ("azurelive", "Azure Live 识别", "azurelive azure 微软 云端 流式 microsoft gpt transcribe", "语音识别用部署在 Azure 上的 gpt-live-transcribe。"),
    ("qwen", "Qwen3 识别", "qwen qwen3 千问 通义 本地 离线", "语音识别用 Qwen3-ASR。"),
    ("funasr", "Fun-ASR 识别", "funasr fun-asr 阿里 通义 本地 离线 cpu", "语音识别用阿里的 Fun-ASR-Nano，本机 CPU 运行。"),
    ("sogou", "搜狗识别", "搜狗 sogou 语音助手 云端 联网", "语音识别用搜狗语音助手，要联网做云端识别。"),
];

/// Text for one engine switch: known ones use the table; ones newly registered in the Gateway and not in the table fall back to the id (display name and color as in `engines::describe`).
fn engine_copy(id: &str) -> (String, String, String) {
    match ENGINE_SWITCHES.iter().find(|(known, ..)| *known == id) {
        Some((_, label, words, desc)) => (label.to_string(), words.to_string(), desc.to_string()),
        None => (format!("{} 识别", engines::describe(id).0), id.to_owned(), format!("语音识别用 {id}（Gateway 里登记的后端）。")),
    }
}

/// Engines the panel shows when no Gateway backends have been received: the fixed six.
fn fallback_engines() -> Vec<String> {
    settings::SPEECH_ENGINE_IDS.iter().map(|s| s.to_string()).collect()
}

/// Switch text for known pinyin backends: (id, name, search terms, description). Backends not written here fall back to `pinyin_engine_copy`.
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

/// Pinyin backends the panel shows when no Gateway backends have been received.
fn fallback_pinyin_engines() -> Vec<String> {
    settings::PINYIN_ENGINE_IDS.iter().map(|s| s.to_string()).collect()
}

const PROFILE_GROUP_NOTE: &str = "每个方案是一组引擎，同时问它们、按简单多数投票合成候选。卡片上的数字来自公开语料上的实验（理想融合），不是线上实测；缺的引擎也能选，Gateway 只用已有的。";

const PINYIN_GROUP_NOTE: &str = "只用打开的后端出候选，至少留一个，改了下一段拼音组合就生效。Gateway 只配了一个后端、或没列出的后端，这里的开关不起作用；连不上 Gateway 时先显示常见的几个。";

/// Note under the first group of the gallery page.
const IMAGES_GROUP_NOTE: &str = "这些设置和下面的图库与命令行 pinshuo image 共用同一份；打开后，输入前缀加号码或命中关键词（文字或拼音）时会把图片作为候选，选中后复制到剪贴板并尝试粘贴。";

/// The note of the candidate-shaping group (decision 0072): the order of the steps is fixed, the switches only skip one; with a single pinyin backend nothing here acts.
const SHAPING_GROUP_NOTE: &str = "几路拼音引擎给出候选后，Gateway 按固定的顺序依次整理：融合方式 → 个人词库 → 上下文 → 整句纠正。顺序不能改，每一步只能开或关；第一个候选只有在信号足够强时才会被换掉，这条规则关不掉。只配了一个拼音后端时，这一组的设置不起作用。改了从下一段拼音组合起生效。没写过的项由 Gateway 配置里的同名选项决定。";

/// The panel's rows of the candidate-shaping group and the setting each one is, in the order of the pipeline (decision 0072, `F10`). The file names are those of the shared table.
const SHAPING_KEYS: [&str; 6] = ["pinyin_fusion", "pinyin_fusion_weights", "pinyin_lexicon", "pinyin_lexicon_inject", "pinyin_context_rerank", "pinyin_lexicon_correct"];

fn shaping_setting(key: &str) -> Option<pinshuo_config::settings::Setting> {
    use pinshuo_config::settings::{PINYIN_CONTEXT_RERANK, PINYIN_FUSION, PINYIN_FUSION_WEIGHTS, PINYIN_LEXICON, PINYIN_LEXICON_CORRECT, PINYIN_LEXICON_INJECT};
    Some(match key {
        "pinyin_fusion" => PINYIN_FUSION,
        "pinyin_fusion_weights" => PINYIN_FUSION_WEIGHTS,
        "pinyin_lexicon" => PINYIN_LEXICON,
        "pinyin_lexicon_inject" => PINYIN_LEXICON_INJECT,
        "pinyin_context_rerank" => PINYIN_CONTEXT_RERANK,
        "pinyin_lexicon_correct" => PINYIN_LEXICON_CORRECT,
        _ => return None,
    })
}
const HOTWORDS_GROUP_NOTE: &str = "命令行 pinshuo voice-hotword 改的是同一份。拼音写在行尾也认得,但识别时只用词本身。";
/// Text the vocabulary folder row shows when the vocabulary directory cannot be found, and the reasons adds and deletes are refused.
const VOCAB_DIR_MISSING: &str = "（没有词表文件夹：设置环境变量 PINSHUO_VOCABULARY_DIR 指到一个文件夹）";
const TERMS_GROUP_NOTE: &str = "同一个误识别写法对应了两个不同的正确写法时,Gateway 对它不做替换,添加时会提醒。";

const CONTINUOUS_FROM_ENV: &str = "短按录音的引擎由环境变量 PINSHUO_SPEECH_ENGINES_CONTINUOUS 决定，这里改不了；去掉环境变量后再改";

const CONTINUOUS_GROUP_NOTE: &str = "不单独选时，和上面的「识别引擎」相同。短按录音只用支持音频推送的引擎；选的引擎都不支持时，改用全部支持的引擎。";

const ENGINE_GROUP_NOTE: &str = "只用打开的引擎识别，至少留一个。Gateway 配置里没列出的引擎，打开了也不会出现；连不上 Gateway 时先显示常见的几个。";

const SIZE_CHOICES: [(&str, &str); 4] = [("small", "小"), ("medium", "中"), ("large", "大"), ("xlarge", "超大")];
const POSITION_CHOICES: [(&str, &str); 3] = [("upper-middle", "中上"), ("middle", "居中"), ("lower-middle", "中下")];
/// Candidate window styles: the first item is the default. Values match those recognized by `frontends/core/src/candidate_ui.rs`.
const CANDIDATE_UI_CHOICES: [(&str, &str); 2] = [("custom", "拼说自己的"), ("system", "系统自带")];
/// Light/dark for candidate card colors: the first item is the default.
const CARD_SCHEME_CHOICES: [(&str, &str); 3] = [("auto", "跟随系统"), ("light", "浅色"), ("dark", "深色")];
const VOLUME_LABELS: [(&str, &str); 3] = [("low", "低"), ("medium", "中"), ("high", "高")];

/// Keys selectable for the "hold to talk" key: (X11 key name, displayed name). The key name is what is written to the `voice-key` file and recognized by the frontend (fcitx5's `keySymFromString`,
/// IBus's `ibus_keyval_from_name`); the first item is the default. These are keys not normally used alone, so they will not conflict with typing;
/// other valid key names written by hand in the file also work; the panel shows the name as-is and selects no item.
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

/// Choices of the voice key mode (decision 0078), as written to the `voice-key-mode` file.
const KEY_MODE_CHOICES: [(&str, &str); 2] = [("hold", "长按录音"), ("toggle", "短按录音")];
/// Choices of the silence timeout of continuous recording (decision 0079), as written to the `voice-idle-timeout` file.
const IDLE_TIMEOUT_CHOICES: [(&str, &str); 7] = [("off", "不超时"), ("10", "10 秒"), ("15", "15 秒"), ("30", "30 秒"), ("60", "1 分钟"), ("120", "2 分钟"), ("300", "5 分钟")];

/// Keys offered as further stop keys of continuous recording (decision 0081): (X11 key name, displayed name), as written to the `voice-stop-keys` file.
/// Other key names written by hand or with `pinshuo config set` work too and are shown as they are. The voice key is not listed: it always stops.
const STOP_KEY_CHOICES: [(&str, &str); 24] = [
    ("Return", "回车"),
    ("space", "空格"),
    ("Tab", "Tab"),
    ("Escape", "Esc"),
    ("Control_R", "右 Ctrl"),
    ("Shift_R", "右 Shift"),
    ("Alt_R", "右 Alt"),
    ("Menu", "菜单键"),
    ("Insert", "Insert"),
    ("Pause", "Pause"),
    ("Scroll_Lock", "ScrollLock"),
    ("F1", "F1"),
    ("F2", "F2"),
    ("F3", "F3"),
    ("F4", "F4"),
    ("F5", "F5"),
    ("F6", "F6"),
    ("F7", "F7"),
    ("F8", "F8"),
    ("F9", "F9"),
    ("F10", "F10"),
    ("F11", "F11"),
    ("F12", "F12"),
    ("F13", "F13"),
];

/// Shortcuts page: (group name, [(key id, key-cap text, name, description)]). In key-cap text `+` joins a key combination, and ` / ` separates interchangeable keys.
/// Content is taken from the actual key handling in `frontends/core` (`voice.rs`, `pinyin.rs`).
type ShortcutRow = (&'static str, &'static str, &'static str, &'static str);
const SHORTCUTS: &[(&str, &[ShortcutRow])] = &[
    (
        "语音输入",
        &[
            ("voice_key", "右 Alt", "长按录音", "按住开始录音，松开后识别并上屏；很快点一下不算说话。默认是右 Alt，可以在「语音输入 · 采集」里换成别的键；换了以后下一次按键就生效，不用重启。环境变量 PINSHUO_VOICE_KEY 优先于这里的选择（它要重启输入法才变），键名写得不对就回到右 Alt。拼音组合中这个键不起作用。"),
            ("voice_toggle", "Ctrl + 右 Alt", "短按录音", "点一下开始持续录音，停顿处自动上屏，再点一下或按回车结束（停止键在「语音输入 · 采集」里增减）；一直没有说话会超时结束（默认 30 秒）。密码框里暂停。"),
            ("voice_cancel", "Esc", "取消这次语音输入", "长按录音时按下，放弃这一次，什么也不输入。"),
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

/// Values the theme choice can take: `system` first, followed by the ids of the themes in the catalog (built-in first, then custom).
fn theme_ids(list: &[theme::CardTheme]) -> Vec<&str> {
    std::iter::once(theme::THEME_SYSTEM).chain(list.iter().map(|t| t.id.as_str())).collect()
}

/// All pages. The order is the order of the page list on the left.
pub fn pages() -> Vec<Page> {
    pages_for(&fallback_engines())
}

/// The registry; speech engine switches are generated from `engines` (backends with speech capability in the Gateway, or the fixed list).
pub fn pages_for(engines: &[String]) -> Vec<Page> {
    pages_with(engines, &fallback_pinyin_engines(), false)
}

/// Likewise, pinyin backend switches are generated from `pinyin_engines` (backends with pinyin capability in the Gateway, or the fixed list).
/// `gateway_known` says whether this list comes from the Gateway; if not, profile cards do not say "which are missing" (the fixed list is only common backends).
pub fn pages_with(engines: &[String], pinyin_engines: &[String], gateway_known: bool) -> Vec<Page> {
    pages_with_themes(engines, pinyin_engines, gateway_known, &theme::builtin_themes())
}

/// Likewise, the theme row offers `themes` (the panel passes its own catalog: built-in themes plus the custom files in its config directory, decision 0073).
fn pages_with_themes(engines: &[String], pinyin_engines: &[String], gateway_known: bool, themes: &[theme::CardTheme]) -> Vec<Page> {
    let mut voice_size = entry(
        "size",
        "面板大小",
        Control::Choice,
        "PINSHUO_VOICE_SIZE",
        "小是单行胶囊，中和大会在出字时展开成卡片，识别文字在下面自动换行。超大的卡片宽度是屏幕的 70%。",
        "语音 面板 浮窗 胶囊 大小 小 中 大 超大 voice size capsule",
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

    // Decision 0090: the switches offered after the commit button of the choice card. The default of each is the setting above it.
    let suffix_option = entry(
        "suffix_option",
        "选择卡上可切换后缀",
        Control::Switch,
        "",
        "在选择卡分歧视图的「上屏」后面多一列「加尾巴 / 不加尾巴」，只对这一句话生效；默认值就是「添加语音后缀」。没填后缀内容时不出现。",
        "语音 选择卡 分歧 上屏 选项 后缀 尾巴 voice suffix option",
    );
    let translate_option = entry(
        "translate_option",
        "选择卡上可切换翻译",
        Control::Switch,
        "",
        "在选择卡分歧视图的「上屏」后面多一列「翻译 / 不翻译」，只对这一句话生效；默认值就是「语音翻译方向」（关闭即默认不翻译，选翻译时用方向列表的第一个）。翻译没启用时不出现。",
        "语音 选择卡 分歧 上屏 选项 翻译 voice translate option",
    );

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
    let mut restart_group = group("定时重启", vec![restart_times, restart_engines]);
    restart_group.note = "到点由 Gateway 发起；改了不用重启 Gateway，约十秒内生效。".into();
    let otel_enabled = entry(
        "otel_enabled",
        "发送运行指标",
        Control::Switch,
        "",
        "Gateway 把各后端的调用次数、结果和耗时用 OpenTelemetry 发到下面填的地址；不含输入的拼音、识别出的文字和声音。没填地址时什么也不发。",
        "指标 监控 遥测 可观测 opentelemetry otel metrics openobserve",
    );
    let mut otel_endpoint = entry(
        "otel_endpoint",
        "接收地址",
        Control::Text,
        "",
        "OTLP/HTTP 的基础地址，不带 /v1/metrics，只支持 http://。OpenObserve 填到组织名为止。",
        "指标 监控 地址 端点 opentelemetry otel endpoint openobserve",
    );
    otel_endpoint.extra = json!({ "placeholder": "http://主机:端口/api/default", "preview": false });
    let mut otel_headers = entry(
        "otel_headers",
        "请求头",
        Control::Text,
        "",
        "名字=值，多个用英文逗号隔开，空格写成 %20。里面通常有凭据，按密码框显示，文件只有你自己能读。",
        "指标 监控 认证 凭据 请求头 opentelemetry otel headers authorization",
    );
    otel_headers.extra = json!({ "placeholder": "Authorization=Basic%20…", "preview": false, "secret": true });
    let mut otel_group = group("运行指标", vec![otel_enabled, otel_endpoint, otel_headers]);
    otel_group.note = "改了不用重启 Gateway，约十秒内生效；Gateway 要能读到这个设置目录。".into();
    let mut maintenance_groups = vec![restart_group, otel_group];
    // Decision 0076: the host mode exists only on Linux (Windows and macOS keep the Gateway and Wanxiang in containers).
    if cfg!(target_os = "linux") {
        let deployment = entry(
            deployment_panel::KEY,
            "Gateway 和万象后端",
            Control::Deployment,
            "",
            "容器：用 Podman 或 Docker 运行，可以加更多后端。宿主机服务：不需要容器，用 pinshuo-services 包和两个 systemd 用户服务运行，只有万象拼音。切换会打开一个终端运行安装脚本，要输入密码安装软件包，期间输入法暂时不可用；万象数据和个人词库都保留。",
            "部署 部署方式 模式 容器 宿主机 本机 服务 无容器 最小版 切换 podman docker systemd pinshuo-install pinshuo-services host container mode deployment",
        );
        let mut deployment_group = group("部署方式", vec![deployment]);
        deployment_group.note = "只对用一键安装脚本 pinshuo-install.sh 装的拼说有效。".into();
        maintenance_groups.push(deployment_group);
    }

    let sound_start = entry(
        "sound_start",
        "开始录音提示音",
        Control::Switch,
        "PINSHUO_VOICE_SOUND",
        "长按语音键、开始录音时响一声短促的提示音，默认开启。下次语音输入时生效。",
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

    let mut sound_fork = entry(
        "sound_fork",
        "分歧点滑动提示音",
        Control::Choice,
        "",
        "在选择卡的分歧视图里，鼠标移到另一个读法上时响一声很短的提示音，默认轻点；可以换音色或关闭。音量跟随提示音音量。点一下就能听到。",
        "语音 提示音 声音 分歧 分歧点 选择卡 滑动 鼠标 悬停 轻点 静音 关闭 sound fork sweep hover tick",
    );
    sound_fork.choices = sound::fork_styles().map(|(name, label)| (name.to_owned(), label.to_owned())).collect();

    let mut fork_frame = entry(
        "fork_frame",
        "分歧点甬道框",
        Control::Choice,
        "",
        "在分歧视图里用一个发光的框围住鼠标所在的那一列。可以选闪烁的快慢、常亮或不显示；开了减少动态效果时框常亮。下次说话时生效。",
        "语音 分歧 分歧点 甬道 列 框 边框 辅助线 闪烁 常亮 显示 关闭 fork lane frame blink",
    );
    fork_frame.choices = choices(&settings::FORK_FRAMES);
    let mut fork_frame_color = entry(
        "fork_frame_color",
        "甬道框颜色",
        Control::Choice,
        "",
        "框和光晕的颜色。黄和绿跟随配色主题。下次说话时生效。",
        "语音 分歧 分歧点 甬道 框 颜色 黄 绿 蓝 红 白 fork lane frame color",
    );
    fork_frame_color.choices = choices(&settings::FORK_FRAME_COLORS);

    let fork_prechain = entry(
        "fork_prechain",
        "分歧点预连线",
        Control::Switch,
        "",
        "分歧视图里有把握的列预先连好，只需点拿不准的列；默认读法和回车上屏的内容不变。开启时每十张卡有一张对照卡：不预连，读法倒序排列，用来比较效果。默认开启，下次说话时生效。",
        "语音 分歧 分歧点 预连 连线 推荐 自动 选择卡 fork chain prechain",
    );

    let fork_homophone = entry(
        "fork_homophone",
        "同音字连选",
        Control::Switch,
        "",
        "在分歧视图里点一个同音字（如「她」），别处还没选过、同样在这几个同音字之间分歧的地方会一起选上它；已经选过的不改。只在鼠标单击时生效，划选和方向键仍逐个选。默认关闭，下次说话时生效。",
        "语音 分歧 分歧点 同音字 连选 批量 全选 选择卡 他她它 homophone fork pick",
    );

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
        "五套内置主题，另外可以把自定义主题文件放进配置目录的 themes 文件夹（每个主题一个 <id>.json），下次打开设置面板就会出现。每套都有深色和浅色两个版本，成对出现：换明暗不换主题。默认跟随系统配色。拼说自己的候选卡片、悬浮工具栏和这个设置面板都用它：设置面板马上换，候选卡片和工具栏下一次按键生效。",
        "通用 外观 配色 主题 颜色 皮肤 黛青 靛蓝 琥珀 胭脂 苔绿 内置 自定义 主题文件 深色 浅色 设置面板 候选 候选窗 候选卡片 工具栏 拼音 theme color palette skin dark light settings panel toolbar candidate card",
    );
    card_theme.choices = std::iter::once((theme::THEME_SYSTEM.to_owned(), "跟随系统".to_owned())).chain(themes.iter().map(|t| (t.id.clone(), t.name.clone()))).collect();
    let mut card_scheme = entry(
        "candidate_scheme",
        "明暗",
        Control::Choice,
        "",
        "选了深色或浅色就固定用它，不管系统；跟随系统时，系统是深色用深色版，是浅色用浅色版。设置面板马上换，候选卡片和工具栏下一次按键生效。",
        "通用 外观 明暗 深色 浅色 暗色 亮色 夜间 跟随系统 设置面板 候选 候选卡片 工具栏 拼音 dark light auto scheme mode",
    );
    card_scheme.choices = choices(&CARD_SCHEME_CHOICES);
    let theme_store = entry(
        theme_store_panel::KEY,
        "主题库",
        Control::ThemeStore,
        "",
        "拼说主题站（rime-themes.hagicode.com）上的现成主题。点“浏览主题库”才联网下载一次列表，打开设置面板时不会联网；可以按名字、英文名或色系（如“绿”）搜索。安装就是把主题文件写进配置目录的 themes 文件夹，装好后出现在上面的配色主题里；“使用”装好后同时选中它。",
        "主题库 主题站 在线 下载 安装 搜索 删除 更新 更多主题 皮肤 配色 rime-themes theme store gallery download install online",
    );

    let images_switch = entry(
        "images",
        "打拼音时出图",
        Control::Switch,
        "",
        "打开后，打拼音时可以从下面的图库里选图上屏。关着的时候图库照样能整理，但输入时不会读它，也不会出图。默认关。",
        "图库 图片 出图 表情包 贴图 发图 images gallery picture sticker meme emoji",
    );
    let mut images_prefix = entry(
        "images_prefix",
        "号码前缀",
        Control::Choice,
        "",
        "先打这个符号再打图片的号码，比如 #3，候选里就列出 3 号图。选的是拼音输入本身不用的符号。",
        "图库 图片 号码 前缀 符号 井号 prefix number hash",
    );
    images_prefix.choices = choices(&[("#", "#"), ("@", "@"), ("/", "/"), ("\\", "\\"), ("~", "~")]);
    let images_keywords = entry(
        "images_keywords",
        "按关键词出图",
        Control::Switch,
        "",
        "打出的字和某张图的关键词相同，或拼音相同（打到两个字母以上的首字母也算，整个词都要对上），就把这张图排在文字候选后面。",
        "图库 图片 关键词 拼音 首字母 匹配 keyword pinyin initials match",
    );
    let mut images_max = entry(
        "images_max",
        "关键词最多出几张",
        Control::Choice,
        "",
        "按关键词匹配时，最多往文字候选后面添几张图。按号码出图不受这个限制。",
        "图库 图片 数量 几张 最多 max count limit",
    );
    images_max.choices = choices(&[("1", "1 张"), ("2", "2 张"), ("3", "3 张"), ("4", "4 张"), ("5", "5 张")]);
    let gallery_entry = entry(
        "gallery",
        "图库",
        Control::Gallery,
        "",
        "加图：把文件拖进来、粘贴路径或按 Ctrl+V 粘贴剪贴板里的图片。号码一经分配就不变，改关键词不影响它。",
        "图库 图片 图 添加 关键词 号码 标题 删除 拖放 粘贴 剪贴板 gallery image picture keyword number title add delete drop paste clipboard",
    );

    let toolbar_switch = entry(
        "toolbar",
        "显示悬浮工具栏",
        Control::Switch,
        "",
        "切到拼说输入法时出现，可以拖到任意位置；也可以点工具栏上的 ✕ 关闭。",
        "工具栏 悬浮 待机 拖动 toolbar floating",
    );

    // "Hold to talk" is listed in two places, the shortcuts page (`sc_voice_key_ref`) and lifecycle -> Captured (`sc_voice_key`). Both are the same editable row over the same
    // `voice-key` file: either one changes the key, and the other follows at once. They need two keys only because a key identifies one row in the registry.
    let voice_key_row = SHORTCUTS[0].1.iter().find(|r| r.0 == "voice_key").expect("voice_key shortcut row");
    let voice_key_entry = |key: &str| {
        let mut e = entry(key, voice_key_row.2, Control::Shortcut, settings::VOICE_KEY_ENV, voice_key_row.3, &format!("快捷键 按键 {} 更换 修改 热键 语音 说话 录音 shortcut hotkey voice record change rebind", voice_key_row.1));
        e.choices = choices(&VOICE_KEY_CHOICES);
        e.choices.retain(|(name, _)| voice_key_offered(name));
        e
    };

    let mut shortcut_groups = Vec::new();
    for (title, rows) in SHORTCUTS {
        let entries: Vec<Entry> = rows
            .iter()
            // The macOS app has no continuous recording, so its shortcut is not listed there.
            .filter(|(key, ..)| !(MACOS && *key == "voice_toggle"))
            .map(|(key, keys, label, desc)| {
                if *key == "voice_key" {
                    voice_key_entry("sc_voice_key_ref")
                } else {
                    entry(&format!("sc_{key}"), label, Control::Shortcut, "", desc, &format!("快捷键 按键 {keys} {} shortcut key", key_names(keys)))
                }
            })
            .collect();
        if !entries.is_empty() {
            shortcut_groups.push(group(title, entries));
        }
    }

    let sc_voice_key = voice_key_entry("sc_voice_key");
    let mut key_mode = entry(
        "key_mode",
        "语音键模式",
        Control::Choice,
        "",
        "长按录音：按住语音键说话，松开后识别并上屏。短按录音：点一下开始持续录音，停顿处切句并自动选结果上屏，再点一下或按停止键结束。两种模式下，Ctrl + 语音键都进入短按录音。下一次按键就生效。",
        "语音 模式 长按 短按 按住 松键 持续 连续 录音 切换 听写 hold toggle release continuous dictation mode",
    );
    key_mode.choices = choices(&KEY_MODE_CHOICES);
    let mut idle_timeout = entry(
        "idle_timeout",
        "短按录音超时",
        Control::Choice,
        "",
        "短按录音时，从按下开始，没有人说话就倒计时，说话会重新计时；到时间自动结束，已经说的内容照常上屏。下一次开始录制时生效。",
        "语音 短按 松键 超时 倒计时 静音 无声 自动结束 持续 录音 timeout idle silence countdown",
    );
    idle_timeout.choices = choices(&IDLE_TIMEOUT_CHOICES);
    let mut stop_keys = entry(
        "stop_keys",
        "短按录音停止键",
        Control::Keys,
        "",
        "短按录音时，按这里任意一个键都结束录音，已经说的内容照常上屏，这个键不会再传给程序（回车不会把消息发出去）。语音键本身总是停止键；连它在内最多 10 个。带 Shift、Ctrl 等组合按下时不算。拼音组合中和密码框里不起作用。",
        "语音 短按 持续 录音 停止 结束 按键 快捷键 回车 空格 stop key enter return finish",
    );
    stop_keys.choices = choices(&STOP_KEY_CHOICES);
    stop_keys.extra = json!({
        "max": MAX_STOP_KEYS,
        "none": NO_KEYS,
        "voiceKeys": VOICE_KEY_CHOICES.iter().map(|(value, label)| json!({ "value": value, "label": label })).collect::<Vec<_>>(),
    });

    let hook_meta = |kind: &str, stage: &str, deadline: &str, egress: &str, text_kept: bool, resource: &str| {
        json!({ "hook": true, "kind": kind, "stage": stage, "deadline": deadline, "egress": egress, "textKept": text_kept, "resource": resource })
    };

    let mut tap_audio_retention = entry(
        "tap_audio_retention",
        "音频留存",
        Control::Switch,
        "",
        "离开 Captured 且采集排空后，把音频交给后台编码器存为本机 0600 文件（ADR 0056）。关闭后不写入新文件；需在 gateway.toml 配好 speech_audio_retain_dir。",
        "生命周期 采集 音频 留存 录音 tap audio retention captured",
    );
    tap_audio_retention.extra = hook_meta("tap", "captured", "不阻塞", "本机", false, "speech_audio_retain_dir");

    let mut tap_decision_log = entry(
        "tap_decision_log",
        "决策导出",
        Control::Switch,
        "",
        "离开 Selecting 以及 Missed / Rechosen 时把事件写入内存环形缓冲，供收集服务拉取（不主动推送，ADR 0049/0053/0054）。需在 gateway.toml 配好 export_listen。",
        "生命周期 选择 决策 导出 记录中心 拉取 tap decision log export selecting",
    );
    tap_decision_log.extra = hook_meta("tap", "selecting", "不阻塞", "可离机（拉取）", true, "export_listen");

    let mut tap_eval_corpus = entry(
        "tap_eval_corpus",
        "评测语料",
        Control::Switch,
        "",
        "仅在用户人工确认选择卡时，把各路结果与确认文本异步追加到本机 0600 文件（ADR 0032）。需在 gateway.toml 配好 speech_corpus。",
        "生命周期 选择 评测 语料 人工确认 tap eval corpus selecting",
    );
    tap_eval_corpus.extra = hook_meta("tap", "selecting", "不阻塞", "本机", true, "speech_corpus");

    let mut tap_outcome_stats = entry(
        "tap_outcome_stats",
        "结局统计",
        Control::Switch,
        "",
        "前端把上屏后的结局（Settled / Undone）报给 Gateway，Gateway 只在内存里累加两个数，不记文字、不写文件、不离开本机；默认开启，重启 Gateway 后清零。",
        "生命周期 上屏 统计 结局 落定 撤销 计数 tap outcome stats settled undone committed",
    );
    tap_outcome_stats.extra = hook_meta("tap", "committed", "不阻塞", "本机", false, "");

    let mut postprocess_enabled = entry(
        "postprocess_enabled",
        "语音后处理总开关",
        Control::Switch,
        "",
        "在词表替换之后、SpeechFinal 之前运行 Gateway Inline 后处理链（ADR 0060/0064）；上限 2000 字符、最多 8 轮收敛，单规则超时或 panic 时回退原文字。",
        "生命周期 定稿 后处理 总开关 inline postprocess finalizing",
    );
    postprocess_enabled.extra = hook_meta("inline", "finalizing", "50 ms / 规则", "本机", false, "");

    let mut postprocess_spacing = entry(
        "postprocess_spacing",
        "中英文间距",
        Control::Switch,
        "",
        "在汉字和紧邻的英文字母之间补一个空格（不删已有空格，不隔开数字）。随总开关生效。",
        "生命周期 定稿 后处理 间距 空格 spacing finalizing",
    );
    postprocess_spacing.extra = hook_meta("inline", "finalizing", "50 ms", "本机", false, "");

    let mut postprocess_numbers = entry(
        "postprocess_numbers",
        "窄范围数字规范化",
        Control::Switch,
        "",
        "仅转换四位年份（如 二零二六年 → 2026年）和 1–100 百分比（如 百分之五十 → 50%），拿不准的保持原样。",
        "生命周期 定稿 后处理 数字 年份 百分比 numbers finalizing",
    );
    postprocess_numbers.extra = hook_meta("inline", "finalizing", "50 ms", "本机", false, "");

    let mut postprocess_fillers = entry(
        "postprocess_fillers",
        "句首/句尾语气词清理",
        Control::Switch,
        "",
        "仅移除句首或句尾被标点/空格隔开的 嗯、呃、额（默认关闭，避免误删词义）。",
        "生命周期 定稿 后处理 语气词 嗯 呃 额 fillers finalizing",
    );
    postprocess_fillers.extra = hook_meta("inline", "finalizing", "50 ms", "本机", false, "");

    // Voice translation (decision 0066): the last step of the Gateway chain at Finalizing. The direction is a persistent setting that the toolbar button also writes and the frontend reads on every press.
    // The switch, the service, its address, region and key (decision 0069) are files in the same directory that the Gateway reads on every utterance; the page decides and `gateway.toml` is only what is used
    // when the page has not said (the Gateway reports whether translation is on: `translate_status`).
    let mut translate_direction = entry(
        "translate_direction",
        "语音翻译方向",
        Control::Choice,
        "",
        "关闭，或把每句话先翻译成另一种语言再上屏。和工具栏上的「译」按钮是同一个设置，下一次按键生效；翻译失败或超时时上屏原文，并提示一次。",
        "生命周期 定稿 翻译 方向 中文 英文 中译英 英译中 译 translate translation direction zh en finalizing",
    );
    translate_direction.choices = choices(&TRANSLATE_DIRECTION_CHOICES);
    let mut translate_directions = entry(
        "translate_directions",
        "翻译方向列表",
        Control::Choice,
        "",
        "工具栏按钮依次切换的方向，顺序就是切换顺序（「双向 中先」是 中→英 再 英→中，「双向 英先」反过来）；只留一个方向时按钮只在开和关之间切换。目前只支持中文和英文。当前方向不在新列表里时按关闭处理。",
        "生命周期 定稿 翻译 方向 列表 顺序 工具栏 translate directions list order finalizing",
    );
    translate_directions.choices = choices(&TRANSLATE_DIRECTIONS_CHOICES);
    let translate_enabled = entry(
        "translate_enabled",
        "启用语音翻译",
        Control::Switch,
        "",
        "打开后，工具栏出现「译」按钮；选了方向的那一句话，文字会发给下面选定的在线翻译服务（只发文字，不发声音，密码框里不发）。没选翻译服务时，打开也不会发出任何东西。关闭后保留已填的内容。",
        "生命周期 定稿 翻译 启用 开关 在线 服务 translate enable switch finalizing",
    );
    let mut translate_provider = entry(
        "translate_provider",
        "翻译服务",
        Control::Choice,
        "",
        "选哪一家，就是同意把要翻译的文字发给哪一家。「未选择」时由 Gateway 的 gateway.toml 决定（没写就不翻译）。Azure 翻译要在下面填密钥，有免费额度；谷歌网页接口不用密钥，但没有合同，随时可能被限流或封掉，只用来试。",
        "生命周期 定稿 翻译 服务 引擎 提供商 azure 微软 谷歌 google provider engine translate finalizing",
    );
    translate_provider.choices = choices(&TRANSLATE_PROVIDER_CHOICES);
    let mut translate_azure_key = entry(
        "translate_azure_key",
        "Azure 翻译密钥",
        Control::Text,
        "",
        "只对 Azure 有用。显示成密码框，点右边的「显示」可以看到；Gateway 每次翻译时重新读，改了不用重启。文件只有你自己能读，不写进日志。留空表示不用页面里的密钥，改用 gateway.toml 里的密钥文件或环境变量 PINSHUO_TRANSLATE_AZURE_KEY。",
        "生命周期 定稿 翻译 密钥 key azure 订阅 密码 translate secret finalizing",
    );
    translate_azure_key.extra = json!({ "placeholder": "粘贴 Azure 翻译资源的密钥", "preview": false, "secret": true });
    let mut translate_azure_region = entry(
        "translate_azure_region",
        "Azure 区域",
        Control::Text,
        "",
        "只对 Azure 有用。区域级或多服务的密钥要填资源的区域，例如 westus2；全球（global）资源的密钥留空。",
        "生命周期 定稿 翻译 区域 region azure westus2 translate finalizing",
    );
    translate_azure_region.extra = json!({ "placeholder": "例如：westus2", "preview": false });
    let mut translate_azure_endpoint = entry(
        "translate_azure_endpoint",
        "Azure 服务地址",
        Control::Text,
        "",
        "只对 Azure 有用，和谷歌的地址各填各的。一般留空，用 Azure 自带的地址。要换成别的云（例如 https://api.translator.azure.cn，资源的根地址，不带路径）、代理或测试服务时填，必须以 http:// 或 https:// 开头。",
        "生命周期 定稿 翻译 服务 地址 端点 endpoint url azure 代理 proxy translate finalizing",
    );
    translate_azure_endpoint.extra = json!({ "placeholder": "留空 = Azure 自带的地址", "preview": false });
    let mut translate_google_endpoint = entry(
        "translate_google_endpoint",
        "谷歌服务地址",
        Control::Text,
        "",
        "只对谷歌网页接口有用，和 Azure 的地址各填各的。一般留空，用自带的地址。要换成代理或测试服务时填 translate_a/single 接口的完整地址，必须以 http:// 或 https:// 开头。",
        "生命周期 定稿 翻译 服务 地址 端点 endpoint url google 谷歌 代理 proxy translate finalizing",
    );
    translate_google_endpoint.extra = json!({ "placeholder": "留空 = 谷歌自带的地址", "preview": false });
    let translate_status = entry(
        "translate_status",
        "翻译钩子状态",
        Control::Info,
        "",
        "Inline 钩子，在定稿链的最后一步；时限 1 秒加每字 40 毫秒（最多 8 秒），2 到 175 个字才翻译。会把这句话的文字发给选定的在线翻译服务（Azure 翻译或谷歌网页接口），不经本机模型；日志和记录里不留文字；计数从 Gateway 启动起算，只在内存里。上面的开关、服务、密钥以这一页为准，页面没填的才用 gateway.toml。",
        "生命周期 定稿 翻译 钩子 状态 计数 超时 失败 跳过 translate hook status finalizing",
    );

    let merging_info = entry(
        "merging_stage_info",
        "归并投票规则",
        Control::Info,
        "",
        "多路识别返回后自动做读音归并、槽位对齐与投票；结果一致或只有一种文字时跳过选择直接定稿。当前没有可调开关。",
        "生命周期 归并 投票 对齐 跳过 选择 merging",
    );
    let finalizing_info = entry(
        "finalizing_stage_info",
        "定稿的顺序",
        Control::Info,
        "",
        "词表替换在选择之前就做完了。定稿先跑后处理链，再翻译（开了才有），最后发出 SpeechFinal；发出之后这句话不能再取消，上屏的事交给前端。每一步的开关在时间线上的对应位置。",
        "生命周期 定稿 顺序 后处理 翻译 finalizing",
    );
    let selecting_info = entry(
        "selecting_stage_info",
        "选择卡按键与重开",
        Control::Info,
        "",
        "多路不一致时弹出选择卡（数字 1–9 选定、方向键/Tab 移动、Enter 确认、Esc 取消）。重新打开选择卡会以同一个 utterance_id 开启新的生命周期。",
        "生命周期 选择 选择卡 重开 按键 selecting",
    );
    let ledger_info = entry(
        "commit_ledger_info",
        "提交账本与终态",
        Control::Info,
        "",
        "内存记录最近提交，失焦或移动光标时清空。语音上屏后的 5 秒是撤销窗口：第一个按键是退格记为 Undone，其他按键、窗口走完、账本被清空或有新的上屏记为 Settled。两种结局都会报给 Gateway 计数（下面的「结局统计」开关），累计数显示在终态条上。",
        "生命周期 上屏 提交 账本 撤销 落定 committed undone settled ledger",
    );

    // The pinyin lifecycle's two taps are the voice ones: the same setting files, listed again under their own rows (a key identifies one row in the registry), kept in step by `mirror_key`.
    let mut pinyin_tap_decision_log = entry(
        "pinyin_tap_decision_log",
        "决策导出",
        Control::Switch,
        "",
        "拼音上屏和退格撤销时，把事件写入内存环形缓冲，供收集服务拉取（不主动推送，ADR 0049/0071）。这个开关和语音的「决策导出」是同一个，改一处两处都变；需在 gateway.toml 配好 export_listen。",
        "生命周期 拼音 上屏 决策 导出 记录中心 拉取 tap decision log export pinyin committed",
    );
    pinyin_tap_decision_log.extra = hook_meta("tap", "committed", "不阻塞", "可离机（拉取）", true, "export_listen");
    let mut pinyin_tap_outcome_stats = entry(
        "pinyin_tap_outcome_stats",
        "结局统计",
        Control::Switch,
        "",
        "前端把拼音上屏后的结局（Settled / Undone）报给 Gateway，Gateway 只在内存里累加两个数（拼音单独计数），不记文字、不写文件、不离开本机；这个开关和语音的「结局统计」是同一个。",
        "生命周期 拼音 上屏 统计 结局 落定 撤销 计数 tap outcome stats pinyin settled undone committed",
    );
    pinyin_tap_outcome_stats.extra = hook_meta("tap", "committed", "不阻塞", "本机", false, "");
    let pinyin_commit_info = entry(
        "pinyin_commit_info",
        "上屏与终态",
        Control::Info,
        "",
        "选定候选后文字写进应用，这次输入进入 Committed。之后 5 秒是撤销窗口：第一个按键是退格记为 Undone，其他按键、失焦或窗口走完记为 Settled；两种结局都由前端报给 Gateway，计数显示在终态条上（需要下面的「结局统计」开着）。编辑中放弃的三种结局（已取消、已丢失、失败）只记在前端，不报给 Gateway。",
        "生命周期 拼音 上屏 撤销 落定 终态 committed undone settled pinyin",
    );

    let mut suffix_enabled = suffix_enabled;
    suffix_enabled.extra = hook_meta("inline", "committed", "100 ms · 链尾", "本机", false, "");

    let config_dir = entry("config_dir", "配置文件夹", Control::Info, "", "上面的设置都保存在这个文件夹里，可以选中后复制。", "配置 文件夹 路径 保存 config folder path");
    let overrides = entry("overrides", "正在生效的覆盖", Control::Info, "", "环境变量的优先级高于文件里的设置。", "环境变量 覆盖 env override");

    let engine_switches: Vec<Entry> = engines
        .iter()
        .map(|id| {
            let (label, words, desc) = engine_copy(id);
            let mut e = entry(&format!("engine_{id}"), &label, Control::Switch, settings::SPEECH_ENGINES_ENV, &desc, &format!("语音 识别 引擎 开关 多路 对比 {words} engine switch"));
            e.color = engines::describe(id).1; // same colors as the multi-engine channels
            e
        })
        .collect();
    let mut engines_group = group("识别引擎", engine_switches);
    // Decision 0093: the Mac's own recognizer is one more lane. It is not a Gateway engine, so it has a file of its own and stays out of `speech-engines`.
    if MACOS {
        let mut apple = entry(APPLE_VOICE_KEY, "苹果识别（本机）", Control::Switch, "", "这台 Mac 用苹果自带的识别多出一路结果，和上面的引擎一起在选择卡上比较。需要 macOS 26，且服务端开着多引擎。下一次按键生效。", "语音 识别 引擎 苹果 apple mac 本机 离线 端侧");
        apple.color = engines::describe("apple").1;
        engines_group.entries.push(apple);
    }
    engines_group.note = ENGINE_GROUP_NOTE.into();

    let mut continuous_own = entry(
        "continuous_engines_own",
        "短按录音单独选引擎",
        Control::Switch,
        settings::CONTINUOUS_ENGINES_ENV,
        "关着时短按录音和长按录音用同一组引擎；打开后在下面另选，长按录音不受影响。下一次开始录制时生效。",
        "语音 短按 连续 持续 录音 引擎 单独 分开 模式 提供者 continuous engine separate provider",
    );
    continuous_own.color = engines::NEUTRAL;
    let continuous_switches = engines.iter().map(|id| {
        let (label, words, desc) = engine_copy(id);
        let mut e = entry(&format!("continuous_engine_{id}"), &format!("短按 · {label}"), Control::Switch, settings::CONTINUOUS_ENGINES_ENV, &desc, &format!("语音 短按 连续 持续 录音 引擎 开关 {words} continuous engine switch"));
        e.color = engines::describe(id).1;
        e
    });
    let mut continuous_group = group("短按录音引擎", std::iter::once(continuous_own).chain(continuous_switches).collect());
    continuous_group.note = CONTINUOUS_GROUP_NOTE.into();
    continuous_group.stage = "recognizing";

    let pinyin_switches: Vec<Entry> = pinyin_engines
        .iter()
        .map(|id| {
            let (label, words, desc) = pinyin_engine_copy(id);
            let mut e = entry(&format!("pinyin_engine_{id}"), &label, Control::Switch, settings::PINYIN_ENGINES_ENV, &desc, &format!("拼音 引擎 后端 开关 启用 禁用 多路 {words} pinyin engine switch"));
            e.color = engines::describe(id).1; // same colors as each channel on the candidate card
            e
        })
        .collect();
    let mut pinyin_group = group("拼音引擎", pinyin_switches);
    pinyin_group.note = PINYIN_GROUP_NOTE.into();
    pinyin_group.stage = "composing";

    // Candidate shaping (decision 0072): the fusion strategy, then the switches in the order the Gateway runs them.
    let mut pinyin_fusion = entry(
        "pinyin_fusion",
        "融合方式",
        Control::Choice,
        "",
        "几路引擎的候选合成一份的办法。覆盖优先（默认）：整句和多路都给出的排前面；名次融合：只按各路名次打分合并；主引擎优先：照主引擎的顺序排，别的引擎只补充；多数优先：给出它的引擎越多越靠前；按权重：名次融合，但每个引擎的分量按下面一行的权重算。公开语料上的离线实验（没有上下文，不是线上实测）：名次融合首选与覆盖优先相同，第一页少 0.04 到 11.6 个点（指标偏向整句覆盖）；主引擎优先首选少 1.5 到 4.8 个点；多数优先少 1.6 到 5.3 个点。按权重取决于你填的权重，没有评分。",
        "拼音 融合 合并 策略 方式 多引擎 投票 覆盖 名次 主引擎 多数 候选整理 fusion strategy merge rrf anchor majority coverage",
    );
    pinyin_fusion.choices = choices(&[("coverage-majority", "覆盖优先"), ("rrf", "名次融合"), ("anchor", "主引擎优先"), ("majority", "多数优先"), ("weighted", "按权重")]);
    let mut pinyin_fusion_weights = entry(
        "pinyin_fusion_weights",
        "引擎权重",
        Control::Text,
        "",
        "只在融合方式选「按权重」时起作用。写成 引擎=数字，多个用英文逗号隔开，例如：wanxiang=2,doubao=1。数字从 0.1 到 10，越大越信这个引擎；没写的引擎算 1；留空表示各引擎一样。按权重时第一个候选就是得分最高的，不再优先主引擎的第一个。",
        "拼音 融合 权重 引擎 信任 加权 候选整理 weights weighted engine",
    );
    pinyin_fusion_weights.extra = json!({ "placeholder": "例如：wanxiang=2,doubao=1", "preview": false });
    let pinyin_lexicon = entry(
        "pinyin_lexicon",
        "个人词库",
        Control::Switch,
        "",
        "用你选过的词给候选重排、补词、纠正整句。关掉后不再读、不再用，也不再学新词（立刻停学，已学的词留着）。Gateway 启动时没打开词库（gateway.toml 里 lexicon = false）的话，这里打开也没用。",
        "拼音 个人词库 词库 学习 选过的词 开关 候选整理 lexicon personal learn switch",
    );
    let mut pinyin_lexicon_inject = entry(
        "pinyin_lexicon_inject",
        "补入词库里的词",
        Control::Choice,
        "",
        "引擎没给出、但词库里有的词：不补，只补正好用完整段字母的词，或连只用了前面几个字母的词也补。个人词库关着时不起作用。",
        "拼音 词库 补词 注入 整段 前缀 候选整理 inject lexicon full prefix",
    );
    pinyin_lexicon_inject.choices = choices(&[("off", "不补"), ("full", "整段"), ("prefix", "含前缀")]);
    let pinyin_context_rerank = entry(
        "pinyin_context_rerank",
        "上下文重排",
        Control::Switch,
        "",
        "光标前刚出现过的词，在候选里往前挪一点。和个人词库互不影响。",
        "拼音 上下文 重排 光标前 前文 候选整理 context rerank",
    );
    let pinyin_lexicon_correct = entry(
        "pinyin_lexicon_correct",
        "整句纠正",
        Control::Switch,
        "",
        "整句候选里有词库里的写法时，多给出一个改成词库写法的版本。个人词库关着时不起作用。",
        "拼音 整句 纠正 词库 候选整理 correct sentence lexicon",
    );
    let mut shaping_group = group("候选整理", vec![pinyin_fusion, pinyin_fusion_weights, pinyin_lexicon, pinyin_lexicon_inject, pinyin_context_rerank, pinyin_lexicon_correct]);
    shaping_group.note = SHAPING_GROUP_NOTE.into();
    shaping_group.stage = "composing";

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
    profile_group.stage = "composing";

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

    engines_group.stage = "recognizing";
    hotwords_group.stage = "merging";
    hotwords_group.node = "vocab";
    hotwords_group.title = "语音热词".into();
    terms_group.stage = "merging";
    terms_group.node = "vocab";
    terms_group.title = "语音术语".into();

    let mut captured_entries = vec![sc_voice_key, key_mode, stop_keys, idle_timeout, sound_start];
    // Continuous recording (its mode, stop keys and timeout) is not in the macOS app.
    if MACOS {
        captured_entries.retain(|e| !matches!(e.key.as_str(), "key_mode" | "stop_keys" | "idle_timeout"));
    }
    // Decision 0083: devices are read with `pactl`, which only Linux has.
    if cfg!(target_os = "linux") {
        captured_entries.insert(0, entry(
            audio_devices::KEY,
            "麦克风",
            Control::Devices,
            "",
            "语音输入从哪个麦克风录音，对所有语音引擎都生效，下一次录音起用。选中的设备拔掉时用系统默认麦克风。",
            "麦克风 话筒 音频输入 输入设备 录音设备 声卡 耳机 默认 microphone mic audio input device pulseaudio pipewire",
        ));
    }

    vec![
        Page {
            id: "lifecycle",
            title: "语音输入",
            summary: "围绕同一条语音话语生命周期，查看 6 个阶段、6 个终态、各路钩子时限与是否离机，并直接调整设置。".into(),
            lifecycle: lifecycle_metadata(),
            groups: vec![
                stage_group("captured", "采集 · Captured", captured_entries),
                node_group("captured", "audio-retention", "音频留存", vec![tap_audio_retention]),
                engines_group,
                continuous_group,
                stage_group("merging", "归并投票 · Merging", vec![merging_info]),
                hotwords_group,
                terms_group,
                node_group("merging", "vocab", "词表文件", vec![vocab_dir]),
                stage_group("selecting", "选择 · Selecting", vec![selecting_info, fork_prechain, fork_homophone, sound_fork, fork_frame, fork_frame_color]),
                node_group("selecting", "decision-log", "决策导出", vec![tap_decision_log]),
                node_group("selecting", "eval-corpus", "评测语料", vec![tap_eval_corpus]),
                stage_group("finalizing", "定稿 · Finalizing", vec![finalizing_info]),
                node_group("finalizing", "postprocess", "定稿后处理链 · Finalizing", vec![postprocess_enabled, postprocess_spacing, postprocess_numbers, postprocess_fillers]),
                node_group("finalizing", "translate", "语音翻译 · Translation", vec![translate_enabled, translate_direction, translate_directions, translate_option, translate_provider, translate_azure_key, translate_azure_region, translate_azure_endpoint, translate_google_endpoint, translate_status]),
                stage_group("committed", "上屏 · Committed", vec![sound_done, ledger_info]),
                node_group("committed", "suffix", "上屏小尾巴", vec![suffix_enabled, suffix_text, suffix_blacklist, suffix_option]),
                node_group("committed", "outcome-stats", "结局统计", vec![tap_outcome_stats]),
                stage_group("appearance", "外观", vec![voice_size]),
                stage_group("appearance", "位置", vec![position, screens]),
                stage_group("appearance", "提示音音色与音量", vec![sound_style, sound_volume]),
            ]
            .into_iter()
            // Continuous recording is not in the macOS app, so neither is its engine list.
            .filter(|g: &Group| !(MACOS && g.title == "短按录音引擎"))
            .collect(),
        },
        Page {
            id: "pinyin",
            title: "拼音输入",
            summary: "围绕一次拼音上屏的生命周期：两个阶段、五个终态、旁路钩子；点时间线上的位置，右边就是它的设置。配色在「通用」里。".into(),
            lifecycle: pinyin_lifecycle_metadata(),
            groups: vec![
                profile_group,
                pinyin_group,
                shaping_group,
                stage_group("composing", "候选窗", vec![candidate_ui]),
                stage_group("committed", "上屏 · Committed", vec![pinyin_commit_info]),
                node_group("committed", "decision-log", "决策导出", vec![pinyin_tap_decision_log]),
                node_group("committed", "outcome-stats", "结局统计", vec![pinyin_tap_outcome_stats]),
            ],
        },
        Page {
            id: "images",
            title: "图库",
            summary: "打拼音时用来出图的图片。每张图有一个固定的号码和几个关键词；输入号码，或输入关键词的字、拼音，候选里就会多出这张图。".into(),
            lifecycle: Value::Null,
            groups: vec![
                Group { note: IMAGES_GROUP_NOTE.into(), ..group("出图", vec![images_switch, images_prefix, images_keywords, images_max]) },
                group("我的图片", vec![gallery_entry]),
            ],
        },
        Page {
            id: "maintenance",
            title: "引擎维护",
            summary: if cfg!(target_os = "linux") { "定时重启上游引擎，让它们保持健康；Gateway 和万象后端用容器还是宿主机服务运行。" } else { "定时重启上游引擎，让它们保持健康。" }.into(),
            lifecycle: Value::Null,
            groups: maintenance_groups,
        },
        Page { id: "toolbar", title: "悬浮工具栏", summary: "待机时留在屏幕上的小工具栏。".into(), lifecycle: Value::Null, groups: vec![group("显示", vec![toolbar_switch])] },
        Page { id: "shortcuts", title: "快捷键", summary: "拼说用到的按键速查。“长按录音”的按键可以在这里更换，在「语音输入 · 采集」里也能换，两处是同一个设置。其余按键只读。".into(), lifecycle: Value::Null, groups: shortcut_groups },
        Page {
            id: "general",
            title: "通用",
            summary: "不属于某一项功能的设置和信息。".into(),
            lifecycle: Value::Null,
            groups: vec![group("配色", vec![card_theme, card_scheme]), group("主题库", vec![theme_store]), group("文件", vec![config_dir]), group("环境变量", vec![overrides])],
        },
    ]
}

/// The registry as JSON (for QML).
pub fn pages_json() -> Value {
    pages_json_for(&fallback_engines())
}

pub fn pages_json_for(engines: &[String]) -> Value {
    pages_json_with(engines, &fallback_pinyin_engines(), false)
}

pub fn pages_json_with(engines: &[String], pinyin_engines: &[String], gateway_known: bool) -> Value {
    pages_json_with_themes(engines, pinyin_engines, gateway_known, &theme::builtin_themes())
}

/// The master switch a row depends on: while it is off the row has no effect, so the page shows it disabled. The tail's switch is not one: it is only the default, the toolbar and the choice card can still turn the tail on.
fn master_of(key: &str) -> Option<&'static str> {
    match key {
        "translate_direction" | "translate_directions" | "translate_option" | "translate_provider" | "translate_azure_key" | "translate_azure_region" | "translate_azure_endpoint" | "translate_google_endpoint" => Some("translate_enabled"),
        "postprocess_spacing" | "postprocess_numbers" | "postprocess_fillers" => Some("postprocess_enabled"),
        _ => None,
    }
}

fn pages_json_with_themes(engines: &[String], pinyin_engines: &[String], gateway_known: bool, themes: &[theme::CardTheme]) -> Value {
    Value::Array(
        pages_with_themes(engines, pinyin_engines, gateway_known, themes)
            .iter()
            .map(|p| {
                json!({
                    "id": p.id, "title": p.title, "summary": p.summary,
                    "lifecycle": p.lifecycle,
                    "groups": p.groups.iter().map(|g| json!({
                        "title": g.title, "note": g.note, "stage": g.stage, "node": g.node,
                        "entries": g.entries.iter().map(|e| json!({
                            "key": e.key, "label": e.label, "control": e.control.name(), "env": e.env, "desc": e.desc,
                            "keywords": e.keywords, "preview": e.preview, "color": e.color,
                            "requires": master_of(&e.key).map(|m| json!({ "key": m, "label": g.entries.iter().find(|o| o.key == m).map(|o| o.label.as_str()) })),
                            "swatches": if e.control == Control::Themes { crate::theme::with_loader(|l| l.swatches(themes)) } else { Value::Null },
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
    all_entries_with(engines, &fallback_pinyin_engines(), false, &theme::builtin_themes())
}

fn all_entries_with(engines: &[String], pinyin_engines: &[String], gateway_known: bool, themes: &[theme::CardTheme]) -> Vec<Entry> {
    pages_with_themes(engines, pinyin_engines, gateway_known, themes).into_iter().flat_map(|p| p.groups).flat_map(|g| g.entries).collect()
}

// ---------------------------------------------------------------------------------------------------------------------
// Screen preference
// ---------------------------------------------------------------------------------------------------------------------

/// A connected screen, numbered from 1 (same numbering as `--list-screens`).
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

/// Screens reported by QML (JSON), numbered in the order given; the first is the primary screen. Unreadable input gives an empty list.
pub fn screens_from_json(text: &str) -> Vec<ScreenRow> {
    let raw: Vec<RawScreen> = serde_json::from_str(text).unwrap_or_default();
    raw.into_iter().enumerate().map(|(i, s)| ScreenRow { number: i + 1, name: s.name, x: s.x, y: s.y, width: s.width, height: s.height, primary: i == 0 }).collect()
}

/// Three made-up screens (same as Taijie's `--sample-screens`), for viewing the screen map on a machine with only one screen.
pub fn sample_screens() -> Vec<ScreenRow> {
    let mk = |number, name: &str, x, y, width, height| ScreenRow { number, name: name.into(), x, y, width, height, primary: number == 1 };
    vec![mk(1, "DP-1", 0, 0, 2560, 1440), mk(2, "HDMI-A-1", 2560, 180, 1920, 1080), mk(3, "eDP-1", -1920, 360, 1920, 1080)]
}

fn token_matches(token: &str, row: &ScreenRow) -> bool {
    token == row.name || (!token.is_empty() && token.bytes().all(|b| b.is_ascii_digit()) && token.parse::<usize>().ok() == Some(row.number))
}

/// {screen number: position (from 1) of the first preference item that points to it}; screens nobody has clicked are not included.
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

/// Each item in the preference: index, original text, whether it matches a connected screen, and the displayed text (a match shows the screen name, so a number reads as DP-1).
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

/// The preference text after screen `number` was clicked: if the preference already points at it, remove those (all matching items); otherwise add it by name at the end (still the same screen after the port changes).
/// Items matching no connected screen are kept as-is.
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

/// The text with preference item `index` removed (unchanged if there is no such item).
pub fn remove_token(text: &str, index: usize) -> String {
    let mut tokens = settings::parse_preference(text);
    if index < tokens.len() {
        tokens.remove(index);
    }
    tokens.join(",")
}

// ---------------------------------------------------------------------------------------------------------------------
// Model
// ---------------------------------------------------------------------------------------------------------------------

/// Environment variables (only those starting with `PINSHUO_`). Tests pass a table and do not touch the process environment.
pub type Env = HashMap<String, String>;

pub fn process_env() -> Env {
    std::env::vars().filter(|(k, _)| k.starts_with("PINSHUO_")).collect()
}

/// Things the caller must do after a change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Flash "已保存" (saved).
    Applied,
    /// The floating toolbar switch changed.
    Toolbar(bool),
    /// Preview with the current timbre and volume.
    Preview,
    /// One fork tick with the current choice and volume.
    PreviewFork,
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
    /// Vocabulary directory (hotwords, voice terms); `None` means not found (on Windows, `PINSHUO_VOCABULARY_DIR` is not set), and the vocabulary page is read-only.
    vocabulary: Option<PathBuf>,
    /// Gallery directory (decision 0067); `None` means not found (on Windows, `PINSHUO_IMAGES_DIR` is not set), and the gallery page is read-only.
    images: Option<PathBuf>,
    /// The picture the gallery page should select, and a counter that goes up each time one is named (so QML notices the same one twice).
    gallery_focus: Option<String>,
    gallery_seq: u64,
    env: Env,
    /// Use made-up screens (`--sample-screens`); in this case screens reported by QML are ignored.
    sample: bool,
    entries: Vec<Entry>,
    /// Speech engines whose switches the panel shows, in display order: backends with speech capability in the Gateway, or the fixed list.
    engines: Vec<String>,
    /// Pinyin backends whose switches the panel shows, in display order: backends with pinyin capability in the Gateway, or the fixed list.
    pinyin_engines: Vec<String>,
    /// Whether `pinyin_engines` comes from the Gateway (false means the fixed list; profile cards then do not say which are missing).
    pinyin_known: bool,
    /// Built-in themes plus the custom theme files in `base`'s `themes` folder (decision 0073); rescanned by `refresh_themes` each time the panel opens.
    themes: pinshuo_config::themes::Catalog,
    /// The theme library row (decision 0075): download state, search text.
    theme_store: theme_store_panel::Store,
    /// Where the install script keeps its copy and config (decision 0076); `None` leaves the deployment row without a switch.
    deployment_paths: Option<deployment_panel::Paths>,
    /// The mode a terminal was opened for in this run of the panel (the row then says the switch is running there).
    deployment_launched: Option<deployment_panel::Mode>,
    /// How the capture devices are read for the microphone row (decision 0083); `None` (tests) lists none.
    audio_detect: Option<fn() -> audio_devices::Devices>,
    /// Latest Gateway-side lifecycle hook configuration/active state (`None` when Gateway is offline or older).
    hooks_status: Option<pinshuo_proto::client::LifecycleHooksStatus>,
    values: BTreeMap<String, String>,
    overrides: BTreeMap<String, String>,
    connected: Vec<ScreenRow>,
    notice: String,
    /// The last change failed or was refused (this makes the status bar red until the next successful change).
    failed: bool,
}

impl Model {
    /// A model without a vocabulary directory (for tests; vocabulary page tests use `with_vocabulary`).
    #[cfg(test)]
    pub fn new(base: Option<PathBuf>, env: Env, sample: bool) -> Model {
        Model::with_vocabulary(base, None, env, sample)
    }

    pub fn with_vocabulary(base: Option<PathBuf>, vocabulary: Option<PathBuf>, env: Env, sample: bool) -> Model {
        let themes = pinshuo_config::themes::Catalog::new(base.as_deref());
        let mut model = Model {
            base,
            vocabulary,
            images: None,
            gallery_focus: None,
            gallery_seq: 0,
            env,
            sample,
            entries: Vec::new(),
            engines: fallback_engines(),
            pinyin_engines: fallback_pinyin_engines(),
            pinyin_known: false,
            themes,
            theme_store: theme_store_panel::Store::default(),
            deployment_paths: None,
            deployment_launched: None,
            audio_detect: None,
            hooks_status: None,
            values: BTreeMap::new(),
            overrides: BTreeMap::new(),
            connected: Vec::new(),
            notice: String::new(),
            failed: false,
        };
        model.rebuild_entries();
        model.reload();
        model
    }

    /// Rebuilds the settings items from the current speech engines, pinyin backends and themes.
    fn rebuild_entries(&mut self) {
        self.entries = all_entries_with(&self.engines, &self.pinyin_engines, self.pinyin_known, self.themes.themes());
    }

    /// Rescans the theme folder (decision 0073). Returns false when no theme file was added, changed or removed; otherwise rebuilds the settings items, rereads the values, and returns true (the caller then republishes the pages).
    pub fn refresh_themes(&mut self) -> bool {
        if !self.themes.refresh() {
            return false;
        }
        self.rebuild_entries();
        self.reload();
        true
    }

    /// Replace the speech engine list (the Gateway's backends changed). Returns false if the list is unchanged; if it changed, rebuilds the settings items, rereads the values, and returns true.
    pub fn set_engines(&mut self, engines: Vec<String>) -> bool {
        if engines.is_empty() || engines == self.engines {
            return false;
        }
        self.engines = engines;
        self.rebuild_entries();
        self.reload();
        true
    }

    /// Replace the pinyin backend list (the Gateway's backends changed); same rules as `set_engines`.
    pub fn set_pinyin_engines(&mut self, pinyin_engines: Vec<String>) -> bool {
        if pinyin_engines.is_empty() || (self.pinyin_known && pinyin_engines == self.pinyin_engines) {
            return false;
        }
        self.pinyin_engines = pinyin_engines;
        self.pinyin_known = true;
        self.rebuild_entries();
        self.reload();
        true
    }

    /// Updates the Gateway-side lifecycle hook status (`None` when Gateway is offline or too old). Returns true when it changed.
    pub fn set_hooks_status(&mut self, status: Option<pinshuo_proto::client::LifecycleHooksStatus>) -> bool {
        if self.hooks_status == status {
            return false;
        }
        self.hooks_status = status;
        self.reload();
        true
    }

    pub fn hooks_status_json(&self) -> Value {
        match &self.hooks_status {
            None => json!({ "known": false }),
            Some(s) => json!({
                "known": true,
                "settingsDirConfigured": s.settings_dir_configured,
                "exportConfigured": s.export_configured,
                "audioRetentionConfigured": s.audio_retention_configured,
                "evalCorpusConfigured": s.eval_corpus_configured,
                "voicePostprocessEnabled": s.voice_postprocess_enabled,
                "voicePostprocessSpacing": s.voice_postprocess_spacing,
                "voicePostprocessNumbers": s.voice_postprocess_numbers,
                "voicePostprocessFillers": s.voice_postprocess_fillers,
                "decisionLogEnabled": s.decision_log_enabled,
                "audioRetentionEnabled": s.audio_retention_enabled,
                "evalCorpusEnabled": s.eval_corpus_enabled,
                "outcomeStatsEnabled": s.outcome_stats_enabled,
                "voiceSettledTotal": s.voice_settled_total,
                "voiceUndoneTotal": s.voice_undone_total,
                "voiceTranslateConfigured": s.voice_translate_configured,
                "voiceTranslateActive": s.voice_translate_active,
                "voiceTranslatedTotal": s.voice_translated_total,
                "voiceTranslateSkippedTotal": s.voice_translate_skipped_total,
                "voiceTranslateTimedOutTotal": s.voice_translate_timed_out_total,
                "voiceTranslateFailedTotal": s.voice_translate_failed_total,
                "pinyinSettledTotal": s.pinyin_settled_total,
                "pinyinUndoneTotal": s.pinyin_undone_total,
            }),
        }
    }

    /// The row of the pinyin lifecycle that lists a tap the voice lifecycle has has its own key (a key identifies one row); this is the key of the tap itself.
    fn hook_key(key: &str) -> &str {
        match key {
            "pinyin_tap_decision_log" => "tap_decision_log",
            "pinyin_tap_outcome_stats" => "tap_outcome_stats",
            other => other,
        }
    }

    /// The other row that shows the same setting (voice and pinyin rows of one tap, `sc_voice_key` and its copy on the shortcuts page), if any.
    fn mirror_key(key: &str) -> Option<&'static str> {
        Some(match key {
            "sc_voice_key" => "sc_voice_key_ref",
            "sc_voice_key_ref" => "sc_voice_key",
            "tap_decision_log" => "pinyin_tap_decision_log",
            "pinyin_tap_decision_log" => "tap_decision_log",
            "tap_outcome_stats" => "pinyin_tap_outcome_stats",
            "pinyin_tap_outcome_stats" => "tap_outcome_stats",
            _ => return None,
        })
    }

    /// Maps a Gateway lifecycle hook UI key to its shared config setting and optional Gateway state boolean.
    fn hook_setting(key: &str) -> Option<(pinshuo_config::settings::Setting, fn(&pinshuo_proto::client::LifecycleHooksStatus) -> bool)> {
        Some(match Model::hook_key(key) {
            "postprocess_enabled" => (VOICE_POSTPROCESS, |s| s.voice_postprocess_enabled),
            "postprocess_spacing" => (VOICE_POSTPROCESS_SPACING, |s| s.voice_postprocess_spacing),
            "postprocess_numbers" => (VOICE_POSTPROCESS_NUMBERS, |s| s.voice_postprocess_numbers),
            "postprocess_fillers" => (VOICE_POSTPROCESS_FILLERS, |s| s.voice_postprocess_fillers),
            "translate_enabled" => (VOICE_TRANSLATE_ENABLED, |s| s.voice_translate_configured),
            "tap_decision_log" => (TAP_DECISION_LOG, |s| s.decision_log_enabled),
            "tap_audio_retention" => (TAP_AUDIO_RETENTION, |s| s.audio_retention_enabled),
            "tap_eval_corpus" => (TAP_EVAL_CORPUS, |s| s.eval_corpus_enabled),
            "tap_outcome_stats" => (TAP_OUTCOME_STATS, |s| s.outcome_stats_enabled),
            _ => return None,
        })
    }

    /// If the Gateway is online and reports a tap's underlying `gateway.toml` resource missing, returns the refusal message.
    fn tap_unconfigured_reason(&self, key: &str) -> Option<&'static str> {
        let status = self.hooks_status.as_ref()?;
        match Model::hook_key(key) {
            "tap_decision_log" if !status.export_configured => Some("Gateway 未配置 export_listen，无法启用决策导出；请先在 gateway.toml 中设置并重启 Gateway"),
            "tap_audio_retention" if !status.audio_retention_configured => Some("Gateway 未配置 speech_audio_retain_dir，无法启用音频留存；请先在 gateway.toml 中设置并重启 Gateway"),
            "tap_eval_corpus" if !status.eval_corpus_configured => Some("Gateway 未配置 speech_corpus，无法启用评测语料；请先在 gateway.toml 中设置并重启 Gateway"),
            _ => None,
        }
    }

    /// The panel's page registry (the speech engine and pinyin backend switches both follow the current lists).
    pub fn pages_json(&self) -> Value {
        pages_json_with_themes(&self.engines, &self.pinyin_engines, self.pinyin_known, self.themes.themes())
    }

    /// Pinyin backend preference; same rules as `engine_preference` (the environment variable `PINSHUO_PINYIN_ENGINES` takes precedence, otherwise the `pinyin-engines` file).
    fn pinyin_preference(&self) -> (Option<Vec<String>>, bool) {
        match self.env_var(settings::PINYIN_ENGINES_ENV).map(settings::parse_pinyin_engines).filter(|list| !list.is_empty()) {
            Some(list) => (Some(list), true),
            None => (settings::pinyin_engines_file(self.base.as_deref()), false),
        }
    }

    /// Speech engine preference: the environment variable takes precedence (only if non-empty after parsing), otherwise the file; if neither exists, None (= all engines the Gateway is configured with).
    /// The second item says whether it comes from the environment variable.
    fn engine_preference(&self) -> (Option<Vec<String>>, bool) {
        match self.env_var(settings::SPEECH_ENGINES_ENV).map(settings::parse_speech_engines).filter(|list| !list.is_empty()) {
            Some(list) => (Some(list), true),
            None => (settings::speech_engines_file(self.base.as_deref()), false),
        }
    }

    /// Continuous recording's engines (decision 0080): its environment variable, then its file, otherwise whatever hold to speak uses.
    /// The second item says whether its own environment variable decides; the third whether it has a list of its own.
    fn continuous_preference(&self) -> (Option<Vec<String>>, bool, bool) {
        if let Some(list) = self.env_var(settings::CONTINUOUS_ENGINES_ENV).map(settings::parse_speech_engines).filter(|list| !list.is_empty()) {
            return (Some(list), true, true);
        }
        match settings::continuous_engines_file(self.base.as_deref()) {
            Some(list) => (Some(list), false, true),
            None => (self.engine_preference().0, false, false),
        }
    }

    fn env_var(&self, name: &str) -> Option<&str> {
        self.env.get(name).map(String::as_str)
    }

    /// An item's current value and whether it is overridden by an environment variable.
    fn load(&self, entry: &Entry) -> (String, bool) {
        let base = self.base.as_deref();
        let env_set = !entry.env.is_empty() && self.env_var(entry.env).is_some_and(|v| !v.trim().is_empty());
        match entry.key.as_str() {
            APPLE_VOICE_KEY => (settings::choice_word(base, APPLE_VOICE_FILE, &["apple", "off"], "off").replace("apple", "on"), false),
            "size" => {
                let from_env = self.env_var("PINSHUO_VOICE_SIZE").and_then(settings::size_index).is_some();
                let index = settings::voice_size(self.env_var("PINSHUO_VOICE_SIZE"), base) as usize;
                (SIZE_CHOICES[index.min(3)].0.to_owned(), from_env)
            }
            "key_mode" => (settings::choice_word(base, "voice-key-mode", &["hold", "toggle"], "hold"), false),
            "idle_timeout" => (settings::choice_word(base, "voice-idle-timeout", &IDLE_TIMEOUT_CHOICES.map(|(n, _)| n), "30"), false),
            "stop_keys" => {
                let value = base.and_then(|dir| Store::new(dir).get(&VOICE_STOP_KEYS).ok()).map(|v| v.value);
                (value.unwrap_or_else(|| VOICE_STOP_KEYS.default_value().to_owned()), false)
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
            "suffix_option" | "translate_option" => {
                let setting = if entry.key == "suffix_option" { VOICE_COMMIT_OPTION_SUFFIX } else { VOICE_COMMIT_OPTION_TRANSLATE };
                let value = base.and_then(|dir| Store::new(dir).get(&setting).ok()).map(|v| v.value);
                (value.unwrap_or_else(|| setting.default_value().to_owned()), false)
            }
            "restart_times" | "restart_engines" => {
                let setting = if entry.key == "restart_times" { ENGINE_RESTART_TIMES } else { ENGINE_RESTART_ENGINES };
                let value = base.and_then(|dir| Store::new(dir).get(&setting).ok()).map(|v| v.value);
                (value.unwrap_or_else(|| setting.default_value().to_owned()), false)
            }
            key if Model::hook_setting(key).is_some() => {
                let (setting, read_gateway) = Model::hook_setting(key).unwrap();
                let from_file = base
                    .and_then(|dir| Store::new(dir).get(&setting).ok())
                    .filter(|eff| eff.source == pinshuo_config::settings::Source::File)
                    .map(|eff| eff.value);
                let value = from_file
                    .or_else(|| self.hooks_status.as_ref().map(|s| (if read_gateway(s) { "on" } else { "off" }).to_owned()))
                    .unwrap_or_else(|| setting.default_value().to_owned());
                (value, false)
            }
            "translate_direction" => {
                let value = base.and_then(|dir| Store::new(dir).translate_direction().ok().flatten()).map_or_else(|| "off".to_owned(), |d| d.code());
                (value, false)
            }
            "translate_directions" => {
                let value = base.and_then(|dir| Store::new(dir).get(&VOICE_TRANSLATE_DIRECTIONS).ok()).map(|v| v.value);
                (value.unwrap_or_else(|| VOICE_TRANSLATE_DIRECTIONS.default_value().to_owned()), false)
            }
            key if translate_service_setting(key).is_some() => {
                let setting = translate_service_setting(key).unwrap();
                // No file is "not set" here (the default of the service is no service), whatever the shared table says the default is.
                let value = base.and_then(|dir| Store::new(dir).get(&setting).ok()).filter(|eff| eff.source == pinshuo_config::settings::Source::File).map(|eff| eff.value);
                (value.unwrap_or_default(), false)
            }
            "translate_status" => (self.translate_status_text(), false),
            key if otel_setting(key).is_some() => {
                let setting = otel_setting(key).unwrap();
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
            "sound_fork" => (settings::choice_word(base, "voice-sound-fork", &sound::fork_styles().map(|(n, _)| n).collect::<Vec<_>>(), sound::DEFAULT_FORK_STYLE), false),
            "fork_frame" => (settings::fork_frame_word(base, "voice-fork-frame", &settings::FORK_FRAMES), false),
            "fork_frame_color" => (settings::fork_frame_word(base, "voice-fork-frame-color", &settings::FORK_FRAME_COLORS), false),
            "fork_prechain" => ((if settings::fork_prechain(base) { "on" } else { "off" }).to_owned(), false),
            "fork_homophone" => ((if settings::fork_homophone(base) { "on" } else { "off" }).to_owned(), false),
            "sound_volume" => (settings::choice_word(base, "voice-sound-volume", &sound::VOLUMES.map(|(n, _)| n), sound::DEFAULT_VOLUME), false),
            "candidate_ui" => (settings::choice_word(base, settings::CANDIDATE_UI_FILE, &CANDIDATE_UI_CHOICES.map(|(n, _)| n), CANDIDATE_UI_CHOICES[0].0), false),
            "candidate_theme" => (settings::choice_word(base, settings::CARD_THEME_FILE, &theme_ids(self.themes.themes()), theme::THEME_SYSTEM), false),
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
            "continuous_engines_own" => {
                let (_, from_env, own) = self.continuous_preference();
                ((if own { "on" } else { "off" }).to_owned(), from_env)
            }
            key if key.starts_with("continuous_engine_") => {
                let (list, from_env, _) = self.continuous_preference();
                let id = &key["continuous_engine_".len()..];
                let on = list.map_or(true, |list| list.iter().any(|x| x == id));
                ((if on { "on" } else { "off" }).to_owned(), from_env)
            }
            "sc_voice_key" | "sc_voice_key_ref" => settings::voice_key(self.env_var(settings::VOICE_KEY_ENV), base),
            "config_dir" => (base.map(display_path).unwrap_or_else(|| "（没有配置文件夹）".into()), false),
            "vocab_dir" => (self.vocabulary.as_deref().map(display_path).unwrap_or_else(|| VOCAB_DIR_MISSING.into()), env_set),
            key @ (vocabulary_panel::HOTWORDS | vocabulary_panel::TERMS) => {
                let (hotwords, terms) = self.vocabulary_lists();
                ((if key == vocabulary_panel::HOTWORDS { hotwords } else { terms }).to_string(), false)
            }
            "gallery" => (self.gallery_value().to_string(), false),
            theme_store_panel::KEY => (self.theme_store_value().to_string(), false),
            deployment_panel::KEY => (self.deployment_value().to_string(), false),
            audio_devices::KEY => {
                let selected = base.and_then(|dir| Store::new(dir).get(&AUDIO_INPUT_DEVICE).ok()).map(|v| v.value);
                let devices = self.audio_detect.map(|detect| detect()).unwrap_or_default();
                (audio_devices::value(&devices, selected.as_deref().unwrap_or(AUDIO_INPUT_DEVICE.default_value())).to_string(), false)
            }
            key if shaping_setting(key).is_some() => {
                let setting = shaping_setting(key).expect("checked");
                let value = base.and_then(|dir| Store::new(dir).get(&setting).ok()).map(|v| v.value);
                (value.unwrap_or_else(|| setting.default_value().to_owned()), false)
            }
            "images" | "images_prefix" | "images_keywords" | "images_max" => {
                let setting = Model::images_setting(&entry.key);
                let value = base.and_then(|dir| Store::new(dir).get(&setting).ok()).map(|v| v.value);
                (value.unwrap_or_else(|| setting.default_value().to_owned()), false)
            }
            "overrides" => (self.overrides_text(), false),
            key if key.starts_with("sc_") => {
                let id = &key[3..];
                let text = SHORTCUTS.iter().flat_map(|(_, rows)| rows.iter()).find(|r| r.0 == id).map(|r| r.1).unwrap_or("");
                // The keypad and laptop Enter key is labelled Return on a Mac.
                let text = if MACOS && text == "Enter" { "Return".to_owned() } else { key_names(text) };
                (text, false)
            }
            _ => (String::new(), false),
        }
    }

    /// The text of the translation hook's status row: whether the Gateway has it, and what became of the utterances that asked for a translation since the Gateway started.
    fn translate_status_text(&self) -> String {
        let Some(s) = &self.hooks_status else { return "Gateway 离线或版本较旧，状态未知".into() };
        if !s.settings_dir_configured && !s.voice_translate_configured {
            return "Gateway 没有挂载设置目录（gateway.toml 的 settings_dir），这一页的翻译设置读不到；翻译只看 gateway.toml 里的 voice_translate 和 voice_translate_provider".into();
        }
        if !s.voice_translate_configured {
            return "翻译没有开：打开上面的「启用语音翻译」并选好「翻译服务」后生效；工具栏上不显示「译」按钮".into();
        }
        let state = if s.voice_translate_active { "已开启" } else { "已配置，但这一次启动没有接通在线翻译服务" };
        format!(
            "{state} · 已翻译 {} · 跳过 {} · 超时 {} · 失败 {}",
            s.voice_translated_total, s.voice_translate_skipped_total, s.voice_translate_timed_out_total, s.voice_translate_failed_total
        )
    }

    /// Items overridden by environment variables, one `name=value` per line (each variable listed once); if there are none, the value is "没有" (none).
    fn overrides_text(&self) -> String {
        let mut lines: Vec<String> = Vec::new();
        for entry in &self.entries {
            if entry.env.is_empty() || entry.key == "overrides" {
                continue;
            }
            // "Is it overridden" must match each item's own load: an invalid value (e.g. the case changed to huge) does not count as an override.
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

    /// Rereads files and screens, and clears the hint.
    pub fn reload(&mut self) {
        self.notice.clear();
        self.failed = false;
        if self.sample {
            self.connected = sample_screens();
        }
        let mut values = BTreeMap::new();
        let mut overrides = BTreeMap::new();
        // "overrides" depends on the other items' override state, so it is computed last.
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

    /// The screens QML sees changed (or were reported for the first time). Ignored when made-up screens are in use.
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

    /// The current screen priority order text.
    fn preference_text(&self) -> String {
        self.values.get("screens").cloned().unwrap_or_default()
    }

    pub fn values_json(&self) -> Value {
        let mut values = json!(self.values);
        // the theme library's tiles mark the theme in use, which any change of `candidate_theme` moves
        if self.values.contains_key(theme_store_panel::KEY) {
            values[theme_store_panel::KEY] = json!(self.theme_store_value().to_string());
        }
        values
    }

    /// The panel's own colors (JSON, `theme::panel_palette`): the theme and light/dark word this panel is showing, so the panel changes color as soon as the choice is made.
    pub fn panel_theme_json(&self) -> String {
        let word = |key: &str, default: &'static str| self.value(key).unwrap_or(default).to_owned();
        let (id, scheme) = (word("candidate_theme", theme::THEME_SYSTEM), word("candidate_scheme", "auto"));
        theme::with_loader(|l| l.panel_palette(self.themes.get(&id), &scheme))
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
        eprintln!("pinshuo-ui: failed to save setting {key}: {e}");
        Vec::new()
    }

    /// This change cannot be made (not a file write failure): nothing is written, and the status bar explains why.
    fn refuse(&mut self, why: &str) -> Vec<Effect> {
        self.notice = why.to_owned();
        self.failed = true;
        Vec::new()
    }

    /// Switch for one speech engine. Adds or removes this engine in the file's list (with no file, it is all engines shown on the panel), writes back in fixed order, and keeps unknown ids at the end.
    /// Not written while the environment variable is set (the switch shows the variable's value); removing the last engine is refused.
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
                self.show_continuous(); // it follows this list while it has none of its own
                vec![Effect::Applied]
            }
        }
    }

    /// The switch of the Mac's own recognizer (decision 0093): the input method reads the file on every press.
    fn set_apple_voice(&mut self, on: bool) -> Vec<Effect> {
        match self.write_file(APPLE_VOICE_FILE, if on { "apple\n" } else { "off\n" }) {
            Err(e) => self.fail("engines", e),
            Ok(()) => {
                self.notice = "已保存".into();
                self.failed = false;
                self.values.insert(APPLE_VOICE_KEY.into(), (if on { "on" } else { "off" }).to_owned());
                vec![Effect::Applied]
            }
        }
    }

    /// Brings the shown values of the continuous recording switches up to date.
    fn show_continuous(&mut self) {
        let (list, _, own) = self.continuous_preference();
        self.values.insert("continuous_engines_own".into(), (if own { "on" } else { "off" }).to_owned());
        for known in &self.engines {
            let on = list.as_ref().map_or(true, |list| list.contains(known));
            self.values.insert(format!("continuous_engine_{known}"), (if on { "on" } else { "off" }).to_owned());
        }
    }

    /// Gives continuous recording its own engine list (starting from the one it uses now), or removes it so that it follows hold to speak again.
    fn set_continuous_own(&mut self, own: bool) -> Vec<Effect> {
        let (list, from_env, has_own) = self.continuous_preference();
        if from_env {
            return self.refuse(CONTINUOUS_FROM_ENV);
        }
        if own == has_own {
            return Vec::new();
        }
        if own {
            let list = list.unwrap_or_else(|| self.engines.clone());
            return self.save_continuous(&list);
        }
        let Some(base) = &self.base else { return self.fail("continuous_engines_own", "没有配置文件夹") };
        match std::fs::remove_file(base.join(settings::CONTINUOUS_ENGINES_FILE)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => self.fail("continuous_engines_own", e),
            _ => {
                self.notice = "已保存".into();
                self.failed = false;
                self.show_continuous();
                vec![Effect::Applied]
            }
        }
    }

    /// Switch for one engine of continuous recording: same rules as `set_engine`. The first change gives it a list of its own.
    fn set_continuous_engine(&mut self, id: &str, on: bool) -> Vec<Effect> {
        let (list, from_env, _) = self.continuous_preference();
        if from_env {
            return self.refuse(CONTINUOUS_FROM_ENV);
        }
        let mut list = list.unwrap_or_else(|| self.engines.clone());
        list.retain(|x| x.as_str() != id);
        if on {
            list.push(id.to_owned());
        }
        if list.is_empty() {
            return self.refuse("至少留一路识别引擎；要关掉这一路，先打开别的");
        }
        self.save_continuous(&list)
    }

    fn save_continuous(&mut self, list: &[String]) -> Vec<Effect> {
        let text = settings::format_speech_engines(list, &self.engines);
        match self.write_file(settings::CONTINUOUS_ENGINES_FILE, &format!("{text}\n")) {
            Err(e) => self.fail("continuous_engines_own", e),
            Ok(()) => {
                self.notice = "已保存".into();
                self.failed = false;
                self.show_continuous();
                vec![Effect::Applied]
            }
        }
    }

    /// Switch for one pinyin backend: same rules as `set_engine`, writes `pinyin-engines`. Takes effect at the next pinyin composition (the frontend rereads on every keypress).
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

    /// Writes the pinyin backend list to the file, then syncs the current values of the switches and profile cards.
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

    /// Select a built-in profile: writes the profile's whole engine list into `pinyin-engines` (the original list is not kept). Engines in the profile are written even if the Gateway has not registered them:
    /// the Gateway only uses the intersection of the preference and registered backends, and ignores the preference when the intersection is empty or none can connect, so input is never blocked; the card states which are missing.
    /// Not written while the environment variable is set.
    fn set_pinyin_profile(&mut self, id: &str) -> Vec<Effect> {
        let Some(profile) = profiles::find(id) else { return Vec::new() };
        if self.pinyin_preference().1 {
            return self.refuse("拼音后端由环境变量 PINSHUO_PINYIN_ENGINES 决定，这里改不了；去掉环境变量后再改");
        }
        self.save_pinyin_engines(&profile.engine_list())
    }

    /// The two vocabulary page lists (JSON). With no vocabulary directory, or when it cannot be read, both are empty (the reason for a read failure goes to stderr, not the UI: the names are user data, and the error contains no words).
    fn vocabulary_lists(&self) -> (Value, Value) {
        let Some(dir) = &self.vocabulary else { return (json!([]), json!([])) };
        let (hotwords, terms, error) = vocabulary_panel::lists_json(&pinshuo_config::vocabulary::Vocabulary::new(dir));
        if let Some(error) = error {
            eprintln!("pinshuo-ui: failed to read the vocabulary: {error}");
        }
        (hotwords, terms)
    }

    /// One write operation on the vocabulary page: refused if there is no vocabulary directory; otherwise handed to `vocabulary_panel`, then the status bar and both lists are updated according to the result.
    fn vocabulary_edit(&mut self, op: impl FnOnce(&pinshuo_config::vocabulary::Vocabulary) -> vocabulary_panel::Outcome) -> Vec<Effect> {
        let Some(dir) = self.vocabulary.clone() else { return self.refuse(VOCAB_DIR_MISSING) };
        let outcome = op(&pinshuo_config::vocabulary::Vocabulary::new(dir));
        // Reread regardless of success: something elsewhere may have changed it during a delete, or a batch add may have half-written; the panel should show what is in the file now.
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

    /// Vocabulary page: add an entry. Hotwords use `first`; for terms `first` is the correct spelling and `second` the misrecognized spellings. An unknown key does nothing.
    pub fn vocab_add(&mut self, key: &str, first: &str, second: &str) -> Vec<Effect> {
        match key {
            vocabulary_panel::HOTWORDS => self.vocabulary_edit(|v| vocabulary_panel::add_hotword(v, first)),
            vocabulary_panel::TERMS => self.vocabulary_edit(|v| vocabulary_panel::add_term(v, first, second)),
            _ => Vec::new(),
        }
    }

    /// Vocabulary page: delete an entry: hotwords by word; terms by correct spelling; if `sub` is non-empty, only that misrecognized spelling is deleted.
    pub fn vocab_remove(&mut self, key: &str, id: &str, sub: &str) -> Vec<Effect> {
        match key {
            vocabulary_panel::HOTWORDS => self.vocabulary_edit(|v| vocabulary_panel::remove_hotword(v, id)),
            vocabulary_panel::TERMS => self.vocabulary_edit(|v| vocabulary_panel::remove_term(v, id, (!sub.is_empty()).then_some(sub))),
            _ => Vec::new(),
        }
    }

    /// Vocabulary page: batch add: validated as a whole; if any line is wrong, nothing is written.
    pub fn vocab_import(&mut self, key: &str, text: &str) -> Vec<Effect> {
        if key != vocabulary_panel::HOTWORDS && key != vocabulary_panel::TERMS {
            return Vec::new();
        }
        self.vocabulary_edit(|v| vocabulary_panel::import(v, key, text))
    }

    /// The shared-table setting behind one of the gallery page's four settings.
    fn images_setting(key: &str) -> pinshuo_config::settings::Setting {
        use pinshuo_config::settings::{IMAGES, IMAGES_KEYWORDS, IMAGES_MAX, IMAGES_PREFIX};
        match key {
            "images" => IMAGES,
            "images_prefix" => IMAGES_PREFIX,
            "images_keywords" => IMAGES_KEYWORDS,
            _ => IMAGES_MAX,
        }
    }

    /// Point the gallery page at a directory (`None`: none could be found) and reread the values.
    pub fn set_images_dir(&mut self, dir: Option<PathBuf>) {
        self.images = dir;
        self.reload();
    }

    /// The gallery page's value (JSON, `gallery_panel::gallery_json`): the pictures by number, and which one to select. Read afresh each time, so a change by `pinshuo image` shows up on the next reload.
    fn gallery_value(&self) -> Value {
        match &self.images {
            Some(dir) => gallery_panel::gallery_json(&pinshuo_config::gallery::Gallery::open(dir), self.gallery_focus.as_deref(), self.gallery_seq),
            None => gallery_panel::missing_json(self.gallery_seq),
        }
    }

    /// One write on the gallery page: refused if there is no gallery directory; otherwise handed to `gallery_panel`, then the status bar and the list are updated according to the result.
    fn gallery_op(&mut self, op: impl FnOnce(&pinshuo_config::gallery::Gallery) -> gallery_panel::Outcome) -> Vec<Effect> {
        let Some(dir) = self.images.clone() else { return self.refuse("没有图库文件夹：设置环境变量 PINSHUO_IMAGES_DIR 指到一个文件夹") };
        let outcome = op(&pinshuo_config::gallery::Gallery::open(dir));
        if outcome.focus.is_some() {
            self.gallery_focus = outcome.focus.clone();
            self.gallery_seq += 1;
        }
        // Reread regardless of success: the page should show what is in the index now.
        self.values.insert("gallery".into(), self.gallery_value().to_string());
        match outcome.message {
            None => {
                self.notice = "已保存".into();
                self.failed = false;
            }
            Some(message) => {
                self.notice = message;
                self.failed = !(outcome.saved && outcome.calm);
            }
        }
        if outcome.saved {
            vec![Effect::Applied]
        } else {
            Vec::new()
        }
    }

    /// Gallery page: add pictures named by text (paths, `file://` URLs).
    pub fn gallery_add(&mut self, text: &str) -> Vec<Effect> {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        self.gallery_op(|g| gallery_panel::add_paths(g, text, home.as_deref()))
    }

    /// Gallery page: add what the clipboard held (the caller read it): copied files first, otherwise a picture.
    pub fn gallery_add_clipboard(&mut self, png: Option<Vec<u8>>, files: Option<String>) -> Vec<Effect> {
        match (files, png) {
            (Some(files), _) => self.gallery_add(&files),
            (None, Some(bytes)) => self.gallery_op(|g| gallery_panel::add_bytes(g, &bytes, None)),
            (None, None) => self.refuse("剪贴板里没有图片，也没有图片文件"),
        }
    }

    /// Gallery page: change a title, a number or the keywords of one picture.
    pub fn gallery_edit(&mut self, id: &str, field: &str, value: &str) -> Vec<Effect> {
        self.gallery_op(|g| gallery_panel::edit(g, id, field, value))
    }

    /// Gallery page: exchange two pictures' numbers.
    pub fn gallery_swap(&mut self, first: &str, second: &str) -> Vec<Effect> {
        self.gallery_op(|g| gallery_panel::swap(g, first, second))
    }

    /// Gallery page: delete a picture.
    pub fn gallery_remove(&mut self, id: &str) -> Vec<Effect> {
        self.gallery_op(|g| gallery_panel::remove(g, id))
    }

    /// The theme library row's value (JSON, `theme_store_panel::Store::json`), marking the theme in use.
    fn theme_store_value(&self) -> Value {
        let current = self.values.get("candidate_theme").map(String::as_str).unwrap_or(theme::THEME_SYSTEM);
        self.theme_store.json(&self.themes, current)
    }

    /// Theme library: the button was pressed. False while a download is already running (nothing to start).
    pub fn theme_store_begin(&mut self) -> bool {
        self.theme_store.begin()
    }

    /// Theme library: the download finished (on another thread; the bridge brings the result here).
    pub fn theme_store_loaded(&mut self, result: Result<(pinshuo_config::theme_index::Index, String), String>) {
        if let Err(why) = &result {
            self.notice = format!("主题库下载失败：{why}");
            self.failed = true;
        }
        self.theme_store.loaded(result);
    }

    /// Theme library: the search box changed.
    pub fn theme_store_search(&mut self, query: &str) {
        self.theme_store.search(query);
    }

    /// Theme library: install a theme of the downloaded index as `<config>/themes/<id>.json` (the site's file, byte for byte), and with `use_it` make it the candidate card's theme.
    /// The theme row above picks it up at once (`refresh_themes`); the caller republishes the pages when that returns true.
    pub fn theme_store_install(&mut self, id: &str, use_it: bool) -> (Vec<Effect>, bool) {
        let Some(entry) = self.theme_store.index().and_then(|i| i.get(id)).cloned() else { return (self.refuse("主题库里没有这个主题，先点“浏览主题库”"), false) };
        let Some(base) = self.base.clone() else { return (self.refuse("没有配置文件夹"), false) };
        if let Err(why) = pinshuo_config::themes::install(&base, &entry.id, &entry.file_text()) {
            return (self.refuse(&format!("安装失败：{why}")), false);
        }
        let changed = self.refresh_themes();
        let mut effects = vec![Effect::Applied];
        if use_it {
            effects.extend(self.set_value("candidate_theme", &entry.id));
        }
        self.notice = if use_it { format!("已安装并使用「{}」", entry.name) } else { format!("已安装「{}」，在上面的配色主题里选用", entry.name) };
        self.failed = false;
        (effects, changed)
    }

    /// Theme library: delete an installed theme file (built-in themes cannot be deleted). The theme in use falls back to following the system.
    pub fn theme_store_remove(&mut self, id: &str) -> (Vec<Effect>, bool) {
        let Some(base) = self.base.clone() else { return (self.refuse("没有配置文件夹"), false) };
        let name = self.themes.get(id).map(|t| t.name.clone()).unwrap_or_else(|| id.to_string());
        match pinshuo_config::themes::remove(&base, id) {
            Ok(true) => {}
            Ok(false) => return (self.refuse("这个主题没有安装"), false),
            Err(why) => return (self.refuse(&format!("删除失败：{why}")), false),
        }
        let changed = self.refresh_themes();
        self.notice = format!("已删除「{name}」");
        self.failed = false;
        (vec![Effect::Applied], changed)
    }

    /// Read the microphone row's devices with `detect`.
    pub fn set_audio_detect(&mut self, detect: fn() -> audio_devices::Devices) {
        self.audio_detect = Some(detect);
        self.reload();
    }

    /// Point the deployment row at the install script's paths (`None`: no home directory, or snapshot mode without them) and reread the values.
    pub fn set_deployment_paths(&mut self, paths: Option<deployment_panel::Paths>) {
        self.deployment_paths = paths;
        self.reload();
    }

    /// The deployment row's value (JSON, `deployment_panel::State::json`), read afresh: a switch run in the terminal shows on the next reload.
    fn deployment_value(&self) -> Value {
        deployment_panel::read(self.deployment_paths.as_ref()).json(display_path, self.deployment_paths.as_ref(), self.deployment_launched)
    }

    /// The deployment row's button: open a terminal that switches to `target` (`container` or `host`). `desktop` is `XDG_CURRENT_DESKTOP`, `find` looks
    /// a terminal up on `PATH`, `spawn` starts the command line (tests pass stand-ins). Refused when the target is the current mode or there is no installer.
    pub fn deployment_switch(
        &mut self,
        target: &str,
        desktop: &str,
        find: impl Fn(&str) -> Option<PathBuf>,
        spawn: impl FnOnce(&[String]) -> std::io::Result<()>,
    ) -> Vec<Effect> {
        let Some(target) = deployment_panel::Mode::parse(target) else { return self.refuse("部署方式只能是 container 或 host") };
        let state = deployment_panel::read(self.deployment_paths.as_ref());
        let Some(installer) = state.installer.clone() else { return self.refuse("没有找到一键安装脚本 pinshuo-install，这里不能切换") };
        if state.mode == target {
            return self.refuse(&format!("现在已经是{}", target.label()));
        }
        let Some((argv, terminal)) = deployment_panel::terminal_argv(&installer, target, desktop, find) else {
            let command = deployment_panel::command_text(&display_path(&installer), target);
            return self.refuse(&format!("没有找到可用的终端，请自己在终端里运行：{command}"));
        };
        if let Err(why) = spawn(&argv) {
            return self.refuse(&format!("打不开终端 {terminal}：{why}"));
        }
        self.deployment_launched = Some(target);
        let value = self.deployment_value().to_string();
        self.values.insert(deployment_panel::KEY.into(), value);
        self.notice = format!("已在 {terminal} 里开始切换到{}，按那里的提示操作", target.label());
        self.failed = false;
        Vec::new()
    }

    fn write_file(&self, name: &str, text: &str) -> Result<(), String> {
        let base = self.base.as_deref().ok_or("没有配置文件夹")?;
        settings::write_text_atomic(&base.join(name), text).map_err(|e| e.to_string())
    }

    /// The user changed a setting. Unknown keys and values not among the options are not processed (nothing is written).
    pub fn set_value(&mut self, key: &str, value: &str) -> Vec<Effect> {
        let Some(entry) = self.entries.iter().find(|e| e.key == key) else { return Vec::new() };
        let valid = match entry.control {
            Control::Choice | Control::Themes | Control::Profiles => entry.choices.iter().any(|(v, _)| v == value),
            Control::Switch => value == "on" || value == "off",
            // The shared table checks the list when it is written.
            Control::Text | Control::Keys => true,
            // Only shortcut rows with options (hold to talk) can be changed.
            Control::Shortcut => entry.choices.iter().any(|(v, _)| v == value),
            // Any single word: the shared table checks it when it is written.
            Control::Devices => true,
            _ => false,
        };
        if !valid {
            return Vec::new();
        }
        if key == APPLE_VOICE_KEY {
            return self.set_apple_voice(value == "on");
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
        if key == "continuous_engines_own" {
            return self.set_continuous_own(value == "on");
        }
        if let Some(id) = key.strip_prefix("continuous_engine_") {
            return self.set_continuous_engine(id, value == "on");
        }
        let mut effects = Vec::new();
        let mut custom_notice: Option<&'static str> = None;
        let value = if entry.control == Control::Text { value.trim() } else { value };
        let saved = match key {
            key if Model::hook_setting(key).is_some() => {
                if value == "on" {
                    if let Some(reason) = self.tap_unconfigured_reason(key) {
                        return self.refuse(reason);
                    }
                }
                let (setting, _) = Model::hook_setting(key).unwrap();
                let Some(base) = &self.base else { return self.fail(key, "没有配置文件夹") };
                let result = Store::new(base).set(&setting, value).map(|_| ());
                if result.is_ok() {
                    custom_notice = Some(match &self.hooks_status {
                        None => "已保存；连接 Gateway 且挂载 settings_dir 后生效",
                        Some(s) if !s.settings_dir_configured => "已保存；Gateway 未挂载 settings_dir，暂不会生效",
                        Some(_) => "已保存，约 5 秒内生效",
                    });
                }
                result.map_err(|e| e.to_string())
            }
            audio_devices::KEY => {
                let Some(base) = &self.base else { return self.fail(key, "没有配置文件夹") };
                let result = Store::new(base).set(&AUDIO_INPUT_DEVICE, value).map(|_| ());
                if result.is_ok() {
                    custom_notice = Some("已保存，下一次录音生效");
                }
                result.map_err(|e| e.to_string())
            }
            "translate_direction" | "translate_directions" => {
                let Some(base) = &self.base else { return self.fail(key, "没有配置文件夹") };
                let store = Store::new(base);
                let setting = if key == "translate_direction" { VOICE_TRANSLATE } else { VOICE_TRANSLATE_DIRECTIONS };
                match store.set(&setting, value) {
                    Err(pinshuo_config::ConfigError::InvalidValue { .. }) if key == "translate_direction" => {
                        return self.refuse("这个方向不在「翻译方向列表」里，先在列表里加上它");
                    }
                    Err(e) => Err(e.to_string()),
                    Ok(_) => {
                        // Shortening the list can leave the current direction out of it; it then counts as off, which is told here and not left to be found out.
                        let left_out = key == "translate_directions" && store.get(&VOICE_TRANSLATE).is_ok_and(|v| v.value != "off") && store.translate_direction().ok().flatten().is_none();
                        custom_notice = Some(if left_out { "已保存；当前翻译方向不在新的列表里，按关闭处理" } else { "已保存，下一次按键生效" });
                        // The row for the direction shows what the frontend will do, which the list can change.
                        let current = Store::new(base).translate_direction().ok().flatten().map_or_else(|| "off".to_owned(), |d| d.code());
                        self.values.insert("translate_direction".into(), current);
                        Ok(())
                    }
                }
            }
            key if translate_service_setting(key).is_some() => {
                let setting = translate_service_setting(key).unwrap();
                let Some(base) = &self.base else { return self.fail(key, "没有配置文件夹") };
                let store = Store::new(base);
                // Empty means "not set": the file goes, and `gateway.toml` decides again.
                let result = if value.is_empty() {
                    store.unset(&setting).map(|_| ())
                } else if (key == "translate_azure_endpoint" || key == "translate_google_endpoint") && !(value.starts_with("https://") || value.starts_with("http://")) {
                    return self.refuse("服务地址要以 http:// 或 https:// 开头");
                } else {
                    store.set(&setting, value).map(|_| ())
                };
                match result {
                    Err(pinshuo_config::ConfigError::InvalidValue { .. }) => {
                        return self.refuse(match key {
                            "translate_azure_region" => "区域是一个词，不能有空格，例如 westus2",
                            "translate_azure_key" => "密钥只能是一行",
                            "translate_azure_endpoint" | "translate_google_endpoint" => "服务地址只能填写一行",
                            _ => "这一项的值不对",
                        })
                    }
                    other => {
                        if other.is_ok() {
                            custom_notice = Some(match &self.hooks_status {
                                None => "已保存；连接 Gateway 且挂载 settings_dir 后生效",
                                Some(s) if !s.settings_dir_configured => "已保存；Gateway 未挂载 settings_dir，暂不会生效",
                                Some(_) => "已保存，下一句话生效",
                            });
                        }
                        other.map_err(|e| e.to_string())
                    }
                }
            }
            key if otel_setting(key).is_some() => {
                let setting = otel_setting(key).unwrap();
                let Some(base) = &self.base else { return self.fail(key, "没有配置文件夹") };
                let store = Store::new(base);
                let result = if value.is_empty() { store.unset(&setting).map(|_| ()) } else { store.set(&setting, value).map(|_| ()) };
                match result {
                    Err(pinshuo_config::ConfigError::InvalidValue { .. }) => return self.refuse("接收地址要以 http:// 开头，请求头只能是一行"),
                    other => other.map_err(|e| e.to_string()),
                }
            }
            "size" => self.write_file("voice-size", &format!("{value}\n")),
            "position" => self.write_file("voice-position", &format!("{value}\n")),
            "key_mode" => self.write_file("voice-key-mode", &format!("{value}\n")),
            "idle_timeout" => self.write_file("voice-idle-timeout", &format!("{value}\n")),
            "stop_keys" => {
                let Some(base) = &self.base else { return self.fail(key, "没有配置文件夹") };
                match Store::new(base).set(&VOICE_STOP_KEYS, value) {
                    Err(pinshuo_config::ConfigError::InvalidValue { .. }) => return self.refuse("连语音键在内最多 10 个停止键"),
                    other => other.map(|_| ()).map_err(|e| e.to_string()),
                }
            }
            "suffix_option" | "translate_option" => {
                let Some(base) = &self.base else { return self.fail(key, "没有配置文件夹") };
                let setting = if key == "suffix_option" { VOICE_COMMIT_OPTION_SUFFIX } else { VOICE_COMMIT_OPTION_TRANSLATE };
                Store::new(base).set(&setting, value).map(|_| ()).map_err(|e| e.to_string())
            }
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
            "images" | "images_prefix" | "images_keywords" | "images_max" => {
                let Some(base) = &self.base else { return self.fail(key, "没有配置文件夹") };
                Store::new(base).set(&Model::images_setting(key), value).map(|_| ()).map_err(|e| e.to_string())
            }
            "pinyin_fusion_weights" => {
                let Some(base) = &self.base else { return self.fail(key, "没有配置文件夹") };
                let store = Store::new(base);
                let setting = shaping_setting(key).expect("a shaping row");
                // Empty means no weights: the file goes away and every engine weighs the same.
                let result = if value.trim().is_empty() { store.unset(&setting).map(|_| ()) } else { store.set(&setting, value).map(|_| ()) };
                match result {
                    Err(pinshuo_config::ConfigError::InvalidValue { .. }) => {
                        return self.refuse("权重要写成 引擎=数字，数字从 0.1 到 10，每个引擎只写一次，多个用英文逗号隔开，例如：wanxiang=2,doubao=1")
                    }
                    other => other.map_err(|e| e.to_string()),
                }
            }
            key if shaping_setting(key).is_some() => {
                let Some(base) = &self.base else { return self.fail(key, "没有配置文件夹") };
                Store::new(base).set(&shaping_setting(key).expect("checked"), value).map(|_| ()).map_err(|e| e.to_string())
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
            "sound_fork" => {
                effects.push(Effect::PreviewFork);
                self.write_file("voice-sound-fork", &format!("{value}\n"))
            }
            "fork_frame" => self.write_file("voice-fork-frame", &format!("{value}\n")),
            "fork_frame_color" => self.write_file("voice-fork-frame-color", &format!("{value}\n")),
            "fork_prechain" => self.write_file("voice-fork-prechain", &format!("{value}\n")),
            "fork_homophone" => self.write_file("voice-fork-homophone", &format!("{value}\n")),
            "candidate_ui" => self.write_file(settings::CANDIDATE_UI_FILE, &format!("{value}\n")),
            "candidate_theme" => self.write_file(settings::CARD_THEME_FILE, &format!("{value}\n")),
            "candidate_scheme" => self.write_file(settings::CARD_SCHEME_FILE, &format!("{value}\n")),
            "sc_voice_key" | "sc_voice_key_ref" => {
                let result = self.write_file(settings::VOICE_KEY_FILE, &format!("{value}\n"));
                if result.is_ok() {
                    // The frontend rereads this key at most one second after each keypress, so the message must say when it takes effect.
                    custom_notice = Some("已保存，下一次按键就生效");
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
                self.notice = custom_notice.unwrap_or("已保存").into();
                self.failed = false;
                if key == audio_devices::KEY {
                    // The row's value is the device list with the choice in it, not the bare name: read it again.
                    if let Some(entry) = self.entries.iter().find(|e| e.key == key).cloned() {
                        let (value, _) = self.load(&entry);
                        self.values.insert(entry.key, value);
                    }
                } else if !self.overrides.contains_key(key) {
                    // For items overridden by an environment variable, the effective value is still the variable's.
                    self.values.insert(key.to_owned(), value.to_owned());
                    // The same setting is listed twice (hold to talk on the shortcuts page and on lifecycle -> Captured; a tap on the voice and the pinyin lifecycle); keep the other copy in step without waiting for a reload.
                    if let Some(other) = Model::mirror_key(key) {
                        self.values.insert(other.into(), value.to_owned());
                    }
                }
                let mut all = vec![Effect::Applied];
                all.extend(effects);
                all
            }
        }
    }

    /// The screen preference is stored as `text`; while an environment variable overrides it, the effective value is unchanged. Empty text deletes the file (back to system-decided).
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

    /// A screen was clicked on the screen map. Ignored while an environment variable overrides it.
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
// Snapshot mode arguments
// ---------------------------------------------------------------------------------------------------------------------

/// `--settings-snapshot <dir>`, `--settings-snapshot=<dir>`, or the environment variable `PINSHUO_UI_SETTINGS_SNAPSHOT` (the argument takes precedence); an empty string does not count.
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

/// `--sample-screens`, or the environment variable `PINSHUO_UI_SAMPLE_SCREENS` is non-empty.
pub fn sample_screens_from(args: &[String], env: Option<&str>) -> bool {
    args.iter().any(|a| a == "--sample-screens") || env.is_some_and(|v| !v.is_empty())
}

// ---------------------------------------------------------------------------------------------------------------------
// Bridge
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
    hooks_json: QString,
    panel_theme: QString,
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
        // Snapshot mode does not touch the real config: it reads and writes config/ in the snapshot directory, and does not preview sounds.
        let base = match &snapshot {
            Some(dir) => {
                let base = dir.join("config");
                let _ = std::fs::create_dir_all(&base);
                Some(base)
            }
            None => settings::config_dir(),
        };
        // Vocabulary directory: snapshot mode reads and writes vocabulary/ in the snapshot directory; otherwise the same as the Gateway and command line (`PINSHUO_VOCABULARY_DIR`, XDG data directory).
        let vocabulary = match &snapshot {
            Some(dir) => Some(dir.join("vocabulary")),
            None => pinshuo_config::paths::vocabulary_dir(),
        };
        let mut model = Model::with_vocabulary(base, vocabulary, process_env(), sample);
        // Gallery directory: snapshot mode uses images/ in the snapshot directory; otherwise the same as the Gateway and command line (`PINSHUO_IMAGES_DIR`, XDG data directory).
        model.set_images_dir(match &snapshot {
            Some(dir) => Some(dir.join("images")),
            None => pinshuo_config::gallery::images_dir(),
        });
        // The install script's copy and config (decision 0076): snapshot mode looks inside the snapshot directory, so the row shows no switch unless a test puts them there.
        // Decision 0083: snapshot mode reads no real devices, so the pictures do not depend on the machine.
        if snapshot.is_none() {
            model.set_audio_detect(audio_devices::detect);
        }
        model.set_deployment_paths(match &snapshot {
            Some(dir) => deployment_panel::Paths::resolve(Some(&dir.join("home")), None, None),
            None => deployment_panel::Paths::from_env(),
        });
        // The helper process received the Gateway state before the panel was created: use the known backends directly.
        if let Some(engines) = gateway_engines() {
            model.set_engines(engines);
        }
        if let Some(engines) = gateway_pinyin_engines() {
            model.set_pinyin_engines(engines);
        }
        if let Some(hooks) = gateway_hooks_status() {
            model.set_hooks_status(Some(hooks));
        }
        // Snapshot mode has no Gateway: sample pinyin backends and lifecycle hook states may be passed via environment variables.
        if snapshot.is_some() {
            if let Some(list) = std::env::var(SAMPLE_PINYIN_BACKENDS_ENV).ok().map(|v| settings::parse_pinyin_engines(&v)).filter(|l| !l.is_empty()) {
                model.set_pinyin_engines(list);
            }
            if let Some(sample_hooks) = std::env::var(SAMPLE_HOOKS_ENV).ok().as_deref().and_then(parse_sample_hooks) {
                model.set_hooks_status(Some(sample_hooks));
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
            hooks_json: q(model.hooks_status_json()),
            panel_theme: QString::from(model.panel_theme_json().as_str()),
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
        // Catch Gateway state that arrived in the window between "object created" and "HANDLE not yet set": when the helper process has just started, the frontend pushes state right away,
        // that `apply_overview` only records it in a static and has no handle to queue to; if the list then does not change, no notification is sent, and the panel would stay on the fixed list.
        // Set the handle first, then read the static; this pairs with `apply_overview`'s "write the static first, then take the handle", so neither order loses an update.
        if let Some(engines) = gateway_engines() {
            self.as_mut().set_engines(engines);
        }
        if let Some(engines) = gateway_pinyin_engines() {
            self.as_mut().set_pinyin_engines(engines);
        }
        if let Some(hooks) = gateway_hooks_status() {
            self.as_mut().set_hooks_status(Some(hooks));
        }
        // Requests arriving before the panel is up (the helper process just started and the frontend sent OpenSettings right away) stay in PENDING; they are picked up now.
        deliver_pending();
    }

    /// Passes the model's state to QML.
    fn publish(mut self: Pin<&mut Self>) {
        let q = |v: Value| QString::from(v.to_string().as_str());
        let (values, overrides, screens, order, hooks, panel_theme, notice, failed) = {
            let m = &self.rust().model;
            (q(m.values_json()), q(m.overrides_json()), q(m.screens_json()), q(m.screen_order_json()), q(m.hooks_status_json()), QString::from(m.panel_theme_json().as_str()), QString::from(m.notice()), m.failed())
        };
        self.as_mut().set_values_json(values);
        self.as_mut().set_overrides_json(overrides);
        self.as_mut().set_screens_json(screens);
        self.as_mut().set_screen_order_json(order);
        self.as_mut().set_hooks_json(hooks);
        self.as_mut().set_panel_theme(panel_theme);
        self.as_mut().set_notice(notice);
        self.as_mut().set_failed(failed);
    }

    /// Runs the side effects `Model` returned, then passes the state to QML.
    fn apply(mut self: Pin<&mut Self>, effects: Vec<Effect>) {
        for effect in effects {
            match effect {
                Effect::Applied => {
                    let n = *self.applied_count() + 1;
                    self.as_mut().set_applied_count(n);
                }
                Effect::Toolbar(on) => toolbar::set_enabled(on),
                Effect::PreviewFork => {
                    let m = &self.rust().model;
                    if let Some(preview) = &self.rust().preview {
                        preview.tick(m.value("sound_fork").unwrap_or(sound::DEFAULT_FORK_STYLE), m.value("sound_volume").unwrap_or(sound::DEFAULT_VOLUME));
                    }
                }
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

    /// The Gateway's speech backends changed: rebuild the speech engine switches (only if the list really changed), and pass the pages and values to QML.
    fn set_engines(mut self: Pin<&mut Self>, engines: Vec<String>) {
        let changed = self.as_mut().rust_mut().model.set_engines(engines);
        if changed {
            let pages = QString::from(self.rust().model.pages_json().to_string().as_str());
            self.as_mut().set_pages_json(pages);
            self.publish();
        }
    }

    /// The Gateway's pinyin backends changed: rebuild the pinyin engine switches; same rules as `set_engines`.
    fn set_pinyin_engines(mut self: Pin<&mut Self>, engines: Vec<String>) {
        let changed = self.as_mut().rust_mut().model.set_pinyin_engines(engines);
        if changed {
            let pages = QString::from(self.rust().model.pages_json().to_string().as_str());
            self.as_mut().set_pages_json(pages);
            self.publish();
        }
    }

    fn set_hooks_status(mut self: Pin<&mut Self>, status: Option<pinshuo_proto::client::LifecycleHooksStatus>) {
        let changed = self.as_mut().rust_mut().model.set_hooks_status(status);
        if changed {
            self.publish();
        }
    }

    pub fn reload(mut self: Pin<&mut Self>, screens: &QString) {
        let rows = screens_from_json(&screens.to_string());
        let themes_changed = {
            let mut rust = self.as_mut().rust_mut();
            rust.model.set_connected_screens(rows);
            // A theme file added, changed or removed since the last opening changes the theme row, so the pages go out again (decision 0073).
            let changed = rust.model.refresh_themes();
            if !changed {
                rust.model.reload();
            }
            changed
        };
        if themes_changed {
            let pages = QString::from(self.rust().model.pages_json().to_string().as_str());
            self.as_mut().set_pages_json(pages);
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

    pub fn gallery_add(mut self: Pin<&mut Self>, text: &QString) {
        let effects = self.as_mut().rust_mut().model.gallery_add(&text.to_string());
        self.apply(effects);
    }

    pub fn gallery_paste_image(mut self: Pin<&mut Self>) {
        // Read here, on the Qt main thread: the clipboard is not the model's business.
        let files = crate::overlay::clipboard_files();
        let png = if files.is_none() { crate::overlay::clipboard_png() } else { None };
        let effects = self.as_mut().rust_mut().model.gallery_add_clipboard(png, files);
        self.apply(effects);
    }

    pub fn gallery_edit(mut self: Pin<&mut Self>, id: &QString, field: &QString, value: &QString) {
        let effects = self.as_mut().rust_mut().model.gallery_edit(&id.to_string(), &field.to_string(), &value.to_string());
        self.apply(effects);
    }

    pub fn gallery_swap(mut self: Pin<&mut Self>, first: &QString, second: &QString) {
        let effects = self.as_mut().rust_mut().model.gallery_swap(&first.to_string(), &second.to_string());
        self.apply(effects);
    }

    pub fn gallery_remove(mut self: Pin<&mut Self>, id: &QString) {
        let effects = self.as_mut().rust_mut().model.gallery_remove(&id.to_string());
        self.apply(effects);
    }

    pub fn theme_store_load(mut self: Pin<&mut Self>) {
        if !self.as_mut().rust_mut().model.theme_store_begin() {
            return;
        }
        self.as_mut().publish();
        let url = pinshuo_config::theme_index::index_url();
        std::thread::spawn(move || {
            let result = pinshuo_config::theme_fetch::fetch_index(&url).map(|index| (index, url));
            if let Some(handle) = HANDLE.get() {
                let _ = handle.lock().unwrap().queue(move |mut obj| {
                    obj.as_mut().rust_mut().model.theme_store_loaded(result);
                    obj.publish();
                });
            }
        });
    }

    pub fn theme_store_search(mut self: Pin<&mut Self>, query: &QString) {
        self.as_mut().rust_mut().model.theme_store_search(&query.to_string());
        self.publish();
    }

    pub fn theme_store_install(mut self: Pin<&mut Self>, id: &QString, use_it: bool) {
        let (effects, themes_changed) = self.as_mut().rust_mut().model.theme_store_install(&id.to_string(), use_it);
        self.as_mut().themes_changed(themes_changed);
        self.apply(effects);
    }

    pub fn theme_store_remove(mut self: Pin<&mut Self>, id: &QString) {
        let (effects, themes_changed) = self.as_mut().rust_mut().model.theme_store_remove(&id.to_string());
        self.as_mut().themes_changed(themes_changed);
        self.apply(effects);
    }

    pub fn deployment_switch(mut self: Pin<&mut Self>, target: &QString) {
        let snapshot = self.rust().snapshot.is_some();
        let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
        let effects = self.as_mut().rust_mut().model.deployment_switch(&target.to_string(), &desktop, deployment_panel::find_on_path, |argv| {
            if snapshot {
                return Err(std::io::Error::other("快照模式不打开终端"));
            }
            // The terminal outlives the panel: nothing waits for it, and its output goes to its own window.
            std::process::Command::new(&argv[0])
                .args(&argv[1..])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .map(|_| ())
        });
        self.apply(effects);
    }

    /// A theme file came or went: the theme row's tiles are part of the pages, so they go out again.
    fn themes_changed(mut self: Pin<&mut Self>, changed: bool) {
        if changed {
            let pages = QString::from(self.rust().model.pages_json().to_string().as_str());
            self.as_mut().set_pages_json(pages);
        }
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

/// The most recent speech-capable backends received from the Gateway (in the Gateway's configured order). None if none has been received; the panel then uses the fixed list.
/// Updated only when the Gateway is online and reports at least one speech backend: a temporary Gateway disconnect does not make the switches disappear.
static GATEWAY_ENGINES: Mutex<Option<Vec<String>>> = Mutex::new(None);

fn gateway_engines() -> Option<Vec<String>> {
    GATEWAY_ENGINES.lock().unwrap().clone()
}

/// Likewise, for pinyin-capable backends.
static GATEWAY_PINYIN_ENGINES: Mutex<Option<Vec<String>>> = Mutex::new(None);

fn gateway_pinyin_engines() -> Option<Vec<String>> {
    GATEWAY_PINYIN_ENGINES.lock().unwrap().clone()
}

/// Takes the speech-capable backend ids from `ServiceOverview`, in the Gateway's order, de-duplicated. If the Gateway is offline, has no backend list (an old Gateway),
/// or has no speech backends, returns None, meaning "this state says nothing; keep as is".
pub fn speech_backends(overview: &pinshuo_proto::ui::ServiceOverview) -> Option<Vec<String>> {
    backends_with(overview, pinshuo_proto::client::Capability::Speech)
}

/// Likewise, for pinyin-capable backends.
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
        // Matches the format the `speech-engines` file accepts: only ids of letters, digits, `_` and `-` may be written.
        let valid = !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        if valid && !ids.iter().any(|x| x == id) {
            ids.push(id.to_owned());
        }
    }
    (!ids.is_empty()).then_some(ids)
}

/// Latest Gateway-side lifecycle hook status (`None` when Gateway is offline or older).
static GATEWAY_HOOKS: Mutex<Option<pinshuo_proto::client::LifecycleHooksStatus>> = Mutex::new(None);

fn gateway_hooks_status() -> Option<pinshuo_proto::client::LifecycleHooksStatus> {
    GATEWAY_HOOKS.lock().unwrap().clone()
}

/// Optional sample hook status for `--settings-snapshot` (JSON object with the camelCase flags from `hooks_status_json`).
const SAMPLE_HOOKS_ENV: &str = "PINSHUO_UI_SAMPLE_HOOKS";

fn parse_sample_hooks(text: &str) -> Option<pinshuo_proto::client::LifecycleHooksStatus> {
    let v: Value = serde_json::from_str(text).ok()?;
    let b = |k: &str| v.get(k).and_then(Value::as_bool).unwrap_or(false);
    Some(pinshuo_proto::client::LifecycleHooksStatus {
        settings_dir_configured: b("settingsDirConfigured"),
        export_configured: b("exportConfigured"),
        audio_retention_configured: b("audioRetentionConfigured"),
        eval_corpus_configured: b("evalCorpusConfigured"),
        voice_postprocess_enabled: b("voicePostprocessEnabled"),
        voice_postprocess_spacing: b("voicePostprocessSpacing"),
        voice_postprocess_numbers: b("voicePostprocessNumbers"),
        voice_postprocess_fillers: b("voicePostprocessFillers"),
        decision_log_enabled: b("decisionLogEnabled"),
        audio_retention_enabled: b("audioRetentionEnabled"),
        eval_corpus_enabled: b("evalCorpusEnabled"),
        outcome_stats_enabled: b("outcomeStatsEnabled"),
        voice_settled_total: v.get("voiceSettledTotal").and_then(Value::as_u64).unwrap_or(0),
        voice_undone_total: v.get("voiceUndoneTotal").and_then(Value::as_u64).unwrap_or(0),
        voice_translate_configured: b("voiceTranslateConfigured"),
        voice_translate_active: b("voiceTranslateActive"),
        voice_translated_total: v.get("voiceTranslatedTotal").and_then(Value::as_u64).unwrap_or(0),
        voice_translate_skipped_total: v.get("voiceTranslateSkippedTotal").and_then(Value::as_u64).unwrap_or(0),
        voice_translate_timed_out_total: v.get("voiceTranslateTimedOutTotal").and_then(Value::as_u64).unwrap_or(0),
        voice_translate_failed_total: v.get("voiceTranslateFailedTotal").and_then(Value::as_u64).unwrap_or(0),
        pinyin_settled_total: v.get("pinyinSettledTotal").and_then(Value::as_u64).unwrap_or(0),
        pinyin_undone_total: v.get("pinyinUndoneTotal").and_then(Value::as_u64).unwrap_or(0),
        ..Default::default()
    })
}

/// Made-up pinyin backend list for snapshot mode (comma-separated), same format as `PINSHUO_PINYIN_ENGINES`. Read only with `--settings-snapshot`.
const SAMPLE_PINYIN_BACKENDS_ENV: &str = "PINSHUO_UI_SAMPLE_PINYIN_BACKENDS";

/// Gateway state sent by the frontend: if the speech backends changed, tell the settings panel to rebuild the speech engine switches. Can be called from any thread.
pub fn apply_overview(overview: &pinshuo_proto::ui::ServiceOverview) {
    let next_hooks = if overview.gateway == pinshuo_proto::ui::GatewayLink::Connected as i32 {
        overview.lifecycle_hooks.clone()
    } else {
        None
    };
    let hooks_changed = {
        let mut known = GATEWAY_HOOKS.lock().unwrap();
        let changed = *known != next_hooks;
        if changed {
            *known = next_hooks.clone();
        }
        changed
    };
    if let (true, Some(handle)) = (hooks_changed, HANDLE.get()) {
        let _ = handle.lock().unwrap().queue(move |obj| obj.set_hooks_status(next_hooks));
    }
    if let Some(engines) = speech_backends(overview) {
        let changed = {
            let mut known = GATEWAY_ENGINES.lock().unwrap();
            let changed = known.as_ref() != Some(&engines);
            if changed {
                *known = Some(engines.clone());
            }
            changed
        };
        // Panel not up yet: take from GATEWAY_ENGINES when it is created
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

/// Opens the settings panel; `page` is a page id; empty means the last page or the first. If the panel is already open, bring it to the front.
pub fn request_open(page: String) {
    *PENDING.lock().unwrap() = Some(page);
    deliver_pending();
}

/// Open request not yet handed over (the last valid one). Whichever of `start` and `request_open` sees it first hands it over; `take` guarantees it is handed over only once.
static PENDING: Mutex<Option<String>> = Mutex::new(None);

fn deliver_pending() {
    let Some(handle) = HANDLE.get() else { return };
    let Some(page) = PENDING.lock().unwrap().take() else { return };
    let _ = handle.lock().unwrap().queue(move |mut obj| {
        obj.as_mut().set_page(QString::from(page.as_str()));
        let n = *obj.open_count() + 1;
        obj.as_mut().set_open_count(n); // add one per request: QML watches it, so the panel can be brought to the front again even when already open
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
        assert_eq!(pages.iter().map(|p| p.id).collect::<Vec<_>>(), ["lifecycle", "pinyin", "images", "maintenance", "toolbar", "shortcuts", "general"], "matches the page ids of OpenSettings in protocol/ui");
        assert_eq!(resolve_page_alias("voice"), ("lifecycle", "overview"));
        assert_eq!(resolve_page_alias("vocabulary"), ("lifecycle", "vocab"));
        assert_eq!(resolve_page_alias("lifecycle"), ("lifecycle", "overview"));
        assert_eq!(resolve_page_alias("pinyin"), ("pinyin", ""));
        let entries = all_entries(&fallback_engines());
        let mut keys: Vec<&str> = entries.iter().map(|e| e.key.as_str()).collect();
        keys.sort_unstable();
        let n = keys.len();
        keys.dedup();
        assert_eq!(keys.len(), n, "keys must not repeat");
        for e in &entries {
            assert!(!e.label.is_empty() && !e.desc.is_empty() && !e.keywords.is_empty(), "{}", e.key);
            match e.control {
                Control::Choice => assert!(e.choices.len() >= 2, "{}: a segmented choice needs at least two items", e.key),
                Control::Themes => assert_eq!(e.choices.len(), 6, "{}: follow-system plus the five built-in themes", e.key),
                Control::Profiles => assert_eq!(e.choices.len(), profiles::PROFILES.len(), "{}: one item per built-in profile", e.key),
                // Only the "hold to talk" shortcut row has options (for changing the key); it is listed on two pages under two keys.
                Control::Shortcut if e.key == "sc_voice_key" || e.key == "sc_voice_key_ref" => assert_eq!(e.choices.len(), VOICE_KEY_CHOICES.len(), "{}", e.key),
                Control::Keys => assert_eq!(e.choices.len(), STOP_KEY_CHOICES.len(), "{}", e.key),
                _ => assert!(e.choices.is_empty(), "{}", e.key),
            }
            assert!(matches!(e.preview, "" | "voice-size" | "voice-position"));
        }
        // Size and position have three levels each, nine timbres, three volume levels.
        let find = |k: &str| entries.iter().find(|e| e.key == k).unwrap();
        assert_eq!(find("size").choices.len(), 3);
        assert_eq!(find("position").choices.len(), 3);
        assert_eq!(find("sound_style").choices.len(), 9);
        assert_eq!(find("sound_volume").choices.iter().map(|c| c.0.as_str()).collect::<Vec<_>>(), ["low", "medium", "high"]);
        assert_eq!(find("size").preview, "voice-size");
        assert_eq!(find("position").preview, "voice-position");
    }

    // ---- Vocabulary page ----

    fn vocab_model(dir: &Path, pairs: &[(&str, &str)]) -> Model {
        Model::with_vocabulary(Some(dir.join("config")), Some(dir.join("vocabulary")), env(pairs), true)
    }

    fn items(m: &Model, key: &str) -> Vec<Value> {
        serde_json::from_str(m.value(key).unwrap()).unwrap()
    }

    fn texts(m: &Model, key: &str) -> Vec<String> {
        items(m, key).iter().map(|i| i["text"].as_str().unwrap().to_owned()).collect()
    }

    fn tiny_png(color: u8) -> Vec<u8> {
        let mut out = Vec::new();
        let mut enc = png::Encoder::new(&mut out, 4, 4);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut w = enc.write_header().unwrap();
        w.write_image_data(&[color; 4 * 4 * 4]).unwrap();
        drop(w);
        out
    }

    fn gallery_model(dir: &Path) -> Model {
        let mut m = model_in(dir, &[]);
        m.set_images_dir(Some(dir.join("images")));
        m
    }

    fn gallery_of(m: &Model) -> Value {
        serde_json::from_str(m.value("gallery").unwrap()).unwrap()
    }

    #[test]
    fn the_images_page_is_a_first_level_page_after_pinyin_with_the_settings_and_the_gallery() {
        let pages = pages();
        let ids: Vec<&str> = pages.iter().map(|p| p.id).collect();
        assert_eq!(ids.iter().position(|id| *id == "images"), ids.iter().position(|id| *id == "pinyin").map(|i| i + 1));
        let page = pages.iter().find(|p| p.id == "images").unwrap();
        assert_eq!(page.title, "图库");
        let keys: Vec<(&str, Control)> = page.groups.iter().flat_map(|g| g.entries.iter()).map(|e| (e.key.as_str(), e.control)).collect();
        assert_eq!(
            keys,
            [("images", Control::Switch), ("images_prefix", Control::Choice), ("images_keywords", Control::Switch), ("images_max", Control::Choice), ("gallery", Control::Gallery)]
        );
        // Searchable by what a person would type.
        for word in ["图库", "关键词", "号码", "gallery"] {
            assert!(all_entries(&fallback_engines()).iter().any(|e| e.key == "gallery" && format!("{} {} {}", e.label, e.desc, e.keywords).contains(word)), "{word}");
        }
    }

    #[test]
    fn the_images_settings_are_written_through_the_shared_store() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[]);
        assert_eq!((m.value("images"), m.value("images_prefix"), m.value("images_keywords"), m.value("images_max")), (Some("off"), Some("#"), Some("on"), Some("2")));
        assert_eq!(m.set_value("images", "on"), vec![Effect::Applied]);
        m.set_value("images_prefix", "@");
        m.set_value("images_max", "4");
        m.set_value("images_keywords", "off");
        assert_eq!(file(dir.path(), "images").as_deref(), Some("on\n"));
        assert_eq!(file(dir.path(), "images-prefix").as_deref(), Some("@\n"));
        assert_eq!(file(dir.path(), "images-max").as_deref(), Some("4\n"));
        // What the panel wrote is what the shared reader (command line, Gateway) reads back.
        let store = Store::new(dir.path());
        assert_eq!(store.get(&pinshuo_config::settings::IMAGES).unwrap().value, "on");
        assert_eq!(store.get(&pinshuo_config::settings::IMAGES_KEYWORDS).unwrap().value, "off");
        let again = model_in(dir.path(), &[]);
        assert_eq!((again.value("images"), again.value("images_prefix"), again.value("images_max")), (Some("on"), Some("@"), Some("4")));
        // A value that is not one of the options writes nothing.
        assert!(m.set_value("images_prefix", "!").is_empty());
        assert!(m.set_value("images_max", "9").is_empty());
        assert_eq!(file(dir.path(), "images-prefix").as_deref(), Some("@\n"));
    }

    #[test]
    fn the_candidate_shaping_group_follows_the_engines_in_the_order_the_gateway_runs_the_steps() {
        // F10, decision 0072: the strategy first, then the switches in the order of the pipeline (S1 fusion, S2 lexicon and its injection, S3 context, S4 correction).
        let pages = pages();
        let page = pages.iter().find(|p| p.id == "pinyin").unwrap();
        let titles: Vec<&str> = page.groups.iter().map(|g| g.title.as_str()).collect();
        assert_eq!(titles, ["方案", "拼音引擎", "候选整理", "候选窗", "上屏 · Committed", "决策导出", "结局统计"], "after the engine profile and switches, before the candidate window");
        let group = page.groups.iter().find(|g| g.title == "候选整理").unwrap();
        assert_eq!((group.stage, group.node), ("composing", ""), "it is a setting of the editing stage");
        let keys: Vec<&str> = group.entries.iter().map(|e| e.key.as_str()).collect();
        assert_eq!(keys, SHAPING_KEYS);
        let controls: Vec<Control> = group.entries.iter().map(|e| e.control).collect();
        assert_eq!(controls, [Control::Choice, Control::Text, Control::Switch, Control::Choice, Control::Switch, Control::Switch]);
        // The page says the settings have no effect with one backend, that the order is fixed, and that the first place rule cannot be switched off.
        for word in ["只配了一个拼音后端", "顺序不能改", "关不掉", "下一段拼音组合"] {
            assert!(group.note.contains(word), "the group note says {word:?}: {}", group.note);
        }
        // The fusion row quotes the offline scores of `docs/research/fusion-strategies.md` and says they are not online data; the weights row says it acts only with the weighted strategy and how the first place is chosen.
        let fusion = group.entries.iter().find(|e| e.key == "pinyin_fusion").unwrap();
        for word in ["离线实验", "不是线上实测", "1.5 到 4.8", "1.6 到 5.3", "0.04 到 11.6", "按权重"] {
            assert!(fusion.desc.contains(word), "the fusion row says {word:?}: {}", fusion.desc);
        }
        let weights = group.entries.iter().find(|e| e.key == "pinyin_fusion_weights").unwrap();
        for word in ["按权重", "0.1 到 10", "没写的引擎算 1", "得分最高"] {
            assert!(weights.desc.contains(word), "the weights row says {word:?}: {}", weights.desc);
        }
        // The lexicon row says it cannot open a lexicon the Gateway did not open, and that switching it off stops learning at once.
        let lexicon = group.entries.iter().find(|e| e.key == "pinyin_lexicon").unwrap();
        assert!(lexicon.desc.contains("lexicon = false") && lexicon.desc.contains("立刻停学"), "{}", lexicon.desc);
        // Every row names no environment variable (the Gateway reads files and gateway.toml only), and is found by what a person would type.
        assert!(group.entries.iter().all(|e| e.env.is_empty()));
        let all = all_entries(&fallback_engines());
        for (word, key) in [("融合", "pinyin_fusion"), ("词库", "pinyin_lexicon"), ("补词", "pinyin_lexicon_inject"), ("上下文", "pinyin_context_rerank"), ("纠正", "pinyin_lexicon_correct"), ("候选整理", "pinyin_fusion")] {
            assert!(all.iter().any(|e| e.key == key && format!("{} {} {}", e.label, e.desc, e.keywords).contains(word)), "{word} finds {key}");
        }
    }

    #[test]
    fn the_candidate_shaping_settings_are_written_through_the_shared_store_and_refuse_other_values() {
        use pinshuo_config::settings::{PINYIN_CONTEXT_RERANK, PINYIN_FUSION, PINYIN_FUSION_WEIGHTS, PINYIN_LEXICON, PINYIN_LEXICON_CORRECT, PINYIN_LEXICON_INJECT};
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[]);
        // No file: the defaults of the shared table, and nothing is written by reading.
        assert_eq!(SHAPING_KEYS.map(|k| m.value(k).unwrap()), ["coverage-majority", "", "on", "full", "on", "on"]);
        assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());
        for (key, value, name) in [
            ("pinyin_fusion", "majority", "pinyin-fusion"),
            ("pinyin_fusion_weights", "wanxiang=2,doubao=0.5", "pinyin-fusion-weights"),
            ("pinyin_lexicon", "off", "pinyin-lexicon"),
            ("pinyin_lexicon_inject", "prefix", "pinyin-lexicon-inject"),
            ("pinyin_context_rerank", "off", "pinyin-context-rerank"),
            ("pinyin_lexicon_correct", "off", "pinyin-lexicon-correct"),
        ] {
            assert_eq!(m.set_value(key, value), vec![Effect::Applied], "{key}");
            assert_eq!(file(dir.path(), name), Some(format!("{value}\n")), "the file the command line and the Gateway read: {name}");
            assert_eq!(m.value(key), Some(value));
        }
        // What the panel wrote is what the shared reader reads back, and a fresh panel shows it.
        let store = Store::new(dir.path());
        assert_eq!(
            [&PINYIN_FUSION, &PINYIN_FUSION_WEIGHTS, &PINYIN_LEXICON, &PINYIN_LEXICON_INJECT, &PINYIN_CONTEXT_RERANK, &PINYIN_LEXICON_CORRECT].map(|s| store.get(s).unwrap().value),
            ["majority", "wanxiang=2,doubao=0.5", "off", "prefix", "off", "off"]
        );
        let again = model_in(dir.path(), &[]);
        assert_eq!(SHAPING_KEYS.map(|k| again.value(k).unwrap()), ["majority", "wanxiang=2,doubao=0.5", "off", "prefix", "off", "off"]);
        // A value that is not one of the options writes nothing, for a choice and for a switch.
        assert!(m.set_value("pinyin_fusion", "no-such-strategy").is_empty());
        // The weights are canonicalised on write, a bad list is refused with a reason and keeps the file, and an empty one removes it.
        assert_eq!(m.set_value("pinyin_fusion_weights", " wanxiang=2.0 , doubao=1 "), vec![Effect::Applied]);
        assert_eq!(file(dir.path(), "pinyin-fusion-weights").as_deref(), Some("wanxiang=2,doubao=1\n"));
        for bad in ["wanxiang", "wanxiang=0", "wanxiang=11", "wanxiang=1,wanxiang=2", "wanxiang=a"] {
            assert!(m.set_value("pinyin_fusion_weights", bad).is_empty(), "{bad}");
            assert!(m.notice().contains("引擎=数字"), "{}", m.notice());
        }
        assert_eq!(file(dir.path(), "pinyin-fusion-weights").as_deref(), Some("wanxiang=2,doubao=1\n"));
        assert_eq!(m.set_value("pinyin_fusion_weights", "  "), vec![Effect::Applied]);
        assert_eq!(file(dir.path(), "pinyin-fusion-weights"), None);
        assert_eq!(m.set_value("pinyin_fusion", "weighted"), vec![Effect::Applied]);
        assert_eq!(file(dir.path(), "pinyin-fusion").as_deref(), Some("weighted\n"));
        assert_eq!(m.set_value("pinyin_fusion", "majority"), vec![Effect::Applied]);
        assert!(m.set_value("pinyin_lexicon_inject", "all").is_empty());
        assert!(m.set_value("pinyin_lexicon", "maybe").is_empty());
        assert_eq!((file(dir.path(), "pinyin-fusion").as_deref(), file(dir.path(), "pinyin-lexicon").as_deref()), (Some("majority\n"), Some("off\n")));
        // Without a config directory the change is refused with a reason, not lost silently.
        let mut none = Model::new(None, env(&[]), true);
        assert!(none.set_value("pinyin_fusion", "rrf").is_empty());
        assert!(none.failed() && none.notice().contains("没有配置文件夹"), "{}", none.notice());
    }

    #[test]
    fn the_candidate_shaping_rows_do_not_touch_the_engine_preference() {
        // The engine profile and the engine switches write `pinyin-engines`; the shaping rows write their own files and never that one (and an engine switch never writes theirs).
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[]);
        m.set_value("pinyin_fusion", "anchor");
        assert_eq!(file(dir.path(), "pinyin-engines"), None);
        m.set_pinyin_engine("wanxiang", false);
        assert_eq!(file(dir.path(), "pinyin-fusion").as_deref(), Some("anchor\n"));
    }

    #[test]
    fn adding_editing_and_removing_pictures_goes_through_the_gallery_files() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = gallery_model(dir.path());
        assert_eq!(gallery_of(&m)["pictures"], json!([]));
        let a = dir.path().join("a.png");
        let b = dir.path().join("b.png");
        std::fs::write(&a, tiny_png(10)).unwrap();
        std::fs::write(&b, tiny_png(20)).unwrap();

        assert_eq!(m.gallery_add(&format!("{}\n{}", a.display(), b.display())), vec![Effect::Applied]);
        assert!(!m.failed(), "{}", m.notice());
        assert_eq!(m.notice(), "已添加 2 张");
        let g = gallery_of(&m);
        let pictures = g["pictures"].as_array().unwrap();
        assert_eq!(pictures.iter().map(|p| p["number"].as_u64().unwrap()).collect::<Vec<_>>(), [1, 2]);
        assert_eq!(g["focus"], pictures[1]["id"], "the last one added is the one to select");
        assert_eq!(g["seq"], 1);
        let (first, second) = (pictures[0]["id"].as_str().unwrap().to_owned(), pictures[1]["id"].as_str().unwrap().to_owned());

        // The same picture again: nothing written, the existing one is named and selected again (seq goes up so QML notices).
        assert!(m.gallery_add(&a.display().to_string()).is_empty());
        assert!(m.failed());
        assert!(m.notice().contains("#1"));
        let g = gallery_of(&m);
        assert_eq!((g["focus"].as_str(), g["seq"].as_u64()), (Some(first.as_str()), Some(2)));

        // Edits.
        assert_eq!(m.gallery_edit(&first, "title", "猫"), vec![Effect::Applied]);
        assert_eq!(m.gallery_edit(&first, "keywords", r#"["变化","女=nv"]"#), vec![Effect::Applied]);
        let g = gallery_of(&m);
        let keywords = &g["pictures"][0]["keywords"];
        assert_eq!((g["pictures"][0]["title"].as_str(), keywords[0]["pinyin"].as_str(), keywords[1]["manual"].as_bool()), (Some("猫"), Some("bianhua"), Some(true)));
        // A number another picture has is refused, nothing changes; a swap exchanges them.
        assert!(m.gallery_edit(&first, "number", "2").is_empty());
        assert!(m.failed() && m.notice().contains("#2"));
        assert_eq!(gallery_of(&m)["pictures"][0]["number"], 1);
        assert_eq!(m.gallery_swap(&first, &second), vec![Effect::Applied]);
        assert_eq!(gallery_of(&m)["pictures"][0]["id"], second.as_str());
        // The files are the ones the command line reads.
        assert_eq!(pinshuo_config::gallery::Gallery::open(dir.path().join("images")).by_number(2).unwrap().id, first);

        assert_eq!(m.gallery_remove(&first), vec![Effect::Applied]);
        assert_eq!(gallery_of(&m)["pictures"].as_array().unwrap().len(), 1);
        assert_eq!(m.notice(), "已删除 #2");
        assert!(!m.failed());
    }

    #[test]
    fn the_clipboard_adds_copied_files_first_then_a_picture_and_says_when_it_holds_neither() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = gallery_model(dir.path());
        assert!(m.gallery_add_clipboard(None, None).is_empty());
        assert!(m.failed() && m.notice().contains("剪贴板"));
        assert_eq!(m.gallery_add_clipboard(Some(tiny_png(5)), None), vec![Effect::Applied]);
        let file = dir.path().join("x.png");
        std::fs::write(&file, tiny_png(6)).unwrap();
        // Both present (a file manager puts the file and its icon): the file wins.
        assert_eq!(m.gallery_add_clipboard(Some(tiny_png(7)), Some(file.display().to_string())), vec![Effect::Applied]);
        assert_eq!(gallery_of(&m)["pictures"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn without_a_gallery_directory_the_page_says_so_and_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[]);
        let g = gallery_of(&m);
        assert_eq!(g["unreadable"], true);
        assert!(g["error"].as_str().unwrap().contains("PINSHUO_IMAGES_DIR"));
        assert!(m.gallery_add("/tmp/whatever.png").is_empty());
        assert!(m.failed() && m.notice().contains("PINSHUO_IMAGES_DIR"));
        assert!(m.gallery_remove("0123456789abcdef").is_empty());
    }

    #[test]
    fn the_vocabulary_section_is_the_vocab_node_before_selecting() {
        let pages = pages();
        let page = pages.iter().find(|p| p.id == "lifecycle").unwrap();
        let groups: Vec<(&str, &str, Vec<(&str, Control)>)> = page
            .groups
            .iter()
            .filter(|g| g.node == "vocab")
            .map(|g| (g.stage, g.title.as_str(), g.entries.iter().map(|e| (e.key.as_str(), e.control)).collect()))
            .collect();
        // Exact replacement happens on each lane's final text and the fuzzy one when the lanes are merged (`speech_multi.rs`), both before Selecting, so the node sits at Merging, not in the chain.
        assert_eq!(
            groups,
            [
                ("merging", "语音热词", vec![("hotwords", Control::List)]),
                ("merging", "语音术语", vec![("terms", Control::List)]),
                ("merging", "词表文件", vec![("vocab_dir", Control::Info)]),
            ]
        );
        let json = pages_json();
        let hot = &json[0]["groups"][5]["entries"][0];
        assert_eq!((hot["control"].as_str(), hot["extra"]["kind"].as_str()), (Some("list"), Some("hotwords")));
        for key in ["placeholder", "bulkHint", "bulkExample", "empty"] {
            assert!(!hot["extra"][key].as_str().unwrap_or("").is_empty(), "hotword: {key}");
        }
        let terms = &json[0]["groups"][6]["entries"][0];
        for key in ["placeholder", "placeholderSecond", "bulkHint", "bulkExample", "empty"] {
            assert!(!terms["extra"][key].as_str().unwrap_or("").is_empty(), "term: {key}");
        }
        // Searchable: hotwords, terms and the vocabulary folder each have search terms.
        for word in ["热词", "术语", "词表"] {
            assert!(all_entries(&fallback_engines()).iter().any(|e| e.control == Control::List && format!("{} {} {}", e.label, e.desc, e.keywords).contains(word)), "{word}");
        }
    }

    #[test]
    fn the_lists_start_empty_and_read_what_the_files_hold() {
        let dir = tempfile::tempdir().unwrap();
        let m = vocab_model(dir.path(), &[]);
        assert_eq!((m.value("hotwords"), m.value("terms")), (Some("[]"), Some("[]")), "the folder does not exist yet: two empty lists");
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
        assert_eq!(texts(&m, "hotwords"), ["拼说"], "the list is new after the add");
        assert_eq!(std::fs::read_to_string(vocab.join("hotwords/cli.txt")).unwrap(), "拼说\n");
        assert_eq!(m.vocab_add("terms", "HagiCode", "哈基code，hagi code"), [Effect::Applied]);
        assert_eq!(items(&m, "terms")[0]["wrongs"], json!(["哈基code", "hagi code"]));
        assert_eq!(m.vocab_remove("terms", "HagiCode", "hagi code"), [Effect::Applied]);
        assert_eq!(items(&m, "terms")[0]["wrongs"], json!(["哈基code"]), "only one misrecognized spelling was deleted");
        assert_eq!(m.vocab_remove("terms", "HagiCode", ""), [Effect::Applied]);
        assert!(items(&m, "terms").is_empty(), "whole entry deleted");
        assert_eq!(m.vocab_remove("hotwords", "拼说", ""), [Effect::Applied]);
        assert!(items(&m, "hotwords").is_empty());
        // The command line uses the same library: it can read files the panel wrote, and other lines are untouched.
        assert_eq!(std::fs::read_to_string(vocab.join("hotwords/cli.txt")).unwrap(), "");
        assert!(!dir.path().join("config").join("hotwords").exists(), "vocabulary is not written to the config directory");
    }

    #[test]
    fn a_refused_edit_writes_nothing_says_why_and_reads_the_files_again() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = vocab_model(dir.path(), &[]);
        assert_eq!(m.vocab_add("hotwords", "拼说", ""), [Effect::Applied]);
        // Each check happens before the next one: the status bar keeps only the latest message.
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
        // The next success turns the red status bar back to "已保存".
        assert_eq!(m.vocab_add("hotwords", "万象", ""), [Effect::Applied]);
        assert_eq!((m.notice(), m.failed()), ("已保存", false));
        // If the file was changed elsewhere (command line), even a failed attempt makes the panel show what the file looks like now.
        std::fs::write(dir.path().join("vocabulary/hotwords/cli.txt"), "拼说\n万象\n台阶\n").unwrap();
        assert!(m.vocab_add("hotwords", "台阶", "").is_empty());
        assert_eq!(texts(&m, "hotwords"), ["台阶", "万象", "拼说"]);
    }

    #[test]
    fn a_warning_after_a_save_is_shown_in_the_red_bar_but_still_counts_as_saved() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = vocab_model(dir.path(), &[]);
        assert_eq!(m.vocab_add("terms", "HagiCode", "hagi code"), [Effect::Applied]);
        assert_eq!(m.vocab_add("terms", "Hagicode", "hagi code"), [Effect::Applied], "written");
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
        assert!(m.vocab_add("lexicon", "x", "y").is_empty(), "an unknown vocabulary does nothing");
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
        // The value table in pinshuo-config is the one the command line and frontend core use; the panel's options and read defaults must match it, or the panel could write values the command line rejects.
        use pinshuo_config::settings::{find, Kind};
        let entries = all_entries(&fallback_engines());
        let panel_values = |key: &str| entries.iter().find(|e| e.key == key).unwrap().choices.iter().map(|c| c.0.clone()).collect::<Vec<_>>();
        for (panel_key, setting_key) in [
            ("size", "voice-size"),
            ("position", "voice-position"),
            ("key_mode", "voice-key-mode"),
            ("idle_timeout", "voice-idle-timeout"),
            ("sound_style", "voice-sound-style"),
            ("sound_fork", "voice-sound-fork"),
            ("fork_frame", "voice-fork-frame"),
            ("fork_frame_color", "voice-fork-frame-color"),
            ("sound_volume", "voice-sound-volume"),
            ("candidate_ui", "candidate-ui"),
            ("candidate_scheme", "candidate-scheme"),
            ("images_prefix", "images-prefix"),
            ("images_max", "images-max"),
            ("pinyin_fusion", "pinyin-fusion"),
            ("pinyin_lexicon_inject", "pinyin-lexicon-inject"),
        ] {
            let Kind::Choice { choices, .. } = find(setting_key).unwrap().kind else { panic!("{setting_key} is not a choice item") };
            let mut shared: Vec<String> = choices.iter().map(|c| c.to_string()).collect();
            let mut shown = panel_values(panel_key);
            shared.sort();
            shown.sort();
            assert_eq!(shown, shared, "{panel_key} ↔ {setting_key}");
        }
        // The theme is not a fixed list (decision 0073): the shared table checks it against the same catalog the panel shows, so without custom files both offer system plus the built-in ids.
        assert!(matches!(find("candidate-theme").unwrap().kind, Kind::Theme), "candidate-theme is a theme item");
        let catalog = pinshuo_config::themes::Catalog::new(None);
        let shared: Vec<String> = std::iter::once(pinshuo_config::themes::SYSTEM.to_owned()).chain(catalog.themes().iter().map(|t| t.id.clone())).collect();
        assert_eq!(panel_values("candidate_theme"), shared);
        // Defaults: what the panel reads when no file exists is the default in the shared table.
        let dir = tempfile::tempdir().unwrap();
        let m = model_in(dir.path(), &[]);
        for (panel_key, setting_key) in [
            ("size", "voice-size"),
            ("position", "voice-position"),
            ("key_mode", "voice-key-mode"),
            ("idle_timeout", "voice-idle-timeout"),
            ("stop_keys", "voice-stop-keys"),
            ("sound_style", "voice-sound-style"),
            ("sound_fork", "voice-sound-fork"),
            ("fork_frame", "voice-fork-frame"),
            ("fork_homophone", "voice-fork-homophone"),
            ("fork_prechain", "voice-fork-prechain"),
            ("fork_frame_color", "voice-fork-frame-color"),
            ("sound_volume", "voice-sound-volume"),
            ("candidate_ui", "candidate-ui"),
            ("candidate_theme", "candidate-theme"),
            ("candidate_scheme", "candidate-scheme"),
            ("toolbar", "toolbar"),
            ("suffix_enabled", "voice-suffix-enabled"),
            ("suffix_text", "voice-suffix-text"),
            ("suffix_blacklist", "voice-suffix-blacklist"),
            ("suffix_option", "voice-commit-option-suffix"),
            ("translate_option", "voice-commit-option-translate"),
            ("sound_start", "voice-sound-start"),
            ("sound_done", "voice-sound-done"),
            ("images", "images"),
            ("images_prefix", "images-prefix"),
            ("images_keywords", "images-keywords"),
            ("images_max", "images-max"),
            ("pinyin_fusion", "pinyin-fusion"),
            ("pinyin_lexicon", "pinyin-lexicon"),
            ("pinyin_lexicon_inject", "pinyin-lexicon-inject"),
            ("pinyin_context_rerank", "pinyin-context-rerank"),
            ("pinyin_lexicon_correct", "pinyin-lexicon-correct"),
        ] {
            assert_eq!(m.value(panel_key), Some(find(setting_key).unwrap().default_value()), "default value of {panel_key}");
        }
        assert_eq!(m.value("sc_voice_key"), Some(find("voice-key").unwrap().default_value()));
        // The switch file names and values are also in the shared table: the panel writes on/off to voice-sound-start, which the command line accepts.
        for setting_key in ["voice-sound-start", "voice-sound-done", "voice-fork-homophone", "voice-fork-prechain", "voice-suffix-enabled", "toolbar", "pinyin-lexicon", "pinyin-context-rerank", "pinyin-lexicon-correct"] {
            let Kind::Choice { choices, .. } = find(setting_key).unwrap().kind else { panic!() };
            assert_eq!(choices, ["on", "off"], "{setting_key}");
        }
        // File name and environment variable for engine preferences.
        assert_eq!(find("speech-engines").unwrap().key, settings::SPEECH_ENGINES_FILE);
        assert_eq!(find("speech-engines").unwrap().env, Some(settings::SPEECH_ENGINES_ENV));
        assert_eq!(find("pinyin-engines").unwrap().key, settings::PINYIN_ENGINES_FILE);
        assert_eq!(find("pinyin-engines").unwrap().env, Some(settings::PINYIN_ENGINES_ENV));
        assert_eq!(find("voice-key").unwrap().key, settings::VOICE_KEY_FILE);
        assert_eq!(find("voice-key").unwrap().env, Some(settings::VOICE_KEY_ENV));
        assert_eq!(find("candidate-ui").unwrap().key, settings::CANDIDATE_UI_FILE);
        assert_eq!(find("candidate-theme").unwrap().key, settings::CARD_THEME_FILE);
        assert_eq!(find("candidate-scheme").unwrap().key, settings::CARD_SCHEME_FILE);
        // The engine list the panel writes is also accepted by the command line: known ids in fixed order use the same format as the panel.
        let written = settings::format_speech_engines(&["funasr".into(), "doubao".into()], &fallback_engines());
        assert_eq!(find("speech-engines").unwrap().normalize(&written).unwrap(), written);
    }

    #[test]
    fn every_registry_choice_is_understood_by_the_readers() {
        // Every option the settings panel writes is recognized by settings.rs and sound.rs.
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
        let lifecycle = &pages[0];
        assert_eq!(lifecycle["id"], "lifecycle");
        assert_eq!(lifecycle["lifecycle"]["stages"].as_array().unwrap().len(), 6);
        assert_eq!(lifecycle["lifecycle"]["outcomes"].as_array().unwrap().len(), 6);
        assert_eq!(lifecycle["lifecycle"]["taps"].as_array().unwrap().len(), 4);
        let groups = lifecycle["groups"].as_array().unwrap();
        assert_eq!(
            groups.iter().map(|g| g["title"].as_str().unwrap()).collect::<Vec<_>>(),
            ["采集 · Captured", "音频留存", "识别引擎", "短按录音引擎", "归并投票 · Merging", "语音热词", "语音术语", "词表文件", "选择 · Selecting", "决策导出", "评测语料", "定稿 · Finalizing", "定稿后处理链 · Finalizing", "语音翻译 · Translation", "上屏 · Committed", "上屏小尾巴", "结局统计", "外观", "位置", "提示音音色与音量"]
        );
        let at = |title: &str| groups.iter().position(|g| g["title"] == title).unwrap_or_else(|| panic!("no group {title}"));
        let size = &groups[at("外观")]["entries"][0];
        assert_eq!(size["key"], "size");
        assert_eq!(size["control"], "choice");
        assert_eq!(size["choices"][2], json!({"value": "large", "label": "大"}));
        assert_eq!(size["choices"][3], json!({"value": "xlarge", "label": "超大"}));
        let engines_at = at("识别引擎");
        assert!(groups[engines_at]["note"].as_str().unwrap().contains("至少留一个"));
        assert_eq!(groups[engines_at]["entries"][0]["control"], "switch");
        assert_eq!(groups[engines_at]["entries"][0]["color"], engines::describe("doubao").1, "Doubao's color matches its multi-engine channel");
        assert_eq!(groups[at("位置")]["entries"][1]["control"], "screens");
        let suffix = &groups[at("上屏小尾巴")];
        assert_eq!((suffix["stage"].as_str(), suffix["node"].as_str()), (Some("committed"), Some("suffix")));
        assert_eq!(suffix["entries"][0]["control"], "switch");
        assert_eq!(suffix["entries"][1]["control"], "text");
        assert!(serde_json::from_str::<Value>(&v.to_string()).is_ok());
    }

    #[test]
    fn lifecycle_hook_toggles_follow_shared_settings_and_refuse_unconfigured_taps() {
        use pinshuo_config::settings::{find, Kind};
        for (panel_key, setting_key) in [
            ("postprocess_enabled", "voice-postprocess"),
            ("postprocess_spacing", "voice-postprocess-spacing"),
            ("postprocess_numbers", "voice-postprocess-numbers"),
            ("postprocess_fillers", "voice-postprocess-fillers"),
            ("tap_decision_log", "tap-decision-log"),
            ("tap_audio_retention", "tap-audio-retention"),
            ("tap_eval_corpus", "tap-eval-corpus"),
            ("tap_outcome_stats", "tap-outcome-stats"),
        ] {
            let Kind::Choice { choices, .. } = find(setting_key).unwrap().kind else { panic!("{setting_key}") };
            assert_eq!(choices, ["on", "off"], "{panel_key}");
        }
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[]);
        // Offline: saves locally and tells user when it will take effect.
        m.set_value("postprocess_enabled", "on");
        assert!(!m.failed());
        assert_eq!(std::fs::read_to_string(dir.path().join("voice-postprocess")).unwrap(), "on\n");
        assert!(m.notice().contains("连接 Gateway"));

        // Online with export_listen missing and settings_dir mounted: turning on decision-log is refused.
        m.set_hooks_status(Some(pinshuo_proto::client::LifecycleHooksStatus {
            settings_dir_configured: true,
            export_configured: false,
            audio_retention_configured: true,
            eval_corpus_configured: false,
            voice_postprocess_enabled: true,
            voice_postprocess_spacing: true,
            voice_postprocess_numbers: true,
            voice_postprocess_fillers: false,
            decision_log_enabled: false,
            audio_retention_enabled: true,
            eval_corpus_enabled: false,
            outcome_stats_enabled: true,
            voice_settled_total: 12,
            voice_undone_total: 3,
            ..Default::default()
        }));
        assert_eq!(m.value("tap_audio_retention"), Some("on"), "defers to Gateway state when no local file exists");
        m.set_value("tap_decision_log", "on");
        assert!(m.failed() && m.notice().contains("export_listen"));
        assert!(!dir.path().join("tap-decision-log").exists());

        m.set_value("tap_audio_retention", "off");
        assert!(!m.failed());
        assert_eq!(std::fs::read_to_string(dir.path().join("tap-audio-retention")).unwrap(), "off\n");
        assert!(m.notice().contains("约 5 秒内生效"));
    }

    /// The lifecycle page is a vertical timeline: stages and the hooks on them, in the order one utterance really passes them, each position with the settings page it opens.
    #[test]
    fn the_timeline_lists_stages_and_hooks_in_the_order_an_utterance_passes_them() {
        let pages = pages();
        let page = pages.iter().find(|p| p.id == "lifecycle").unwrap();
        let nodes = page.lifecycle["nodes"].as_array().unwrap();
        let ids: Vec<&str> = nodes.iter().map(|n| n["id"].as_str().unwrap()).collect();
        assert_eq!(
            ids,
            ["captured", "audio-retention", "recognizing", "merging", "vocab", "selecting", "decision-log", "eval-corpus", "finalizing", "postprocess", "translate", "boundary", "committed", "suffix", "outcome-stats"]
        );
        // Translation is the last step of the Gateway chain, `SpeechFinal` leaves right after it, and the tail is the first hook the frontend runs: two consecutive positions around the boundary.
        let at = |id: &str| ids.iter().position(|i| *i == id).unwrap();
        assert_eq!((at("translate") + 1, at("boundary") + 1, at("committed") + 1), (at("boundary"), at("committed"), at("suffix")));
        // The stage nodes are the six stages, in the stage order.
        let stage_ids: Vec<&str> = page.lifecycle["stages"].as_array().unwrap().iter().map(|s| s["id"].as_str().unwrap()).collect();
        let stage_nodes: Vec<&str> = nodes.iter().filter(|n| n["kind"] == "stage").map(|n| n["id"].as_str().unwrap()).collect();
        assert_eq!(stage_nodes, stage_ids);
        for stage in &stage_ids {
            assert!(page.groups.iter().any(|g| g.stage == *stage && g.node.is_empty()), "{stage}: its own settings page");
        }
        for node in nodes.iter().filter(|n| matches!(n["kind"].as_str(), Some("inline" | "tap"))) {
            let id = node["id"].as_str().unwrap();
            let groups: Vec<&Group> = page.groups.iter().filter(|g| g.node == id).collect();
            assert!(!groups.is_empty(), "{id}: a settings page");
            assert!(groups.iter().all(|g| g.stage == node["stage"].as_str().unwrap()), "{id}: its groups are on its stage");
            if let Some(key) = node["toggle"]["key"].as_str() {
                assert!(groups.iter().any(|g| g.entries.iter().any(|e| e.key == key)), "{id}: the switch `{key}` is one of its rows");
            }
        }
        for g in page.groups.iter().filter(|g| !g.node.is_empty()) {
            assert!(ids.contains(&g.node), "{}: names a position that is not on the timeline", g.node);
        }
    }

    /// Rows under a master switch name it, the master is a switch above them in the same group, and the timeline switch of translation waits for it too.
    #[test]
    fn rows_under_a_master_switch_name_it_and_sit_below_it() {
        let pages = pages_json_with(&[], &[], false);
        let mut gated = 0;
        for group in pages.as_array().unwrap()[0]["groups"].as_array().unwrap() {
            let entries = group["entries"].as_array().unwrap();
            for (at, entry) in entries.iter().enumerate() {
                let Some(master) = entry["requires"]["key"].as_str() else { continue };
                gated += 1;
                assert!(entries[..at].iter().any(|e| e["key"] == master && e["control"] == "switch" && e["label"] == entry["requires"]["label"]), "{}: below `{master}`", entry["key"]);
            }
        }
        assert_eq!(gated, 11);
        let translate = lifecycle_metadata()["nodes"].as_array().unwrap().iter().find(|n| n["id"] == "translate").cloned().unwrap();
        assert_eq!(translate["toggle"]["requires"], "translate_enabled");
    }

    /// Voice translation (decision 0066 step 6): three rows in a group of their own at the finalizing stage, after the post-processing chain (translation is the last step there).
    #[test]
    fn the_translation_rows_sit_after_the_post_processing_chain_at_the_finalizing_stage() {
        let lifecycle = pages_json_with(&[], &[], false);
        let groups = lifecycle.as_array().unwrap()[0]["groups"].as_array().unwrap().clone();
        let at = |title: &str| groups.iter().position(|g| g["title"].as_str().is_some_and(|t| t.starts_with(title))).unwrap_or_else(|| panic!("no group {title}"));
        let (chain, translation) = (at("定稿后处理链"), at("语音翻译"));
        assert_eq!(translation, chain + 1, "right after the chain");
        let group = &groups[translation];
        assert_eq!(group["stage"], "finalizing");
        let rows: Vec<_> = group["entries"].as_array().unwrap().iter().map(|e| (e["key"].as_str().unwrap(), e["control"].as_str().unwrap())).collect();
        assert_eq!(
            rows,
            [
                ("translate_enabled", "switch"),
                ("translate_direction", "choice"),
                ("translate_directions", "choice"),
                ("translate_option", "switch"),
                ("translate_provider", "choice"),
                ("translate_azure_key", "text"),
                ("translate_azure_region", "text"),
                ("translate_azure_endpoint", "text"),
                ("translate_google_endpoint", "text"),
                ("translate_status", "info")
            ]
        );
        let values = |key: &str| -> Vec<String> {
            group["entries"].as_array().unwrap().iter().find(|e| e["key"] == key).unwrap()["choices"].as_array().unwrap().iter().map(|c| c["value"].as_str().unwrap().to_owned()).collect()
        };
        assert_eq!(values("translate_direction"), ["off", "zh-en", "en-zh"]);
        assert_eq!(values("translate_directions"), ["zh-en,en-zh", "en-zh,zh-en", "zh-en", "en-zh"]);
    }

    #[test]
    fn the_direction_is_the_toolbars_setting_off_by_default_and_a_direction_outside_the_list_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[]);
        assert_eq!((m.value("translate_direction"), m.value("translate_directions")), (Some("off"), Some("zh-en,en-zh")), "off, both directions, by default");

        m.set_value("translate_direction", "en-zh");
        assert!(!m.failed(), "{}", m.notice());
        assert_eq!(file(dir.path(), "voice-translate").as_deref(), Some("en-zh\n"));
        assert_eq!(m.value("translate_direction"), Some("en-zh"));
        assert_eq!(toolbar::load_translate(Some(dir.path())), "en-zh", "the toolbar button reads what the page wrote");
        assert!(m.notice().contains("下一次按键"));

        // The other way round: the toolbar button writes, the page shows it after a reload.
        toolbar::cycle_translate(Some(dir.path())).unwrap();
        m.reload();
        assert_eq!(m.value("translate_direction"), Some("off"));

        // Order of the list is the order of the toolbar's cycle.
        m.set_value("translate_directions", "en-zh,zh-en");
        assert_eq!(file(dir.path(), "voice-translate-directions").as_deref(), Some("en-zh,zh-en\n"));
        assert_eq!(toolbar::next_translate(Some(dir.path())), "en-zh");

        // A single direction: the other one cannot be chosen and nothing is written for it.
        m.set_value("translate_directions", "zh-en");
        m.set_value("translate_direction", "en-zh");
        assert!(m.failed() && m.notice().contains("方向列表"), "{}", m.notice());
        assert_eq!(file(dir.path(), "voice-translate").as_deref(), Some("off\n"), "the refused write changed nothing");

        // Cutting the list under a direction that is chosen: it counts as off, and the page says so.
        m.set_value("translate_directions", "zh-en,en-zh");
        m.set_value("translate_direction", "en-zh");
        m.set_value("translate_directions", "zh-en");
        assert!(!m.failed());
        assert!(m.notice().contains("按关闭处理"), "{}", m.notice());
        assert_eq!(m.value("translate_direction"), Some("off"), "the page shows what the frontend will do");
        assert_eq!(toolbar::load_translate(Some(dir.path())), "off");

        // Anything that is not on the menu is ignored, as for every other choice.
        m.set_value("translate_direction", "fr-en");
        assert_eq!(file(dir.path(), "voice-translate").as_deref(), Some("en-zh\n"), "nothing changed for a value that is not a choice");
    }

    #[test]
    fn the_translation_service_is_set_on_the_page_the_key_is_a_password_field_that_can_be_read_back_and_empty_removes_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[]);
        let entries = all_entries(&fallback_engines());
        let secret = |key: &str| entries.iter().find(|e| e.key == key).unwrap().extra["secret"].as_bool().unwrap_or(false);
        assert!(secret("translate_azure_key"), "the key is shown as a password field");
        assert!(!secret("translate_azure_region") && !secret("translate_azure_endpoint") && !secret("translate_google_endpoint"), "nothing else is");
        assert_eq!(
            ["translate_enabled", "translate_provider", "translate_azure_key", "translate_azure_region", "translate_azure_endpoint", "translate_google_endpoint"].map(|k| m.value(k)),
            [Some("off"), Some(""), Some(""), Some(""), Some(""), Some("")],
            "nothing chosen by default: no service, no key"
        );

        m.set_value("translate_provider", "azure");
        assert!(!m.failed(), "{}", m.notice());
        assert_eq!(file(dir.path(), "voice-translate-provider").as_deref(), Some("azure\n"));
        m.set_value("translate_azure_key", "  abc 123  ");
        assert!(!m.failed(), "{}", m.notice());
        assert_eq!(file(dir.path(), "voice-translate-azure-key").as_deref(), Some("abc 123\n"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(dir.path().join("voice-translate-azure-key")).unwrap().permissions().mode() & 0o777, 0o600, "only its owner can read the key file");
        }
        m.set_value("translate_azure_region", "westus2");
        m.set_value("translate_azure_endpoint", "https://api.translator.azure.cn");
        m.set_value("translate_google_endpoint", "http://127.0.0.1:8080/translate_a/single");
        m.set_value("translate_enabled", "on");
        assert!(!m.failed(), "{}", m.notice());
        assert_eq!(file(dir.path(), "voice-translate-enabled").as_deref(), Some("on\n"));
        // The page reads everything back, the key included: the password field can show it.
        m.reload();
        assert_eq!(
            ["translate_enabled", "translate_provider", "translate_azure_key", "translate_azure_region", "translate_azure_endpoint", "translate_google_endpoint"].map(|k| m.value(k)),
            [Some("on"), Some("azure"), Some("abc 123"), Some("westus2"), Some("https://api.translator.azure.cn"), Some("http://127.0.0.1:8080/translate_a/single")]
        );

        // What is not valid is refused and changes nothing.
        m.set_value("translate_azure_endpoint", "ftp://example.com");
        assert!(m.failed() && m.notice().contains("http"), "{}", m.notice());
        m.set_value("translate_azure_region", "west us");
        assert!(m.failed(), "{}", m.notice());
        m.set_value("translate_provider", "deepl");
        assert_eq!(file(dir.path(), "voice-translate-provider").as_deref(), Some("azure\n"), "a service that is not on the menu is ignored");
        assert_eq!(file(dir.path(), "voice-translate-azure-endpoint").as_deref(), Some("https://api.translator.azure.cn\n"), "each service has its own address");
        assert_eq!(file(dir.path(), "voice-translate-google-endpoint").as_deref(), Some("http://127.0.0.1:8080/translate_a/single\n"));
        assert_eq!(file(dir.path(), "voice-translate-azure-region").as_deref(), Some("westus2\n"));

        // Emptying a row removes its file, and gateway.toml decides again; "not chosen" removes the service.
        m.set_value("translate_azure_key", "");
        m.set_value("translate_azure_endpoint", "");
        m.set_value("translate_google_endpoint", "");
        m.set_value("translate_provider", "");
        assert!(!m.failed(), "{}", m.notice());
        for name in ["voice-translate-azure-key", "voice-translate-azure-endpoint", "voice-translate-google-endpoint", "voice-translate-provider"] {
            assert_eq!(file(dir.path(), name), None, "{name}");
        }
        assert_eq!((m.value("translate_provider"), m.value("translate_azure_key")), (Some(""), Some("")));
        // The Gateway reports it is on through gateway.toml: the switch shows that when the page has not said.
        let dir2 = tempfile::tempdir().unwrap();
        let mut m2 = model_in(dir2.path(), &[]);
        m2.set_hooks_status(Some(pinshuo_proto::client::LifecycleHooksStatus { settings_dir_configured: true, voice_translate_configured: true, ..Default::default() }));
        assert_eq!(m2.value("translate_enabled"), Some("on"));
    }

    #[test]
    fn the_translation_status_row_tells_whether_the_gateway_has_it_and_what_became_of_the_utterances() {
        use pinshuo_proto::client::LifecycleHooksStatus;
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[]);
        assert!(m.value("translate_status").unwrap().contains("状态未知"), "no Gateway");
        m.set_hooks_status(Some(LifecycleHooksStatus::default()));
        let text = m.value("translate_status").unwrap();
        assert!(text.contains("settings_dir") && text.contains("voice_translate"), "a Gateway without the settings directory cannot see this page: {text}");
        m.set_hooks_status(Some(LifecycleHooksStatus { settings_dir_configured: true, ..Default::default() }));
        let text = m.value("translate_status").unwrap();
        assert!(text.contains("翻译没有开") && text.contains("翻译服务"), "{text}");
        m.set_hooks_status(Some(LifecycleHooksStatus { voice_translate_configured: true, voice_translate_active: false, ..Default::default() }));
        assert!(m.value("translate_status").unwrap().contains("没有接通"));
        m.set_hooks_status(Some(LifecycleHooksStatus {
            voice_translate_configured: true,
            voice_translate_active: true,
            voice_translated_total: 5,
            voice_translate_skipped_total: 1,
            voice_translate_timed_out_total: 2,
            voice_translate_failed_total: 3,
            ..Default::default()
        }));
        assert_eq!(m.value("translate_status"), Some("已开启 · 已翻译 5 · 跳过 1 · 超时 2 · 失败 3"));
        let json = m.hooks_status_json();
        assert_eq!((json["voiceTranslateConfigured"].as_bool(), json["voiceTranslatedTotal"].as_u64(), json["voiceTranslateFailedTotal"].as_u64()), (Some(true), Some(5), Some(3)));

        // The sample used for snapshots carries the same fields.
        let sample = parse_sample_hooks(r#"{"voiceTranslateConfigured":true,"voiceTranslateActive":true,"voiceTranslatedTotal":7,"voiceTranslateTimedOutTotal":1}"#).unwrap();
        assert_eq!((sample.voice_translate_configured, sample.voice_translate_active, sample.voice_translated_total, sample.voice_translate_timed_out_total), (true, true, 7, 1));
    }

    /// Statistics hang on the two outcomes only the frontend sees (decision 0064 step 8): a tap at the `committed` stage, switched by `tap-outcome-stats`, with the Gateway's running totals shown on the outcome strip.
    #[test]
    fn the_outcome_statistics_tap_sits_at_committed_and_the_two_outcomes_are_reached() {
        let lifecycle = pages_json_with(&[], &[], false);
        let lifecycle = &lifecycle.as_array().unwrap()[0];
        let meta = &lifecycle["lifecycle"];
        for outcome in meta["outcomes"].as_array().unwrap() {
            assert_eq!(outcome["unreached"], false, "{outcome}: every outcome has a way in");
        }
        let tap = meta["taps"].as_array().unwrap().iter().find(|t| t["id"] == "outcome-stats").expect("the statistics tap is listed");
        assert_eq!((tap["stage"].as_str(), tap["settingKey"].as_str(), tap["egress"].as_str(), tap["textKept"].as_bool()), (Some("committed"), Some("tap_outcome_stats"), Some("本机"), Some(false)));
        let committed = meta["stages"].as_array().unwrap().iter().find(|stage| stage["id"] == "committed").unwrap();
        assert_eq!(committed["outcomes"], json!(["undone", "settled"]));

        // The switch is in the committed group, on by default, and its file is the Gateway's override file.
        let groups = lifecycle["groups"].as_array().unwrap();
        let committed_group = groups.iter().find(|g| g["stage"] == "committed" && g["entries"].as_array().unwrap().iter().any(|e| e["key"] == "tap_outcome_stats")).expect("a committed group holds the statistics switch");
        let entry = committed_group["entries"].as_array().unwrap().iter().find(|e| e["key"] == "tap_outcome_stats").unwrap();
        assert_eq!((entry["control"].as_str(), entry["extra"]["kind"].as_str()), (Some("switch"), Some("tap")), "{entry}");

        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[]);
        assert_eq!(m.value("tap_outcome_stats"), Some("on"), "no file, no Gateway: the default is on");
        m.set_value("tap_outcome_stats", "off");
        assert!(!m.failed());
        assert_eq!(file(dir.path(), "tap-outcome-stats").as_deref(), Some("off\n"));
        assert_eq!(m.value("tap_outcome_stats"), Some("off"));

        // Online and with no file: the switch follows what the Gateway says, and the totals go to QML.
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[]);
        m.set_hooks_status(Some(pinshuo_proto::client::LifecycleHooksStatus { outcome_stats_enabled: false, voice_settled_total: 12, voice_undone_total: 3, settings_dir_configured: true, ..Default::default() }));
        assert_eq!(m.value("tap_outcome_stats"), Some("off"), "the Gateway has it off");
        let status = m.hooks_status_json();
        assert_eq!((status["voiceSettledTotal"].as_u64(), status["voiceUndoneTotal"].as_u64(), status["outcomeStatsEnabled"].as_bool()), (Some(12), Some(3), Some(false)));
        // The snapshot sample reads the same keys back.
        let sample = parse_sample_hooks(&status.to_string()).unwrap();
        assert_eq!((sample.voice_settled_total, sample.voice_undone_total, sample.outcome_stats_enabled), (12, 3, false));
    }

    /// Decision 0071: the pinyin page describes the pinyin lifecycle: two stages, the five endings, and the same two totals as the voice ones, counted apart.
    #[test]
    fn the_pinyin_lifecycle_is_described_beside_the_voice_one_and_its_totals_reach_qml() {
        let lifecycle = pages_json_with(&[], &fallback_pinyin_engines(), false);
        let pages = lifecycle.as_array().unwrap();
        let pinyin_page = pages.iter().find(|p| p["id"] == "pinyin").expect("the pinyin page");
        let pinyin = &pinyin_page["lifecycle"];
        assert_eq!((pages[0]["lifecycle"]["counts"].as_str(), pinyin["counts"].as_str()), (Some("voice"), Some("pinyin")), "each page's ending chips show its own totals");
        assert!(pinyin["appearance"].is_null() && pinyin["skipPaths"].as_array().unwrap().is_empty(), "the appearance view and the skip paths are the voice page's only");
        let ids = |v: &Value| v.as_array().unwrap().iter().map(|x| x["id"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
        assert_eq!(ids(&pinyin["stages"]), ["composing", "committed"], "the stage names are the ones of `PinyinStage`");
        assert_eq!(ids(&pinyin["outcomes"]), ["cancelled", "lost", "failed", "undone", "settled"]);
        let stages = pinyin["stages"].as_array().unwrap();
        assert_eq!(stages[0]["outcomes"], json!(["cancelled", "lost", "failed"]), "before the commit");
        assert_eq!(stages[1]["outcomes"], json!(["undone", "settled"]), "after the commit");
        // Every ending a stage names is one the list defines, and the taps are the two voice ones with their own switches (no new switch).
        let defined = ids(&pinyin["outcomes"]);
        for stage in stages {
            for o in stage["outcomes"].as_array().unwrap() {
                assert!(defined.iter().any(|d| d == o.as_str().unwrap()), "{o}");
            }
        }
        assert_eq!(ids(&pinyin["taps"]), ["decision-log", "outcome-stats"]);
        // The timeline: the two stages, then the two taps hanging on the commit (the same files as the voice ones, so the node switches use the voice keys).
        assert_eq!(ids(&pinyin["nodes"]), ["composing", "committed", "decision-log", "outcome-stats"]);
        let toggle_keys: Vec<&str> = pinyin["nodes"].as_array().unwrap().iter().filter_map(|n| n["toggle"]["key"].as_str()).collect();
        assert_eq!(toggle_keys, ["tap_decision_log", "tap_outcome_stats"]);
        // Every setting row of the page hangs on a stage or a node of the timeline, and a node's group is the page of that node.
        let node_ids = ids(&pinyin["nodes"]);
        for g in pinyin_page["groups"].as_array().unwrap() {
            let at = g["node"].as_str().filter(|n| !n.is_empty()).or(g["stage"].as_str()).unwrap_or("");
            assert!(node_ids.iter().any(|n| n == at), "group {} sits at {at:?}, which is not on the timeline", g["title"]);
        }
        let at = |id: &str| pinyin_page["groups"].as_array().unwrap().iter().filter(|g| g["node"] == id || (g["node"] == "" && g["stage"] == id)).flat_map(|g| g["entries"].as_array().unwrap().iter().map(|e| e["key"].as_str().unwrap().to_owned())).collect::<Vec<_>>();
        assert_eq!(at("composing")[0], "pinyin_profile", "the engines and the candidate window are the editing stage's");
        assert!(at("composing").contains(&"candidate_ui".to_owned()) && at("composing").contains(&"pinyin_engine_wanxiang".to_owned()));
        assert_eq!(at("decision-log"), ["pinyin_tap_decision_log"]);
        assert_eq!(at("outcome-stats"), ["pinyin_tap_outcome_stats"]);
        let voice_taps: Vec<String> = ids(&lifecycle.as_array().unwrap()[0]["lifecycle"]["taps"]);
        for tap in ids(&pinyin["taps"]) {
            assert!(voice_taps.contains(&tap), "{tap} is a tap the voice rail already has, with its switch");
        }
        // Nothing in it holds user text: the metadata is fixed copy.
        assert!(pinyin["outcomes"].as_array().unwrap().iter().all(|o| o.get("text").is_none()));

        // The two pinyin totals travel apart from the voice ones, both ways.
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[]);
        m.set_hooks_status(Some(pinshuo_proto::client::LifecycleHooksStatus { outcome_stats_enabled: true, voice_settled_total: 12, voice_undone_total: 3, pinyin_settled_total: 40, pinyin_undone_total: 5, settings_dir_configured: true, ..Default::default() }));
        let status = m.hooks_status_json();
        assert_eq!((status["pinyinSettledTotal"].as_u64(), status["pinyinUndoneTotal"].as_u64()), (Some(40), Some(5)));
        assert_eq!((status["voiceSettledTotal"].as_u64(), status["voiceUndoneTotal"].as_u64()), (Some(12), Some(3)));
        let sample = parse_sample_hooks(&status.to_string()).unwrap();
        assert_eq!((sample.pinyin_settled_total, sample.pinyin_undone_total), (40, 5));
    }

    /// The pinyin lifecycle lists the two taps again under its own rows; they are the voice settings, so either row changes both, and the Gateway's refusals are the same.
    #[test]
    fn the_pinyin_tap_rows_are_the_voice_taps_under_other_keys() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[]);
        assert_eq!((m.value("tap_outcome_stats"), m.value("pinyin_tap_outcome_stats")), (Some("on"), Some("on")), "no file, no Gateway: the default is on, on both rows");
        assert_eq!(m.set_value("pinyin_tap_outcome_stats", "off"), vec![Effect::Applied]);
        assert_eq!((m.value("tap_outcome_stats"), m.value("pinyin_tap_outcome_stats")), (Some("off"), Some("off")));
        assert_eq!(std::fs::read_to_string(dir.path().join("tap-outcome-stats")).unwrap().trim(), "off", "one file, the voice one");
        assert_eq!(m.set_value("tap_outcome_stats", "on"), vec![Effect::Applied]);
        assert_eq!((m.value("tap_outcome_stats"), m.value("pinyin_tap_outcome_stats")), (Some("on"), Some("on")));
        // Switching the decision export on needs `export_listen` in the Gateway, for this row as for the voice one.
        m.set_hooks_status(Some(pinshuo_proto::client::LifecycleHooksStatus { export_configured: false, settings_dir_configured: true, ..Default::default() }));
        assert!(m.set_value("pinyin_tap_decision_log", "on").is_empty(), "refused: the Gateway has no export_listen");
        assert!(m.notice().contains("export_listen"));
        assert_eq!(m.value("tap_decision_log"), Some("off"));
    }

    #[test]
    fn defaults_when_nothing_is_set() {
        let dir = tempfile::tempdir().unwrap();
        let m = model_in(dir.path(), &[]);
        for (key, want) in [("size", "small"), ("position", "upper-middle"), ("screens", ""), ("sound_start", "on"), ("sound_done", "on"), ("sound_style", "woodblock"), ("sound_volume", "medium"), ("toolbar", "on"), ("candidate_ui", "custom"), ("candidate_theme", "system"), ("candidate_scheme", "auto")] {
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
        assert_eq!((m.value("sound_start"), m.value("sound_done")), (Some("off"), Some("on")), "PINSHUO_VOICE_SOUND=done keeps only the done sound");
        assert_eq!(m.value("sc_voice_key"), Some("Shift_R"));
        for key in ["size", "position", "screens", "sound_start", "sound_done", "sc_voice_key"] {
            assert!(m.is_overridden(key), "{key}");
        }
        assert!(!m.is_overridden("sound_style"));
        let listed: Vec<&str> = m.value("overrides").unwrap().lines().collect();
        assert_eq!(listed.len(), 5, "PINSHUO_VOICE_SOUND is listed only once: {listed:?}");
        for line in ["PINSHUO_VOICE_SIZE=large", "PINSHUO_VOICE_POSITION=lower-middle", "PINSHUO_VOICE_SCREENS=DP-1", "PINSHUO_VOICE_SOUND=done", "PINSHUO_VOICE_KEY=Shift_R"] {
            assert!(listed.contains(&line), "{line} is not in {listed:?}");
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
    fn the_metrics_export_is_set_on_the_maintenance_page() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[]);
        assert_eq!(m.value("otel_enabled"), Some("on"));
        m.set_value("otel_endpoint", "http://127.0.0.1:5080/api/default");
        m.set_value("otel_headers", "Authorization=Basic%20abc");
        assert_eq!(file(dir.path(), "otel-endpoint").as_deref(), Some("http://127.0.0.1:5080/api/default\n"));
        m.set_value("otel_endpoint", "https://refused.example");
        assert_eq!(file(dir.path(), "otel-endpoint").as_deref(), Some("http://127.0.0.1:5080/api/default\n"));
        m.set_value("otel_endpoint", "");
        assert_eq!(file(dir.path(), "otel-endpoint"), None);
        assert_eq!(m.value("otel_headers"), Some("Authorization=Basic%20abc"));
    }

    #[test]
    fn engine_restart_schedule_is_stored_in_the_shared_files_and_cleared_by_blank() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[]);
        assert_eq!((m.value("restart_times"), m.value("restart_engines")), (Some(""), Some("")));
        // What is written to the file is the canonical form from the shared settings library: zero-padded, ascending, de-duplicated.
        assert_eq!(m.set_value("restart_times", " 16:30, 4:00 ,04:00"), [Effect::Applied]);
        assert_eq!(file(dir.path(), "engine-restart-times").as_deref(), Some("04:00,16:30\n"));
        assert_eq!(m.set_value("restart_engines", "wanxiang + sensevoice"), [Effect::Applied]);
        assert_eq!(file(dir.path(), "engine-restart-engines").as_deref(), Some("wanxiang,sensevoice\n"));
        let mut again = model_in(dir.path(), &[]);
        assert_eq!((again.value("restart_times"), again.value("restart_engines")), (Some("04:00,16:30"), Some("wanxiang,sensevoice")));
        // Invalid values are refused and the file is not touched.
        for bad in ["25:00", "noon", "01:00,02:00,03:00,04:00,05:00"] {
            assert!(again.set_value("restart_times", bad).is_empty(), "{bad}");
            assert!(again.failed());
        }
        assert!(again.set_value("restart_engines", "bad!").is_empty());
        assert_eq!(file(dir.path(), "engine-restart-times").as_deref(), Some("04:00,16:30\n"));
        // Empty = off: delete the file.
        assert_eq!(again.set_value("restart_times", "  "), [Effect::Applied]);
        assert!(file(dir.path(), "engine-restart-times").is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn choosing_a_microphone_writes_the_source_name() {
        fn detect() -> audio_devices::Devices {
            audio_devices::Devices { list: vec![audio_devices::Device { name: "alsa_input.usb-mic".into(), description: "USB Microphone".into() }], default: String::new() }
        }
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[]);
        m.set_audio_detect(detect);
        assert_eq!(m.set_value(audio_devices::KEY, "alsa_input.usb-mic"), vec![Effect::Applied]);
        assert_eq!(file(dir.path(), "audio-input-device").as_deref(), Some("alsa_input.usb-mic\n"));
        let value: Value = serde_json::from_str(m.value(audio_devices::KEY).unwrap()).unwrap();
        assert_eq!(value["selected"], "alsa_input.usb-mic");
        assert_eq!(value["devices"].as_array().unwrap().len(), 2);
        m.set_value(audio_devices::KEY, "two words");
        assert!(m.failed());
        assert_eq!(file(dir.path(), "audio-input-device").as_deref(), Some("alsa_input.usb-mic\n"));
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
        // The next read (the new model) matches how sound.rs reads it.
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
        // Switches and other options are not previewed.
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
        for id in pinshuo_config::themes::BUILTIN_IDS.into_iter().chain([theme::THEME_SYSTEM]) {
            assert_eq!(m.set_value("candidate_theme", id), vec![Effect::Applied], "{id}");
        }
        assert!(m.set_value("candidate_theme", "neon").is_empty(), "an unknown theme writes nothing");
        assert!(m.set_value("candidate_scheme", "sepia").is_empty());
        assert_eq!(file(dir.path(), "candidate-theme").as_deref(), Some("system\n"));
        assert_eq!(file(dir.path(), "candidate-scheme").as_deref(), Some("dark\n"));
        std::fs::write(dir.path().join("candidate-theme"), "garbage\n").unwrap();
        assert_eq!(model_in(dir.path(), &[]).value("candidate_theme"), Some("system"), "unrecognized falls back to follow-system");
        std::fs::write(dir.path().join("candidate-theme"), "moss\n").unwrap();
        assert_eq!(model_in(dir.path(), &[]).value("candidate_theme"), Some("moss"));
    }

    #[test]
    fn the_panel_takes_its_colors_from_the_theme_and_scheme_it_is_showing() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[]);
        let palette = |m: &Model| serde_json::from_str::<Value>(&m.panel_theme_json()).unwrap();
        let system = palette(&m);
        assert_eq!(m.set_value("candidate_scheme", "light"), vec![Effect::Applied]);
        assert_eq!(m.set_value("candidate_theme", "amber"), vec![Effect::Applied]);
        let amber = palette(&m);
        assert_eq!((amber["dark"].as_bool(), amber["paper"].as_str()), (Some(false), Some("#faf3e6")), "the amber light surface, no restart and no second read of the files");
        assert_eq!(m.set_value("candidate_scheme", "dark"), vec![Effect::Applied]);
        assert_eq!((palette(&m)["dark"].as_bool(), palette(&m)["paper"].as_str()), (Some(true), Some("#2a2319")));
        assert_ne!(palette(&m), system);
        assert_eq!(m.set_value("candidate_theme", "system"), vec![Effect::Applied]);
        assert_eq!(palette(&m)["dark"], true, "dark is still chosen with system colors");
    }

    #[test]
    fn theme_entry_carries_swatches_for_every_theme_in_the_json() {
        let v = pages_json();
        let page = |id: &str| v.as_array().unwrap().iter().find(|p| p["id"] == id).unwrap_or_else(|| panic!("page {id}"));
        let group = page("general")["groups"].as_array().unwrap().iter().find(|g| g["title"] == "配色").expect("the general page has the color group");
        assert!(page("pinyin")["groups"].as_array().unwrap().iter().all(|g| g["entries"].as_array().unwrap().iter().all(|e| e["control"] != "themes")), "the theme is no longer on the pinyin page");
        let e = &group["entries"][0];
        assert_eq!((e["key"].as_str(), e["control"].as_str()), (Some("candidate_theme"), Some("themes")));
        let sw = e["swatches"].as_array().unwrap();
        assert_eq!(sw.len(), 6);
        assert_eq!(sw.iter().map(|x| x["value"].as_str().unwrap()).collect::<Vec<_>>(), ["system", "dai", "indigo", "amber", "rouge", "moss"]);
        let other = page("pinyin")["groups"].as_array().unwrap().iter().find(|g| g["title"] == "候选窗").expect("pinyin page has the candidate window group");
        assert!(other["entries"][0]["swatches"].is_null(), "other items have no swatches");
        assert_eq!(group["entries"][1]["choices"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn a_custom_theme_file_shows_up_when_the_panel_opens_again_and_goes_away_with_its_file() {
        // Decision 0073: the panel scans `<config>/themes/` when it is built and again each time it opens (`refresh_themes`); nothing is cached past a change.
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[]);
        let swatch_values = |m: &Model| {
            let v = m.pages_json();
            let page = v.as_array().unwrap().iter().find(|p| p["id"] == "general").unwrap().clone();
            let e = page["groups"].as_array().unwrap().iter().flat_map(|g| g["entries"].as_array().unwrap().clone()).find(|e| e["key"] == "candidate_theme").unwrap();
            e["swatches"].as_array().unwrap().iter().map(|x| (x["value"].as_str().unwrap().to_owned(), x["custom"].as_bool().unwrap_or(false))).collect::<Vec<_>>()
        };
        assert_eq!(swatch_values(&m).len(), 6);
        assert!(m.set_value("candidate_theme", "nord").is_empty(), "no such theme yet");
        assert!(!m.refresh_themes(), "nothing changed");

        let themes = dir.path().join("themes");
        std::fs::create_dir_all(&themes).unwrap();
        std::fs::write(
            themes.join("nord.json"),
            r##"{"name": "北境", "dark": {"surface": "#2e3440", "text": "#eceff4", "accent": "#88c0d0"}, "light": {"surface": "#eceff4", "text": "#2e3440", "accent": "#5e81ac"}}"##,
        )
        .unwrap();
        std::fs::write(themes.join("broken.json"), "{").unwrap();
        assert!(m.refresh_themes(), "a new file is picked up");
        let sw = swatch_values(&m);
        assert_eq!(sw.len(), 7, "the broken file is skipped");
        assert_eq!(sw.last().unwrap(), &("nord".to_owned(), true), "custom themes come after the built-in ones and are marked");
        assert!(sw[1..6].iter().all(|(_, custom)| !custom));
        let choices = m.entries.iter().find(|e| e.key == "candidate_theme").unwrap().choices.clone();
        assert_eq!(choices.last().unwrap(), &("nord".to_owned(), "北境".to_owned()));

        assert_eq!(m.set_value("candidate_theme", "nord"), vec![Effect::Applied]);
        assert_eq!(file(dir.path(), "candidate-theme").as_deref(), Some("nord\n"));
        assert_eq!(m.set_value("candidate_scheme", "dark"), vec![Effect::Applied]);
        let palette = serde_json::from_str::<Value>(&m.panel_theme_json()).unwrap();
        assert_eq!(palette["paper"].as_str(), Some("#2e3440"), "the panel recolors with the custom theme");
        assert_eq!(model_in(dir.path(), &[]).value("candidate_theme"), Some("nord"), "a fresh panel reads it back");

        std::fs::remove_file(themes.join("nord.json")).unwrap();
        assert!(m.refresh_themes(), "a removed file is noticed");
        assert_eq!(swatch_values(&m).len(), 6);
        assert_eq!(m.value("candidate_theme"), Some("system"), "a theme whose file is gone falls back to follow-system");
    }

    #[test]
    fn the_theme_library_installs_uses_and_removes_a_theme_of_the_site() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[]);
        let store = |m: &Model| serde_json::from_str::<Value>(m.values_json()[theme_store_panel::KEY].as_str().unwrap()).unwrap();
        assert_eq!(store(&m)["phase"], "idle", "nothing is downloaded when the panel opens");
        let (effects, changed) = m.theme_store_install("wechat", true);
        assert!(effects.is_empty() && !changed && m.failed(), "nothing to install before the list is downloaded");

        assert!(m.theme_store_begin());
        let index = pinshuo_config::theme_index::parse(
            r##"{"format": "pinshuo-theme-index", "version": 1, "themes": [
                {"id": "wechat", "nameEn": "WeChat", "hue": "green", "theme": {"name": "微信", "dark": {"surface": "#191919", "text": "#e8eae8", "accent": "#2aae67"}, "light": {"surface": "#f5f7f5", "text": "#191919", "accent": "#07c160"}}}
            ]}"##,
        )
        .unwrap();
        let text = index.get("wechat").unwrap().file_text();
        m.theme_store_loaded(Ok((index, "file:///index.json".into())));
        assert_eq!(store(&m)["themes"][0]["status"], "available");

        let (effects, changed) = m.theme_store_install("wechat", true);
        assert!(changed, "the theme row gains a tile");
        assert!(effects.contains(&Effect::Applied));
        assert_eq!(std::fs::read_to_string(dir.path().join("themes/wechat.json")).unwrap(), text, "the site's file, byte for byte");
        assert_eq!(m.value("candidate_theme"), Some("wechat"));
        assert_eq!(file(dir.path(), "candidate-theme").as_deref(), Some("wechat\n"));
        let tile = store(&m)["themes"][0].clone();
        assert_eq!((tile["status"].as_str(), tile["current"].as_bool()), (Some("installed"), Some(true)));

        let (_, changed) = m.theme_store_remove("wechat");
        assert!(changed);
        assert!(!dir.path().join("themes/wechat.json").exists());
        assert_eq!(m.value("candidate_theme"), Some("system"), "the removed theme no longer colours the card");
        assert_eq!(store(&m)["themes"][0]["status"], "available");
        let (_, changed) = m.theme_store_remove("dai");
        assert!(!changed && m.failed(), "built-in themes cannot be deleted");
    }

    #[test]
    fn candidate_ui_defaults_to_custom_and_writes_the_file_the_frontend_reads() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[]);
        assert_eq!(m.value("candidate_ui"), Some("custom"), "no file: Pinshuo's own candidate card");
        assert_eq!(m.set_value("candidate_ui", "system"), vec![Effect::Applied]);
        assert_eq!(file(dir.path(), "candidate-ui").as_deref(), Some("system\n"));
        assert_eq!(m.value("candidate_ui"), Some("system"));
        assert_eq!(m.set_value("candidate_ui", "custom"), vec![Effect::Applied]);
        assert_eq!(file(dir.path(), "candidate-ui").as_deref(), Some("custom\n"));
        assert!(m.set_value("candidate_ui", "native").is_empty(), "an unknown value writes nothing");
        assert_eq!(file(dir.path(), "candidate-ui").as_deref(), Some("custom\n"));
        // The file contains unrecognized content: use the default.
        std::fs::write(dir.path().join("candidate-ui"), "garbage\n").unwrap();
        assert_eq!(model_in(dir.path(), &[]).value("candidate_ui"), Some("custom"));
        std::fs::write(dir.path().join("candidate-ui"), "system\n").unwrap();
        assert_eq!(model_in(dir.path(), &[]).value("candidate_ui"), Some("system"));
    }

    #[test]
    fn stop_keys_are_written_as_a_list_of_at_most_nine_beside_the_voice_key() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[]);
        assert_eq!(m.value("stop_keys"), Some("Return"));
        assert_eq!(m.set_value("stop_keys", "Return,space"), vec![Effect::Applied]);
        assert_eq!(file(dir.path(), "voice-stop-keys").as_deref(), Some("Return,space\n"));
        assert_eq!(m.set_value("stop_keys", "none"), vec![Effect::Applied]);
        assert_eq!(m.value("stop_keys"), Some("none"));
        m.set_value("stop_keys", "F1,F2,F3,F4,F5,F6,F7,F8,F9,F10");
        assert!(m.failed() && m.notice().contains("10"), "{}", m.notice());
        assert_eq!(file(dir.path(), "voice-stop-keys").as_deref(), Some("none\n"), "a refused list is not written");
    }

    #[test]
    fn voice_key_is_chosen_from_the_list_and_written_where_the_frontends_read_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[]);
        assert_eq!(m.value("sc_voice_key"), Some("Alt_R"));
        assert_eq!(m.set_value("sc_voice_key", "Pause"), vec![Effect::Applied]);
        assert_eq!(file(dir.path(), "voice-key").as_deref(), Some("Pause\n"), "the file the frontend reads");
        assert_eq!(m.value("sc_voice_key"), Some("Pause"));
        assert_eq!(m.notice(), "已保存，下一次按键就生效", "the frontend rereads the key a second later; say so");
        assert!(!m.failed());
        assert_eq!(model_in(dir.path(), &[]).value("sc_voice_key"), Some("Pause"), "reopening the panel still shows it");
        // Every selectable key can be stored, and each is in a form the frontend recognizes (no whitespace).
        for (name, label) in VOICE_KEY_CHOICES {
            assert!(!name.contains(char::is_whitespace) && !label.is_empty());
            assert_eq!(m.set_value("sc_voice_key", name), vec![Effect::Applied], "{name}");
            assert_eq!(file(dir.path(), "voice-key"), Some(format!("{name}\n")));
        }
        // Other keys written by hand in the file: shown as-is, replaced when an item is chosen.
        std::fs::write(dir.path().join("voice-key"), "F14\n").unwrap();
        assert_eq!(model_in(dir.path(), &[]).value("sc_voice_key"), Some("F14"));
        // The shortcuts page lists the same row and edits the same file: a change on either page shows on both, and it can be made from either.
        assert_eq!(m.set_value("sc_voice_key", "Control_R"), vec![Effect::Applied]);
        assert_eq!((m.value("sc_voice_key"), m.value("sc_voice_key_ref")), (Some("Control_R"), Some("Control_R")));
        assert_eq!(m.set_value("sc_voice_key_ref", "Pause"), vec![Effect::Applied]);
        assert_eq!(file(dir.path(), "voice-key").as_deref(), Some("Pause\n"), "the same file the frontend reads");
        assert_eq!((m.value("sc_voice_key"), m.value("sc_voice_key_ref")), (Some("Pause"), Some("Pause")));
        assert_eq!(m.notice(), "已保存，下一次按键就生效");
        assert!(m.set_value("sc_voice_key_ref", "Esc").is_empty(), "a key outside the list is refused here as well");
        assert_eq!(file(dir.path(), "voice-key").as_deref(), Some("Pause\n"));
        let again = model_in(dir.path(), &[]);
        assert_eq!((again.value("sc_voice_key"), again.value("sc_voice_key_ref")), (Some("Pause"), Some("Pause")), "reopening shows it on both pages");
        // With the environment variable set, both rows show it, both are marked, and a choice on either is stored but does not change what is in effect.
        let mut env_m = model_in(dir.path(), &[("PINSHUO_VOICE_KEY", "F14")]);
        assert_eq!((env_m.value("sc_voice_key"), env_m.value("sc_voice_key_ref")), (Some("F14"), Some("F14")));
        assert!(env_m.is_overridden("sc_voice_key") && env_m.is_overridden("sc_voice_key_ref"));
        assert_eq!(env_m.set_value("sc_voice_key_ref", "Menu"), vec![Effect::Applied]);
        assert_eq!((env_m.value("sc_voice_key"), env_m.value("sc_voice_key_ref")), (Some("F14"), Some("F14")));
        // Other shortcuts are read-only.
        assert!(m.set_value("sc_voice_cancel", "Esc").is_empty());
    }

    #[test]
    fn voice_key_environment_variable_wins_over_the_chosen_key() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[("PINSHUO_VOICE_KEY", "Shift_R")]);
        assert_eq!(m.set_value("sc_voice_key", "Pause"), vec![Effect::Applied]);
        assert_eq!(file(dir.path(), "voice-key").as_deref(), Some("Pause\n"), "file still written");
        assert_eq!(m.value("sc_voice_key"), Some("Shift_R"), "the environment variable is still the effective one");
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
            ("config_dir", "/tmp"),   // read-only
            ("overrides", "x"),       // read-only
            ("sc_voice_key", "Esc"),  // not among the selectable keys
            ("sc_voice_key", "../x"),
            ("sc_voice_cancel", "Esc"),   // other shortcuts are read-only
            ("screens", "DP-1"),      // screens use their own interface
        ] {
            assert_eq!(m.set_value(key, value), Vec::<Effect>::new(), "{key}={value}");
        }
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "nothing was written");
        assert_eq!(m.notice(), "");
    }

    #[test]
    fn a_saved_value_does_not_replace_an_overriding_environment_value() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[("PINSHUO_VOICE_SIZE", "large")]);
        assert_eq!(m.set_value("size", "small"), vec![Effect::Applied]);
        assert_eq!(file(dir.path(), "voice-size").as_deref(), Some("small\n"), "file still written");
        assert_eq!(m.value("size"), Some("large"), "the environment variable is still the effective one");
        assert!(m.is_overridden("size"));
    }

    #[test]
    fn a_failed_write_says_so_and_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("file");
        std::fs::write(&blocker, "x").unwrap();
        let mut m = Model::new(Some(blocker.join("sub")), Env::new(), true); // the parent of the config folder is a file: cannot be created
        assert_eq!(m.set_value("size", "large"), Vec::<Effect>::new());
        assert!(m.failed());
        assert!(m.notice().starts_with("保存失败："), "{}", m.notice());
        assert_eq!(m.value("size"), Some("small"), "value unchanged");
        // Same when there is no config folder.
        let mut none = Model::new(None, Env::new(), true);
        assert!(none.set_value("position", "middle").is_empty());
        assert!(none.failed());
        // The next success restores the hint.
        let ok = tempfile::tempdir().unwrap();
        let mut good = Model::new(Some(ok.path().to_path_buf()), Env::new(), true);
        good.set_value("size", "medium");
        assert!(!good.failed());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn deployment_row_switches_through_a_terminal() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let paths = deployment_panel::Paths::resolve(Some(&home), None, None).unwrap();
        let mut m = model_in(dir.path(), &[]);
        let pages = pages();
        let maintenance = pages.iter().find(|p| p.id == "maintenance").unwrap();
        assert!(maintenance.groups.iter().any(|g| g.entries.iter().any(|e| e.control == Control::Deployment)), "the row is on the engine maintenance page");
        let value = |m: &Model| serde_json::from_str::<Value>(m.value(deployment_panel::KEY).unwrap()).unwrap();
        let find = |name: &str| (name == "konsole").then(|| PathBuf::from("/usr/bin/konsole"));

        // No paths at all: no switch, and the button is refused without starting anything.
        assert_eq!(value(&m)["available"], false);
        let effects = m.deployment_switch("host", "KDE", find, |_| panic!("nothing to start"));
        assert!(effects.is_empty() && m.failed());

        // The install script's copy and config are there: container mode, the button opens Konsole running the script.
        std::fs::create_dir_all(paths.installer.parent().unwrap()).unwrap();
        std::fs::write(&paths.installer, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&paths.installer, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::create_dir_all(paths.config.parent().unwrap()).unwrap();
        std::fs::write(&paths.config, "MODE=container\n").unwrap();
        m.set_deployment_paths(Some(paths.clone()));
        assert_eq!(value(&m)["available"], true);
        assert_eq!(value(&m)["target"], "host");

        assert!(m.deployment_switch("container", "KDE", find, |_| panic!("already container")).is_empty());
        assert_eq!(m.notice(), "现在已经是容器");
        assert!(m.deployment_switch("podman", "KDE", find, |_| panic!("bad word")).is_empty());
        assert!(m.failed());
        assert!(m.deployment_switch("host", "KDE", |_| None, |_| panic!("no terminal")).is_empty());
        assert!(m.notice().contains("install --mode host --with-ui"), "without a terminal the notice gives the command: {}", m.notice());

        let started = std::cell::RefCell::new(Vec::new());
        m.deployment_switch("host", "KDE", find, |argv| {
            started.borrow_mut().extend(argv.iter().cloned());
            Ok(())
        });
        let argv = started.into_inner();
        assert_eq!(argv[0], "/usr/bin/konsole");
        assert_eq!(&argv[argv.len() - 5..], [paths.installer.to_string_lossy().as_ref(), "install", "--mode", "host", "--with-ui"]);
        assert!(!m.failed(), "{}", m.notice());
        assert!(m.notice().contains("konsole"));
        assert_eq!(value(&m)["launched"], "host");

        // A terminal that cannot start is reported, and the row does not claim a switch is running.
        let mut fresh = model_in(dir.path(), &[]);
        fresh.set_deployment_paths(Some(paths.clone()));
        fresh.deployment_switch("host", "KDE", find, |_| Err(std::io::Error::other("boom")));
        assert!(fresh.failed() && fresh.notice().contains("boom"));
        assert_eq!(value(&fresh)["launched"], "");

        // The script finished in the terminal: the next reload shows the new mode.
        std::fs::write(&paths.config, "MODE=host\n").unwrap();
        m.reload();
        assert_eq!(value(&m)["mode"], "host");
        assert_eq!(value(&m)["target"], "container");
    }

    #[test]
    fn reload_clears_the_notice_and_rereads_the_files() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[]);
        m.set_value("size", "large");
        assert_eq!(m.notice(), "已保存");
        std::fs::write(dir.path().join("voice-size"), "medium\n").unwrap(); // changed elsewhere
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
        let group = page.groups.iter().find(|g| g.title == "拼音引擎").expect("pinyin page has the \"拼音引擎\" group");
        let keys: Vec<&str> = group.entries.iter().map(|e| e.key.as_str()).collect();
        assert_eq!(keys, ["pinyin_engine_doubao", "pinyin_engine_sogou", "pinyin_engine_wanxiang", "pinyin_engine_xunfei"]);
        assert!(group.entries.iter().all(|e| e.control == Control::Switch && e.env == "PINSHUO_PINYIN_ENGINES"));
        assert_eq!(pinyin_on(&m), settings::PINYIN_ENGINE_IDS);
        // The speech switches are unaffected: different key, different file.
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
        assert_eq!(pinyin_on(&model_in(dir.path(), &[])), ["doubao", "wanxiang", "xunfei"], "reads back the same");
        assert_eq!(m.set_value("pinyin_engine_sogou", "on"), vec![Effect::Applied]);
        assert_eq!(file(dir.path(), "pinyin-engines").as_deref(), Some("doubao,sogou,wanxiang,xunfei\n"));
    }

    #[test]
    fn the_last_pinyin_engine_stays_on_and_the_environment_wins() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("pinyin-engines"), "wanxiang\n").unwrap();
        let mut m = model_in(dir.path(), &[]);
        assert!(m.set_value("pinyin_engine_wanxiang", "off").is_empty(), "no engine left; refused");
        assert!(m.failed());
        assert_eq!(file(dir.path(), "pinyin-engines").as_deref(), Some("wanxiang\n"));
        let mut env = model_in(dir.path(), &[("PINSHUO_PINYIN_ENGINES", "doubao+sogou")]);
        assert_eq!(pinyin_on(&env), ["doubao", "sogou"]);
        assert!(env.is_overridden("pinyin_engine_doubao"));
        assert!(env.set_value("pinyin_engine_xunfei", "on").is_empty(), "not written while the environment variable is set");
        assert!(env.notice().contains("PINSHUO_PINYIN_ENGINES"));
    }

    /// JSON for the profile cards on the pinyin page (the `pinyin_profile` item in `pages_json`).
    fn profile_cards(m: &Model) -> Vec<Value> {
        let pages = m.pages_json();
        let entry = pages
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|p| p["groups"].as_array().unwrap())
            .flat_map(|g| g["entries"].as_array().unwrap())
            .find(|e| e["key"] == "pinyin_profile")
            .expect("pinyin page has a profile item")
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
        assert_eq!(page.groups[1].title, "拼音引擎", "profiles are above the engine switches");
        let choices: Vec<&str> = page.groups[0].entries[0].choices.iter().map(|(v, _)| v.as_str()).collect();
        assert_eq!(choices, ["balanced", "quality", "page", "fast", "single"]);
        // No preference (= the Gateway uses all engines): not any profile.
        assert_eq!(m.value("pinyin_profile"), Some("custom"));
    }

    #[test]
    fn choosing_a_profile_writes_its_engines_and_moves_the_switches_even_when_gateway_lacks_some() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[]);
        // The Gateway registers only Doubao and Wanxiang: none of the three engines in the balanced profile is present, but it can still be chosen.
        assert!(m.set_pinyin_engines(ids(&["doubao", "wanxiang"])));
        assert_eq!(m.set_value("pinyin_profile", "balanced"), vec![Effect::Applied]);
        assert_eq!(file(dir.path(), "pinyin-engines").as_deref(), Some("rime-frost,libime,qqpinyin\n"));
        assert_eq!(m.value("pinyin_profile"), Some("balanced"));
        assert_eq!(m.value("pinyin_engine_doubao"), Some("off"));
        assert_eq!(m.value("pinyin_engine_wanxiang"), Some("off"));
        assert_eq!(m.notice(), "已保存");
        assert!(!m.failed());
        assert_eq!(model_in(dir.path(), &[]).value("pinyin_profile"), Some("balanced"), "reads back the same");

        // Switching replaces the whole list; the original is not kept.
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
        assert_eq!(m.value("pinyin_profile"), Some("quality"), "adding Wanxiang gives exactly the quality profile");
        m.set_value("pinyin_engine_libime", "off");
        assert_eq!(m.value("pinyin_profile"), Some("custom"));
        m.set_value("pinyin_engine_libime", "on");
        assert_eq!(m.value("pinyin_profile"), Some("quality"));
    }

    #[test]
    fn the_environment_decides_over_a_profile_and_unknown_profiles_write_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mut env = model_in(dir.path(), &[("PINSHUO_PINYIN_ENGINES", "libime+rime-frost+qqpinyin")]);
        assert_eq!(env.value("pinyin_profile"), Some("balanced"), "the environment variable list is accepted too");
        assert!(env.is_overridden("pinyin_profile"));
        assert!(env.set_value("pinyin_profile", "fast").is_empty());
        assert!(env.failed());
        assert!(env.notice().contains("PINSHUO_PINYIN_ENGINES"));
        assert!(file(dir.path(), "pinyin-engines").is_none());

        let mut m = model_in(dir.path(), &[]);
        assert!(m.set_value("pinyin_profile", "nonexistent").is_empty());
        assert!(m.set_value("pinyin_profile", "custom").is_empty(), "custom is only a display value and cannot be chosen");
        assert!(file(dir.path(), "pinyin-engines").is_none());
    }

    #[test]
    fn cards_name_the_missing_engines_only_after_the_gateway_has_reported_its_backends() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[]);
        let before = profile_cards(&m);
        assert!(before.iter().all(|c| c["status"] == "unknown"), "Gateway not connected yet: not known whether anything is missing");

        m.set_pinyin_engines(ids(&["rime-frost", "libime", "wanxiang"]));
        let after = profile_cards(&m);
        let card = |id: &str| after.iter().find(|c| c["id"] == id).unwrap();
        assert_eq!(card("balanced")["status"], "missing");
        assert_eq!(card("balanced")["missing"], json!(["QQ拼音"]));
        assert_eq!(card("single")["status"], "ready");
        assert_eq!(card("quality")["overLimit"], true);

        // If the list the Gateway reports happens to match the fixed list, still record that it is connected.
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
        assert!(!m.set_pinyin_engines(vec![]), "an empty list changes nothing");
        assert!(m.set_pinyin_engines(ids(&["doubao", "mystery"])));
        assert!(!m.set_pinyin_engines(ids(&["doubao", "mystery"])), "unchanged, so no rebuild");
        let keys: Vec<&str> = m.entries.iter().filter(|e| e.key.starts_with("pinyin_engine_")).map(|e| e.key.as_str()).collect();
        assert_eq!(keys, ["pinyin_engine_doubao", "pinyin_engine_mystery"]);
        assert_eq!(m.value("pinyin_engine_sogou"), None, "a backend not in the Gateway has no switch");
        assert_eq!(m.value("engine_sensevoice"), Some("on"), "the speech switches are still there");
        std::fs::write(dir.path().join("pinyin-engines"), "doubao,ghost\n").unwrap();
        m.reload();
        m.set_value("pinyin_engine_mystery", "on");
        assert_eq!(file(dir.path(), "pinyin-engines").as_deref(), Some("doubao,mystery,ghost\n"), "unknown ids stay at the end");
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
        assert_eq!(toggle_screen("", &rows, 2), "HDMI-A-1", "added by name; still the same screen after the port changes");
        assert_eq!(toggle_screen("HDMI-A-1", &rows, 1), "HDMI-A-1,DP-1");
        assert_eq!(toggle_screen("HDMI-A-1,DP-1", &rows, 2), "DP-1", "clicking a selected one removes it");
        assert_eq!(toggle_screen("2,3", &rows, 2), "3", "a number also counts as clicking it");
        assert_eq!(toggle_screen("gone,DP-1", &rows, 3), "gone,DP-1,eDP-1", "unmatched items are kept");
        assert_eq!(toggle_screen("DP-1", &rows, 9), "DP-1", "no such screen: unchanged");
        assert_eq!(remove_token("a,b,c", 1), "a,c");
        assert_eq!(remove_token("a,b", 5), "a,b");
        let ranks = screen_ranks(&tokens("HDMI-A-1, 1, HDMI-A-1"), &rows);
        assert_eq!((ranks.get(&2), ranks.get(&1), ranks.get(&3)), (Some(&1), Some(&2), None), "takes the position of the first click on it");
    }

    #[test]
    fn preference_chips_show_names_and_mark_missing_screens() {
        let chips = preference_chips(&tokens("2, ghost, DP-1"), &rows());
        assert_eq!(chips[0], json!({"index": 0, "token": "2", "connected": true, "label": "HDMI-A-1"}), "a number reads as the screen name");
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
        assert!(!dir.path().join("voice-screen").exists(), "restore default: delete the file");
        assert_eq!(m.value("screens"), Some(""));
        // The speech panel reads the same thing.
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
        assert_eq!(real.screens_json(), json!([]), "not reported yet: no screens");
        real.set_connected_screens(rows.clone());
        assert_eq!(real.screens_json().as_array().unwrap().len(), 2);
        assert_eq!(real.screens_json()[1]["label"], "2  DP-2  2560×1440");
        assert_eq!(real.screens_json()[0]["label"], "1  eDP-1  1920×1080  （主屏）");
        let mut sample = Model::new(Some(dir.path().to_path_buf()), Env::new(), true);
        sample.set_connected_screens(rows);
        assert_eq!(sample.screens_json().as_array().unwrap().len(), 3, "three made-up screens");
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
        assert_eq!(speech_backends(&overview(Connected, backends.clone())), Some(ids(&["doubao", "sogou"])), "only speech-capable ones, de-duplicated; invalid ids dropped");
        assert_eq!(speech_backends(&overview(Unreachable, backends)), None, "Gateway offline: says nothing");
        assert_eq!(speech_backends(&overview(Connected, vec![])), None, "an old Gateway has no backend list");
        assert_eq!(speech_backends(&overview(Connected, vec![backend("wanxiang", &[Pinyin])])), None, "no speech backends");
        let mut by_engine = backend("", &[Speech]);
        by_engine.engine_id = "qwen".into();
        assert_eq!(speech_backends(&overview(Connected, vec![by_engine])), Some(ids(&["qwen"])), "without a backend id, the engine identifier is used");
    }

    #[test]
    fn the_engine_switches_follow_the_gateway_and_keep_the_preference_file_intact() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = model_in(dir.path(), &[]);
        assert!(!m.set_engines(vec![]), "an empty list changes nothing");
        assert!(m.set_engines(ids(&["doubao", "sogou", "mystery"])));
        assert!(!m.set_engines(ids(&["doubao", "sogou", "mystery"])), "unchanged, so no rebuild");
        let keys: Vec<&str> = m.entries.iter().filter(|e| e.key.starts_with("engine_")).map(|e| e.key.as_str()).collect();
        assert_eq!(keys, ["engine_doubao", "engine_sogou", "engine_mystery"]);
        assert_eq!(m.value("engine_sogou"), Some("on"), "no preference: all on");
        assert_eq!(m.value("engine_xunfei"), None, "an engine not in the Gateway has no switch");
        assert!(m.set_value("engine_xunfei", "on").is_empty(), "a nonexistent switch is not processed");
        assert!(file(dir.path(), "speech-engines").is_none());

        // The user's existing preference file (old name local = sensevoice) has no sogou: sogou is off on the panel; when turned on it is written back, and other ids are kept as-is.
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
        assert_eq!(entries[1]["color"], engines::describe("mystery").1, "newly registered engines also take a color from the 20-color palette by name hash");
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
        assert_eq!(m.value("sc_pinyin_digit"), Some("1–5"), "pinyin word choice is 1 to 5 (page size 5)");
        assert_eq!(m.value("sc_settings_search"), Some("Ctrl+F / /"));
        // The "hold to talk" key is listed here as an editable row (the same setting as Lifecycle -> Captured).
        assert_eq!(m.value("sc_voice_key_ref"), Some("Alt_R"));
        let with_choices: Vec<&str> = page.groups.iter().flat_map(|g| &g.entries).filter(|e| !e.choices.is_empty()).map(|e| e.key.as_str()).collect();
        assert_eq!(with_choices, ["sc_voice_key_ref"], "only the hold-to-talk key can be changed on the shortcuts page; the other rows are read-only");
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
        assert_eq!(snapshot_dir_from(&args(&["--settings-snapshot=/out2"]), Some("/env")), Some(PathBuf::from("/out2")), "the argument takes precedence");
        assert_eq!(snapshot_dir_from(&args(&[]), Some("/env")), Some(PathBuf::from("/env")));
        assert_eq!(snapshot_dir_from(&args(&[]), Some("")), None);
        assert_eq!(snapshot_dir_from(&args(&["--settings-snapshot"]), None), None, "a missing directory does not count");
        assert_eq!(snapshot_dir_from(&args(&["--list-screens"]), None), None);
        assert!(sample_screens_from(&args(&["--sample-screens"]), None));
        assert!(sample_screens_from(&args(&[]), Some("1")));
        assert!(!sample_screens_from(&args(&[]), Some("")));
        assert!(!sample_screens_from(&args(&[]), None));
    }

    // ---- Speech engine switches ----

    /// The engine switches currently open (in fixed order).
    fn engines_on(m: &Model) -> Vec<&'static str> {
        settings::SPEECH_ENGINE_IDS.iter().copied().filter(|id| m.value(&format!("engine_{id}")) == Some("on")).collect()
    }

    fn engine_file(dir: &Path) -> Option<String> {
        file(dir, "speech-engines")
    }

    #[test]
    fn engine_switches_sit_in_their_own_group_with_the_engine_colors() {
        let lifecycle = pages().into_iter().find(|p| p.id == "lifecycle").unwrap();
        let group = lifecycle.groups.iter().find(|g| g.title == "识别引擎").expect("lifecycle page has the 识别引擎 group");
        assert_eq!(group.stage, "recognizing");
        assert!(group.note.contains("至少留一个") && group.note.contains("没列出的引擎，打开了也不会出现") && group.note.contains("连不上 Gateway 时"));
        let ids: Vec<&str> = group.entries.iter().map(|e| e.key.strip_prefix("engine_").unwrap()).collect();
        assert_eq!(ids, settings::SPEECH_ENGINE_IDS, "no Gateway backends: six switches in fixed order");
        for e in &group.entries {
            let id = e.key.strip_prefix("engine_").unwrap();
            assert_eq!((e.control, e.env), (Control::Switch, "PINSHUO_SPEECH_ENGINES"), "{}", e.key);
            assert_eq!(e.color, engines::describe(id).1, "{id}: color comes from engines.rs (its multi-engine channel)");
            assert_ne!(e.color, engines::NEUTRAL, "{id} should have a preset palette color, not neutral gray");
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
        assert_eq!(m.value("engine_ghost"), None, "an unknown id has no switch");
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
        assert_eq!(engine_file(dir.path()).as_deref(), Some("doubao,xunfei,sensevoice,azure,qwen,funasr\n"), "all on is written too, equivalent to no preference");
        assert_eq!(engines_on(&model_in(dir.path(), &[])), settings::SPEECH_ENGINE_IDS, "reads back the same");
    }

    #[test]
    fn switches_add_and_remove_in_the_fixed_order() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("speech-engines"), "funasr\n").unwrap();
        let mut m = model_in(dir.path(), &[]);
        m.set_value("engine_doubao", "on");
        assert_eq!(engine_file(dir.path()).as_deref(), Some("doubao,funasr\n"), "written in fixed order");
        m.set_value("engine_funasr", "off");
        assert_eq!(engine_file(dir.path()).as_deref(), Some("doubao\n"));
        assert_eq!(engines_on(&m), ["doubao"]);
    }

    #[test]
    fn continuous_recording_follows_the_engine_list_until_it_gets_its_own() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("speech-engines"), "doubao,sensevoice\n").unwrap();
        let mut m = model_in(dir.path(), &[]);
        assert_eq!((m.value("continuous_engines_own"), m.value("continuous_engine_doubao"), m.value("continuous_engine_azure")), (Some("off"), Some("on"), Some("off")));
        // Following: a change to the hold list shows here too.
        m.set_value("engine_azure", "on");
        assert_eq!(m.value("continuous_engine_azure"), Some("on"));
        // The first change writes its own file and leaves the hold list alone.
        assert_eq!(m.set_value("continuous_engine_doubao", "off"), vec![Effect::Applied]);
        assert_eq!(file(dir.path(), "speech-engines-continuous").as_deref(), Some("sensevoice,azure\n"));
        assert_eq!(file(dir.path(), "speech-engines").as_deref(), Some("doubao,sensevoice,azure\n"));
        assert_eq!((m.value("continuous_engines_own"), m.value("engine_doubao")), (Some("on"), Some("on")));
        m.set_value("continuous_engine_sensevoice", "off");
        assert!(m.set_value("continuous_engine_azure", "off").is_empty(), "no engine left; refused");
        // Switching the own list off goes back to following.
        assert_eq!(m.set_value("continuous_engines_own", "off"), vec![Effect::Applied]);
        assert!(file(dir.path(), "speech-engines-continuous").is_none());
        assert_eq!((m.value("continuous_engine_doubao"), m.value("continuous_engine_azure")), (Some("on"), Some("on")));
        // Switching it on starts from what is used now.
        assert_eq!(m.set_value("continuous_engines_own", "on"), vec![Effect::Applied]);
        assert_eq!(file(dir.path(), "speech-engines-continuous").as_deref(), Some("doubao,sensevoice,azure\n"));
    }

    #[test]
    fn the_last_engine_cannot_be_turned_off() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("speech-engines"), "doubao\n").unwrap();
        let mut m = model_in(dir.path(), &[]);
        assert!(m.set_value("engine_doubao", "off").is_empty(), "no engine left; refused");
        assert!(m.failed());
        assert_eq!(m.notice(), "至少留一路识别引擎；要关掉这一路，先打开别的");
        assert_eq!(engine_file(dir.path()).as_deref(), Some("doubao\n"), "file unchanged");
        assert_eq!(engines_on(&m), ["doubao"], "the switch is still on");
        // Turn another one on first, then this one can be turned off; a successful change after a refusal clears the red status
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
        assert_eq!(m.set_value("engine_doubao", "off"), vec![Effect::Applied], "ghost still there, list not empty");
        assert_eq!(engine_file(dir.path()).as_deref(), Some("ghost\n"));
        assert!(engines_on(&m).is_empty(), "no known switch is on");
    }

    #[test]
    fn the_environment_decides_the_engines_and_the_switches_say_so() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("speech-engines"), "doubao\n").unwrap();
        let mut m = model_in(dir.path(), &[("PINSHUO_SPEECH_ENGINES", " sensevoice+azure ")]);
        assert_eq!(engines_on(&m), ["sensevoice", "azure"], "the file is overridden by the environment variable");
        for id in settings::SPEECH_ENGINE_IDS {
            assert!(m.is_overridden(&format!("engine_{id}")), "{id} shows it comes from an environment variable");
        }
        assert_eq!(m.value("overrides"), Some("PINSHUO_SPEECH_ENGINES=sensevoice+azure"), "the same variable is listed on one line");
        assert!(m.set_value("engine_qwen", "on").is_empty(), "not written while the environment variable is set");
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
        assert_eq!(std::fs::read_dir(&base).unwrap().count(), 1, "no temporary file left behind");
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
        assert_eq!(m.value("engine_xunfei"), Some("on"), "value unchanged");
    }
}

/// End-to-end test of snapshot mode: really starts the helper process (offscreen, software rendering); `--settings-snapshot` makes the settings window render each page, a search and one change,
/// checks the written state (JSON), the PNGs and the settings that landed in files. When PINSHUO_UI_TEST_SHOTS is set, the PNGs are kept in `$PINSHUO_UI_TEST_SHOTS/settings/` (`run-in-container.sh shots`).
/// The executable under test is target/debug/pinshuo-ui, so run cargo build before cargo test.
#[cfg(test)]
mod snapshot_tests {
    use super::*;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    /// The helper process's listen address: on Unix, a socket file in the temp directory; on Windows, a named pipe name with the process id.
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
        assert!(path.exists(), "cannot find {}; run cargo build first", path.display());
        path
    }

    /// (width, height, bytes per pixel, pixels).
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

    /// Number of pixels in the image matching a color, limited to the area x < x_max.
    fn count(path: &Path, rgb: (u8, u8, u8), x_max: usize) -> usize {
        let (w, _h, ch, bytes) = decode(path);
        bytes.chunks(ch).enumerate().filter(|(i, px)| i % w < x_max && near(px, rgb)).count()
    }

    fn pixel(path: &Path, x: usize, y: usize) -> Vec<u8> {
        let (w, _h, ch, bytes) = decode(path);
        bytes[(y * w + x) * ch..(y * w + x + 1) * ch].to_vec()
    }

    /// The panel's colors for a theme and light/dark: the test measures pixels against what the theme system says, not against constants.
    fn palette(theme_id: &str, scheme: i32) -> Value {
        let o = theme::Overrides { card_theme: theme::builtin_theme(theme_id), card_scheme: scheme, ..theme::Overrides::default() };
        theme::panel_palette(&theme::compute(&theme::System::default(), &o))
    }

    fn rgb(p: &Value, key: &str) -> (u8, u8, u8) {
        let hex = p[key].as_str().unwrap();
        let v = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).unwrap();
        (v(1), v(3), v(5))
    }

    /// The theme the snapshot configures (indigo, light); `INK` and the others are its panel colors.
    const TEST_THEME: (&str, &str, i32) = ("indigo", "light", 1);
    fn test_color(key: &str) -> (u8, u8, u8) {
        rgb(&palette(TEST_THEME.0, TEST_THEME.2), key)
    }

    fn state(dir: &Path, name: &str) -> Value {
        let text = std::fs::read_to_string(dir.join(format!("{name}.json"))).unwrap_or_else(|e| panic!("no {name}.json: {e}"));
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
        // Clear first: leaving the last image would let the "rendered" check pass without waiting for this render.
        let _ = std::fs::remove_dir_all(&out);
        let cfg = out.join("config");
        std::fs::create_dir_all(&cfg).unwrap();
        // Engines: Doubao and Azure on, Xunfei etc. off; the file also has one unknown id configured in the Gateway (kept, but gets no switch)
        for (name, text) in [("candidate-theme", format!("{}\n", TEST_THEME.0)), ("candidate-scheme", format!("{}\n", TEST_THEME.1))] {
            std::fs::write(cfg.join(name), text).unwrap();
        }
        for (name, text) in [("voice-position", "lower-middle\n"), ("voice-screen", "HDMI-A-1,ghost\n"), ("voice-sound-style", "bell\n"), ("voice-sound-volume", "high\n"), ("voice-sound-done", "off\n"), ("speech-engines", "doubao,azure,ghost\n")] {
            std::fs::write(cfg.join(name), text).unwrap();
        }
        // Vocabulary: snapshot mode reads and writes <snapshot dir>/vocabulary/. Taijie's hotwords (with pinyin) and terms in two files must all be read by the panel.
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
        // Pictures for the gallery page: bigger than a thumbnail, so the thumbnails are really made. The snapshot adds them through the page's own invocables.
        let samples = out.join("samples");
        std::fs::create_dir_all(&samples).unwrap();
        for (name, rgb) in [("cat", [230u8, 160, 60]), ("dog", [90, 140, 200]), ("fish", [60, 170, 120])] {
            let mut data = Vec::new();
            let mut enc = png::Encoder::new(&mut data, 320, 240);
            enc.set_color(png::ColorType::Rgb);
            enc.set_depth(png::BitDepth::Eight);
            let mut w = enc.write_header().unwrap();
            w.write_image_data(&(0..320 * 240).flat_map(|_| rgb).collect::<Vec<u8>>()).unwrap();
            drop(w);
            std::fs::write(samples.join(format!("{name}.png")), data).unwrap();
        }
        let xdg = tmp.path().join("xdg"); // config directory read by the other parts of the helper process (toolbar), kept separate from the real one
        // The theme library's index (decision 0075): two themes of the site, one green.
        let theme_index = out.join("theme-index.json");
        std::fs::write(
            &theme_index,
            r##"{"format": "pinshuo-theme-index", "version": 1, "site": "https://rime-themes.hagicode.com", "themes": [
                {"id": "wechat", "nameEn": "WeChat", "hue": "green", "author": "Pinshuo", "license": "MIT", "theme": {"name": "微信", "dark": {"surface": "#191919", "text": "#e8eae8", "accent": "#2aae67"}, "light": {"surface": "#f5f7f5", "text": "#191919", "accent": "#07c160"}}},
                {"id": "qq", "nameEn": "QQ", "hue": "blue", "author": "Pinshuo", "license": "MIT", "theme": {"name": "QQ", "dark": {"surface": "#141a22", "text": "#e6edf5", "accent": "#3aa0ff"}, "light": {"surface": "#f3f7fb", "text": "#141a22", "accent": "#0b7ad6"}}}
            ]}"##,
        )
        .unwrap();
        // The deployment row (decision 0076): snapshot mode looks for the install script under <snapshot dir>/home, so a stand-in there gives the row its button.
        {
            use std::os::unix::fs::PermissionsExt;
            let installer = out.join("home/.local/bin/pinshuo-install");
            std::fs::create_dir_all(installer.parent().unwrap()).unwrap();
            std::fs::write(&installer, "#!/bin/sh\nexit 1\n").unwrap();
            std::fs::set_permissions(&installer, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::create_dir_all(out.join("home/.config/pinshuo-install")).unwrap();
            std::fs::write(out.join("home/.config/pinshuo-install/config"), "MODE=container\n").unwrap();
        }
        let log = std::fs::File::create(out.join("stderr.log")).unwrap();
        let mut child = Command::new(app_binary())
            .arg("--listen")
            .arg(listen_address(tmp.path()))
            .arg("--settings-snapshot")
            .arg(&out)
            .arg("--sample-screens")
            .env("XDG_CONFIG_HOME", &xdg)
            .env("APPDATA", &xdg)
            .env("PINSHUO_VOICE_SIZE", "medium") // one environment variable override: the "from environment variable" hint
            .env_remove("PINSHUO_VOICE_SOUND")
            .env_remove("PINSHUO_VOICE_POSITION")
            .env_remove("PINSHUO_VOICE_SCREENS")
            .env_remove("PINSHUO_VOICE_KEY")
            .env_remove("PINSHUO_SPEECH_ENGINES")
            .env_remove("PINSHUO_PINYIN_ENGINES")
            .env_remove("PINSHUO_VOCABULARY_DIR")
            .env_remove("PINSHUO_IMAGES_DIR")
            .env(pinshuo_config::theme_index::INDEX_URL_ENV, &theme_index) // the theme library reads a local index: snapshots never touch the network
            .env("PINSHUO_UI_SAMPLE_PINYIN_BACKENDS", "doubao,wanxiang,rime-frost,libime") // the Gateway registers only these four engines; QQ拼音 is missing
            .stdin(Stdio::null())
            .stderr(log)
            .spawn()
            .expect("cannot start pinshuo-ui");
        let deadline = Instant::now() + Duration::from_secs(300);
        let done = out.join("done");
        while !done.exists() {
            if let Some(status) = child.try_wait().unwrap() {
                panic!("helper process exited early ({status}): {}", std::fs::read_to_string(out.join("stderr.log")).unwrap_or_default());
            }
            assert!(Instant::now() < deadline, "snapshot did not finish within 300 seconds: {:?}", std::fs::read_dir(&out).unwrap().map(|e| e.unwrap().file_name()).collect::<Vec<_>>());
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = child.kill();
        let _ = child.wait();

        // QML had no errors: binding loops, type errors, undefined names... would all appear in the log with file name and line number.
        let stderr = std::fs::read_to_string(out.join("stderr.log")).unwrap_or_default();
        let bad: Vec<&str> = stderr.lines().filter(|l| l.contains("SettingsPanel.qml") || l.contains("GalleryEditor.qml")).collect();
        assert!(bad.is_empty(), "the settings panel's QML has warnings or errors:\n{}", bad.join("\n"));

        // Every step has a PNG and state.
        let steps = [
            "settings",
            "settings-pinyin",
            "settings-images",
            "settings-images-edited",
            "settings-images-refused",
            "settings-maintenance",
            "settings-toolbar",
            "settings-shortcuts",
            "settings-general",
            "settings-lifecycle-captured",
            "settings-lifecycle-selecting",
            "settings-lifecycle-finalizing",
            "settings-lifecycle-vocab",
            "settings-lifecycle-postprocess",
            "settings-lifecycle-translate",
            "settings-lifecycle-suffix",
            "settings-lifecycle-committed",
            "settings-lifecycle-appearance",
            "settings-lifecycle-full",
            "settings-shortcuts-full",
            "settings-pinyin-full",
            "settings-pinyin-profile",
            "settings-pinyin-composing",
            "settings-pinyin-committed",
            "settings-pinyin-decision-log",
            "settings-pinyin-outcome-stats",
            "settings-pinyin-edited",
            "settings-search",
            "settings-empty",
            "settings-edited",
            "settings-vocabulary-edited",
            "settings-vocabulary-refused",
            "settings-vocabulary-bulk",
        ];
        for name in steps {
            let png = out.join(format!("{name}.png"));
            let (w, h, ch, bytes) = decode(&png);
            let st = state(&out, name);
            assert_eq!((w as u64, h as u64), (st["width"].as_u64().unwrap(), st["height"].as_u64().unwrap()), "{name}: image size equals the window size");
            assert!(w >= 780 && h >= 620, "{name}:{w}x{h}");
            // The left is the sidebar color; the blank area outside the card on the right is the page background, not a blank or all-black image.
            assert!(near(&pixel(&png, 4, 4), test_color("side")), "{name}: sidebar background {:?}", pixel(&png, 4, 4));
            assert!(near(&pixel(&png, w - 16, 4), test_color("paper")), "{name}: page background (the space right of the card) {:?}", pixel(&png, w - 16, 4));
            let distinct: std::collections::HashSet<&[u8]> = bytes.chunks(ch).collect();
            assert!(distinct.len() > 20, "{name}: too few colors, looks like a blank image ({})", distinct.len());
        }

        // Engine maintenance: the scheduled restarts and, on Linux, the deployment row with its button (the stand-in installer above).
        let maintenance = state(&out, "settings-maintenance");
        assert_eq!(group_titles(&maintenance), ["定时重启", "运行指标", "部署方式"]);
        let deployment: Value = serde_json::from_str(maintenance["values"][deployment_panel::KEY].as_str().unwrap()).unwrap();
        assert_eq!((deployment["available"].as_bool(), deployment["mode"].as_str(), deployment["target"].as_str()), (Some(true), Some("container"), Some("host")), "{deployment}");

        // First page: lifecycle overview.
        let first = state(&out, "settings");
        assert_eq!(first["page"], "lifecycle");
        assert_eq!(first["stage"], "overview");
        assert_eq!(
            group_titles(&first),
            ["采集 · Captured", "音频留存", "识别引擎", "短按录音引擎", "归并投票 · Merging", "语音热词", "语音术语", "词表文件", "选择 · Selecting", "决策导出", "评测语料", "定稿 · Finalizing", "定稿后处理链 · Finalizing", "语音翻译 · Translation", "上屏 · Committed", "上屏小尾巴", "结局统计", "外观", "位置", "提示音音色与音量"]
        );
        assert!(rows(&first).contains(&"sc_voice_key".to_owned()));
        assert!(rows(&first).contains(&"translate_direction".to_owned()));
        assert!(rows(&first).contains(&"tap_audio_retention".to_owned()));
        assert!(rows(&first).contains(&"tap_decision_log".to_owned()));
        assert!(rows(&first).contains(&"postprocess_enabled".to_owned()));
        assert!(rows(&first).contains(&"suffix_enabled".to_owned()));
        let v = &first["values"];
        assert_eq!((v["size"].as_str(), v["position"].as_str(), v["sound_style"].as_str(), v["sound_volume"].as_str()), (Some("medium"), Some("lower-middle"), Some("bell"), Some("high")), "values read from the file and the environment variable");
        assert_eq!((v["sound_start"].as_str(), v["sound_done"].as_str()), (Some("on"), Some("off")));
        let engines_on: Vec<&str> = ["doubao", "xunfei", "sensevoice", "azure", "qwen", "funasr"].into_iter().filter(|id| v[format!("engine_{id}")] == "on").collect();
        assert_eq!(engines_on, ["doubao", "azure"], "speech-engines file: Doubao and Azure on, ghost has no switch");
        assert!(first["overrides"].get("engine_doubao").is_none(), "set by the file, not the environment variable");
        assert!(first["overrides"].get("size").is_some() && first["overrides"].get("position").is_none(), "only values set by the environment variable count as overrides");
        let screens = first["screens"].as_array().unwrap();
        assert_eq!(screens.iter().map(|s| s["name"].as_str().unwrap()).collect::<Vec<_>>(), ["DP-1", "HDMI-A-1", "eDP-1"], "three made-up screens");
        assert_eq!(screens.iter().map(|s| s["rank"].as_u64().unwrap()).collect::<Vec<_>>(), [0, 1, 0], "HDMI-A-1 ranks first in the priority order");
        assert_eq!(first["screenOrder"][0]["label"], "HDMI-A-1");
        assert_eq!(first["screenOrder"][1]["connected"], false, "unconnected items are kept and can be removed");
        assert!(first["contentHeight"].as_f64().unwrap() > first["viewHeight"].as_f64().unwrap(), "the lifecycle overview is taller than the window; it scrolls");
        // The selected page is an ink-colored block in the sidebar; while searching no page is selected.
        let ink_selected = count(&out.join("settings.png"), test_color("ink"), 188);
        let ink_searching = count(&out.join("settings-search.png"), test_color("ink"), 188);
        assert!(ink_selected > ink_searching + 4000, "sidebar ink pixels: selected {ink_selected}, searching {ink_searching}");
        // The page has cards (white background).
        assert!(count(&out.join("settings.png"), test_color("card"), 100_000) > 20_000, "card background");

        // Stage filtering: each stage shows only its own groups.
        let captured = state(&out, "settings-lifecycle-captured");
        assert_eq!((captured["stage"].as_str(), group_titles(&captured)), (Some("captured"), vec!["采集 · Captured".to_owned()]));
        let selecting = state(&out, "settings-lifecycle-selecting");
        assert_eq!((selecting["stage"].as_str(), group_titles(&selecting)), (Some("selecting"), vec!["选择 · Selecting".to_owned()]));
        let committed = state(&out, "settings-lifecycle-committed");
        assert_eq!((committed["stage"].as_str(), group_titles(&committed)), (Some("committed"), vec!["上屏 · Committed".to_owned()]));
        let appearance = state(&out, "settings-lifecycle-appearance");
        assert_eq!(group_titles(&appearance), ["外观", "位置", "提示音音色与音量"]);
        // A hook or tap position opens only its own settings; the stage position holds the stage's own.
        let own = |name: &str, stage: &str, titles: &[&str]| {
            let st = state(&out, name);
            assert_eq!((st["stage"].as_str(), group_titles(&st)), (Some(stage), titles.iter().map(|t| t.to_string()).collect::<Vec<_>>()), "{name}");
        };
        own("settings-lifecycle-finalizing", "finalizing", &["定稿 · Finalizing"]);
        own("settings-lifecycle-postprocess", "postprocess", &["定稿后处理链 · Finalizing"]);
        own("settings-lifecycle-translate", "translate", &["语音翻译 · Translation"]);
        own("settings-lifecycle-suffix", "suffix", &["上屏小尾巴"]);
        assert_eq!(rows(&state(&out, "settings-lifecycle-suffix")), ["suffix_enabled", "suffix_text", "suffix_blacklist", "suffix_option"]);
        assert_eq!(rows(&state(&out, "settings-lifecycle-translate")), ["translate_enabled", "translate_direction", "translate_directions", "translate_option", "translate_provider", "translate_azure_key", "translate_azure_region", "translate_azure_endpoint", "translate_google_endpoint", "translate_status"]);

        // The timeline: top to bottom in the order an utterance passes the positions. Translation and the tail are two consecutive positions with the Gateway | frontend boundary between them,
        // and the hooks that can be switched carry their switch on the timeline.
        let timeline = first["timeline"].as_array().unwrap();
        let order: Vec<&str> = timeline.iter().map(|n| n["id"].as_str().unwrap()).collect();
        assert_eq!(order, ["captured", "audio-retention", "recognizing", "merging", "vocab", "selecting", "decision-log", "eval-corpus", "finalizing", "postprocess", "translate", "boundary", "committed", "suffix", "outcome-stats"]);
        let (mut last_bottom, mut x0) = (-1.0_f64, None);
        for n in timeline {
            let (y, h, x) = (n["y"].as_f64().unwrap(), n["height"].as_f64().unwrap(), n["x"].as_f64().unwrap());
            assert!(y >= last_bottom - 0.5, "{}: starts at {y}, below the one before (ends {last_bottom})", n["id"]);
            assert!((x - *x0.get_or_insert(x)).abs() < 0.5, "{}: one vertical line, x {x}", n["id"]);
            last_bottom = y + h;
        }
        let node = |id: &str| timeline.iter().find(|n| n["id"] == id).unwrap();
        assert_eq!(timeline.iter().filter(|n| n["toggle"] == true).map(|n| n["id"].as_str().unwrap()).collect::<Vec<_>>(), ["audio-retention", "decision-log", "eval-corpus", "postprocess", "translate", "suffix", "outcome-stats"]);
        assert_eq!(first["lifeMode"], true);
        assert!(node("translate")["y"].as_f64().unwrap() < node("suffix")["y"].as_f64().unwrap(), "translation sits above the tail");
        // The overview has all stages and scrolls in a bounded window.
        let full = state(&out, "settings-lifecycle-full");
        assert!(full["contentHeight"].as_f64().unwrap() > 3000.0, "the full lifecycle overview lists every stage: {full}");

        // Pinyin page: profiles are at the top; with no preference it is "custom"; the balanced profile missing QQ拼音 can still be chosen, and the file holds the profile's whole list.
        let pinyin = state(&out, "settings-pinyin-full");
        assert_eq!(group_titles(&pinyin), ["方案", "拼音引擎", "候选整理", "候选窗", "上屏 · Committed", "决策导出", "结局统计"], "the colors moved to the general page; the overview lists every position of the timeline");
        assert_eq!(pinyin["lifeMode"], true, "the pinyin page is a timeline like the voice one");
        let pinyin_order: Vec<&str> = pinyin["timeline"].as_array().unwrap().iter().map(|n| n["id"].as_str().unwrap()).collect();
        assert_eq!(pinyin_order, ["composing", "committed", "decision-log", "outcome-stats"]);
        // Each position opens only its own settings; the editing stage holds the engines and the candidate window, the taps hold their switches (the same files as the voice taps).
        let own_pinyin = |name: &str, stage: &str, titles: &[&str], keys: &[&str]| {
            let st = state(&out, name);
            assert_eq!((st["stage"].as_str(), group_titles(&st)), (Some(stage), titles.iter().map(|t| t.to_string()).collect::<Vec<_>>()), "{name}");
            let want: Vec<String> = keys.iter().map(|k| k.to_string()).collect();
            assert_eq!(&rows(&st)[rows(&st).len() - want.len()..], &want[..], "{name}");
        };
        own_pinyin("settings-pinyin-composing", "composing", &["方案", "拼音引擎", "候选整理", "候选窗"], &["candidate_ui"]);
        own_pinyin("settings-pinyin-committed", "committed", &["上屏 · Committed"], &["pinyin_commit_info"]);
        own_pinyin("settings-pinyin-decision-log", "decision-log", &["决策导出"], &["pinyin_tap_decision_log"]);
        own_pinyin("settings-pinyin-outcome-stats", "outcome-stats", &["结局统计"], &["pinyin_tap_outcome_stats"]);
        // Either row of a tap is the same setting: switching the pinyin one off shows on the voice one too, and writes the one file.
        let edited = state(&out, "settings-pinyin-edited");
        assert_eq!((edited["values"]["pinyin_tap_outcome_stats"].as_str(), edited["values"]["tap_outcome_stats"].as_str()), (Some("off"), Some("off")), "{edited}");
        assert_eq!(std::fs::read_to_string(cfg.join("tap-outcome-stats")).unwrap().trim(), "off");
        let general = state(&out, "settings-general");
        assert_eq!(group_titles(&general), ["配色", "主题库", "文件", "环境变量"]);
        let store = |st: &Value| serde_json::from_str::<Value>(st["values"][theme_store_panel::KEY].as_str().unwrap()).unwrap();
        assert_eq!(store(&general)["phase"], "idle", "opening the panel downloads nothing");
        // The theme library: the button downloads the (local) index; a search by colour family and an install write the site's file and add a swatch.
        let loaded = store(&state(&out, "settings-theme-store"));
        assert_eq!((loaded["phase"].as_str(), loaded["total"].as_u64()), (Some("ready"), Some(2)), "{loaded}");
        let installed = state(&out, "settings-theme-store-installed");
        let after = store(&installed);
        assert_eq!((after["query"].as_str(), after["matched"].as_u64()), (Some("绿"), Some(1)), "{after}");
        assert_eq!((after["themes"][0]["id"].as_str(), after["themes"][0]["status"].as_str()), (Some("wechat"), Some("installed")), "{after}");
        assert!(!installed["failed"].as_bool().unwrap(), "{}", installed["notice"]);
        assert!(cfg.join("themes/wechat.json").exists(), "installed into the config folder's themes");
        assert_eq!(installed["values"]["candidate_theme"].as_str(), Some(TEST_THEME.0), "installing alone does not switch the theme");
        assert_eq!(&rows(&general)[..2], ["candidate_theme", "candidate_scheme"]);
        assert_eq!((general["values"]["candidate_theme"].as_str(), general["values"]["candidate_scheme"].as_str()), (Some(TEST_THEME.0), Some(TEST_THEME.1)), "the panel shows what the files say");
        assert_eq!(rows(&pinyin)[0], "pinyin_profile");
        assert_eq!(pinyin["values"]["pinyin_profile"], "custom");
        // Candidate shaping (decision 0072): the five rows come after the engine switches, in the order the Gateway runs the steps, and show the defaults when no file exists.
        let shaping: Vec<String> = rows(&pinyin).into_iter().filter(|k| SHAPING_KEYS.contains(&k.as_str())).collect();
        assert_eq!(shaping, SHAPING_KEYS, "{pinyin}");
        for (key, want) in [("pinyin_fusion", "coverage-majority"), ("pinyin_lexicon", "on"), ("pinyin_lexicon_inject", "full"), ("pinyin_context_rerank", "on"), ("pinyin_lexicon_correct", "on")] {
            assert_eq!(pinyin["values"][key], want, "{key}");
        }
        assert!(pinyin["contentHeight"].as_f64().unwrap() <= pinyin["viewHeight"].as_f64().unwrap() + 1.0, "the whole pinyin page fits: {pinyin}");
        let chosen = state(&out, "settings-pinyin-profile");
        assert_eq!(chosen["values"]["pinyin_profile"], "balanced");
        assert_eq!(chosen["values"]["pinyin_engine_doubao"], "off");
        assert_eq!(chosen["notice"], "已保存");
        assert_eq!(std::fs::read_to_string(cfg.join("pinyin-engines")).unwrap(), "rime-frost,libime,qqpinyin\n");

        // Other pages.
        let toolbar = state(&out, "settings-toolbar");
        assert_eq!((toolbar["page"].as_str(), group_titles(&toolbar), rows(&toolbar)), (Some("toolbar"), vec!["显示".to_owned()], vec!["toolbar".to_owned()]));
        assert_eq!(toolbar["values"]["toolbar"], "on");
        let shortcuts = state(&out, "settings-shortcuts-full");
        assert_eq!(group_titles(&shortcuts), ["语音输入", "多路识别的选择卡", "拼音输入", "悬浮工具栏", "设置窗口"]);
        assert_eq!(rows(&shortcuts).len(), 18);
        assert!(shortcuts["contentHeight"].as_f64().unwrap() <= shortcuts["viewHeight"].as_f64().unwrap() + 1.0, "the whole shortcuts page fits: {shortcuts}");
        let general = state(&out, "settings-general");
        assert_eq!(rows(&general), ["candidate_theme", "candidate_scheme", "theme_store", "config_dir", "overrides"]);
        assert_eq!(general["values"]["overrides"], "PINSHUO_VOICE_SIZE=medium");
        assert!(general["values"]["config_dir"].as_str().unwrap().replace('\\', "/").ends_with("/config"), "snapshot mode uses config in the snapshot directory: {}", general["values"]["config_dir"]);

        // Search: "屏幕" (screen) matches screen and position etc.; group names carry the page name; a search with no results shows the empty state.
        let search = state(&out, "settings-search");
        assert_eq!((search["searching"].as_bool(), search["query"].as_str()), (Some(true), Some("屏幕")));
        let found = rows(&search);
        assert!(found.contains(&"screens".to_owned()) && found.contains(&"position".to_owned()), "{found:?}");
        assert!(group_titles(&search).iter().all(|t| t.contains(" · ")), "{:?}", group_titles(&search));
        let empty = state(&out, "settings-empty");
        assert!(empty["groups"].as_array().unwrap().is_empty());
        let empty_png = out.join("settings-empty.png");
        let page_cards = count(&empty_png, test_color("card"), 100_000) - count(&empty_png, test_color("card"), 188); // the search box in the sidebar is also card-colored
        assert!(page_cards < 200, "no cards on the page when there are no results: {page_cards}");

        // Changes: timbre changed to 玻璃, clicked the third screen, size changed to 大 (overridden by the environment variable, so the effective value stays 中).
        let edited = state(&out, "settings-edited");
        assert_eq!(edited["values"]["sound_style"], "glass");
        assert_eq!(edited["values"]["size"], "medium", "the environment variable still overrides");
        assert!(edited["notice"].as_str().unwrap_or("").starts_with("已保存"), "{edited}");
        assert_eq!(edited["failed"], false);
        assert!(edited["applied"].as_u64().unwrap() >= 6, "six changes: {}", edited["applied"]);
        assert_eq!(edited["values"]["suffix_enabled"], "on");
        assert_eq!(edited["values"]["suffix_text"], "这段信息来自于语音识别");
        assert_eq!(edited["values"]["engine_qwen"], "on", "turn on Qwen3 recognition");
        assert_eq!(edited["values"]["postprocess_enabled"], "on", "turn on voice post-processing");
        assert_eq!(std::fs::read_to_string(cfg.join("voice-postprocess")).unwrap(), "on\n");
        assert_eq!(std::fs::read_to_string(cfg.join("speech-engines")).unwrap(), "doubao,azure,qwen,ghost\n", "fixed order, ghost stays at the end");
        assert_eq!(edited["screens"][2]["rank"], 3, "eDP-1 is added at the end of the priority order");
        assert_eq!(std::fs::read_to_string(cfg.join("voice-sound-style")).unwrap(), "glass\n");
        assert_eq!(std::fs::read_to_string(cfg.join("voice-size")).unwrap(), "large\n", "file still written");
        assert_eq!(std::fs::read_to_string(cfg.join("voice-screen")).unwrap(), "HDMI-A-1,ghost,eDP-1\n");
        assert!(!xdg.join("pinshuo").join("voice-sound-style").exists(), "snapshot mode does not touch the real config directory");

        // Vocabulary section (the vocabulary position on the lifecycle timeline, before Selecting): hotwords, terms, vocab_dir.
        let finalizing = state(&out, "settings-lifecycle-vocab");
        assert_eq!(finalizing["page"], "lifecycle");
        assert_eq!(finalizing["stage"], "vocab");
        assert_eq!(group_titles(&finalizing), ["语音热词", "语音术语", "词表文件"]);
        assert_eq!(rows(&finalizing), ["hotwords", "terms", "vocab_dir"]);
        assert!(finalizing["contentHeight"].as_f64().unwrap() <= finalizing["viewHeight"].as_f64().unwrap() + 1.0, "the whole vocabulary view fits: {finalizing}");
        let list = |st: &Value, key: &str| -> Vec<Value> { serde_json::from_str(st["values"][key].as_str().unwrap()).unwrap() };
        let texts = |items: &[Value]| items.iter().map(|i| i["text"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
        assert_eq!(texts(&list(&finalizing, "hotwords")), ["雾凇", "台阶", "万象", "拼说"]);
        assert_eq!(texts(&list(&finalizing, "terms")), ["HagiCode", "拼说"]);
        assert!(finalizing["values"]["vocab_dir"].as_str().unwrap().replace('\\', "/").ends_with("/vocabulary"), "snapshot mode uses vocabulary in the snapshot directory: {}", finalizing["values"]["vocab_dir"]);
        assert!(finalizing["overrides"].get("vocab_dir").is_none());
        // The page has visible content: cards and ink-colored "添加" (add) buttons (one per group, at least a few hundred pixels).
        assert!(count(&out.join("settings-lifecycle-vocab.png"), test_color("card"), 100_000) > 20_000, "card background");
        assert!(count(&out.join("settings-lifecycle-vocab.png"), test_color("ink"), 100_000) - count(&out.join("settings-lifecycle-vocab.png"), test_color("ink"), 188) > 1500, "the two add buttons are ink-colored");

        // Add and delete: they write the files in the vocabulary directory and other lines are kept as-is.
        let edited = state(&out, "settings-vocabulary-edited");
        assert_eq!(edited["failed"], false, "{edited}");
        assert_eq!(texts(&list(&edited, "hotwords")), ["HagiCode", "雾凇", "台阶", "拼说"], "added HagiCode, removed 万象");
        // (the later "very long list" step appends to cli.txt, so these two checks compare only the start)
        assert!(std::fs::read_to_string(vocab.join("hotwords/cli.txt")).unwrap().starts_with("台阶\n雾凇\nHagiCode\n"));
        assert_eq!(std::fs::read_to_string(vocab.join("hotwords/taijie.txt")).unwrap(), "# 台阶\n拼说 pin shuo\n", "removing 万象 deletes only its line");
        let terms = list(&edited, "terms");
        assert_eq!(texts(&terms), ["Gateway", "HagiCode", "拼说"], "added Gateway; one of the two misrecognized spellings of 拼说 was removed, the entry remains");
        assert_eq!(terms[0]["wrongs"], json!(["盖特维", "盖特威"]));
        assert!(std::fs::read_to_string(vocab.join("voice-terms/cli.txt")).unwrap().starts_with("HagiCode | 哈基code | hagi code\nGateway | 盖特维 | 盖特威\n"));
        assert_eq!(std::fs::read_to_string(vocab.join("voice-terms/taijie.txt")).unwrap(), "拼说 | 拼硕\n");
        // One line in the batch add is wrong: nothing is written, the status bar is red, and the list and files are unchanged.
        let refused = state(&out, "settings-vocabulary-refused");
        assert_eq!(refused["failed"], true);
        assert!(refused["notice"].as_str().unwrap().contains("第 2 行") && refused["notice"].as_str().unwrap().contains("一条都没有写入"), "{}", refused["notice"]);
        assert_eq!(texts(&list(&refused, "terms")), ["Gateway", "HagiCode", "拼说"]);
        assert!(!std::fs::read_to_string(vocab.join("voice-terms/cli.txt")).unwrap().contains("好的"));
        assert!(!cfg.join("hotwords").exists() && !cfg.join("voice-terms").exists(), "vocabulary is not written to the config directory");
        // The image with the batch add area expanded has more highlighted areas than the collapsed one (an extra input box and button): more content, so it is taller.
        let bulk = state(&out, "settings-vocabulary-bulk");
        assert!(bulk["contentHeight"].as_f64().unwrap() > refused["contentHeight"].as_f64().unwrap() + 100.0, "the page gets taller after expanding batch add: {} → {}", refused["contentHeight"], bulk["contentHeight"]);

        // The gallery page: a first-level page; adding through the invocables writes the index and files in images/ of the snapshot directory, and the page shows them.
        let images = state(&out, "settings-images-edited");
        assert_eq!(images["page"], "images");
        assert_eq!(group_titles(&images), ["出图", "我的图片"]);
        assert_eq!(images["failed"], false, "{images}");
        let gallery: Value = serde_json::from_str(images["values"]["gallery"].as_str().unwrap()).unwrap();
        let pictures = gallery["pictures"].as_array().unwrap();
        assert_eq!(pictures.iter().map(|p| p["number"].as_u64().unwrap()).collect::<Vec<_>>(), [1, 2, 3]);
        assert_eq!(pictures[0]["title"], "开心的猫");
        assert_eq!(pictures[0]["keywords"][0]["pinyin"], "kaixin");
        assert_eq!(images["values"]["images"], "on");
        assert!(out.join("images/index.json").exists() && out.join("images/thumbs").read_dir().unwrap().count() == 3, "thumbnails were made for pictures bigger than 256 px");
        assert!(!cfg.join("images").is_dir() && !cfg.join("index.json").exists(), "pictures are not written to the config directory");
        assert!(images["contentHeight"].as_f64().unwrap() > 700.0, "the page holds the grid and the editor: {}", images["contentHeight"]);
        // A number another picture has: refused, the status bar is red, the index is unchanged.
        let refused_number = state(&out, "settings-images-refused");
        assert_eq!(refused_number["failed"], true);
        assert!(refused_number["notice"].as_str().unwrap().contains("#1"), "{}", refused_number["notice"]);
        let after: Value = serde_json::from_str(refused_number["values"]["gallery"].as_str().unwrap()).unwrap();
        assert_eq!(after["pictures"], gallery["pictures"]);

        // Very long lists (300 hotwords, 80 terms): the vocabulary view stays bounded (the timeline column beside it + two capped lists); each list scrolls in its own fixed-height box.
        let many = state(&out, "settings-vocabulary-many");
        assert_eq!(list(&many, "hotwords").len(), 300 + 4, "all 300 are written to the file and the list");
        assert_eq!(list(&many, "terms").len(), 80 + 3);
        let f = |v: &Value| v.as_f64().unwrap();
        assert!(f(&many["contentHeight"]) < 3100.0, "the list is long, but the vocabulary view height is still capped: {}", many["contentHeight"]);
        for key in ["hotwords", "terms"] {
            let l = &many["lists"][key];
            assert!(f(&l["height"]) <= 240.0 + 1.0, "{key}'s list box is at most 240 pixels tall: {l}");
            assert!(f(&l["contentHeight"]) > f(&l["height"]) + 50.0, "{key} scrolls inside its box: {l}");
        }
        let scrolled = state(&out, "settings-vocabulary-many-scrolled");
        assert!(f(&scrolled["lists"]["hotwords"]["contentY"]) > 0.0, "the hotword list scrolled to the bottom: {}", scrolled["lists"]["hotwords"]);
        assert!(f(&scrolled["lists"]["hotwords"]["contentHeight"]) > f(&many["lists"]["hotwords"]["contentHeight"]) + 100.0, "after scrolling to the bottom, the next batch shows: {} → {}", many["lists"]["hotwords"], scrolled["lists"]["hotwords"]);
        assert!(f(&scrolled["lists"]["terms"]["contentY"]) > 100.0, "the term list scrolled to the middle: {}", scrolled["lists"]["terms"]);
        assert!((f(&scrolled["contentHeight"]) - f(&many["contentHeight"])).abs() < 60.0, "scrolling inside the lists does not change the page height: {} → {}", many["contentHeight"], scrolled["contentHeight"]);

        // Responsive layout (the window is an ordinary resizable window; the page re-flows with its width). The old steps above ran at 780 wide:
        // a 188-pixel sidebar and one column. These run at other widths and name their own size in the plan.
        let lifecycle_full_780 = f(&full["contentHeight"]);
        for name in ["settings-wide", "settings-wide-translate", "settings-wide-pinyin", "settings-mid", "settings-compact", "settings-compact-pinyin", "settings-wide-images", "settings-compact-images", "settings-compact-search"] {
            let png = out.join(format!("{name}.png"));
            let (w, h, ch, bytes) = decode(&png);
            let st = state(&out, name);
            assert_eq!((w as u64, h as u64), (st["width"].as_u64().unwrap(), st["height"].as_u64().unwrap()), "{name}: image size equals the window size");
            assert!(near(&pixel(&png, 4, 4), test_color("side")), "{name}: sidebar or header background {:?}", pixel(&png, 4, 4));
            let distinct: std::collections::HashSet<&[u8]> = bytes.chunks(ch).collect();
            assert!(distinct.len() > 20, "{name}: too few colors, looks like a blank image ({})", distinct.len());
        }
        // Wide (a maximised window): sidebar 220, the page column capped at 960 and centred; the lifecycle timeline sits beside its settings, which are one column.
        let wide = state(&out, "settings-wide");
        assert_eq!((wide["width"].as_u64(), wide["compact"].as_bool(), wide["columns"].as_u64()), (Some(1400), Some(false), Some(1)), "{wide}");
        assert_eq!((f(&wide["sideWidth"]), f(&wide["pageWidth"]), wide["split"].as_bool(), f(&wide["timelineWidth"])), (220.0, 960.0, Some(true), 288.0), "{wide}");
        assert_eq!(group_titles(&wide), group_titles(&first), "the same groups, only laid out differently");
        // The page column is centred in the 1180 px right of the sidebar, so its left edge is at 220 + 110, and the timeline card keeps 8 px inside it.
        assert!((wide["timeline"][0]["x"].as_f64().unwrap() - 338.0).abs() < 3.0, "the timeline is the left column of the page: {}", wide["timeline"][0]);
        assert!(f(&wide["contentHeight"]) < lifecycle_full_780, "side by side the overview is shorter than stacked at 780 wide: {} against {lifecycle_full_780}", wide["contentHeight"]);
        assert!(near(&pixel(&out.join("settings-wide.png"), 1400 - 16, 4), test_color("paper")), "the right edge of a wide window is page background");
        let wide_translate = state(&out, "settings-wide-translate");
        assert_eq!((wide_translate["columns"].as_u64(), wide_translate["split"].as_bool(), group_titles(&wide_translate)), (Some(1), Some(true), vec!["语音翻译 · Translation".to_owned()]));
        assert_eq!((state(&out, "settings-wide-pinyin")["columns"].as_u64(), state(&out, "settings-wide-pinyin")["split"].as_bool()), (Some(1), Some(true)), "a timeline page keeps its settings in one column beside the timeline");
        assert_eq!(group_titles(&state(&out, "settings-wide-pinyin")), group_titles(&pinyin));
        // The gallery page takes the whole width even in a wide window (its grid and editor do not fit in half), and nothing on it is cut off at either end of the sizes.
        let wide_images = state(&out, "settings-wide-images");
        assert_eq!((wide_images["columns"].as_u64(), f(&wide_images["pageWidth"])), (Some(1), 960.0), "{wide_images}");
        for name in ["settings-images-edited", "settings-wide-images", "settings-compact-images"] {
            assert_eq!(state(&out, name)["clipped"], json!([]), "{name}: no text is elided or painted past its box");
        }
        // Mid-size: the sidebar stays, one column of 700.
        let mid = state(&out, "settings-mid");
        assert_eq!((mid["compact"].as_bool(), mid["columns"].as_u64(), f(&mid["sideWidth"]), f(&mid["pageWidth"])), (Some(false), Some(1), 188.0, 700.0), "{mid}");
        assert_eq!(mid["split"], true, "700 wide is the least the timeline and its settings share");
        // Narrow: the sidebar becomes a header strip across the top (title, search and page chips), the page uses the full width, one column.
        let compact = state(&out, "settings-compact");
        assert_eq!((compact["compact"].as_bool(), compact["columns"].as_u64(), f(&compact["sideWidth"]), f(&compact["pageWidth"])), (Some(true), Some(1), 560.0, 520.0), "{compact}");
        assert!(f(&compact["sideHeight"]) > 80.0 && f(&compact["sideHeight"]) < 200.0, "the header strip is a strip, not a column: {}", compact["sideHeight"]);
        assert_eq!(group_titles(&compact), group_titles(&first), "narrow windows lose no group");
        assert_eq!(compact["split"], false, "narrow: the timeline is above its settings");
        let (line, group_top) = (compact["timeline"][0]["y"].as_f64().unwrap(), compact["timeline"].as_array().unwrap().last().unwrap()["y"].as_f64().unwrap());
        assert!(group_top > line, "the timeline reads top to bottom here too");
        let compact_png = out.join("settings-compact.png");
        assert!(near(&pixel(&compact_png, 560 - 12, 400), test_color("paper")), "the page under the header strip is page background at the edge");
        assert!(near(&pixel(&compact_png, 560 - 12, 4), test_color("side")), "the header strip spans the whole width");
        let compact_search = state(&out, "settings-compact-search");
        assert_eq!((compact_search["searching"].as_bool(), compact_search["compact"].as_bool()), (Some(true), Some(true)));
        assert!(rows(&compact_search).contains(&"screens".to_owned()), "search works the same in the header strip");

        // The panel follows the theme system: after the theme is picked on the general page (moss, dark), every layer of the window is that theme's.
        let themed = state(&out, "settings-themed");
        assert_eq!(themed["page"], "general");
        let themed_rows = rows(&themed);
        assert!(themed_rows.contains(&"candidate_theme".to_owned()) && themed_rows.contains(&"candidate_scheme".to_owned()), "the theme and light/dark are on the general page: {themed_rows:?}");
        let moss = palette("moss", 2);
        let themed_png = out.join("settings-themed.png");
        let (tw, _, _, _) = decode(&themed_png);
        assert!(near(&pixel(&themed_png, 4, 4), rgb(&moss, "side")), "sidebar in the moss dark theme {:?}", pixel(&themed_png, 4, 4));
        assert!(near(&pixel(&themed_png, tw - 16, 4), rgb(&moss, "paper")), "page background in the moss dark theme {:?}", pixel(&themed_png, tw - 16, 4));
        assert!(count(&themed_png, rgb(&moss, "card"), 100_000) > 20_000, "raised surfaces in the moss dark theme");
        assert_eq!(std::fs::read_to_string(cfg.join("candidate-theme")).unwrap(), "moss\n", "the pick was written for the card and the toolbar too");
        assert_eq!(themed["clipped"], json!([]), "nothing is cut off in the themed window");

        // The lifecycle page at the window size each kind of screen opens it at (`fitSize` of the usable area): the window fits the screen, the layout
        // follows its width, and nothing is elided, painted past its box or pushed out of the window, so nobody has to drag the window bigger.
        let screens: [(u64, u64); 8] = [(800, 600), (1024, 600), (1280, 720), (1366, 768), (1440, 900), (1920, 1080), (2560, 1440), (3840, 2160)];
        let stage_ids = ["overview", "captured", "recognizing", "merging", "selecting", "finalizing", "committed", "appearance", "vocab", "postprocess", "translate", "suffix"];
        let mut checked = 0;
        for (i, (sw, sh)) in screens.into_iter().enumerate() {
            let stages: &[&str] = if i == 0 || i == 3 || i == 6 { &stage_ids } else { &stage_ids[..1] };
            for stage in stages {
                let name = format!("res-{sw}x{sh}-{stage}");
                let png = out.join(format!("{name}.png"));
                let (w, h, _, _) = decode(&png);
                let st = state(&out, &name);
                let (ww, wh) = (st["width"].as_u64().unwrap(), st["height"].as_u64().unwrap());
                assert_eq!((w as u64, h as u64), (ww, wh), "{name}: image size equals the window size");
                assert!(ww <= sw && wh + 48 <= sh, "{name}: the window ({ww}x{wh}) fits the screen ({sw}x{sh}, minus a 48 px panel)");
                assert!(ww >= sw * 8 / 10 || ww == 1500, "{name}: the window uses most of the screen width: {ww} of {sw}");
                assert_eq!(st["stage"], *stage, "{name}");
                assert!(!st["groups"].as_array().unwrap().is_empty(), "{name}: the stage shows its groups");
                assert_eq!(st["clipped"], json!([]), "{name}: something is cut off or sticks out of a {ww}x{wh} window");
                // The lifecycle page puts its settings in one column beside (or under) the timeline.
                assert_eq!(st["columns"].as_u64(), Some(1), "{name}: columns at {ww} wide");
                checked += 1;
            }
        }
        assert_eq!(checked, 3 * 12 + 5, "every resolution step was checked");
    }
}
