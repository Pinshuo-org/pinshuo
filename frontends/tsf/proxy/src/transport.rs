//! Transport abstraction: the proxy only cares about "read a frame, write a frame, close".
//! The Windows implementation is the named pipe ([`crate::winpipe`]); [`tcp`] is the loopback implementation for tests, so logic tests can run on Linux.

use std::io::{self, Read};

/// Write end: used exclusively by the main loop thread (one writer at a time).
pub trait FrameWriter: Send {
    /// Writes out a whole frame (the frame already has its length prefix). If the peer does not read, there must be a limit (fail on timeout), so it cannot stall the main loop.
    fn write_frame(&mut self, frame: &[u8]) -> io::Result<()>;
    /// Closes the connection, and makes a blocked read on another thread return an error. Can be called repeatedly.
    fn shutdown(&self);
}

pub struct Accepted {
    pub reader: Box<dyn Read + Send>,
    pub writer: Box<dyn FrameWriter>,
}

pub trait Listener: Send + 'static {
    /// Blocks until a connection arrives, or `stopper()` is called (returns `Ok(None)`).
    fn accept(&mut self) -> io::Result<Option<Accepted>>;
    /// Returns a function that can wake `accept` from another thread.
    fn stopper(&self) -> Box<dyn Fn() + Send + Sync>;
}

/// Loopback TCP: for tests.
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
        /// Listens on `127.0.0.1:0`; the port is obtained with [`TcpTransport::local_addr`].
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
                let _ = TcpStream::connect(addr); // Wake the blocked accept
            })
        }
    }
}
