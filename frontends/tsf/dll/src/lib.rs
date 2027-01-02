//! Pinshuo TSF text service (Rust implementation, experimental). The DLL is loaded into every application that uses TSF,
//! so: statically link the runtime, do not depend on gRPC and protobuf, start no background threads, and do not let panics cross the COM boundary.
#![cfg_attr(not(windows), allow(dead_code))]

pub mod keys;
pub mod text;
pub mod voice;

#[cfg(windows)]
mod client;
#[cfg(windows)]
mod com;
#[cfg(windows)]
mod service;
#[cfg(windows)]
mod window;
