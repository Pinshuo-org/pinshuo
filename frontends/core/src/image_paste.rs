//! Image paste, step 1 (ADR 0067): put one picture on the system clipboard and tell the person to paste it. Nothing more.
//!
//! This is the "clipboard writer and notice fallback" step: no gallery, no candidates, no protocol field. The picture is one file named by the environment variable
//! [`ENV_TEST_FILE`], and the trigger is a key (Ctrl+Alt+I, [`is_trigger`]). With the variable unset the feature does nothing and the key goes to the application
//! (ADR 0067 item 2: off by default). It makes no attempt to press Ctrl+V for the person: `forwardKey(Ctrl+V)` was measured to lose the Ctrl modifier in Chrome and Firefox
//! on KWin (ADR 0067, measurement 2), so the paste itself stays with the person until step 5 finds a method that works.
//!
//! Rules kept here, from ADR 0067 and `docs/research/clipboard.md` section 5:
//! - a sensitive field is refused;
//! - the picture type is decided by its content (PNG and GIF signatures), not by its name; anything else is refused;
//! - a picture over [`MAX_BYTES`] is refused;
//! - the file name, the path and the content never go into a log or a notice;
//! - nothing is persisted from the clipboard; when an automatic paste runs, the previous plain-text clipboard content may be kept briefly in memory and restored after a delay if our picture is still on the clipboard (ADR 0067 item 5.3).
//!
//! Writing is done by a helper program, as measured in ADR 0067: `wl-copy` on Wayland (KWin offers `ext-data-control`, which a process without focus can use; a Qt clipboard call from a
//! process without focus did not take ownership), `xclip` on X11 **[X11 path not tested]**. A PNG goes as `image/png`. A GIF goes as a `text/uri-list` file entry, because `image/gif`
//! alone was not delivered to Chrome and Firefox.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The environment variable that names the test picture and, by being set, turns step 1 on.
pub const ENV_TEST_FILE: &str = "PINSHUO_IMAGE_TEST_FILE";
/// Largest picture accepted (ADR 0067 item 7).
pub const MAX_BYTES: u64 = 8 * 1024 * 1024;
/// Largest previous clipboard text kept in memory for restore (ADR 0067 item 5.3).
pub const MAX_RESTORE_TEXT_BYTES: usize = 1024 * 1024;
/// Default delay after an automatic paste before restoring the previous clipboard text (ADR 0067 item 5.3).
pub const DEFAULT_RESTORE_DELAY: Duration = Duration::from_millis(500);
/// How long the writer program may take. `wl-copy` and `xclip` fork into the background and the parent returns at once.
pub const WRITER_TIMEOUT: Duration = Duration::from_secs(3);
/// The pause between the clipboard write and the pressed Ctrl+V.
#[cfg(target_os = "linux")]
const PASTE_SETTLE: Duration = Duration::from_millis(80);

const NOTICE_TITLE: &str = "拼说";
const NOTICE_COPIED: &str = "图片已复制,按 Ctrl+V 粘贴";
const NOTICE_FAILED: &str = "图片没有复制成功";

/// What the picture is, decided by its first bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Png,
    Gif,
}

/// `Some` when the bytes start with a PNG or GIF signature.
pub fn kind_of(head: &[u8]) -> Option<Kind> {
    if head.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        Some(Kind::Png)
    } else if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
        Some(Kind::Gif)
    } else {
        None
    }
}

/// The kind of window system the writer has to talk to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Display {
    Wayland,
    X11,
    None,
}

/// Wayland wins when both are set (an XWayland session has both); empty values count as unset.
pub fn display_from(wayland_display: Option<&str>, x11_display: Option<&str>) -> Display {
    let set = |v: Option<&str>| v.is_some_and(|s| !s.is_empty());
    if set(wayland_display) {
        Display::Wayland
    } else if set(x11_display) {
        Display::X11
    } else {
        Display::None
    }
}

/// The display of this process, from its environment.
pub fn display_from_env() -> Display {
    display_from(
        std::env::var("WAYLAND_DISPLAY").ok().as_deref(),
        std::env::var("DISPLAY").ok().as_deref(),
    )
}

/// One writer program run: what to start and what to feed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriterCommand {
    pub program: String,
    pub args: Vec<String>,
    pub stdin: Stdin,
}

/// What goes to the program's standard input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stdin {
    /// The content of this file (the picture itself).
    File(PathBuf),
    /// These bytes (a `text/uri-list` body).
    Bytes(Vec<u8>),
}

/// The writer command for a picture. `path` must be absolute for a GIF (the `file://` entry needs it); a relative one is refused with `None`. `None` also when there is no display.
pub fn writer_command(kind: Kind, path: &Path, display: Display) -> Option<WriterCommand> {
    let uri_list = |p: &Path| -> Option<Vec<u8>> {
        if !p.is_absolute() {
            return None;
        }
        let mut uri = String::from("file://");
        for b in p.to_str()?.bytes() {
            match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => uri.push(b as char),
                _ => uri.push_str(&format!("%{b:02X}")),
            }
        }
        uri.push_str("\r\n");
        Some(uri.into_bytes())
    };
    let (mime, stdin) = match kind {
        Kind::Png => ("image/png", Stdin::File(path.to_path_buf())),
        Kind::Gif => ("text/uri-list", Stdin::Bytes(uri_list(path)?)),
    };
    match display {
        Display::Wayland => Some(WriterCommand {
            program: "wl-copy".into(),
            args: vec!["--type".into(), mime.into()],
            stdin,
        }),
        Display::X11 => Some(WriterCommand {
            program: "xclip".into(),
            args: vec!["-selection".into(), "clipboard".into(), "-t".into(), mime.into()],
            stdin,
        }),
        Display::None => None,
    }
}

