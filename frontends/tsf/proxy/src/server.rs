//! 服务端:接受连接,把所有连接的所有工作投递到一个主循环线程顺序执行。
//! 对应 C++ 的 main-loop.h 与 ProxyServer。
//!
//! 输入法核心要求"全部在一个线程上调用":管道读线程只读帧并投递,这里的循环线程是唯一碰
//! `Connection`、控制器和 Gateway 的线程。

use std::collections::HashMap;
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use pinshuo_tsf_ipc::read_frame;

use crate::conn::Connection;
use crate::controller::{default_symbol_source, SymbolSource};
use crate::gateway::{Gateway, PinyinPush};
use crate::log;
use crate::transport::{FrameWriter, Listener};
use crate::ui::LoopHost;
use pinshuo_frontend_core::ui_client::UiClient;

pub enum Job {
    New(u64, Box<dyn FrameWriter>),
    Frame(u64, Vec<u8>),
    Closed(u64),
    /// 拼音事件流推来的事件:连接号、事件所属的会话、事件。
    Push(u64, String, PinyinPush),
    /// 界面辅助进程的回调(经 `UiHost::main_thread_poster` 投递):在主循环线程上执行。
    Call(Box<dyn FnOnce() + Send>),
    /// 候选卡片的显示状态变了(确认显示、超时、失败):这个连接要按新状态重画系统界面。
    Redraw(u64),
    /// 辅助进程启动等待的定时到了:`(连接, 已看过的次数)`。
    HelperPoll(u64, u32),
    Quit,
}

pub struct Server {
    tx: Sender<Job>,
    stop_accept: Box<dyn Fn() + Send + Sync>,
    stopping: Arc<AtomicBool>,
    acceptor: Option<JoinHandle<()>>,
    looper: Option<JoinHandle<()>>,
}

fn run_loop(rx: Receiver<Job>, tx: Sender<Job>, gateway: Arc<dyn Gateway>, symbols: SymbolSource, ui: Option<Arc<UiClient>>) {
    let mut conns: HashMap<u64, Connection> = HashMap::new();
    let host = LoopHost::new(tx.clone());
    loop {
        host.run_due();
        let job = match host.next_timeout() {
            Some(wait) => match rx.recv_timeout(wait) {
                Ok(job) => job,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => break,
            },
            None => match rx.recv() {
                Ok(job) => job,
                Err(_) => break,
            },
        };
        match job {
            Job::New(id, writer) => {
                let mut conn = Connection::new(id, writer, gateway.clone(), tx.clone());
                conn.set_symbol_source(symbols.clone());
                if let Some(ui) = &ui {
                    conn.set_ui(host.clone(), ui.clone());
                }
                conns.insert(id, conn);
            }
            Job::Frame(id, payload) => {
                if let Some(c) = conns.get_mut(&id) {
                    c.handle(&payload);
                    if c.is_closed() {
                        conns.remove(&id);
                    }
                }
            }
            Job::Push(id, session, push) => {
                if let Some(c) = conns.get_mut(&id) {
                    c.handle_push(&session, push);
                    if c.is_closed() {
                        conns.remove(&id);
                    }
                }
            }
            Job::Call(f) => f(),
            Job::Redraw(id) => {
                if let Some(c) = conns.get_mut(&id) {
                    c.redraw();
                    if c.is_closed() {
                        conns.remove(&id);
                    }
                }
            }
            Job::HelperPoll(id, tries) => {
                if let Some(c) = conns.get_mut(&id) {
                    c.helper_poll(tries);
                    if c.is_closed() {
                        conns.remove(&id);
                    }
                }
            }
            Job::Closed(id) => {
                // 连接掉了:Connection 的 Drop 会先 Reset 再 CloseSession
                conns.remove(&id);
            }
            Job::Quit => break,
        }
    }
    // 退出前把还开着的连接都清理掉(Drop)
    conns.clear();
}

fn spawn_reader(id: u64, mut reader: Box<dyn Read + Send>, tx: Sender<Job>) {
    let spawned = std::thread::Builder::new().name(format!("pinshuo-conn-{id}")).spawn(move || {
        while let Ok(payload) = read_frame(&mut reader) {
            if tx.send(Job::Frame(id, payload)).is_err() {
                return;
            }
        }
        let _ = tx.send(Job::Closed(id));
    });
    if let Err(e) = spawned {
        log::warn(&format!("cannot start a reader thread: {e}"));
    }
}

impl Server {
    pub fn start(listener: impl Listener, gateway: Arc<dyn Gateway>) -> Server {
        Self::start_with_symbols(listener, gateway, default_symbol_source())
    }

    /// 同 `start`,符号模式(全角/半角、中英文标点)的来源由调用方给(测试用)。
    pub fn start_with_symbols(listener: impl Listener, gateway: Arc<dyn Gateway>, symbols: SymbolSource) -> Server {
        Self::start_full(listener, gateway, symbols, None)
    }

    /// 带界面辅助进程:候选卡片、悬浮工具栏经 `ui` 显示。`None` 时一切照旧(系统自带的候选窗)。
    pub fn start_full(mut listener: impl Listener, gateway: Arc<dyn Gateway>, symbols: SymbolSource, ui: Option<Arc<UiClient>>) -> Server {
        let (tx, rx) = channel::<Job>();
        let stopping = Arc::new(AtomicBool::new(false));
        let stop_accept = listener.stopper();

        let loop_tx = tx.clone();
        let looper = std::thread::Builder::new().name("pinshuo-main".into()).spawn(move || run_loop(rx, loop_tx, gateway, symbols, ui)).expect("spawn main loop");

        let acc_tx = tx.clone();
        let acc_stopping = stopping.clone();
        let acceptor = std::thread::Builder::new()
            .name("pinshuo-accept".into())
            .spawn(move || {
                let mut next_id = 1u64;
                while !acc_stopping.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok(Some(acc)) => {
                            let id = next_id;
                            next_id += 1;
                            // 先登记连接,再起读线程:同一个通道里 New 一定排在这条连接的 Frame 前面
                            if acc_tx.send(Job::New(id, acc.writer)).is_err() {
                                break;
                            }
                            spawn_reader(id, acc.reader, acc_tx.clone());
                        }
                        Ok(None) => break,
                        Err(e) => {
                            log::warn(&format!("accept failed: {e}"));
                            std::thread::sleep(Duration::from_millis(500));
                        }
                    }
                }
            })
            .expect("spawn acceptor");

        Server { tx, stop_accept, stopping, acceptor: Some(acceptor), looper: Some(looper) }
    }

    /// 可以从别的线程(例如控制台事件的回调)让主循环退出。
    pub fn quit_handle(&self) -> Sender<Job> {
        self.tx.clone()
    }

    /// 阻塞到主循环退出(收到 `Job::Quit`)。
    pub fn wait(&mut self) {
        if let Some(h) = self.looper.take() {
            let _ = h.join();
        }
    }

    pub fn stop(&mut self) {
        if self.stopping.swap(true, Ordering::SeqCst) {
            return;
        }
        (self.stop_accept)();
        if let Some(h) = self.acceptor.take() {
            let _ = h.join();
        }
        let _ = self.tx.send(Job::Quit);
        self.wait();
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop();
    }
}
