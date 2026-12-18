//! 拼说记录中心(参考实现,决策 0050):读收集服务写下的 `events-*.jsonl`,按天统计输入和输出,
//! 经只读的 HTTP API 交给统计页面。
//!
//! - 只读:不写数据目录,不连 Gateway。事件里是用户的输入记录,API 只给计数,不给文字。
//! - 合并更正:撤销(退格)的决策不计入输出,重选(`rechosen`)的决策按改选后的文字算。
//! - 按 `(boot_id, seq)` 去重:收集服务至少一次的语义会在崩溃后重复最后一批。
//! - 日界线由请求带来的 UTC 偏移决定(浏览器的时区),文件名里的 UTC 日期只用来分文件。

pub mod api;
pub mod dataset;
pub mod model;
pub mod stats;
pub mod vocab;

pub use api::{router, AppState};
