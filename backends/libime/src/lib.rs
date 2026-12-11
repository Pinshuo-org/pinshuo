//! 拼说 libime 后端的库:把 libime(fcitx5 的拼音库)接到万象后端库的 [`Ime`](pinshuo_backend_wanxiang::Ime) 接口上。
//! 协议层(gRPC 服务、会话、候选快照)是万象后端的库,这里只负责 libime 的装配。

pub mod ffi;
pub mod ime;
