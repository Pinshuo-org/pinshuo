//! Library part of pinshuo-proxy: everything except transport is platform-independent, so tests can run on Linux.
//!
//! Layers (corresponding to the C++ version's `frontends/tsf/src/proxy` and `frontends/common`):
//! - `controller`: pinyin state machine (`PinyinController` + `mapKeySym`).
//! - `gateway`: Gateway client: synchronous interface (`Gateway`) plus tonic implementation.
//! - `conn`: protocol handling for one pipe connection (`Connection::handle`).
//! - `server`: main loop: all processing for all connections runs sequentially on one thread.
//! - `transport`: abstraction for reading and writing frames; tests use TCP loopback, Windows uses named pipes (`winpipe`).
pub mod addr;
pub mod audio;
pub mod conn;
pub mod controller;
pub mod gateway;
pub mod log;
pub mod server;
pub mod transport;
pub mod ui;
pub mod voice;
#[cfg(windows)]
mod wavein;
#[cfg(windows)]
pub mod winpipe;
