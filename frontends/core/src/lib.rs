//! Pinshuo frontend core (framework-independent), replacing the C++ `frontends/common` (decision 0020 / ADR 0020).
//!
//! Does not reference any input method framework: framework-specific work (timers, returning to the main thread, preedit, candidate window, commit) is injected by the adapter layer through the traits in [`host`].
//! The controller and view are used only on the framework's main thread. gRPC calls are synchronous calls with a deadline (`client`); as in the C++ version, the main thread waits at most one timeout.
//!
//! Module mapping (the original C++ files were in `frontends/common/src/`, now deleted; see git history):
//!
//! | Module | C++ source |
//! | --- | --- |
//! | `host` | `ui-host.h` |
//! | `address`、`connection`、`client` | `gateway-address.*`、`gateway-connection.*`、`pinyin-client.*` |
//! | `session` | `gateway-session.*` |
//! | `pinyin` | `pinyin-controller.*`、`pinyin-view.h` |
//! | `config_files`、`speech_engines`、`voice_key` | `config-files.*`、`speech-engines.*`、`voice-key.*` |
//! | `ui_client`、`card_view`、`candidate_ui` | `ui-client.*`、`card-view.*`、`candidate-ui.*` |
//! | `status_watcher` | `status-watcher.*` |
//! | `voice`、`voice_view` | `voice-controller.*`、`voice-view.*` |
//! | `translate_direction` | (new, ADR 0066 step 5) the `voice-translate` setting read on every press, and the hint for a translation that did not happen |
//! | `image_paste` | (new, ADR 0067 step 1) one picture to the system clipboard plus a "press Ctrl+V" notice; off unless `PINSHUO_IMAGE_TEST_FILE` is set |
//! | `ascii_mode` | (new) Chinese / English mode, switched by a lone Shift tap |
//! | `commit_ledger` | (new, ADR 0062) in-memory record of what was committed per input context; the commit helper every commit site uses |

pub mod address;
pub mod ascii_mode;
pub mod candidate_ui;
pub mod card_view;
pub mod client;
pub mod commit_ledger;
pub mod commit_watch;
pub mod config_files;
pub mod connection;
pub mod dictation;
pub mod host;
pub mod image_paste;
pub mod input_context;
pub mod pinyin;
pub mod pinyin_engines;
#[cfg(target_os = "linux")]
pub mod portal_paste;
pub mod session;
pub mod speech_engines;
pub mod status_watcher;
pub mod symbol_settings;
pub mod translate_direction;
pub mod types;
pub mod ui_client;
pub mod voice;
pub mod voice_key;
pub mod voice_view;
