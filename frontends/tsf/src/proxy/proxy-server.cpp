#include "proxy-server.h"

#include <windows.h>

#include <sddl.h>

#include <chrono>
#include <cstdio>
#include <mutex>
#include <set>
#include <vector>

#include "gateway-session.h"
#include "ipc.h"
#include "pinyin-controller.h"
#include "pipe-io.h"

namespace pinshuo::tsf {
namespace {

void logLine(const std::string &level, const std::string &message) {
    // 只写方法名、状态码、错误码一类的短说明,不含拼音和候选(与 UiHost::logInfo 的约定一致)。
    std::fprintf(stderr, "pinshuo-proxy: %s: %s\n", level.c_str(), message.c_str());
    std::string line = "pinshuo-proxy: " + level + ": " + message + "\n";
    OutputDebugStringA(line.c_str());
}

// 定时器句柄:销毁即取消。
class LoopTimer final : public pinshuo::UiTimer {
public:
    explicit LoopTimer(std::shared_ptr<MainLoop::Timer> timer) : timer_(std::move(timer)) {}
    ~LoopTimer() override { timer_->cancelled = true; }

private:
    std::shared_ptr<MainLoop::Timer> timer_;
};

// 一条连接的状态。除读线程以外,所有成员都只在 MainLoop 的线程上访问。
class Connection final : public std::enable_shared_from_this<Connection>, public pinshuo::PinyinHost {
public:
    Connection(MainLoop &loop, std::unique_ptr<PipeIo> io, std::shared_ptr<pinshuo::PinyinClient> client)
        : loop_(loop), io_(std::move(io)), client_(std::move(client)) {}

    // 读线程:帧一到就投递到主循环。
    void startReader() {
        auto self = shared_from_this();
        reader_ = std::thread([self] {
            std::string payload;
            for (;;) {
                const IoStatus st = self->io_->readFrame(&payload, INFINITE);
                if (st != IoStatus::Ok) break;
                self->loop_.post([self, p = payload] { self->handle(p); });
            }
            self->loop_.post([self] { self->onClosed(); });
        });
        reader_.detach();
    }

    // PinyinHost:效果先收集,每个请求处理完、回 KeyReply 之前一并发出。
    void render(const pinshuo::PinyinView &view) override {
        RenderState state;
        // systemUi 为假表示别处在画候选卡片;Windows 这一版没有辅助进程,所以总是真。
        state.composing = view.composing && view.systemUi;
        if (state.composing) {
            state.preedit = view.preedit;
            state.cursor = view.cursor <= view.preedit.size() ? view.cursor : static_cast<uint32_t>(view.preedit.size());
            state.candidates = view.page.texts;
            state.highlight = view.page.highlightInPage;
        }
        if (!effects_.empty() && effects_.back().isRender) {
            effects_.back().frame = encodeRender(state); // 同一次请求里的多次重画只留最后一次
        } else {
            effects_.push_back({true, encodeRender(state)});
        }
    }
    void commit(const std::string &text) override { effects_.push_back({false, Writer(Msg::Commit).str(text).frame()}); }

    std::unique_ptr<pinshuo::UiTimer> startTimer(std::chrono::milliseconds delay, std::function<void()> fn) override {
        return std::make_unique<LoopTimer>(loop_.postAfter(delay, std::move(fn)));
    }
    std::function<void(std::function<void()>)> mainThreadPoster() override {
        std::weak_ptr<bool> alive = alive_;
        return [this, alive](std::function<void()> fn) {
            loop_.post([alive, fn = std::move(fn)] {
                if (alive.lock()) fn();
            });
        };
    }
    void logInfo(const std::string &message) override { logLine("info", message); }
    void logWarn(const std::string &message) override { logLine("warn", message); }

