// TSF 的 DLL 与代理进程之间的线协议(决策 0015)。头文件即协议,两端共用,不依赖 Windows 头文件,所以也能在别的平台上单测。
//
// 传输:命名管道(字节模式),每个 TSF 线程(一个宿主应用里的一个输入线程)一条连接。
// 帧:u32 小端的载荷长度 + 载荷;载荷:u8 消息类型 + 字段。字符串:u32 长度 + UTF-8 字节。整数一律小端。
// 请求与应答:DLL 发出 Key 后同步等 KeyReply。KeyReply 之前代理可能先发若干 Render 和 Commit(同一次按键产生的效果),
// DLL 把它们收齐,在 KeyReply 到达后一并应用到文本里。
// 代理不会主动发消息给没有进行中请求的 DLL(这一版没有语音,语音需要的推送通道见决策 0015 的"后续")。
#pragma once

#include <cstdint>
#include <cstring>
#include <string>
#include <vector>

namespace pinshuo::tsf {

constexpr uint32_t kProtocolVersion = 1;
// 单帧载荷上限,防止对端出错时按垃圾长度分配内存。
constexpr uint32_t kMaxFramePayload = 1u << 20;

enum class Msg : uint8_t {
    // DLL → 代理
    Hello = 0x01,   // u32 协议版本, u64 实例号, u32 进程号
    Key = 0x02,     // u32 keysym, u32 mods, u8 release, u8 probe
    Focus = 0x03,   // u8 in(0 = 失焦或停用:放手会话)
    Reset = 0x04,   // 应用重置了输入框
    PickRow = 0x05, // u32 页内行号(鼠标点候选)
    Caret = 0x06,   // i32 x, y, w, h(屏幕像素)
    Bye = 0x07,
    // 代理 → DLL
    HelloAck = 0x81, // u32 协议版本, u8 Gateway 地址可用
    Render = 0x82,   // u8 composing, str preedit, u32 cursor(字节), u32 高亮行, u32 n, n × str 候选
    Commit = 0x83,   // str 要上屏的文字
    KeyReply = 0x84, // u8 eaten
};

// 修饰键位,取值与 IBus 的修饰键掩码同值。
constexpr uint32_t kModShift = 1u << 0;
constexpr uint32_t kModCtrl = 1u << 2;
constexpr uint32_t kModAlt = 1u << 3;
constexpr uint32_t kModSuper = 1u << 6;

class Writer {
public:
    explicit Writer(Msg type) { buf_.push_back(static_cast<char>(type)); }
    Writer &u8(uint8_t v) {
        buf_.push_back(static_cast<char>(v));
        return *this;
    }
    Writer &u32(uint32_t v) {
        for (int i = 0; i < 4; ++i) buf_.push_back(static_cast<char>((v >> (8 * i)) & 0xff));
        return *this;
    }
    Writer &i32(int32_t v) { return u32(static_cast<uint32_t>(v)); }
    Writer &u64(uint64_t v) {
        for (int i = 0; i < 8; ++i) buf_.push_back(static_cast<char>((v >> (8 * i)) & 0xff));
        return *this;
    }
    Writer &str(const std::string &s) {
        u32(static_cast<uint32_t>(s.size()));
        buf_.append(s);
        return *this;
    }
    // 带长度前缀的完整帧。
    std::string frame() const {
        std::string out;
        const uint32_t n = static_cast<uint32_t>(buf_.size());
        for (int i = 0; i < 4; ++i) out.push_back(static_cast<char>((n >> (8 * i)) & 0xff));
        out.append(buf_);
        return out;
    }

private:
    std::string buf_;
};

// 读载荷。任何一次越界读都把 ok() 置为假并返回零值;调用者在读完后检查一次。
// Reader 只引用载荷,不拷贝:载荷要比 Reader 活得久,所以不接受临时字符串(编译期拒绝)。
class Reader {
public:
    explicit Reader(std::string &&) = delete;
    explicit Reader(const std::string &payload) : p_(payload.data()), n_(payload.size()) {
        if (n_ == 0) ok_ = false;
    }
    Msg type() {
        const uint8_t t = u8();
        return static_cast<Msg>(t);
    }
    uint8_t u8() {
        if (!need(1)) return 0;
        return static_cast<uint8_t>(p_[pos_++]);
    }
    uint32_t u32() {
        if (!need(4)) return 0;
        uint32_t v = 0;
        for (int i = 0; i < 4; ++i) v |= static_cast<uint32_t>(static_cast<uint8_t>(p_[pos_ + i])) << (8 * i);
        pos_ += 4;
        return v;
    }
    int32_t i32() { return static_cast<int32_t>(u32()); }
    uint64_t u64() {
        if (!need(8)) return 0;
        uint64_t v = 0;
        for (int i = 0; i < 8; ++i) v |= static_cast<uint64_t>(static_cast<uint8_t>(p_[pos_ + i])) << (8 * i);
        pos_ += 8;
        return v;
    }
    std::string str() {
        const uint32_t len = u32();
        if (!ok_ || !need(len)) return {};
        std::string s(p_ + pos_, len);
        pos_ += len;
        return s;
    }
    bool ok() const { return ok_; }
    bool atEnd() const { return pos_ == n_; }

private:
    bool need(size_t k) {
        if (!ok_ || n_ - pos_ < k) {
            ok_ = false;
            return false;
        }
        return true;
    }
    const char *p_;
    size_t n_;
    size_t pos_ = 0;
    bool ok_ = true;
};

// 一次按键产生的画面效果,DLL 一侧收集后应用。
struct RenderState {
    bool composing = false;
    std::string preedit;
    uint32_t cursor = 0;
    uint32_t highlight = 0;
    std::vector<std::string> candidates;
};

inline std::string encodeRender(const RenderState &s) {
    Writer w(Msg::Render);
    w.u8(s.composing ? 1 : 0).str(s.preedit).u32(s.cursor).u32(s.highlight).u32(static_cast<uint32_t>(s.candidates.size()));
    for (const auto &c : s.candidates) w.str(c);
    return w.frame();
}

inline bool decodeRender(Reader &r, RenderState *out) {
    RenderState s;
    s.composing = r.u8() != 0;
    s.preedit = r.str();
    s.cursor = r.u32();
    s.highlight = r.u32();
    const uint32_t n = r.u32();
    if (!r.ok() || n > 64) return false; // 一页最多几个候选;64 是对垃圾数据的防线
    for (uint32_t i = 0; i < n; ++i) s.candidates.push_back(r.str());
    if (!r.ok()) return false;
    *out = std::move(s);
    return true;
}

} // namespace pinshuo::tsf
