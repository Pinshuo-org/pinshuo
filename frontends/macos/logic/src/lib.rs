//! Platform-independent part of the macOS frontend (decision 0074).
//!
//! The IMK glue in `../app` turns each `NSEvent` into a [`keys::MacKey`], hands it to the [`engine::Engine`] of that client, and draws what the engine asks for
//! through [`engine::Surface`] (marked text, `IMKCandidates`, `insertText:`). Everything here builds and is tested on Linux; nothing links AppKit.
//!
//! | Module | Contents |
//! | --- | --- |
//! | `keys` | `NSEvent` key code, characters and modifier flags → X11 keysym for the pinyin controller, or pass to the application |
//! | `marked` | `PinyinView` → marked text with a UTF-16 caret, and the candidate list with its highlighted row |
//! | `apple` | Apple's recognizer on this Mac as one more speech engine, through a helper process (decision 0093) |
//! | `main_thread` | Timers and "run on the main thread" on top of a dispatcher (the main dispatch queue on macOS), keeping non-`Send` closures on the main thread |
//! | `address` | The Gateway address: `PINSHUO_GATEWAY_ADDR`, else the first line of `gateway-addr` in the config directory, else `127.0.0.1:50151` |
//! | `engine` | One engine per IMK client: session, pinyin controller, and the `PinyinHost` that draws through a `Surface` |

pub mod address;
pub mod apple;
pub mod engine;
pub mod keys;
pub mod main_thread;
pub mod marked;
