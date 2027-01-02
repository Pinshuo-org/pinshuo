//! Wire protocol between the TSF DLL and the proxy process, byte-identical to the C++ version `frontends/tsf/src/ipc.h`.
//!
//! Frame: u32 little-endian payload length + payload; payload: u8 message type + fields. String: u32 length + UTF-8 bytes. Integers are always little-endian.
//! Request and reply: the DLL sends `Key` and then synchronously waits for `KeyReply`; before `KeyReply` the proxy may first send several `Render` and `Commit`.
//! Unprompted push: when no request is waiting, the proxy may also send `Render` on its own (the Gateway merges more candidates in the background, or drops the composition,
//! see `PinyinEvents`). There is no new message type: during composition the DLL uses a timer to pick up frames from the pipe.
//! Consistency is guaranteed by the golden bytes generated from the C++ version's `ipc.h` in the `tests` module.

use std::io::{self, Read, Write};

pub const PROTOCOL_VERSION: u32 = 1;
/// Upper limit on a single frame's payload, to prevent allocating memory from a garbage length sent by a faulty peer.
pub const MAX_FRAME_PAYLOAD: u32 = 1 << 20;
/// Maximum candidates per page; 64 is a defense against garbage data.
pub const MAX_CANDIDATES: u32 = 64;

/// Modifier bit positions; values match the IBus modifier masks.
pub const MOD_SHIFT: u32 = 1 << 0;
pub const MOD_CTRL: u32 = 1 << 2;
pub const MOD_ALT: u32 = 1 << 3;
pub const MOD_SUPER: u32 = 1 << 6;

/// Feature bit in `Hello` and `HelloAck`: this side speaks the voice messages. A side without it never receives one, so an older DLL or proxy keeps working.
pub const FEATURE_VOICE: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Msg {
    // DLL → proxy
    Hello = 0x01,
    Key = 0x02,
    Focus = 0x03,
    Reset = 0x04,
    PickRow = 0x05,
    Caret = 0x06,
    Bye = 0x07,
    VoiceKey = 0x08,
    VoiceCancel = 0x09,
    // Proxy → DLL
    HelloAck = 0x81,
    Render = 0x82,
    Commit = 0x83,
    KeyReply = 0x84,
    Voice = 0x85,
    VoiceKeyName = 0x86,
}

impl Msg {
    pub fn from_u8(v: u8) -> Option<Msg> {
        Some(match v {
            0x01 => Msg::Hello,
            0x02 => Msg::Key,
            0x03 => Msg::Focus,
            0x04 => Msg::Reset,
            0x05 => Msg::PickRow,
            0x06 => Msg::Caret,
            0x07 => Msg::Bye,
            0x08 => Msg::VoiceKey,
            0x09 => Msg::VoiceCancel,
            0x81 => Msg::HelloAck,
            0x82 => Msg::Render,
            0x83 => Msg::Commit,
            0x84 => Msg::KeyReply,
            0x85 => Msg::Voice,
            0x86 => Msg::VoiceKeyName,
            _ => return None,
        })
    }
}

/// Writes one message's payload; `frame()` gives the complete frame with its length prefix.
pub struct Writer {
    buf: Vec<u8>,
}

impl Writer {
    pub fn new(t: Msg) -> Self {
        Writer { buf: vec![t as u8] }
    }
    pub fn u8(mut self, v: u8) -> Self {
        self.buf.push(v);
        self
    }
    pub fn u32(mut self, v: u32) -> Self {
        self.buf.extend_from_slice(&v.to_le_bytes());
        self
    }
    pub fn i32(self, v: i32) -> Self {
        self.u32(v as u32)
    }
    pub fn u64(mut self, v: u64) -> Self {
        self.buf.extend_from_slice(&v.to_le_bytes());
        self
    }
    pub fn str(mut self, s: &str) -> Self {
        self.buf.extend_from_slice(&(s.len() as u32).to_le_bytes());
        self.buf.extend_from_slice(s.as_bytes());
        self
    }
    pub fn frame(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(4 + self.buf.len());
        out.extend_from_slice(&(self.buf.len() as u32).to_le_bytes());
        out.extend_from_slice(&self.buf);
        out
    }
}

