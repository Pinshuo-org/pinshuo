//! 传输抽象:代理只关心"读一帧、写一帧、关掉"。
//! Windows 的实现是命名管道([`crate::winpipe`]);[`tcp`] 是测试用的回环实现,让逻辑测试在 Linux 上就能跑。

use std::io::{self, Read};

/// 写端:由主循环的线程独占使用(同一时刻一个写者)。
pub trait FrameWriter: Send {
    /// 写出一整帧(帧已带长度前缀)。对端不读时要有上限(超时即失败),不能拖死主循环。
    fn write_frame(&mut self, frame: &[u8]) -> io::Result<()>;
    /// 关闭连接,并让另一线程上阻塞中的读返回错误。可重复调用。
    fn shutdown(&self);
}

pub struct Accepted {
    pub reader: Box<dyn Read + Send>,
    pub writer: Box<dyn FrameWriter>,
}

pub trait Listener: Send + 'static {
    /// 阻塞到有连接进来,或 `stopper()` 被调用(返回 `Ok(None)`)。
    fn accept(&mut self) -> io::Result<Option<Accepted>>;
    /// 返回一个可以从别的线程叫醒 `accept` 的函数。
    fn stopper(&self) -> Box<dyn Fn() + Send + Sync>;
}

/// 回环 TCP:测试用。
pub mod tcp {
    use super::*;
    use std::io::Write;
    use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    pub struct TcpTransport {
        listener: TcpListener,
        addr: SocketAddr,
        stopping: Arc<AtomicBool>,
    }

    impl TcpTransport {
        /// 监听 `127.0.0.1:0`,端口用 [`TcpTransport::local_addr`] 取。
        pub fn bind_loopback() -> io::Result<Self> {
            let listener = TcpListener::bind("127.0.0.1:0")?;
            let addr = listener.local_addr()?;
            Ok(TcpTransport { listener, addr, stopping: Arc::new(AtomicBool::new(false)) })
        }
        pub fn local_addr(&self) -> SocketAddr {
            self.addr
        }
    }

    struct TcpWriter(TcpStream);

    impl FrameWriter for TcpWriter {
        fn write_frame(&mut self, frame: &[u8]) -> io::Result<()> {
            self.0.write_all(frame)
        }
        fn shutdown(&self) {
            let _ = self.0.shutdown(Shutdown::Both);
        }
    }

    impl Listener for TcpTransport {
        fn accept(&mut self) -> io::Result<Option<Accepted>> {
            let (stream, _) = self.listener.accept()?;
            if self.stopping.load(Ordering::SeqCst) {
                return Ok(None);
            }
            stream.set_nodelay(true)?;
            stream.set_write_timeout(Some(Duration::from_millis(2000)))?;
            let reader = stream.try_clone()?;
            Ok(Some(Accepted { reader: Box::new(reader), writer: Box::new(TcpWriter(stream)) }))
        }
        fn stopper(&self) -> Box<dyn Fn() + Send + Sync> {
            let stopping = self.stopping.clone();
            let addr = self.addr;
            Box::new(move || {
                stopping.store(true, Ordering::SeqCst);
                let _ = TcpStream::connect(addr); // 叫醒阻塞中的 accept
            })
        }
    }
}