/// Ctrl+Alt+I without Shift or Super; lock bits (CapsLock, NumLock) are not modifiers. `sym` is the X11 keysym, `raw_states` the fcitx5 modifier mask (same bits as `pinyin.rs`).
pub fn is_trigger(sym: u32, raw_states: u32, is_release: bool) -> bool {
    const SHIFT: u32 = 0x01;
    const CTRL: u32 = 0x04;
    const ALT: u32 = 0x08;
    const SUPER: u32 = 0x40;
    !is_release && matches!(sym, 0x69 | 0x49) && raw_states & (SHIFT | CTRL | ALT | SUPER) == CTRL | ALT
}

const MOD_SHIFT: u32 = 0x01;
const MOD_CTRL: u32 = 0x04;
const MOD_ALT: u32 = 0x08;
const MOD_SUPER: u32 = 0x40;
const MOD_ALL: u32 = MOD_SHIFT | MOD_CTRL | MOD_ALT | MOD_SUPER;

/// The modifiers the person is holding, as far as the key handler has seen. A pressed Ctrl+V only works once they are let go: a key sent through the portal cannot cancel a
/// modifier that is physically held (measured, ADR 0067: the synthetic Alt release was ignored and the application saw Ctrl+Alt+V), so the paste waits for this to be empty.
#[derive(Debug, Default)]
pub struct ModifierWatch(std::sync::atomic::AtomicU32);

impl ModifierWatch {
    /// Records one key event. `raw_states` is the fcitx5 modifier mask of the event; on a release the released modifier is taken out, whether or not the mask still has it.
    pub fn note(&self, sym: u32, raw_states: u32, is_release: bool) {
        let mut held = raw_states & MOD_ALL;
        if is_release {
            held &= !match sym {
                0xffe1 | 0xffe2 => MOD_SHIFT,
                0xffe3 | 0xffe4 => MOD_CTRL,
                0xffe7 | 0xffe8 | 0xffe9 | 0xffea => MOD_ALT,
                0xffeb | 0xffec => MOD_SUPER,
                _ => 0,
            };
        }
        self.0.store(held, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn held(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::SeqCst) != 0
    }

    /// Waits until nothing is held. False if that did not happen within `timeout`.
    pub fn wait_released(&self, timeout: Duration) -> bool {
        let start = Instant::now();
        while self.held() {
            if start.elapsed() >= timeout {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        true
    }
}

/// The process-wide watch, fed by the key handler of the frontend.
pub fn modifiers() -> &'static ModifierWatch {
    static WATCH: std::sync::OnceLock<ModifierWatch> = std::sync::OnceLock::new();
    WATCH.get_or_init(ModifierWatch::default)
}

/// Feeds the process-wide watch. Call for every key event, before [`is_trigger`].
pub fn note_key(sym: u32, raw_states: u32, is_release: bool) {
    modifiers().note(sym, raw_states, is_release);
}

/// The test picture named by the environment, if any. An empty value counts as unset.
pub fn test_file_from_env() -> Option<PathBuf> {
    std::env::var_os(ENV_TEST_FILE).filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// Why nothing was put on the clipboard. Carries no file name, path or content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    SensitiveField,
    NoDisplay,
    Unreadable,
    NotPngOrGif,
    TooLarge,
    WriterFailed,
}

/// The MIME type written to the clipboard for a picture kind.
pub fn mime_of(kind: Kind) -> &'static str {
    match kind {
        Kind::Png => "image/png",
        Kind::Gif => "text/uri-list",
    }
}

/// Chooses the plain-text MIME type to read from a newline-separated type list.
/// Returns `None` if no plain-text type is offered or if an image type is also offered (ADR 0067 item 5.3: text only).
pub fn choose_plain_text_mime(types_output: &str, display: Display) -> Option<&'static str> {
    let lines: Vec<&str> = types_output.lines().map(str::trim).filter(|s| !s.is_empty()).collect();
    if lines.iter().any(|t| t.starts_with("image/")) {
        return None;
    }
    let preferred: &[&'static str] = match display {
        Display::Wayland => &["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"],
        Display::X11 => &["UTF8_STRING", "text/plain;charset=utf-8", "text/plain"],
        Display::None => return None,
    };
    preferred.iter().copied().find(|cand| lines.iter().any(|t| t.eq_ignore_ascii_case(cand)))
}

/// Reads the configured clipboard restore delay (`images-restore-ms`, default 500 ms; `0` disables restore).
pub fn restore_delay_from_config() -> Duration {
    let Ok(store) = pinshuo_config::settings::Store::from_env() else {
        return DEFAULT_RESTORE_DELAY;
    };
    let Ok(entry) = store.get(&pinshuo_config::settings::IMAGES_RESTORE_MS) else {
        return DEFAULT_RESTORE_DELAY;
    };
    entry.value.parse::<u64>().map(Duration::from_millis).unwrap_or(DEFAULT_RESTORE_DELAY)
}

