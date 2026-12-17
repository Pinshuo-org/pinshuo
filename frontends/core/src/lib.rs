//! 拼说前端核心(框架无关),取代 C++ 的 `frontends/common`(决策 0020)。
//!
//! 不引用任何输入法框架:框架相关的事(定时器、回主线程、预编辑、候选窗、上屏)由适配层经 [`host`] 里的 trait 注入。
//! 控制器和视图只在框架的主线程上使用;gRPC 调用是带截止时间的同步调用(`client`),与 C++ 版一样,主线程最多等一个超时。
//!
//! 模块对应关系(原 C++ 文件在 `frontends/common/src/`,已删除,见 git 历史):
//!
//! | 模块 | C++ 源 |
//! | --- | --- |
//! | `host` | `ui-host.h` |
//! | `address`、`connection`、`client` | `gateway-address.*`、`gateway-connection.*`、`pinyin-client.*` |
//! | `session` | `gateway-session.*` |
//! | `pinyin` | `pinyin-controller.*`、`pinyin-view.h` |
//! | `segments`、`segment_input` | (新,决策 0021)分段流式组合的纯状态机,和它的键盘路径、画面转换;原型 |
//! | `config_files`、`speech_engines`、`voice_key` | `config-files.*`、`speech-engines.*`、`voice-key.*` |
//! | `ui_client`、`card_view`、`candidate_ui` | `ui-client.*`、`card-view.*`、`candidate-ui.*` |
//! | `status_watcher` | `status-watcher.*` |
//! | `voice`、`voice_view` | `voice-controller.*`、`voice-view.*` |

pub mod address;
pub mod candidate_ui;
pub mod card_view;
pub mod client;
pub mod config_files;
pub mod connection;
pub mod host;
pub mod input_context;
pub mod pinyin;
pub mod pinyin_engines;
pub mod pinyin_input;
pub mod segment_input;
pub mod segment_resolver;
pub mod segments;
pub mod session;
pub mod speech_engines;
pub mod status_watcher;
pub mod syllables;
pub mod symbol_settings;
pub mod types;
pub mod ui_client;
pub mod voice;
pub mod voice_key;
pub mod voice_view;
