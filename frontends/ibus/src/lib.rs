//! Pinshuo's IBus frontend (decisions 0004, 0020): the library part of the engine process `ibus-engine-pinshuo`.
//!
//! Framework-independent logic (session, pinyin state machine, UI helper client) lives in `pinshuo-frontend-core`; this crate only does the IBus side:
//! the hand-written libibus FFI ([`ffi`]), the thin layer that hands `IBusEngine` to glib-rs subclassing ([`engine_base`]),
//! how preedit and the candidate table are drawn, GLib timers and returning to the main thread ([`host`]), hotkey checks ([`keys`]), and the engine itself ([`engine`]).

pub mod engine;
pub mod engine_base;
pub mod ffi;
pub mod host;
pub mod keys;