/// Reads a payload. Any out-of-bounds read sets `ok()` to false and returns a zero value; the caller checks once after reading.
pub struct Reader<'a> {
    p: &'a [u8],
    pos: usize,
    ok: bool,
}

impl<'a> Reader<'a> {
    pub fn new(payload: &'a [u8]) -> Self {
        Reader { p: payload, pos: 0, ok: !payload.is_empty() }
    }
    fn need(&mut self, k: usize) -> bool {
        if !self.ok || self.p.len() - self.pos < k {
            self.ok = false;
            return false;
        }
        true
    }
    /// Message type; an unknown type returns None and makes `ok()` false.
    pub fn msg(&mut self) -> Option<Msg> {
        let t = self.u8();
        let m = Msg::from_u8(t);
        if m.is_none() {
            self.ok = false;
        }
        m
    }
    pub fn u8(&mut self) -> u8 {
        if !self.need(1) {
            return 0;
        }
        let v = self.p[self.pos];
        self.pos += 1;
        v
    }
    pub fn u32(&mut self) -> u32 {
        if !self.need(4) {
            return 0;
        }
        let v = u32::from_le_bytes(self.p[self.pos..self.pos + 4].try_into().unwrap());
        self.pos += 4;
        v
    }
    pub fn i32(&mut self) -> i32 {
        self.u32() as i32
    }
    pub fn u64(&mut self) -> u64 {
        if !self.need(8) {
            return 0;
        }
        let v = u64::from_le_bytes(self.p[self.pos..self.pos + 8].try_into().unwrap());
        self.pos += 8;
        v
    }
    pub fn str(&mut self) -> String {
        let len = self.u32() as usize;
        if !self.ok || !self.need(len) {
            return String::new();
        }
        // The C++ version does not validate UTF-8; here invalid bytes are leniently replaced, so garbage data from the peer does not panic.
        let s = String::from_utf8_lossy(&self.p[self.pos..self.pos + len]).into_owned();
        self.pos += len;
        s
    }
    pub fn ok(&self) -> bool {
        self.ok
    }
    pub fn at_end(&self) -> bool {
        self.pos == self.p.len()
    }
}

/// Visual effect of one keypress.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RenderState {
    pub composing: bool,
    pub preedit: String,
    /// Caret position, counted in bytes of the preedit.
    pub cursor: u32,
    pub highlight: u32,
    pub candidates: Vec<String>,
    /// The UI helper's candidate card draws these: the DLL does not draw its own candidate window, and the preedit text in the application is left empty (the card draws it instead).
    /// When encoding, one extra byte is written only if true; when false, the frame is byte-identical to older versions without this field; old frames decode as false.
    pub card: bool,
}

pub fn encode_render(s: &RenderState) -> Vec<u8> {
    let mut w = Writer::new(Msg::Render).u8(s.composing as u8).str(&s.preedit).u32(s.cursor).u32(s.highlight).u32(s.candidates.len() as u32);
    for c in &s.candidates {
        w = w.str(c);
    }
    if s.card {
        w = w.u8(1);
    }
    w.frame()
}

pub fn decode_render(r: &mut Reader) -> Option<RenderState> {
    let composing = r.u8() != 0;
    let preedit = r.str();
    let cursor = r.u32();
    let highlight = r.u32();
    let n = r.u32();
    if !r.ok() || n > MAX_CANDIDATES {
        return None;
    }
    let mut candidates = Vec::with_capacity(n as usize);
    for _ in 0..n {
        candidates.push(r.str());
    }
    let card = if r.at_end() { false } else { r.u8() != 0 };
    if !r.ok() {
        return None;
    }
    Some(RenderState { composing, preedit, cursor, highlight, candidates, card })
}

