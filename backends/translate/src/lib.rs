//! Pinshuo translation container adapter (backends/translate, decision 0066).
//!
//! A small program in front of `llama-server` (llama.cpp, CPU build, a GGUF translation model). It speaks the completion contract `pinshuo.postprocess.v1` on a Unix socket
//! (`Complete(instruction, text, deadline_ms)`), declares itself as `pinshuo.dev/kind: postprocess` with the feature `translation`, and talks to the model server on `127.0.0.1` inside the same container.
//! The container has no network: the socket in the shared run directory is all it needs.
//!
//! The adapter is general in what it passes on (an instruction and a text) and narrow in what it accepts: only the translation instruction, because that is what was measured and what it declares.

pub mod config;
pub mod http;
pub mod listen;
pub mod llama;
pub mod service;
pub mod supervisor;

pub use config::Config;
pub use service::Service;
