//! Server: accepts connections and dispatches all work of all connections to one main-loop thread, which runs it sequentially.
//! Corresponds to the C++ main-loop.h and ProxyServer.
//!
//! The IME core requires that everything is called on one thread: the pipe reader thread only reads frames and dispatches them; the loop thread here is the only thread that touches
//! `Connection`, the controller and the Gateway.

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
use crate::voice::VoiceSetup;
use pinshuo_frontend_core::ui_client::UiClient;

pub enum Job {
    New(u64, Box<dyn FrameWriter>),
    Frame(u64, Vec<u8>),
    Closed(u64),
    /// Events pushed by the pinyin event stream: connection id, the session the event belongs to, and the event.
    Push(u64, String, PinyinPush),
    /// Callbacks from the UI helper process (posted via `UiHost::main_thread_poster`): run on the main loop thread.
    Call(Box<dyn FnOnce() + Send>),
    /// The candidate card's display state changed (display confirmed, timed out, failed): this connection must redraw the system UI according to the new state.
    Redraw(u64),
    /// Timer for the helper process startup wait fired: `(connection, number of times already seen)`.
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

fn run_loop(rx: Receiver<Job>, tx: Sender<Job>, gateway: Arc<dyn Gateway>, symbols: SymbolSource, ui: Option<Arc<UiClient>>, voice: Option<VoiceSetup>) {
    let mut conns: HashMap<u64, Connection> = HashMap::new();
    let host = LoopHost::new(tx.clone());
    loop {
        host.run_due();
        // Voice input changes on its own (Gateway events, timers): send what the last job or timer produced.
        conns.values_mut().for_each(Connection::flush_voice);
        conns.retain(|_, c| !c.is_closed());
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
                if let Some(voice) = &voice {
                    conn.set_voice(host.clone(), voice.clone());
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
                // Connection dropped: Connection's Drop runs Reset first, then CloseSession
                conns.remove(&id);
            }
            Job::Quit => break,
        }
    }
    // Before exit, clean up all connections still open (Drop)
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

    /// Same as `start`, but the source of symbol mode (full-width/half-width, Chinese/English punctuation) is provided by the caller (for tests).
    pub fn start_with_symbols(listener: impl Listener, gateway: Arc<dyn Gateway>, symbols: SymbolSource) -> Server {
        Self::start_full(listener, gateway, symbols, None)
    }

    /// With the UI helper process: the candidate card and floating toolbar are shown via `ui`. When `None`, everything is as before (the system candidate window).
    pub fn start_full(listener: impl Listener, gateway: Arc<dyn Gateway>, symbols: SymbolSource, ui: Option<Arc<UiClient>>) -> Server {
        Self::start_with_voice(listener, gateway, symbols, ui, None)
    }

    /// With voice input as well: the recording is made here and sent to the Gateway at `voice.address`.
    pub fn start_with_voice(mut listener: impl Listener, gateway: Arc<dyn Gateway>, symbols: SymbolSource, ui: Option<Arc<UiClient>>, voice: Option<VoiceSetup>) -> Server {
        let (tx, rx) = channel::<Job>();
        let stopping = Arc::new(AtomicBool::new(false));
        let stop_accept = listener.stopper();

        let loop_tx = tx.clone();
        let looper = std::thread::Builder::new().name("pinshuo-main".into()).spawn(move || run_loop(rx, loop_tx, gateway, symbols, ui, voice)).expect("spawn main loop");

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
                            // Register the connection first, then start the reader thread: on the same channel, New is guaranteed to come before this connection's Frame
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

    /// Can be called from another thread (e.g. the console event callback) to make the main loop exit.
    pub fn quit_handle(&self) -> Sender<Job> {
        self.tx.clone()
    }

    /// Blocks until the main loop exits (receives `Job::Quit`).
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