/// The side effects, so tests can replace them.
pub trait Effects {
    /// Runs the writer and returns whether it succeeded (exit status 0 within the timeout).
    fn write_clipboard(&self, command: &WriterCommand) -> bool;
    /// Shows a short notice to the person.
    fn notify(&self, title: &str, body: &str);
    /// Presses Ctrl+V for the person after the clipboard write. True only when the keys were really pressed; any other outcome returns false and the notice is shown instead.
    fn paste(&self) -> bool;
    /// How long to wait after an automatic paste before restoring the previous clipboard text. `Duration::ZERO` disables reading and restoring.
    fn restore_delay(&self) -> Duration {
        Duration::ZERO
    }
    /// Reads the current plain-text clipboard content into memory (never logged, never persisted). `None` when empty, non-text or unreadable.
    fn read_clipboard_text(&self, _display: Display) -> Option<String> {
        None
    }
    /// True only when the clipboard still holds `expected` under the MIME type of `kind`.
    fn clipboard_holds(&self, _kind: Kind, _expected: &[u8], _display: Display) -> bool {
        false
    }
    /// Writes plain-text content back to the clipboard.
    fn write_clipboard_text(&self, _text: &str, _display: Display) -> bool {
        false
    }
}

/// Puts the picture on the clipboard, then either presses Ctrl+V (a portal grant is held) or shows the "press Ctrl+V" notice.
/// When an automatic paste succeeds and restore is enabled, restores the previous plain-text clipboard after the configured delay,
/// only if the clipboard still holds our picture (ADR 0067 item 5.3).
pub fn offer(
    path: &Path,
    display: Display,
    sensitive_field: bool,
    effects: &dyn Effects,
) -> Result<(), Refused> {
    let outcome = try_offer(path, display, sensitive_field, effects);
    match &outcome {
        Ok(written) => {
            if effects.paste() {
                if let Some((prev_text, delay)) = &written.restore {
                    let expected = expected_bytes(&written.command);
                    std::thread::sleep(*delay);
                    if let Some(bytes) = expected {
                        if effects.clipboard_holds(written.kind, &bytes, display) {
                            let _ = effects.write_clipboard_text(prev_text, display);
                        }
                    }
                }
            } else {
                // With the fallback notice the person has not pressed Ctrl+V yet: never overwrite the clipboard.
                effects.notify(NOTICE_TITLE, NOTICE_COPIED);
            }
        }
        // A sensitive field gets no notice either: nothing about the field is shown or recorded.
        Err(Refused::SensitiveField) => {}
        Err(_) => effects.notify(NOTICE_TITLE, NOTICE_FAILED),
    }
    outcome.map(|_| ())
}

struct WrittenOffer {
    kind: Kind,
    command: WriterCommand,
    restore: Option<(String, Duration)>,
}

fn expected_bytes(command: &WriterCommand) -> Option<Vec<u8>> {
    match &command.stdin {
        Stdin::Bytes(bytes) => Some(bytes.clone()),
        Stdin::File(path) => {
            let mut file = std::fs::File::open(path).ok()?;
            let mut buf = Vec::new();
            file.by_ref().take(MAX_BYTES + 1).read_to_end(&mut buf).ok()?;
            (buf.len() as u64 <= MAX_BYTES).then_some(buf)
        }
    }
}

fn try_offer(
    path: &Path,
    display: Display,
    sensitive_field: bool,
    effects: &dyn Effects,
) -> Result<WrittenOffer, Refused> {
    if sensitive_field {
        return Err(Refused::SensitiveField);
    }
    if display == Display::None {
        return Err(Refused::NoDisplay);
    }
    let size = std::fs::metadata(path).map_err(|_| Refused::Unreadable)?.len();
    if size > MAX_BYTES {
        return Err(Refused::TooLarge);
    }
    let mut head = [0u8; 8];
    let mut file = std::fs::File::open(path).map_err(|_| Refused::Unreadable)?;
    let n = file.read(&mut head).map_err(|_| Refused::Unreadable)?;
    let kind = kind_of(&head[..n]).ok_or(Refused::NotPngOrGif)?;
    let absolute = std::fs::canonicalize(path).map_err(|_| Refused::Unreadable)?;
    let command = writer_command(kind, &absolute, display).ok_or(Refused::Unreadable)?;
    let delay = effects.restore_delay();
    let restore = if delay > Duration::ZERO {
        effects.read_clipboard_text(display).map(|text| (text, delay))
    } else {
        None
    };
    if effects.write_clipboard(&command) {
        Ok(WrittenOffer { kind, command, restore })
    } else {
        Err(Refused::WriterFailed)
    }
}

/// The real effects: a child process for the writer, `notify-send` for the notice (a failure to notify is ignored).
pub struct SystemEffects;

impl Effects for SystemEffects {
    fn write_clipboard(&self, command: &WriterCommand) -> bool {
        run_writer(command, WRITER_TIMEOUT)
    }

