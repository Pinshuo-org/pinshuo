//! TSF 的 DLL 与代理进程之间的线协议,与 C++ 版 `frontends/tsf/src/ipc.h` 字节一致。
//!
//! 帧:u32 小端的载荷长度 + 载荷;载荷:u8 消息类型 + 字段。字符串:u32 长度 + UTF-8 字节。整数一律小端。
//! 请求与应答:DLL 发出 `Key` 后同步等 `KeyReply`;`KeyReply` 之前代理可能先发若干 `Render` 和 `Commit`。
//! 主动推送:没有请求在等时,代理也可能单独发 `Render`(Gateway 在后台整合出更多候选、或丢弃了组合,
//! 见 `PinyinEvents`)。没有新消息类型:DLL 在组合期间用定时器取走管道里的帧。
//! 一致性由 `tests` 里 C++ 版 `ipc.h` 生成的黄金字节保证。

use std::io::{self, Read, Write};

pub const PROTOCOL_VERSION: u32 = 1;
/// 单帧载荷上限,防止对端出错时按垃圾长度分配内存。
pub const MAX_FRAME_PAYLOAD: u32 = 1 << 20;
/// 一页最多几个候选;64 是对垃圾数据的防线。
pub const MAX_CANDIDATES: u32 = 64;

/// 修饰键位,取值与 IBus 的修饰键掩码同值。
pub const MOD_SHIFT: u32 = 1 << 0;
pub const MOD_CTRL: u32 = 1 << 2;
pub const MOD_ALT: u32 = 1 << 3;
pub const MOD_SUPER: u32 = 1 << 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Msg {
    // DLL → 代理
    Hello = 0x01,
    Key = 0x02,
    Focus = 0x03,
    Reset = 0x04,
    PickRow = 0x05,
    Caret = 0x06,
    Bye = 0x07,
    // 代理 → DLL
    HelloAck = 0x81,
    Render = 0x82,
    Commit = 0x83,
    KeyReply = 0x84,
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
            0x81 => Msg::HelloAck,
            0x82 => Msg::Render,
            0x83 => Msg::Commit,
            0x84 => Msg::KeyReply,
            _ => return None,
        })
    }
}

/// 写一条消息的载荷,`frame()` 给出带长度前缀的完整帧。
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

/// 读载荷。任何一次越界读都把 `ok()` 置为假并返回零值;调用者读完后检查一次。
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
    /// 消息类型;未知类型返回 None 并使 `ok()` 为假。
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
        // C++ 版不校验 UTF-8;这里宽容地替换非法字节,不因对端的垃圾数据 panic。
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

/// 一次按键产生的画面效果。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RenderState {
    pub composing: bool,
    pub preedit: String,
    /// 光标位置,按预编辑里的字节计。
    pub cursor: u32,
    pub highlight: u32,
    pub candidates: Vec<String>,
    /// 界面辅助进程的候选卡片在画这些内容:DLL 不画自己的候选窗,应用里的预编辑文字也留空(卡片替它画)。
    /// 编码时只有为真才多写一个字节,为假时帧与不带这个字段的旧版本逐字节相同;旧帧解码出来是假。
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

/// DLL → 代理。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToProxy {
    Hello { version: u32, instance: u64, pid: u32 },
    Key { keysym: u32, mods: u32, release: bool, probe: bool },
    Focus { focus_in: bool },
    Reset,
    PickRow(u32),
    Caret { x: i32, y: i32, w: i32, h: i32 },
    Bye,
}

