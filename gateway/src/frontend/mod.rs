//! 前端 gRPC 服务(`pinshuo.client.v1.ClientService`):原生前端与 Gateway 之间的入口。
//!
//! 实现:会话的打开、关闭与隔离,拼音按键、翻页、选词、重置,能力查询,SessionEvents 的能力状态推送
//! (G2),以及语音按住说话、草稿、最终结果、取消,与拼音的合并上屏(G3,见 `speech.rs`)。
//!
//! 入口:
//! - [`FrontendListener::bind`]:按配置的监听地址绑定(回环 TCP 或 Unix socket)。
//!   占用、路径已存在、父目录缺失都直接返回 [`FrontendError`],不换地址。
//! - [`FrontendListener::serve`]:把监听交给 [`crate::Gateway`],返回 [`FrontendServer`]。
//! - [`FrontendServer::shutdown`]:释放全部会话(拼音组合在后端 reset),结束事件流,停止服务。
//!
//! 设计要点和与 `protocol/client/client.proto` 的对应,见各子模块的文件头注释。
//! 日志与错误信息只含状态、错误码和会话标识,不含识别文字或拼音内容。

mod admin;
mod context;
mod decision_log;
mod error;
mod events;
mod export_service;
mod lane_health;
mod lexicon_correct;
mod lexicon_replay;
mod pinyin;
mod pinyin_merge;
mod pinyin_multi;
mod pinyin_segments;
mod service;
mod session;
mod speech;
mod speech_align;
mod speech_corpus;
mod speech_history;
mod speech_merge;
mod speech_multi;
pub(crate) mod speech_phonetic;
mod transport;

pub(crate) use context::MIN_BONUS;
pub(crate) use pinyin_multi::{is_pinyin_letter, letters};
pub use error::FrontendError;
pub use lexicon_replay::{replay_selections, ReplayEntry, ReplayLane, ReplayRanks};
pub use speech_corpus::{evaluate_file, EvalReport};
pub use transport::{FrontendListener, FrontendServer};