    fn notify(&self, title: &str, body: &str) {
        let _ = Command::new("notify-send")
            .args(["--app-name=pinshuo", "--expire-time=3000", title, body])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(|mut child| std::thread::spawn(move || child.wait()));
    }

    #[cfg(target_os = "linux")]
    fn paste(&self) -> bool {
        // Let the compositor take the new selection, and the person's trigger keys settle, before Ctrl+V goes in.
        std::thread::sleep(PASTE_SETTLE);
        crate::portal_paste::press_paste()
    }

    #[cfg(not(target_os = "linux"))]
    fn paste(&self) -> bool {
        false
    }

    fn restore_delay(&self) -> Duration {
        restore_delay_from_config()
    }

    fn read_clipboard_text(&self, display: Display) -> Option<String> {
        let types_bytes = read_clipboard_mime_types(display, WRITER_TIMEOUT)?;
        let types_str = std::str::from_utf8(&types_bytes).ok()?;
        let mime = choose_plain_text_mime(types_str, display)?;
        let bytes = read_clipboard_bytes(mime, display, WRITER_TIMEOUT, MAX_RESTORE_TEXT_BYTES)?;
        String::from_utf8(bytes).ok()
    }

    fn clipboard_holds(&self, kind: Kind, expected: &[u8], display: Display) -> bool {
        let mime = mime_of(kind);
        let Some(actual) = read_clipboard_bytes(mime, display, WRITER_TIMEOUT, MAX_BYTES as usize) else {
            return false;
        };
        actual == expected
    }

    fn write_clipboard_text(&self, text: &str, display: Display) -> bool {
        let command = match display {
            Display::Wayland => WriterCommand {
                program: "wl-copy".into(),
                args: vec!["--type".into(), "text/plain;charset=utf-8".into()],
                stdin: Stdin::Bytes(text.as_bytes().to_vec()),
            },
            Display::X11 => WriterCommand {
                program: "xclip".into(),
                args: vec!["-selection".into(), "clipboard".into(), "-t".into(), "UTF8_STRING".into()],
                stdin: Stdin::Bytes(text.as_bytes().to_vec()),
            },
            Display::None => return false,
        };
        run_writer(&command, WRITER_TIMEOUT)
    }
}

fn read_clipboard_mime_types(display: Display, timeout: Duration) -> Option<Vec<u8>> {
    match display {
        Display::Wayland => run_reader("wl-paste", &["--list-types"], timeout, 64 * 1024),
        Display::X11 => run_reader("xclip", &["-o", "-selection", "clipboard", "-t", "TARGETS"], timeout, 64 * 1024),
        Display::None => None,
    }
}

fn read_clipboard_bytes(mime: &str, display: Display, timeout: Duration, max_bytes: usize) -> Option<Vec<u8>> {
    match display {
        Display::Wayland => run_reader("wl-paste", &["--no-newline", "--type", mime], timeout, max_bytes),
        Display::X11 => run_reader("xclip", &["-o", "-selection", "clipboard", "-t", mime], timeout, max_bytes),
        Display::None => None,
    }
}

/// Runs a clipboard reader with a hard byte limit and timeout; kills it on timeout or overflow.
pub fn run_reader(program: &str, args: &[&str], timeout: Duration, max_bytes: usize) -> Option<Vec<u8>> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let limit = (max_bytes as u64).saturating_add(1);
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.by_ref().take(limit).read_to_end(&mut buf);
        buf
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if start.elapsed() < timeout => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return None;
            }
        }
    };
    let bytes = reader.join().ok()?;
    if !status.success() || bytes.len() > max_bytes {
        return None;
    }
    Some(bytes)
}

