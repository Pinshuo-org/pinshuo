// 线协议的编码和解码。不依赖 Windows 和 gRPC,任何平台都能编译运行。
#include <iostream>
#include <string>

#include "ipc.h"

using namespace pinshuo::tsf;

namespace {
int failures = 0;
void check(bool ok, const char *what) {
    std::cout << (ok ? "PASS " : "FAIL ") << what << "\n";
    if (!ok) ++failures;
}

// 去掉帧头,得到载荷。
std::string payloadOf(const std::string &frame) {
    uint32_t n = 0;
    for (int i = 0; i < 4; ++i) n |= static_cast<uint32_t>(static_cast<uint8_t>(frame[i])) << (8 * i);
    return frame.substr(4, n);
}
} // namespace

int main() {
    {
        const std::string frame = Writer(Msg::Key).u32(0x6e).u32(kModCtrl | kModAlt).u8(1).u8(0).frame();
        check(frame.size() == 4 + 1 + 4 + 4 + 1 + 1, "Key frame has the expected size");
        const std::string p = payloadOf(frame);
        Reader r(p);
        check(r.type() == Msg::Key, "type round-trips");
        check(r.u32() == 0x6e, "keysym round-trips");
        check(r.u32() == (kModCtrl | kModAlt), "modifiers round-trip");
        check(r.u8() == 1 && r.u8() == 0, "flags round-trip");
        check(r.ok() && r.atEnd(), "reader consumed everything without error");
    }
    {
        const std::string frame = Writer(Msg::Hello).u32(kProtocolVersion).u64(0x0123456789abcdefULL).u32(4242).frame();
        const std::string p = payloadOf(frame);
        Reader r(p);
        r.type();
        check(r.u32() == kProtocolVersion, "version round-trips");
        check(r.u64() == 0x0123456789abcdefULL, "u64 round-trips");
        check(r.u32() == 4242 && r.ok(), "pid round-trips");
    }
    {
        const std::string frame = Writer(Msg::Caret).i32(-5).i32(1920).i32(0).i32(-1).frame();
        const std::string p = payloadOf(frame);
        Reader r(p);
        r.type();
        check(r.i32() == -5 && r.i32() == 1920 && r.i32() == 0 && r.i32() == -1 && r.ok(), "negative i32 round-trips");
    }
    {
        RenderState s;
        s.composing = true;
        s.preedit = "ni\xE5\xA5\xBD"; // "ni好"
        s.cursor = 2;
        s.highlight = 1;
        s.candidates = {"\xE4\xBD\xA0\xE5\xA5\xBD", "\xE4\xBD\xA0"};
        const std::string p = payloadOf(encodeRender(s));
        Reader r(p);
        check(r.type() == Msg::Render, "Render type");
        RenderState out;
        check(decodeRender(r, &out), "Render decodes");
        check(out.composing && out.preedit == s.preedit && out.cursor == 2 && out.highlight == 1 && out.candidates == s.candidates,
              "Render fields round-trip (UTF-8 intact)");
    }
    {
        // 越界:字符串长度声明比载荷长,不能读出垃圾也不能越界。
        std::string bad = payloadOf(Writer(Msg::Commit).u32(1000).frame());
        Reader r(bad);
        r.type();
        const std::string s = r.str();
        check(!r.ok() && s.empty(), "an oversized string length is rejected");
    }
    {
        // 候选数量声明过大:拒绝,不分配。
        const std::string frame = Writer(Msg::Render).u8(1).str("a").u32(1).u32(0).u32(1000000).frame();
        const std::string p = payloadOf(frame);
        Reader r(p);
        r.type();
        RenderState out;
        check(!decodeRender(r, &out), "an absurd candidate count is rejected");
    }
    {
        const std::string empty;
        Reader r(empty);
        check(!r.ok(), "an empty payload is not ok");
        const std::string bye = payloadOf(Writer(Msg::Bye).frame());
        Reader r2(bye);
        r2.type();
        r2.u32(); // 读过头
        check(!r2.ok(), "reading past the end sets the error flag");
    }
    std::cout << (failures == 0 ? "ALL PASS" : "FAILURES") << "\n";
    return failures == 0 ? 0 : 1;
}