    void handle(const std::string &payload) {
        if (closed_) return;
        Reader r(payload);
        const Msg type = r.type();
        switch (type) {
        case Msg::Hello: {
            const uint32_t version = r.u32();
            r.u64(); // 实例号:只给日志用,这里不记
            r.u32();
            if (!r.ok() || version != kProtocolVersion) {
                logWarn("hello: protocol mismatch");
                closeNow();
                return;
            }
            open();
            send(Writer(Msg::HelloAck).u32(kProtocolVersion).u8(1).frame());
            return;
        }
        case Msg::Key: {
            const uint32_t keysym = r.u32();
            const uint32_t mods = r.u32();
            const bool release = r.u8() != 0;
            const bool probe = r.u8() != 0;
            if (!r.ok() || !pinyin_) return replyAndFlush(false);
            replyAndFlush(onKey(keysym, mods, release, probe));
            return;
        }
        case Msg::Focus: {
            const bool in = r.u8() != 0;
            if (pinyin_) {
                if (in) {
                    pinyin_->setEngineActive(true);
                } else {
                    pinyin_->release();
                }
            }
            replyAndFlush(false);
            return;
        }
        case Msg::Reset:
            if (pinyin_) pinyin_->resetByApplication();
            replyAndFlush(false);
            return;
        case Msg::PickRow: {
            const uint32_t row = r.u32();
            if (pinyin_ && r.ok()) pinyin_->pickRow(static_cast<int>(row));
            replyAndFlush(true);
            return;
        }
        case Msg::Caret: {
            caret_.x = static_cast<float>(r.i32());
            caret_.y = static_cast<float>(r.i32());
            caret_.width = static_cast<float>(r.i32());
            caret_.height = static_cast<float>(r.i32());
            haveCaret_ = r.ok();
            return; // 没有应答
        }
        case Msg::Bye:
            closeNow();
            return;
        default:
            logWarn("unknown message type");
            closeNow();
            return;
        }
    }

    void onClosed() {
        closeNow();
    }

    std::optional<pinshuo::CaretRect> caretRect() const override {
        if (!haveCaret_) return std::nullopt;
        return caret_;
    }

private:
    struct Effect {
        bool isRender;
        std::string frame;
    };

    void open() {
        if (pinyin_) return;
        session_ = pinshuo::SessionTable::instance().acquire(this, client_, [this](const std::string &m) { logWarn(m); });
        pinyin_ = std::make_unique<pinshuo::PinyinController>(*session_, *this, nullptr);
    }

    bool wouldEat(uint32_t keysym) const {
        const uint32_t vk = pinshuo::mapKeySym(keysym);
        if (vk == 0) return false;
        if (pinyin_->composing()) return true;
        return vk >= 'A' && vk <= 'Z'; // 没有组合时只有字母开始组合
    }

    bool onKey(uint32_t keysym, uint32_t mods, bool release, bool probe) {
        if (release) return false;
        // 带 Shift、Ctrl、Alt、Super 的键交还应用(与 fcitx5、IBus 一致)。
        if (mods & (kModShift | kModCtrl | kModAlt | kModSuper)) return false;
        if (probe) return wouldEat(keysym);
        return pinyin_->key(keysym);
    }

    void replyAndFlush(bool eaten) {
        for (const Effect &e : effects_) send(e.frame);
        effects_.clear();
        send(Writer(Msg::KeyReply).u8(eaten ? 1 : 0).frame());
    }

    void send(const std::string &frame) {
        if (closed_) return;
        if (!io_->write(frame)) closeNow();
    }

    // 先放手拼音一侧(组合中先 PinyinReset),再关管道。可重复调用。
    void closeNow() {
        if (closed_) return;
        closed_ = true;
        pinyin_.reset();
        session_.reset();
        alive_.reset();
        io_->shutdown();
    }

