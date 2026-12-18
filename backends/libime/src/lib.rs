//! Library of the Pinshuo libime backend: connects libime (fcitx5's pinyin library) to the [`Ime`](pinshuo_backend_wanxiang::Ime) interface of the wanxiang backend library.
//! The protocol layer (gRPC service, sessions, candidate snapshots) is the wanxiang backend library; this crate only wires up libime.

pub mod ffi;
pub mod ime;
