#include "ui-client.h"

#ifndef _WIN32
#include <fcntl.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>
#endif

#include <cstdlib>
#include <deque>
#include <utility>
#include <vector>

#include <grpcpp/grpcpp.h>

namespace pinshuo {
namespace {

constexpr uint32_t kUiProtocolVersion = 1;
// 辅助进程已经在跑时,连接应当很快成功。
constexpr std::chrono::milliseconds kProbeTimeout{150};
// 拉起辅助进程后等它开始监听(Qt 和 QML 加载要一会儿)。
constexpr std::chrono::milliseconds kLaunchWait{4000};
// 流打开后等 HelperHello 的上限。
constexpr std::chrono::milliseconds kHelloTimeout{1000};
// 一次失败或断开之后多久内不再重试。
constexpr std::chrono::seconds kRetryDelay{3};
constexpr size_t kSeqOwnerKeep = 64;

bool isOff(const char *value) {
    if (!value) return false;
    const std::string v = value;
    return v == "off" || v == "0" || v == "false";
}

#ifdef _WIN32
// Windows:界面辅助进程还没有移植(决策 0015),不拉起。uiConfigFromEnvironment 在 Windows 上也不给配置,这里只为链接。
bool spawnHelper(const std::string &, const std::string &) { return false; }
#else
// 在 PATH 里找可执行文件。含 '/' 的按路径本身。找不到返回空。
std::string resolveExecutable(const std::string &name) {
    if (name.empty()) return {};
    if (name.find('/') != std::string::npos) return access(name.c_str(), X_OK) == 0 ? name : std::string();
    const char *path = std::getenv("PATH");
    if (!path) return {};
    std::string rest = path;
    size_t start = 0;
    while (start <= rest.size()) {
        size_t end = rest.find(':', start);
        if (end == std::string::npos) end = rest.size();
        const std::string dir = rest.substr(start, end - start);
        if (!dir.empty()) {
            const std::string candidate = dir + "/" + name;
            struct stat st {};
            if (access(candidate.c_str(), X_OK) == 0 && stat(candidate.c_str(), &st) == 0 && S_ISREG(st.st_mode)) return candidate;
        }
        start = end + 1;
    }
    return {};
}

// 拉起辅助进程并让它脱离本进程:fork 两次,中间进程立刻退出,辅助进程由 init 接管,不留僵尸。
// fork 之后到 exec 之前只用异步信号安全的调用(本进程是多线程的输入法)。继承来的文件描述符全部关掉,
// 免得常驻的辅助进程握着输入法的连接不放。
bool spawnHelper(const std::string &path, const std::string &socketPath) {
    const std::string exe = resolveExecutable(path);
    if (exe.empty()) return false;
    std::string flag = "--listen";
    std::string socket = socketPath;
    char *const argv[] = {const_cast<char *>(exe.c_str()), const_cast<char *>(flag.c_str()), const_cast<char *>(socket.c_str()), nullptr};
    const pid_t pid = fork();
    if (pid < 0) return false;
    if (pid == 0) {
        setsid();
        const pid_t grandchild = fork();
        if (grandchild != 0) _exit(grandchild < 0 ? 1 : 0);
        const int devnull = open("/dev/null", O_RDWR);
        if (devnull >= 0) {
            dup2(devnull, 0);
            dup2(devnull, 1);
            dup2(devnull, 2);
        }
        syscall(SYS_close_range, 3u, ~0u, 0u);
        execv(argv[0], argv);
        _exit(127);
    }
    int status = 0;
    waitpid(pid, &status, 0);
    return WIFEXITED(status) && WEXITSTATUS(status) == 0;
}
#endif

} // namespace

bool uiConfigFromEnvironment(const std::string &frontendId, UiConfig *config) {
#ifdef _WIN32
    // Windows 上没有 Unix 套接字约定,辅助进程也还没有移植:语音面板和候选卡片走系统界面。
    (void)frontendId;
    (void)config;
    return false;
#endif
    if (isOff(std::getenv("PINSHUO_UI"))) return false;
    UiConfig c;
    if (const char *socket = std::getenv("PINSHUO_UI_SOCKET"); socket && *socket) {
        c.socketPath = socket;
    } else if (const char *runtime = std::getenv("XDG_RUNTIME_DIR"); runtime && *runtime) {
        c.socketPath = std::string(runtime) + "/pinshuo-ui.sock";
    } else {
        return false; // 没有安全的地方放 socket
    }
    const char *bin = std::getenv("PINSHUO_UI_BIN");
    c.helperPath = bin ? bin : "pinshuo-ui";
    c.frontendId = frontendId;
    const char *session = std::getenv("XDG_SESSION_TYPE");
    if ((session && std::string(session) == "wayland") || std::getenv("WAYLAND_DISPLAY")) {
        c.platform = ui::v1::PLATFORM_LINUX_WAYLAND;
    } else if (std::getenv("DISPLAY")) {
        c.platform = ui::v1::PLATFORM_LINUX_X11;
    }
    const char *preview = std::getenv("PINSHUO_UI_PREVIEW");
    c.preview = preview && std::string(preview) == "1";
    *config = std::move(c);
    return true;
}

// 一条已握手的连接:写线程的队列和取消入口。
struct UiClient::Link {
    std::mutex mu;
    std::condition_variable cv;
    std::deque<ui::v1::FrontendMessage> queue;
    bool closed = false;
    bool helloAccepted = false;
    grpc::ClientContext *context = nullptr;