impl ToProxy {
    pub fn encode(&self) -> Vec<u8> {
        match *self {
            ToProxy::Hello { version, instance, pid } => Writer::new(Msg::Hello).u32(version).u64(instance).u32(pid).frame(),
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
            Msg::Hello => ToProxy::Hello { version: r.u32(), instance: r.u64(), pid: r.u32() },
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

/// 代理 → DLL。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FromProxy {
    HelloAck { version: u32, gateway_ok: bool },
    Render(RenderState),
    Commit(String),
    KeyReply { eaten: bool },
}

impl FromProxy {
    pub fn encode(&self) -> Vec<u8> {
        match self {
            FromProxy::HelloAck { version, gateway_ok } => Writer::new(Msg::HelloAck).u32(*version).u8(*gateway_ok as u8).frame(),
            FromProxy::Render(s) => encode_render(s),
            FromProxy::Commit(t) => Writer::new(Msg::Commit).str(t).frame(),
            FromProxy::KeyReply { eaten } => Writer::new(Msg::KeyReply).u8(*eaten as u8).frame(),
        }
    }

    pub fn decode(payload: &[u8]) -> Option<FromProxy> {
        let mut r = Reader::new(payload);
        let m = r.msg()?;
        let v = match m {
            Msg::HelloAck => FromProxy::HelloAck { version: r.u32(), gateway_ok: r.u8() != 0 },
            Msg::Render => FromProxy::Render(decode_render(&mut r)?),
            Msg::Commit => FromProxy::Commit(r.str()),
            Msg::KeyReply => FromProxy::KeyReply { eaten: r.u8() != 0 },
            _ => return None,
        };
        r.ok().then_some(v)
    }
}

/// 从字节流读一帧载荷。长度超过上限按协议错误处理(`InvalidData`),不分配。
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

    // 下面的黄金字节由 C++ 版 ipc.h 的 Writer 和 encodeRender 在同一台机器上生成(C++ 版已删除,见 git 历史和 frontends/tsf/README.md),
    // 不是按规格推出来的:两种实现的一致性以它们为准。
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
            (ToProxy::Hello { version: 1, instance: 0x0102030405060708, pid: 4242 }, HELLO),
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
            // 解码:去掉 4 字节长度前缀
            assert_eq!(ToProxy::decode(&bytes[4..]), Some(msg.clone()), "decode {msg:?}");
        }
    }

    #[test]
    fn from_proxy_matches_cpp_bytes() {
        let render = RenderState { composing: true, preedit: "ni hao".into(), cursor: 6, highlight: 1, candidates: vec!["你好".into(), "你".into(), "尼".into()], card: false };
        let cases: Vec<(FromProxy, &str)> = vec![
            (FromProxy::HelloAck { version: 1, gateway_ok: true }, HELLO_ACK),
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
        // 空载荷、未知类型、越界读、候选数超限都不能成功解码,也不能 panic。
        assert_eq!(ToProxy::decode(&[]), None);
        assert_eq!(ToProxy::decode(&[0x7f]), None);
        assert_eq!(ToProxy::decode(&hex("02 6e 00")), None); // Key 被截断
        assert_eq!(FromProxy::decode(&hex("82 01 00 00 00 00 00 00 00 00 00 00 00 ff ff ff ff")), None); // 候选数 4294967295
        assert_eq!(FromProxy::decode(&hex("83 ff ff ff 7f 41")), None); // 字符串长度超过载荷
        // 方向不对:代理消息不能被当作 DLL 消息解
        assert_eq!(ToProxy::decode(&hex("84 01")), None);
        assert_eq!(FromProxy::decode(&hex("02 00 00 00 00 00 00 00 00 00 00")), None);
    }

    #[test]
    fn frame_io_enforces_limits() {
        let ok = ToProxy::Reset.encode();
        assert_eq!(read_frame(&mut &ok[..]).unwrap(), vec![0x04]);
        // 长度为 0、超过上限、被截断都是错误
        assert!(read_frame(&mut &hex("00 00 00 00")[..]).is_err());
        assert!(read_frame(&mut &hex("01 00 10 00 04")[..]).is_err());
        assert!(read_frame(&mut &hex("05 00 00 00 04")[..]).is_err());
    }

    #[test]
    fn lossy_utf8_does_not_panic() {
        let mut r = Reader::new(&[0x83, 2, 0, 0, 0, 0xff, 0xfe]);
        assert_eq!(r.msg(), Some(Msg::Commit));
        let s = r.str();
        assert!(r.ok() && s.contains('\u{fffd}'));
    }
}
