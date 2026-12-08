#include "proxy-client.h"

namespace pinshuo::tsf {
namespace {

// 代理处理一个请求时可能等 Gateway 的后端超时(700 毫秒,语音 1500 毫秒),留出余量。
constexpr DWORD kReplyTimeoutMs = 2500;
constexpr DWORD kLaunchRetryMs = 5000;
// 连不上(代理起不来、没有 Gateway 地址)之后的冷却:这段时间里按键直接交还应用,不再等。
constexpr DWORD kRetryAfterFailureMs = 5000;
constexpr DWORD kConnectWaitMs = 300;

extern "C" IMAGE_DOS_HEADER __ImageBase;

std::wstring proxyPath() {
    wchar_t buf[MAX_PATH];
    const DWORD n = GetModuleFileNameW(reinterpret_cast<HMODULE>(&__ImageBase), buf, MAX_PATH);
    if (n == 0 || n >= MAX_PATH) return {};
    std::wstring dir(buf, n);
    const size_t slash = dir.find_last_of(L"\\/");
    if (slash == std::wstring::npos) return {};
    return dir.substr(0, slash + 1) + L"pinshuo-proxy.exe";
}

} // namespace

bool ProxyClient::launchProxy() {
    const ULONGLONG now = GetTickCount64();
    if (lastLaunch_ != 0 && now - lastLaunch_ < kLaunchRetryMs) return false; // 刚试过,不要每个按键都拉起一次
    lastLaunch_ = now;
    const std::wstring path = proxyPath();
    if (path.empty()) return false;
    std::wstring cmd = L"\"" + path + L"\"";
    STARTUPINFOW si{};
    si.cb = sizeof(si);
    PROCESS_INFORMATION pi{};
    // 脱离宿主应用的作业对象,免得应用退出时把代理一起带走;不允许脱离时退而求其次。
    DWORD flags = CREATE_NO_WINDOW | DETACHED_PROCESS | CREATE_BREAKAWAY_FROM_JOB;
    BOOL ok = CreateProcessW(path.c_str(), cmd.data(), nullptr, nullptr, FALSE, flags, nullptr, nullptr, &si, &pi);
    if (!ok) {
        flags &= ~static_cast<DWORD>(CREATE_BREAKAWAY_FROM_JOB);
        ok = CreateProcessW(path.c_str(), cmd.data(), nullptr, nullptr, FALSE, flags, nullptr, nullptr, &si, &pi);
    }
    if (!ok) return false;
    CloseHandle(pi.hThread);
    CloseHandle(pi.hProcess);
    return true;
}

bool ProxyClient::ensureConnected() {
    if (io_) return true;
    if (retryAfter_ != 0 && GetTickCount64() < retryAfter_) return false;
    const auto fail = [this] {
        retryAfter_ = GetTickCount64() + kRetryAfterFailureMs;
        return false;
    };
    std::unique_ptr<PipeIo> io(connectToProxy(kConnectWaitMs));
    if (!io) {
        if (!launchProxy()) return fail();
        for (int i = 0; i < 20 && !io; ++i) { // 最多等 2 秒让代理开始监听
            Sleep(100);
            io.reset(connectToProxy(kConnectWaitMs));
        }
        if (!io) return fail();
    }
    const std::string hello = Writer(Msg::Hello).u32(kProtocolVersion).u64(reinterpret_cast<uint64_t>(this)).u32(GetCurrentProcessId()).frame();
    if (!io->write(hello)) return fail();
    std::string payload;
    if (io->readFrame(&payload, kReplyTimeoutMs) != IoStatus::Ok) return fail();
    Reader r(payload);
    if (r.type() != Msg::HelloAck || r.u32() != kProtocolVersion || !r.ok()) return fail();
    io_ = std::move(io);
    retryAfter_ = 0;
    return true;
}

bool ProxyClient::request(const std::string &frame, Reply *out) {
    if (!ensureConnected()) return false;
    if (!io_->write(frame)) {
        close();
        return false;
    }
    Reply reply;
    for (;;) {
        std::string payload;
        if (io_->readFrame(&payload, kReplyTimeoutMs) != IoStatus::Ok) {
            close();
            return false;
        }
        Reader r(payload);
        const Msg type = r.type();
        if (type == Msg::Render) {
            Effect e;
            e.isRender = true;
            if (!decodeRender(r, &e.render)) {
                close();
                return false;
            }
            reply.effects.push_back(std::move(e));
        } else if (type == Msg::Commit) {
            Effect e;
            e.commit = r.str();
            if (!r.ok()) {
                close();
                return false;
            }
            reply.effects.push_back(std::move(e));
        } else if (type == Msg::KeyReply) {
            reply.eaten = r.u8() != 0;
            if (!r.ok()) {
                close();
                return false;
            }
            *out = std::move(reply);
            return true;
        } else {
            close();
            return false;
        }
    }
}

bool ProxyClient::key(uint32_t keysym, uint32_t mods, bool release, bool probe, Reply *out) {
    return request(Writer(Msg::Key).u32(keysym).u32(mods).u8(release ? 1 : 0).u8(probe ? 1 : 0).frame(), out);
}
bool ProxyClient::focus(bool in, Reply *out) {
    if (!in && !connected()) return false; // 没连过就没有会话要放手
    return request(Writer(Msg::Focus).u8(in ? 1 : 0).frame(), out);
}
bool ProxyClient::reset(Reply *out) {
    if (!connected()) return false;
    return request(Writer(Msg::Reset).frame(), out);
}
bool ProxyClient::pickRow(uint32_t row, Reply *out) { return request(Writer(Msg::PickRow).u32(row).frame(), out); }

void ProxyClient::close() {
    if (io_) {
        io_->write(Writer(Msg::Bye).frame(), 200);
        io_.reset();
    }
}

} // namespace pinshuo::tsf