/// DLL → proxy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToProxy {
    /// `features` is written only when non-zero, so the frame without it is byte-identical to the older one.
    Hello { version: u32, instance: u64, pid: u32, features: u32 },
    Key { keysym: u32, mods: u32, release: bool, probe: bool },
    Focus { focus_in: bool },
    Reset,
    PickRow(u32),
    Caret { x: i32, y: i32, w: i32, h: i32 },
    Bye,
    /// The voice key went down or up. No reply is awaited; the proxy answers with pushed `Voice` frames. `sensitive`: the field is a password or PIN field.
    VoiceKey { down: bool, sensitive: bool },
    /// Another key was typed while the voice key was held: drop the recording. No reply.
    VoiceCancel,
}

impl ToProxy {
    pub fn encode(&self) -> Vec<u8> {
        match *self {
            ToProxy::Hello { version, instance, pid, features } => {
                let w = Writer::new(Msg::Hello).u32(version).u64(instance).u32(pid);
                if features == 0 { w.frame() } else { w.u32(features).frame() }
            }
            ToProxy::VoiceKey { down, sensitive } => Writer::new(Msg::VoiceKey).u8(down as u8).u8(sensitive as u8).frame(),
            ToProxy::VoiceCancel => Writer::new(Msg::VoiceCancel).frame(),
            ToProxy::Key { keysym, mods, release, probe } => Writer::new(Msg::Key).u32(keysym).u32(mods).u8(release as u8).u8(probe as u8).frame(),
            ToProxy::Focus { focus_in } => Writer::new(Msg::Focus).u8(focus_in as u8).frame(),
            ToProxy::Reset => Writer::new(Msg::Reset).frame(),
            ToProxy::PickRow(i) => Writer::new(Msg::PickRow).u32(i).frame(),
            ToProxy::Caret { x, y, w, h } => Writer::new(Msg::Caret).i32(x).i32(y).i32(w).i32(h).frame(),
            ToProxy::Bye => Writer::new(Msg::Bye).frame(),
        }
    }

    pub fn decode(payload: &[u8]) -> Option<ToProxy> {
        let mut r = Reader::new(payload);
        let m = r.msg()?;
        let v = match m {
            Msg::Hello => {
                let (version, instance, pid) = (r.u32(), r.u64(), r.u32());
                let features = if r.at_end() { 0 } else { r.u32() };
                ToProxy::Hello { version, instance, pid, features }
            }
            Msg::VoiceKey => ToProxy::VoiceKey { down: r.u8() != 0, sensitive: r.u8() != 0 },
            Msg::VoiceCancel => ToProxy::VoiceCancel,
            Msg::Key => ToProxy::Key { keysym: r.u32(), mods: r.u32(), release: r.u8() != 0, probe: r.u8() != 0 },
            Msg::Focus => ToProxy::Focus { focus_in: r.u8() != 0 },
            Msg::Reset => ToProxy::Reset,
            Msg::PickRow => ToProxy::PickRow(r.u32()),
            Msg::Caret => ToProxy::Caret { x: r.i32(), y: r.i32(), w: r.i32(), h: r.i32() },
            Msg::Bye => ToProxy::Bye,
            _ => return None,
        };
        r.ok().then_some(v)
    }
}

/// Proxy → DLL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FromProxy {
    HelloAck { version: u32, gateway_ok: bool, features: u32 },
    Render(RenderState),
    Commit(String),
    KeyReply { eaten: bool },
    /// Where voice input stands: `active` from the press until it ends, `choice` while the multi-engine choice card owns the keyboard,
    /// `preedit` the voice line to show in the application (empty: remove it; the helper's panel draws it when it can).
    Voice { active: bool, choice: bool, preedit: String },
    /// The configured voice key (the `voice-key` setting, an X11 key name; empty is the default, right Alt).
    VoiceKeyName(String),
}

impl FromProxy {
    pub fn encode(&self) -> Vec<u8> {
        match self {
            FromProxy::HelloAck { version, gateway_ok, features } => {
                let w = Writer::new(Msg::HelloAck).u32(*version).u8(*gateway_ok as u8);
                if *features == 0 { w.frame() } else { w.u32(*features).frame() }
            }
            FromProxy::Voice { active, choice, preedit } => Writer::new(Msg::Voice).u8(*active as u8).u8(*choice as u8).str(preedit).frame(),
            FromProxy::VoiceKeyName(name) => Writer::new(Msg::VoiceKeyName).str(name).frame(),
            FromProxy::Render(s) => encode_render(s),
            FromProxy::Commit(t) => Writer::new(Msg::Commit).str(t).frame(),
            FromProxy::KeyReply { eaten } => Writer::new(Msg::KeyReply).u8(*eaten as u8).frame(),
        }
    }