    MainLoop &loop_;
    std::unique_ptr<PipeIo> io_;
    std::shared_ptr<pinshuo::PinyinClient> client_;
    std::shared_ptr<pinshuo::GatewaySession> session_;
    std::unique_ptr<pinshuo::PinyinController> pinyin_;
    std::shared_ptr<bool> alive_ = std::make_shared<bool>(true);
    std::vector<Effect> effects_;
    pinshuo::CaretRect caret_;
    bool haveCaret_ = false;
    bool closed_ = false;
    std::thread reader_;
};

// 只允许当前用户和应用容器(UWP、商店应用里的 TSF 线程)读写;低完整性级别的进程也能写。
SECURITY_ATTRIBUTES makePipeSecurity(PSECURITY_DESCRIPTOR *sdOut) {
    const std::wstring sddl = L"D:(A;;GA;;;" + currentUserSid() + L")(A;;GRGW;;;AC)S:(ML;;NW;;;LW)";
    SECURITY_ATTRIBUTES sa{};
    sa.nLength = sizeof(sa);
    sa.bInheritHandle = FALSE;
    *sdOut = nullptr;
    ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.c_str(), SDDL_REVISION_1, sdOut, nullptr);
    sa.lpSecurityDescriptor = *sdOut;
    return sa;
}

HANDLE createPipe(const std::wstring &name, bool first, DWORD *lastError) {
    PSECURITY_DESCRIPTOR sd = nullptr;
    SECURITY_ATTRIBUTES sa = makePipeSecurity(&sd);
    const DWORD openMode = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | (first ? FILE_FLAG_FIRST_PIPE_INSTANCE : 0);
    HANDLE h = CreateNamedPipeW(name.c_str(), openMode, PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                                PIPE_UNLIMITED_INSTANCES, 64 * 1024, 64 * 1024, 0, sd ? &sa : nullptr);
    *lastError = GetLastError();
    if (sd) LocalFree(sd);
    return h;
}

} // namespace

ProxyServer::ProxyServer(MainLoop &loop, std::shared_ptr<pinshuo::PinyinClient> client, std::wstring pipeName)
    : loop_(loop), client_(std::move(client)), pipeName_(pipeName.empty() ? pipeNameForCurrentUser() : std::move(pipeName)) {}

ProxyServer::~ProxyServer() { stop(); }

bool ProxyServer::start(std::string *error) {
    DWORD err = 0;
    HANDLE h = createPipe(pipeName_, true, &err);
    if (h == INVALID_HANDLE_VALUE) {
        *error = "CreateNamedPipe failed, error " + std::to_string(err) + (err == ERROR_ACCESS_DENIED ? " (name already in use)" : "");
        return false;
    }
    firstPipe_ = h;
    stopEvent_ = CreateEventW(nullptr, TRUE, FALSE, nullptr);
    acceptor_ = std::thread([this] { acceptLoop(); });
    return true;
}

void ProxyServer::stop() {
    if (stopping_.exchange(true)) return;
    if (stopEvent_) SetEvent(static_cast<HANDLE>(stopEvent_));
    if (acceptor_.joinable()) acceptor_.join();
    if (stopEvent_) CloseHandle(static_cast<HANDLE>(stopEvent_));
    stopEvent_ = nullptr;
}

void ProxyServer::acceptLoop() {
    HANDLE pipe = static_cast<HANDLE>(firstPipe_);
    firstPipe_ = nullptr;
    HANDLE connected = CreateEventW(nullptr, TRUE, FALSE, nullptr);
    while (!stopping_) {
        if (pipe == nullptr) {
            DWORD err = 0;
            pipe = createPipe(pipeName_, false, &err);
            if (pipe == INVALID_HANDLE_VALUE) {
                pipe = nullptr;
                logLine("warn", "CreateNamedPipe failed, error " + std::to_string(err));
                if (WaitForSingleObject(static_cast<HANDLE>(stopEvent_), 500) == WAIT_OBJECT_0) break;
                continue;
            }
        }
        OVERLAPPED ov{};
        ov.hEvent = connected;
        ResetEvent(connected);
        bool ok = false;
        if (ConnectNamedPipe(pipe, &ov)) {
            ok = true;
        } else {
            const DWORD err = GetLastError();
            if (err == ERROR_PIPE_CONNECTED) {
                ok = true;
            } else if (err == ERROR_IO_PENDING) {
                HANDLE waits[2] = {connected, static_cast<HANDLE>(stopEvent_)};
                if (WaitForMultipleObjects(2, waits, FALSE, INFINITE) == WAIT_OBJECT_0) {
                    DWORD ignored = 0;
                    ok = GetOverlappedResult(pipe, &ov, &ignored, FALSE) != 0;
                } else {
                    CancelIoEx(pipe, &ov);
                    break;
                }
            }
        }
        if (!ok) {
            CloseHandle(pipe);
            pipe = nullptr;
            continue;
        }
        auto conn = std::make_shared<Connection>(loop_, std::make_unique<PipeIo>(pipe), client_);
        pipe = nullptr; // 所有权交给 PipeIo
        conn->startReader();
    }
    if (pipe) CloseHandle(pipe);
    CloseHandle(connected);
}

} // namespace pinshuo::tsf
