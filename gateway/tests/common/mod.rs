//! 测试共用:预留回环端口(backends、client_pinyin 共用)。
//!
//! "先取一个空闲端口、释放、再绑定"会在释放与绑定之间被同一进程的其他连接或服务抢走,绑定时返回 AddrInUse。
//! 预留的做法:只绑定、不监听。别的程序不能再绑定这个端口;连接它会被拒绝,与没有人监听相同。
//! 需要真正启动服务时,先 [`ReservedPort::release`] 放掉预留,立即绑定;同端口的重绑由调用方只在上限内重试 AddrInUse。

use std::mem::size_of;
use std::os::fd::{FromRawFd, OwnedFd};

/// 预留的回环端口:持有期间只绑定、不监听。丢弃即释放。
pub struct ReservedPort {
    _fd: OwnedFd,
    port: u16,
}

impl ReservedPort {
    /// 预留的端口号。
    pub fn port(&self) -> u16 {
        self.port
    }

    /// 释放预留并返回端口号。调用方应立即在该端口上启动服务。
    pub fn release(self) -> u16 {
        let port = self.port;
        drop(self);
        port
    }
}

/// 在 127.0.0.1 上预留一个端口(绑定、不监听)。
pub fn reserve_port() -> ReservedPort {
    // SAFETY: 只调用 libc 的套接字函数,参数都是本函数内构造的有效值;
    // 返回的描述符随即交给 OwnedFd 管理,唯一的所有者是返回值。
    unsafe {
        let raw = libc::socket(libc::AF_INET, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0);
        assert!(raw >= 0, "创建套接字失败");
        let fd = OwnedFd::from_raw_fd(raw);
        let mut addr: libc::sockaddr_in = std::mem::zeroed();
        addr.sin_family = libc::AF_INET as libc::sa_family_t;
        addr.sin_addr.s_addr = u32::from_be_bytes([127, 0, 0, 1]).to_be();
        let bound = libc::bind(
            raw,
            &addr as *const libc::sockaddr_in as *const libc::sockaddr,
            size_of::<libc::sockaddr_in>() as libc::socklen_t,
        );
        assert_eq!(bound, 0, "预留回环端口失败");
        let mut out: libc::sockaddr_in = std::mem::zeroed();
        let mut len = size_of::<libc::sockaddr_in>() as libc::socklen_t;
        let got = libc::getsockname(
            raw,
            &mut out as *mut libc::sockaddr_in as *mut libc::sockaddr,
            &mut len,
        );
        assert_eq!(got, 0, "读取预留端口失败");
        ReservedPort {
            _fd: fd,
            port: u16::from_be(out.sin_port),
        }
    }
}