    pub fn decode(payload: &[u8]) -> Option<FromProxy> {
        let mut r = Reader::new(payload);
        let m = r.msg()?;
        let v = match m {
            Msg::HelloAck => {
                let (version, gateway_ok) = (r.u32(), r.u8() != 0);
                let features = if r.at_end() { 0 } else { r.u32() };
                FromProxy::HelloAck { version, gateway_ok, features }
            }
            Msg::Voice => FromProxy::Voice { active: r.u8() != 0, choice: r.u8() != 0, preedit: r.str() },
            Msg::VoiceKeyName => FromProxy::VoiceKeyName(r.str()),
            Msg::Render => FromProxy::Render(decode_render(&mut r)?),
            Msg::Commit => FromProxy::Commit(r.str()),
            Msg::KeyReply => FromProxy::KeyReply { eaten: r.u8() != 0 },
            _ => return None,
        };
        r.ok().then_some(v)
    }
}

/// Reads a frame's payload from a byte stream. A length over the limit is a protocol error (`InvalidData`) and nothing is allocated.
pub fn read_frame<R: Read>(r: &mut R) -> io::Result<Vec<u8>> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len)?;
    let n = u32::from_le_bytes(len);
    if n == 0 || n > MAX_FRAME_PAYLOAD {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("bad frame length {n}")));
    }
    let mut buf = vec![0u8; n as usize];
    r.read_exact(&mut buf)?;
    Ok(buf)
}