/// Runs the writer, feeds it its input and waits at most `timeout`; kills it after that. True only for exit status 0.
pub fn run_writer(command: &WriterCommand, timeout: Duration) -> bool {
    use std::io::Write;
    let stdin = match &command.stdin {
        Stdin::File(path) => match std::fs::File::open(path) {
            Ok(f) => Stdio::from(f),
            Err(_) => return false,
        },
        Stdin::Bytes(_) => Stdio::piped(),
    };
    let Ok(mut child) = Command::new(&command.program)
        .args(&command.args)
        .stdin(stdin)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    if let Stdin::Bytes(bytes) = &command.stdin {
        if let Some(mut pipe) = child.stdin.take() {
            if pipe.write_all(bytes).is_err() {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if start.elapsed() < timeout => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

/// The trigger's work, off the key handler's thread: writer and notice take tens of milliseconds and must not delay the key (ADR 0067 item 5.2: the paste is the person's).
pub fn offer_in_background(path: PathBuf, display: Display) {
    std::thread::spawn(move || {
        let _ = offer(&path, display, false, &SystemEffects);
    });
}

/// Resolves a gallery picture id to its file path on this host (ADR 0067 item 4). Never logs the id or path.
pub fn resolve_image_path(id: &str) -> Option<PathBuf> {
    if id.is_empty() {
        return None;
    }
    let dir = pinshuo_config::gallery_read::images_dir()?;
    let entries = pinshuo_config::gallery_read::read(&dir).ok()?;
    let entry = entries.iter().find(|e| e.id == id)?;
    Some(pinshuo_config::gallery_read::file_path(&dir, entry))
}

/// Resolves parallel picture ids to thumbnail paths on this host (empty string for text candidates or missing pictures).
/// Falls back to the picture's own file when no separate thumbnail exists (pictures already within 256 px).
pub fn resolve_thumbnails(ids: &[String]) -> Vec<String> {
    if ids.is_empty() || ids.iter().all(String::is_empty) {
        return Vec::new();
    }
    let Some(dir) = pinshuo_config::gallery_read::images_dir() else {
        return Vec::new();
    };
    let Ok(entries) = pinshuo_config::gallery_read::read(&dir) else {
        return Vec::new();
    };
    ids.iter()
        .map(|id| {
            if id.is_empty() {
                return String::new();
            }
            let Some(entry) = entries.iter().find(|e| e.id == *id) else {
                return String::new();
            };
            let thumb = pinshuo_config::gallery_read::thumbnail_path(&dir, entry);
            let path = if thumb.is_file() {
                thumb
            } else {
                pinshuo_config::gallery_read::file_path(&dir, entry)
            };
            path.to_str().unwrap_or_default().to_owned()
        })
        .collect()
}

/// Starts pasting a gallery picture by id on a background thread (ADR 0067 step 3).
/// Counts one use in the gallery index only when the picture was actually offered.
pub fn offer_id_in_background(id: String, display: Display) {
    if display == Display::None || id.is_empty() {
        return;
    }
    std::thread::spawn(move || {
        let Some(dir) = pinshuo_config::gallery_read::images_dir() else {
            return;
        };
        let Ok(entries) = pinshuo_config::gallery_read::read(&dir) else {
            return;
        };
        let Some(entry) = entries.iter().find(|e| e.id == id) else {
            return;
        };
        let path = pinshuo_config::gallery_read::file_path(&dir, entry);
        if offer(&path, display, false, &SystemEffects).is_ok() {
            let _ = pinshuo_config::gallery_read::record_use(&dir, &id);
        }
    });
}

/// Returns the `(virtual_key, shift)` for an active image-prefix setting when `keysym` matches it, or `None` when disabled or not the prefix.
pub fn active_prefix_key(keysym: u32) -> Option<(u32, bool)> {
    let ch = char::from_u32(keysym)?;
    if !matches!(ch, '#' | '@' | '/' | '\\' | '~') {
        return None;
    }
    let store = pinshuo_config::settings::Store::from_env().ok()?;
    let enabled = store
        .get(&pinshuo_config::settings::IMAGES)
        .is_ok_and(|e| e.value.eq_ignore_ascii_case("on"));
    if !enabled {
        return None;
    }
    let prefix = store
        .get(&pinshuo_config::settings::IMAGES_PREFIX)
        .ok()
        .and_then(|e| e.value.chars().next())
        .unwrap_or('#');
    if ch != prefix {
        return None;
    }
    match ch {
        '#' => Some((0x33, true)),
        '@' => Some((0x32, true)),
        '/' => Some((0xBF, false)),
        '\\' => Some((0xDC, false)),
        '~' => Some((0xC0, true)),
        _ => None,
    }
}

/// True when `preedit` belongs to picture prefix mode (`#`, `@`, `/`, `\`, `~`).
pub fn is_prefix_preedit(preedit: &str) -> bool {
    preedit
        .chars()
        .next()
        .is_some_and(|c| matches!(c, '#' | '@' | '/' | '\\' | '~'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn the_watch_follows_modifiers_down_and_up() {
        let w = ModifierWatch::default();
        assert!(!w.held());
        w.note(0x69, MOD_CTRL | MOD_ALT, false); // the trigger itself
        assert!(w.held());
        w.note(0xffe9, MOD_CTRL | MOD_ALT, true); // Alt released; the mask may still list it
        assert!(w.held(), "Ctrl is still down");
        w.note(0xffe3, MOD_CTRL, true); // Ctrl released with the mask still listing Ctrl
        assert!(!w.held());
        w.note(0x69, 0x10 | 0x02, false); // lock bits are not modifiers
        assert!(!w.held());
        w.note(0xffe9, MOD_ALT, true);
        assert!(!w.held());
    }

    #[test]
    fn waiting_returns_when_the_last_modifier_is_released_and_gives_up_otherwise() {
        let w = std::sync::Arc::new(ModifierWatch::default());
        w.note(0x69, MOD_CTRL | MOD_ALT, false);
        assert!(!w.wait_released(Duration::from_millis(50)), "still held: gives up");
        let releaser = w.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(60));
            releaser.note(0xffe9, MOD_CTRL, true);
            std::thread::sleep(Duration::from_millis(40));
            releaser.note(0xffe3, 0, true);
        });
        assert!(w.wait_released(Duration::from_secs(5)));
        t.join().unwrap();
    }
    use std::io::Write as _;

    const PNG: &[u8] = &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0];

    #[derive(Default)]
    struct Fake {
        ok: bool,
        /// What `paste` answers: true = the keys were pressed.
        pastes: bool,
        restore_delay: Duration,
        prev_text: Option<String>,
        still_holds: bool,
        commands: RefCell<Vec<WriterCommand>>,
        notices: RefCell<Vec<(String, String)>>,
        /// How often `paste` was called, and how many notices existed at that moment (the paste comes after the write and before any notice).
        paste_calls: RefCell<Vec<usize>>,
        restored_texts: RefCell<Vec<String>>,
        read_calls: RefCell<usize>,
        holds_checks: RefCell<Vec<(Kind, Vec<u8>)>>,
    }
    impl Effects for Fake {
        fn write_clipboard(&self, command: &WriterCommand) -> bool {
            self.commands.borrow_mut().push(command.clone());
            self.ok
        }
        fn notify(&self, title: &str, body: &str) {
            self.notices.borrow_mut().push((title.into(), body.into()));
        }
        fn paste(&self) -> bool {
            assert_eq!(self.commands.borrow().len(), self.paste_calls.borrow().len() + 1, "the paste comes after a write");
            self.paste_calls.borrow_mut().push(self.notices.borrow().len());
            self.pastes
        }
        fn restore_delay(&self) -> Duration {
            self.restore_delay
        }
        fn read_clipboard_text(&self, _display: Display) -> Option<String> {
            *self.read_calls.borrow_mut() += 1;
            self.prev_text.clone()
        }
        fn clipboard_holds(&self, kind: Kind, expected: &[u8], _display: Display) -> bool {
            self.holds_checks.borrow_mut().push((kind, expected.to_vec()));
            self.still_holds
        }
        fn write_clipboard_text(&self, text: &str, _display: Display) -> bool {
            self.restored_texts.borrow_mut().push(text.into());
            true
        }
    }

    fn file(dir: &tempfile::TempDir, name: &str, bytes: &[u8]) -> PathBuf {
        let path = dir.path().join(name);
        std::fs::File::create(&path).unwrap().write_all(bytes).unwrap();
        path
    }

    #[test]
    fn the_type_comes_from_the_content_not_the_name() {
        assert_eq!(kind_of(PNG), Some(Kind::Png));
        assert_eq!(kind_of(b"GIF89a\x01\x00"), Some(Kind::Gif));
        assert_eq!(kind_of(b"GIF87a"), Some(Kind::Gif));
        assert_eq!(kind_of(b"\xff\xd8\xff\xe0"), None, "JPEG is not accepted in step 1");
        assert_eq!(kind_of(b"<svg"), None);
        assert_eq!(kind_of(b""), None);
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake { ok: true, ..Default::default() };
        let renamed = file(&dir, "cat.png", b"not an image at all");
        assert_eq!(offer(&renamed, Display::Wayland, false, &fake), Err(Refused::NotPngOrGif));
        let png_named_txt = file(&dir, "cat.txt", PNG);
        assert_eq!(offer(&png_named_txt, Display::Wayland, false, &fake), Ok(()));
    }

    #[test]
    fn wayland_png_goes_to_wl_copy_as_image_png_from_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = file(&dir, "a.png", PNG);
        let fake = Fake { ok: true, ..Default::default() };
        assert_eq!(offer(&path, Display::Wayland, false, &fake), Ok(()));
        let commands = fake.commands.borrow();
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].program, "wl-copy");
        assert_eq!(commands[0].args, ["--type", "image/png"]);
        assert_eq!(commands[0].stdin, Stdin::File(std::fs::canonicalize(&path).unwrap()));
        assert_eq!(fake.notices.borrow().as_slice(), [(NOTICE_TITLE.into(), NOTICE_COPIED.into())]);
    }

    #[test]
    fn a_gif_goes_as_a_uri_list_entry_never_as_bare_image_gif() {
        let dir = tempfile::tempdir().unwrap();
        let path = file(&dir, "a b.gif", b"GIF89a....");
        let fake = Fake { ok: true, ..Default::default() };
        assert_eq!(offer(&path, Display::Wayland, false, &fake), Ok(()));
        let commands = fake.commands.borrow();
        assert_eq!(commands[0].args, ["--type", "text/uri-list"]);
        let Stdin::Bytes(body) = &commands[0].stdin else { panic!("a GIF is fed as bytes") };
        let body = String::from_utf8(body.clone()).unwrap();
        assert!(body.starts_with("file:///"), "{body}");
        assert!(body.ends_with("a%20b.gif\r\n"), "the space is escaped: {body}");
    }

    #[test]
    fn x11_uses_xclip_and_no_display_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = file(&dir, "a.png", PNG);
        let fake = Fake { ok: true, ..Default::default() };
        assert_eq!(offer(&path, Display::X11, false, &fake), Ok(()));
        let commands = fake.commands.borrow();
        assert_eq!(commands[0].program, "xclip");
        assert_eq!(commands[0].args, ["-selection", "clipboard", "-t", "image/png"]);
        drop(commands);
        let none = Fake { ok: true, ..Default::default() };
        assert_eq!(offer(&path, Display::None, false, &none), Err(Refused::NoDisplay));
        assert!(none.commands.borrow().is_empty());
    }

    #[test]
    fn a_pressed_paste_replaces_the_notice_and_a_missing_one_falls_back_to_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = file(&dir, "a.png", PNG);
        let pressed = Fake { ok: true, pastes: true, ..Default::default() };
        assert_eq!(offer(&path, Display::Wayland, false, &pressed), Ok(()));
        assert_eq!(pressed.paste_calls.borrow().len(), 1);
        assert!(pressed.notices.borrow().is_empty(), "the keys were pressed, so nothing needs to be said");
        let fallback = Fake { ok: true, pastes: false, ..Default::default() };
        assert_eq!(offer(&path, Display::Wayland, false, &fallback), Ok(()));
        assert_eq!(fallback.paste_calls.borrow().len(), 1);
        assert_eq!(*fallback.notices.borrow(), vec![(NOTICE_TITLE.to_string(), NOTICE_COPIED.to_string())]);
    }

    #[test]
    fn nothing_is_pressed_when_nothing_was_copied() {
        let dir = tempfile::tempdir().unwrap();
        let path = file(&dir, "a.png", PNG);
        let failed = Fake { ok: false, pastes: true, ..Default::default() };
        assert_eq!(offer(&path, Display::Wayland, false, &failed), Err(Refused::WriterFailed));
        let sensitive = Fake { ok: true, pastes: true, ..Default::default() };
        assert_eq!(offer(&path, Display::Wayland, true, &sensitive), Err(Refused::SensitiveField));
        let nodisplay = Fake { ok: true, pastes: true, ..Default::default() };
        assert_eq!(offer(&path, Display::None, false, &nodisplay), Err(Refused::NoDisplay));
        for fake in [&failed, &sensitive, &nodisplay] {
            assert!(fake.paste_calls.borrow().is_empty(), "Ctrl+V must not be pressed with a stale clipboard");
        }
    }

    #[test]
    fn a_sensitive_field_touches_nothing_and_shows_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = file(&dir, "a.png", PNG);
        let fake = Fake { ok: true, ..Default::default() };
        assert_eq!(offer(&path, Display::Wayland, true, &fake), Err(Refused::SensitiveField));
        assert!(fake.commands.borrow().is_empty(), "the writer did not run");
        assert!(fake.notices.borrow().is_empty(), "and no notice was shown");
    }

    #[test]
    fn refusals_say_so_with_a_generic_notice_that_names_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("secret-name.png");
        let fake = Fake { ok: true, ..Default::default() };
        assert_eq!(offer(&missing, Display::Wayland, false, &fake), Err(Refused::Unreadable));
        let big = dir.path().join("big.png");
        let f = std::fs::File::create(&big).unwrap();
        f.set_len(MAX_BYTES + 1).unwrap();
        assert_eq!(offer(&big, Display::Wayland, false, &fake), Err(Refused::TooLarge));
        let bad = Fake { ok: false, ..Default::default() };
        let path = file(&dir, "a.png", PNG);
        assert_eq!(offer(&path, Display::Wayland, false, &bad), Err(Refused::WriterFailed));
        for (title, body) in fake.notices.borrow().iter().chain(bad.notices.borrow().iter()) {
            assert_eq!((title.as_str(), body.as_str()), (NOTICE_TITLE, NOTICE_FAILED));
            assert!(!body.contains("secret-name"));
        }
        assert_eq!(fake.notices.borrow().len() + bad.notices.borrow().len(), 3);
    }

    #[test]
    fn the_trigger_is_exactly_ctrl_alt_i() {
        assert!(is_trigger(0x69, 0x04 | 0x08, false));
        assert!(is_trigger(0x49, 0x04 | 0x08, false), "a capital I from CapsLock still counts");
        assert!(is_trigger(0x69, 0x04 | 0x08 | 0x10 | 0x02, false), "NumLock and CapsLock are not modifiers");
        assert!(!is_trigger(0x69, 0x04 | 0x08, true), "release");
        assert!(!is_trigger(0x69, 0x04, false));
        assert!(!is_trigger(0x69, 0x08, false));
        assert!(!is_trigger(0x69, 0x04 | 0x08 | 0x01, false), "Shift");
        assert!(!is_trigger(0x69, 0x04 | 0x08 | 0x40, false), "Super");
        assert!(!is_trigger(0x6a, 0x04 | 0x08, false));
    }

    #[test]
    fn display_prefers_wayland_and_ignores_empty_values() {
        assert_eq!(display_from(Some("wayland-0"), Some(":0")), Display::Wayland);
        assert_eq!(display_from(None, Some(":0")), Display::X11);
        assert_eq!(display_from(Some(""), Some(":0")), Display::X11);
        assert_eq!(display_from(Some(""), Some("")), Display::None);
        assert_eq!(display_from(None, None), Display::None);
    }

    #[test]
    fn a_relative_gif_path_is_refused() {
        assert_eq!(writer_command(Kind::Gif, Path::new("a.gif"), Display::Wayland), None);
        assert!(writer_command(Kind::Png, Path::new("a.png"), Display::Wayland).is_some());
    }

    #[cfg(unix)]
    #[test]
    fn the_real_runner_feeds_stdin_reports_failure_and_kills_a_hung_writer() {
        let dir = tempfile::tempdir().unwrap();
        let path = file(&dir, "a.png", PNG);
        let run = |program: &str, args: &[&str], stdin: Stdin, ms: u64| {
            run_writer(
                &WriterCommand {
                    program: program.into(),
                    args: args.iter().map(|s| s.to_string()).collect(),
                    stdin,
                },
                Duration::from_millis(ms),
            )
        };
        assert!(run("cat", &[], Stdin::File(path.clone()), 2000));
        assert!(run("cat", &[], Stdin::Bytes(b"file:///x\r\n".to_vec()), 2000));
        assert!(!run("false", &[], Stdin::Bytes(vec![]), 2000));
        assert!(!run("pinshuo-no-such-program", &[], Stdin::Bytes(vec![]), 2000));
        assert!(!run("cat", &[], Stdin::File(dir.path().join("missing")), 2000));
        let start = Instant::now();
        assert!(!run("sleep", &["10"], Stdin::Bytes(vec![]), 200));
        assert!(start.elapsed() < Duration::from_secs(3), "the hung writer was killed at the timeout");
    }

    #[test]
    fn prefix_preedit_recognizes_gallery_prefixes() {
        for p in ["#", "#3", "@", "/12", "\\", "~1"] {
            assert!(is_prefix_preedit(p), "{p} should be prefix preedit");
        }
        for p in ["", "ni", "ni'hao", "a#"] {
            assert!(!is_prefix_preedit(p), "{p} should not be prefix preedit");
        }
    }

    #[test]
    fn plain_text_mime_selection_skips_images() {
        assert_eq!(
            choose_plain_text_mime("text/plain\ntext/plain;charset=utf-8\n", Display::Wayland),
            Some("text/plain;charset=utf-8")
        );
        assert_eq!(
            choose_plain_text_mime("UTF8_STRING\ntext/plain\n", Display::X11),
            Some("UTF8_STRING")
        );
        assert_eq!(
            choose_plain_text_mime("text/plain;charset=utf-8\nimage/png\n", Display::Wayland),
            None,
            "mixed image+text clipboard is not saved as plain text"
        );
        assert_eq!(choose_plain_text_mime("image/png\n", Display::Wayland), None);
        assert_eq!(choose_plain_text_mime("text/plain\n", Display::None), None);
    }

    #[test]
    fn restore_runs_only_after_automatic_paste_when_picture_still_on_clipboard() {
        let dir = tempfile::tempdir().unwrap();
        let path = file(&dir, "a.png", PNG);

        // Restores when auto-pasted and our PNG is still on the clipboard.
        let ok = Fake {
            ok: true,
            pastes: true,
            restore_delay: Duration::from_millis(1),
            prev_text: Some("previous".into()),
            still_holds: true,
            ..Default::default()
        };
        assert_eq!(offer(&path, Display::Wayland, false, &ok), Ok(()));
        assert_eq!(*ok.holds_checks.borrow(), vec![(Kind::Png, PNG.to_vec())]);
        assert_eq!(*ok.restored_texts.borrow(), vec!["previous".to_string()]);

        // Does NOT overwrite clipboard if the person copied something else in the meantime.
        let changed = Fake {
            ok: true,
            pastes: true,
            restore_delay: Duration::from_millis(1),
            prev_text: Some("previous".into()),
            still_holds: false,
            ..Default::default()
        };
        assert_eq!(offer(&path, Display::Wayland, false, &changed), Ok(()));
        assert_eq!(changed.holds_checks.borrow().len(), 1);
        assert!(changed.restored_texts.borrow().is_empty());

        // Does NOT restore on fallback notice (person has not pressed Ctrl+V yet).
        let fallback = Fake {
            ok: true,
            pastes: false,
            restore_delay: Duration::from_millis(1),
            prev_text: Some("previous".into()),
            still_holds: true,
            ..Default::default()
        };
        assert_eq!(offer(&path, Display::Wayland, false, &fallback), Ok(()));
        assert!(fallback.holds_checks.borrow().is_empty());
        assert!(fallback.restored_texts.borrow().is_empty());

        // Does NOT read clipboard when restore delay is zero or field is sensitive.
        let off = Fake {
            ok: true,
            pastes: true,
            restore_delay: Duration::ZERO,
            prev_text: Some("previous".into()),
            still_holds: true,
            ..Default::default()
        };
        assert_eq!(offer(&path, Display::Wayland, false, &off), Ok(()));
        assert_eq!(*off.read_calls.borrow(), 0);
        assert!(off.restored_texts.borrow().is_empty());

        let sensitive = Fake {
            ok: true,
            pastes: true,
            restore_delay: Duration::from_millis(1),
            prev_text: Some("secret".into()),
            still_holds: true,
            ..Default::default()
        };
        assert_eq!(offer(&path, Display::Wayland, true, &sensitive), Err(Refused::SensitiveField));
        assert_eq!(*sensitive.read_calls.borrow(), 0);
        assert!(sensitive.restored_texts.borrow().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn run_reader_enforces_byte_limit_and_timeout() {
        assert_eq!(run_reader("printf", &["hello"], Duration::from_secs(2), 10), Some(b"hello".to_vec()));
        assert_eq!(run_reader("printf", &["0123456789x"], Duration::from_secs(2), 10), None, "over limit");
        assert_eq!(run_reader("false", &[], Duration::from_secs(2), 10), None);
        let start = Instant::now();
        assert_eq!(run_reader("sleep", &["10"], Duration::from_millis(150), 10), None);
        assert!(start.elapsed() < Duration::from_secs(3));
    }
}