    void push(ui::v1::FrontendMessage message) {
        std::lock_guard<std::mutex> lock(mu);
        if (closed) return;
        queue.push_back(std::move(message));
        cv.notify_all();
    }
    void close() {
        std::lock_guard<std::mutex> lock(mu);
        closed = true;
        cv.notify_all();
    }
    void acceptHello() {
        std::lock_guard<std::mutex> lock(mu);
        helloAccepted = true;
        cv.notify_all();
    }
    void cancel() {
        std::lock_guard<std::mutex> lock(mu);
        if (context) context->TryCancel();
    }
};

UiClient::UiClient(UiConfig config) : config_(std::move(config)) {}

UiClient::~UiClient() {
    std::shared_ptr<Link> link;
    {
        std::lock_guard<std::mutex> lock(mu_);
        stop_ = true;
        link = link_;
        cv_.notify_all();
    }
    // 读线程可能卡在 Read 上:取消流让它返回。握手前的连接没有登记到 link_,它自己会因 stop_ 退出。
    if (link) link->cancel();
    if (worker_.joinable()) worker_.join();
}

UiClient *UiClient::shared(const std::string &frontendId) {
    static std::unique_ptr<UiClient> instance = [&]() -> std::unique_ptr<UiClient> {
        UiConfig config;
        if (!uiConfigFromEnvironment(frontendId, &config)) return nullptr;
        return std::make_unique<UiClient>(std::move(config));
    }();
    return instance.get();
}

void UiClient::warmUpLocked() {
    if (stop_ || usable_ || connecting_) return;
    want_ = true;
    if (!worker_.joinable()) worker_ = std::thread([this] { run(); });
    cv_.notify_all();
}

void UiClient::warmUp() {
    std::lock_guard<std::mutex> lock(mu_);
    warmUpLocked();
}

bool UiClient::supportsToolbar() const {
    std::lock_guard<std::mutex> lock(mu_);
    return usable_ && helperToolbar_;
}

bool UiClient::supportsSettingsPanel() const {
    std::lock_guard<std::mutex> lock(mu_);
    return usable_ && helperSettings_;
}

bool UiClient::supportsTray() const {
    std::lock_guard<std::mutex> lock(mu_);
    return usable_ && helperTray_;
}

void UiClient::pushOverviewLocked() {
    if (!usable_ || !link_ || !helperTray_ || !haveOverview_) return;
    ui::v1::FrontendMessage message;
    *message.mutable_overview() = overview_;
    link_->push(std::move(message));
}

void UiClient::setServiceOverview(const ui::v1::ServiceOverview &overview) {
    std::lock_guard<std::mutex> lock(mu_);
    overview_ = overview;
    haveOverview_ = true;
    pushOverviewLocked();
    warmUpLocked();
}

void UiClient::pushToolbarLocked(bool force) {
    if (!usable_ || !link_ || !helperToolbar_) return;
    const bool active = !toolbarActive_.empty();
    if (!force && active == toolbarSent_) return;
    // 新连接上什么都没有活动时不必发:辅助进程的工具栏默认就是收起的。
    if (force && !active) {
        toolbarSent_ = false;
        return;
    }
    toolbarSent_ = active;
    ui::v1::FrontendMessage message;
    message.mutable_toolbar()->set_active(active);
    link_->push(std::move(message));
}

void UiClient::setToolbarActive(uint64_t subscription, bool active) {
    std::lock_guard<std::mutex> lock(mu_);
    if (!subscribers_.count(subscription)) return;
    if (active) {
        toolbarActive_.insert(subscription);
    } else {
        toolbarActive_.erase(subscription);
    }
    pushToolbarLocked(false);
}

void UiClient::openSettings(const std::string &page) {
    std::lock_guard<std::mutex> lock(mu_);
    if (usable_ && link_) {
        if (!helperSettings_) return;
        ui::v1::FrontendMessage message;
        message.mutable_open_settings()->set_page(page);
        link_->push(std::move(message));
        return;
    }
    settingsPending_ = true;
    settingsPage_ = page;
    warmUpLocked();
}

bool UiClient::usable() const {
    std::lock_guard<std::mutex> lock(mu_);
    return usable_;
}

bool UiClient::canReplaceSystemUi() const {
    std::lock_guard<std::mutex> lock(mu_);
    return usable_ && canReplace_;
}

bool UiClient::canFollowCaret() const {
    std::lock_guard<std::mutex> lock(mu_);
    return usable_ && canReplace_ && canFollow_;
}

bool UiClient::locatesSystemPopup() const {
    std::lock_guard<std::mutex> lock(mu_);
    return usable_ && canReplace_ && locatesPopup_;
}

uint64_t UiClient::subscribe(UiHandlers handlers, UiPoster poster) {
    std::lock_guard<std::mutex> lock(mu_);
    const uint64_t id = nextSubscription_++;
    subscribers_[id] = Subscriber{std::move(handlers), std::move(poster)};
    return id;
}

void UiClient::unsubscribe(uint64_t subscription) {
    std::lock_guard<std::mutex> lock(mu_);
    subscribers_.erase(subscription);
    if (owner_ == subscription) owner_ = 0;
    if (toolbarActive_.erase(subscription)) pushToolbarLocked(false);
    for (auto it = seqOwner_.begin(); it != seqOwner_.end();) {
        it = it->second == subscription ? seqOwner_.erase(it) : std::next(it);
    }
}

uint64_t UiClient::show(uint64_t subscription, ui::v1::Scene scene, const ui::v1::Placement *placement) {
    std::lock_guard<std::mutex> lock(mu_);
    if (!usable_ || !link_ || !subscribers_.count(subscription)) return 0;
    if (placement) {
        ui::v1::FrontendMessage where;
        *where.mutable_placement() = *placement;
        link_->push(std::move(where));
    }
    scene.set_seq(++seq_);
    owner_ = subscription;
    seqOwner_[seq_] = subscription;
    while (seqOwner_.size() > kSeqOwnerKeep) seqOwner_.erase(seqOwner_.begin());
    ui::v1::FrontendMessage message;
    *message.mutable_scene() = std::move(scene);
    link_->push(std::move(message));
    return seq_;
}

void UiClient::place(uint64_t subscription, const ui::v1::Placement &placement) {
    std::lock_guard<std::mutex> lock(mu_);
    if (!usable_ || !link_ || owner_ != subscription) return;
    ui::v1::FrontendMessage message;
    *message.mutable_placement() = placement;
    link_->push(std::move(message));
}

void UiClient::hide(uint64_t subscription, ui::v1::ExitStyle exit) {
    std::lock_guard<std::mutex> lock(mu_);
    if (!usable_ || !link_ || owner_ != subscription) return;
    ui::v1::FrontendMessage message;
    ui::v1::Scene *scene = message.mutable_scene();
    scene->set_seq(++seq_);
    scene->set_exit(exit);
    owner_ = 0;
    seqOwner_[seq_] = subscription;
    link_->push(std::move(message));
}

void UiClient::postLinkLost(const std::string &reason) {
    std::vector<std::pair<UiPoster, std::function<void(const std::string &)>>> targets;
    {
        std::lock_guard<std::mutex> lock(mu_);
        for (auto &entry : subscribers_) {
            if (entry.second.handlers.linkLost) targets.emplace_back(entry.second.poster, entry.second.handlers.linkLost);
        }
    }
    for (auto &target : targets) {
        target.first([handler = std::move(target.second), reason] { handler(reason); });
    }
}

void UiClient::run() {
    std::unique_lock<std::mutex> lock(mu_);
    while (!stop_) {
        cv_.wait(lock, [this] { return stop_ || want_ || haveOverview_; });
        // 托盘在没有输入事件、Gateway 状态不变时也要恢复连接。
        if (haveOverview_) cv_.wait_until(lock, retryAt_, [this] { return stop_; });
        if (stop_) break;
        want_ = false;
        if (std::chrono::steady_clock::now() < retryAt_) continue;
        connecting_ = true;
        lock.unlock();
        const std::string reason = runConnection();
        lock.lock();
        connecting_ = false;
        usable_ = false;
        canReplace_ = false;
        canFollow_ = false;
        locatesPopup_ = false;
        helperToolbar_ = false;
        helperSettings_ = false;
        helperTray_ = false;
        toolbarSent_ = false;
        settingsPending_ = false; // 这次连接没把它送出去(失败、断了):丢掉,免得很久以后突然弹出
        link_.reset();
        owner_ = 0;
        retryAt_ = std::chrono::steady_clock::now() + kRetryDelay;
        if (stop_) break;
        lock.unlock();
        postLinkLost(reason);
        lock.lock();
    }
}

bool UiClient::connectChannel(std::shared_ptr<grpc::Channel> channel) {
    const auto stopped = [this] {
        std::lock_guard<std::mutex> lock(mu_);
        return stop_;
    };
    if (channel->WaitForConnected(std::chrono::system_clock::now() + kProbeTimeout)) return true;
    if (stopped() || config_.helperPath.empty()) return false;
    if (!spawnHelper(config_.helperPath, config_.socketPath)) return false;
    const auto until = std::chrono::steady_clock::now() + kLaunchWait;
    while (std::chrono::steady_clock::now() < until && !stopped()) {
        if (channel->WaitForConnected(std::chrono::system_clock::now() + std::chrono::milliseconds(200))) return true;
    }
    return false;
}

std::string UiClient::runConnection() {
    grpc::ChannelArguments args;
    args.SetInt(GRPC_ARG_INITIAL_RECONNECT_BACKOFF_MS, 100);
    args.SetInt(GRPC_ARG_MIN_RECONNECT_BACKOFF_MS, 100);
    args.SetInt(GRPC_ARG_MAX_RECONNECT_BACKOFF_MS, 300);
    auto channel = grpc::CreateCustomChannel("unix:" + config_.socketPath, grpc::InsecureChannelCredentials(), args);
    if (!connectChannel(channel)) return "helper not reachable";

    auto link = std::make_shared<Link>();
    grpc::ClientContext context;
    {
        std::lock_guard<std::mutex> lock(link->mu);
        link->context = &context;
    }
    auto stub = ui::v1::UiService::NewStub(channel);
    auto stream = stub->Session(&context);

    // 写线程:先发 Hello,再按队列顺序发 Scene。等 HelperHello 超时就取消流,让读线程返回。
    std::thread writer([&] {
        ui::v1::FrontendMessage hello;
        hello.mutable_hello()->set_protocol_version(kUiProtocolVersion);
        hello.mutable_hello()->set_frontend_id(config_.frontendId);
        hello.mutable_hello()->set_platform(config_.platform);
        if (!stream->Write(hello)) return;
        {
            std::unique_lock<std::mutex> lock(link->mu);
            if (!link->cv.wait_for(lock, kHelloTimeout, [&] { return link->helloAccepted || link->closed; }) || !link->helloAccepted) {
                if (!link->closed && link->context) link->context->TryCancel();
                return;
            }
        }
        while (true) {
            ui::v1::FrontendMessage message;
            {
                std::unique_lock<std::mutex> lock(link->mu);
                link->cv.wait(lock, [&] { return link->closed || !link->queue.empty(); });
                if (link->closed) return;
                message = std::move(link->queue.front());
                link->queue.pop_front();
            }
            if (!stream->Write(message)) return;
        }
    });

    std::string reason = "helper closed the stream";
    bool gotHello = false;
    ui::v1::HelperMessage message;
    while (stream->Read(&message)) {
        if (message.has_hello()) {
            if (gotHello) continue;
            gotHello = true;
            const auto &hello = message.hello();
            if (hello.protocol_version() != kUiProtocolVersion) {
                reason = "protocol version mismatch";
                break;
            }
            const bool overlay = hello.features().overlay();
            if (!overlay && !config_.preview) {
                reason = "helper cannot overlay";
                break;
            }
            {
                std::lock_guard<std::mutex> lock(mu_);
                if (stop_) break;
                seq_ = 0; // 辅助进程按流记 seq,每条新流从 1 开始
                seqOwner_.clear();
                owner_ = 0;
                link_ = link;
                usable_ = true;
                canReplace_ = overlay;
                canFollow_ = hello.features().caret_follow();
                locatesPopup_ = hello.features().locates_system_popup();
                helperToolbar_ = hello.features().toolbar();
                helperSettings_ = hello.features().settings_panel();
                helperTray_ = hello.features().tray();
                // 重连后补发当前的工具栏状态;等着的"打开设置"此刻发出(消息进队列,握手确认后由写线程发)。
                pushToolbarLocked(true);
                pushOverviewLocked(); // 托盘:重连后补发最近一次状态
                if (settingsPending_) {
                    settingsPending_ = false;
                    if (helperSettings_) {
                        ui::v1::FrontendMessage open;
                        open.mutable_open_settings()->set_page(settingsPage_);
                        link_->push(std::move(open));
                    }
                }
            }
            link->acceptHello();
        } else if (message.has_scene_result()) {
            const auto &result = message.scene_result();
            std::function<void(uint64_t, ui::v1::DisplayState, ui::v1::DisplayFailure)> handler;
            UiPoster poster;
            {
                std::lock_guard<std::mutex> lock(mu_);
                const auto owner = seqOwner_.find(result.seq());
                if (owner != seqOwner_.end()) {
                    const auto sub = subscribers_.find(owner->second);
                    if (sub != subscribers_.end()) {
                        handler = sub->second.handlers.sceneResult;
                        poster = sub->second.poster;
                    }
                }
            }
            if (handler && poster) {
                poster([handler = std::move(handler), seq = result.seq(), state = result.state(), failure = result.failure()] {
                    handler(seq, state, failure);
                });
            }
        } else if (message.has_cancel_requested()) {
            std::function<void()> handler;
            UiPoster poster;
            {
                std::lock_guard<std::mutex> lock(mu_);
                const auto sub = subscribers_.find(owner_);
                if (sub != subscribers_.end()) {
                    handler = sub->second.handlers.cancelRequested;
                    poster = sub->second.poster;
                }
            }
            if (handler && poster) poster([handler = std::move(handler)] { handler(); });
        } else if (message.has_choice_picked()) {
            const uint64_t sceneSeq = message.choice_picked().scene_seq();
            const uint32_t index = message.choice_picked().index();
            std::function<void(uint64_t, uint32_t)> handler;
            UiPoster poster;
            {
                std::lock_guard<std::mutex> lock(mu_);
                const auto sub = subscribers_.find(owner_);
                if (sub != subscribers_.end()) {
                    handler = sub->second.handlers.choicePicked;
                    poster = sub->second.poster;
                }
            }
            if (handler && poster) poster([handler = std::move(handler), sceneSeq, index] { handler(sceneSeq, index); });
        }
        // CandidatePicked 和 PageRequested:鼠标点选候选要求辅助进程的窗口接收鼠标,候选卡现在仍是点击穿透的(mouse_pick 只覆盖选择卡),
        // 前端也还没有订阅这个回调。收到就忽略。
    }

    {
        std::lock_guard<std::mutex> lock(mu_);
        usable_ = false;
        canReplace_ = false;
        canFollow_ = false;
        locatesPopup_ = false;
        helperToolbar_ = false;
        helperSettings_ = false;
        helperTray_ = false;
        toolbarSent_ = false;
    }
    link->cancel();
    link->close();
    writer.join();
    stream->Finish();
    {
        // 连接对象还会被 UiClient 持有一小会儿(析构时要取消它):context 即将销毁,先摘掉指针。
        std::lock_guard<std::mutex> lock(link->mu);
        link->context = nullptr;
    }
    return reason;
}

} // namespace pinshuo