pub fn write_frame<W: Write>(w: &mut W, frame: &[u8]) -> io::Result<()> {
    w.write_all(frame)?;
    w.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        s.split_whitespace().map(|b| u8::from_str_radix(b, 16).unwrap()).collect()
    }

    // The golden bytes below were generated on the same machine by the C++ version's ipc.h Writer and encodeRender (the C++ version has been deleted, see git history and frontends/tsf/README.md),
    // they were not derived from the spec: the two implementations' consistency is defined by them.
    const HELLO: &str = "11 00 00 00 01 01 00 00 00 08 07 06 05 04 03 02 01 92 10 00 00";
    const KEY: &str = "0b 00 00 00 02 6e 00 00 00 05 00 00 00 00 01";
    const FOCUS_IN: &str = "02 00 00 00 03 01";
    const RESET: &str = "01 00 00 00 04";
    const PICKROW: &str = "05 00 00 00 05 03 00 00 00";
    const CARET: &str = "11 00 00 00 06 fb ff ff ff 64 00 00 00 07 00 00 00 18 00 00 00";
    const BYE: &str = "01 00 00 00 07";
    const HELLO_ACK: &str = "06 00 00 00 81 01 00 00 00 01";
    const RENDER: &str = "30 00 00 00 82 01 06 00 00 00 6e 69 20 68 61 6f 06 00 00 00 01 00 00 00 03 00 00 00 06 00 00 00 e4 bd a0 e5 a5 bd 03 00 00 00 e4 bd a0 03 00 00 00 e5 b0 bc";
    const COMMIT: &str = "0b 00 00 00 83 06 00 00 00 e4 bd a0 e5 a5 bd";
    const KEYREPLY: &str = "02 00 00 00 84 01";

    #[test]
    fn to_proxy_matches_cpp_bytes() {
        let cases: Vec<(ToProxy, &str)> = vec![
            (ToProxy::Hello { version: 1, instance: 0x0102030405060708, pid: 4242, features: 0 }, HELLO),
            (ToProxy::Key { keysym: 0x6e, mods: MOD_SHIFT | MOD_CTRL, release: false, probe: true }, KEY),
            (ToProxy::Focus { focus_in: true }, FOCUS_IN),
            (ToProxy::Reset, RESET),
            (ToProxy::PickRow(3), PICKROW),
            (ToProxy::Caret { x: -5, y: 100, w: 7, h: 24 }, CARET),
            (ToProxy::Bye, BYE),
        ];
        for (msg, golden) in cases {
            let bytes = msg.encode();
            assert_eq!(bytes, hex(golden), "encode {msg:?}");
            // Decode: strip the 4-byte length prefix
            assert_eq!(ToProxy::decode(&bytes[4..]), Some(msg.clone()), "decode {msg:?}");
        }
    }

    #[test]
    fn from_proxy_matches_cpp_bytes() {
        let render = RenderState { composing: true, preedit: "ni hao".into(), cursor: 6, highlight: 1, candidates: vec!["你好".into(), "你".into(), "尼".into()], card: false };
        let cases: Vec<(FromProxy, &str)> = vec![
            (FromProxy::HelloAck { version: 1, gateway_ok: true, features: 0 }, HELLO_ACK),
            (FromProxy::Render(render), RENDER),
            (FromProxy::Commit("你好".into()), COMMIT),
            (FromProxy::KeyReply { eaten: true }, KEYREPLY),
        ];
        for (msg, golden) in cases {
            let bytes = msg.encode();
            assert_eq!(bytes, hex(golden), "encode {msg:?}");
            assert_eq!(FromProxy::decode(&bytes[4..]), Some(msg.clone()), "decode {msg:?}");
        }
    }

    #[test]
    fn rejects_garbage_like_cpp() {
        // Empty payload, unknown type, out-of-bounds read, and candidate count over the limit must all fail to decode, and must not panic.
        assert_eq!(ToProxy::decode(&[]), None);
        assert_eq!(ToProxy::decode(&[0x7f]), None);
        assert_eq!(ToProxy::decode(&hex("02 6e 00")), None); // Key is truncated
        assert_eq!(FromProxy::decode(&hex("82 01 00 00 00 00 00 00 00 00 00 00 00 ff ff ff ff")), None); // candidate count 4294967295
        assert_eq!(FromProxy::decode(&hex("83 ff ff ff 7f 41")), None); // string length exceeds payload
        // Wrong direction: a proxy message must not be decoded as a DLL message
        assert_eq!(ToProxy::decode(&hex("84 01")), None);
        assert_eq!(FromProxy::decode(&hex("02 00 00 00 00 00 00 00 00 00 00")), None);
    }

    #[test]
    fn frame_io_enforces_limits() {
        let ok = ToProxy::Reset.encode();
        assert_eq!(read_frame(&mut &ok[..]).unwrap(), vec![0x04]);
        // Length 0, over the limit, and truncated are all errors
        assert!(read_frame(&mut &hex("00 00 00 00")[..]).is_err());
        assert!(read_frame(&mut &hex("01 00 10 00 04")[..]).is_err());
        assert!(read_frame(&mut &hex("05 00 00 00 04")[..]).is_err());
    }

    #[test]
    fn voice_messages_round_trip_and_old_handshakes_still_decode() {
        for msg in [
            ToProxy::Hello { version: 1, instance: 7, pid: 8, features: FEATURE_VOICE },
            ToProxy::VoiceKey { down: true, sensitive: false },
            ToProxy::VoiceKey { down: false, sensitive: true },
            ToProxy::VoiceCancel,
        ] {
            assert_eq!(ToProxy::decode(&msg.encode()[4..]), Some(msg.clone()), "{msg:?}");
        }
        for msg in [
            FromProxy::HelloAck { version: 1, gateway_ok: true, features: FEATURE_VOICE },
            FromProxy::Voice { active: true, choice: false, preedit: "正在聆听...".into() },
            FromProxy::VoiceKeyName("Pause".into()),
        ] {
            assert_eq!(FromProxy::decode(&msg.encode()[4..]), Some(msg.clone()), "{msg:?}");
        }
    }

    #[test]
    fn lossy_utf8_does_not_panic() {
        let mut r = Reader::new(&[0x83, 2, 0, 0, 0, 0xff, 0xfe]);
        assert_eq!(r.msg(), Some(Msg::Commit));
        let s = r.str();
        assert!(r.ok() && s.contains('\u{fffd}'));
    }
}
