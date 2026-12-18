//! 拼说决策事件收集服务(决策 0049,协议见 `protocol/ingest/ingest.proto`)。
//!
//! 这是参考实现,刻意做得最小:它是 Gateway 导出服务的客户端,长轮询 `Pull`,把事件原样转成 JSON、
//! 按 UTC 日期追加进 `events-YYYY-MM-DD.jsonl`,再把"拉到哪里"记进 `cursor.json`。后续的数据处理、页面
//! 读这些文件,或者换成自己的收集服务(协议是公开的),都不需要改 Gateway。
//!
//! 语义
//! - 至少一次:先写事件、落盘,再写游标。进程在两步之间崩溃,重启后会重复拉到最后一批,下游按
//!   `(boot_id, seq)` 去重。
//! - Gateway 重启(boot_id 变了)或缓冲写满覆盖了没取走的事件(gap),都往文件里写一行标记(`type` 为
//!   `boot_changed`、`gap`),让下游知道这里有断档,而不是悄悄少了数据。
//! - 日志只记条数和状态,不记事件内容。
//! - 文件权限:目录 0700,文件 0600。

mod addr;
mod json;
mod run;
mod store;

pub use addr::{parse_endpoint, Endpoint};
pub use json::event_to_json;
pub use run::{run, Config, Stop};
pub use store::{utc_date, Cursor, Store};
