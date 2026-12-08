// 界面辅助进程(pinshuo-ui)的客户端,框架无关(决策 0004、0005、0006;契约 protocol/ui/ui.proto)。
//
// 它管:找到或拉起辅助进程、经本机 Unix socket 开一条 UiService.Session 流、握手(Hello 与版本)、把 Scene 发过去、
// 把 SceneResult 和取消请求交回订阅者。它不决定画什么,也不决定要不要收起系统自带的界面:那是用户(VoiceView)的事。
//
// 安全规则(契约):
//   - 只有 Hello 里 overlay 为真,canReplaceSystemUi() 才为真。辅助进程不能覆盖时,前端不得因它而收起系统自带的界面。
//     默认连这样的辅助进程都不用(无覆盖层的窗口可能抢走输入焦点);PINSHUO_UI_PREVIEW=1 允许发 Scene 给它看效果,但系统界面照旧。
//   - 连不上、握手失败、版本不同、流断开:usable() 变假,订阅者收到 linkLost,必须立刻改用系统自带的界面。
//   - 每个 Scene 的 SceneResult 的 200 毫秒期限由订阅者用自己的定时器盯(kSceneResultTimeout),这里不替它判断。
//
// 线程:所有公开方法线程安全。网络在后台线程上做,订阅者的回调经订阅时给的 poster 交回订阅者自己的线程。
// 隐私:Scene 里的草稿、最终文字不写日志;本类不写任何日志,只把原因(固定字符串)交给订阅者。
#pragma once

#include <chrono>
#include <cstdint>
#include <functional>
#include <map>
#include <memory>
#include <mutex>
#include <set>
#include <condition_variable>
#include <string>
#include <thread>

#include "ui/ui.grpc.pb.h"

namespace pinshuo {

// 每个 Scene 必须在这个时间内得到 SceneResult(契约),否则前端改用系统界面。
inline constexpr std::chrono::milliseconds kSceneResultTimeout{200};

struct UiConfig {
    std::string socketPath;  // 辅助进程监听的 Unix socket
    std::string helperPath;  // 辅助进程的可执行文件(含 '/' 按路径用,否则在 PATH 里找);空表示不拉起,只连已有的
    std::string frontendId;  // FrontendHello.frontend_id,例如 "fcitx5"、"ibus"
    ui::v1::Platform platform = ui::v1::PLATFORM_UNSPECIFIED;
    bool preview = false;    // 辅助进程不能覆盖时仍发 Scene(开发用);系统界面照旧显示
};

// 从环境变量取配置。返回 false 表示界面辅助进程被关掉了(PINSHUO_UI=off)或没有地方放 socket。
//   PINSHUO_UI           off、0、false 关闭
//   PINSHUO_UI_SOCKET    socket 路径,默认 $XDG_RUNTIME_DIR/pinshuo-ui.sock
//   PINSHUO_UI_BIN       辅助进程,默认 pinshuo-ui;设为空表示不拉起
//   PINSHUO_UI_PREVIEW   1 开启预览
bool uiConfigFromEnvironment(const std::string &frontendId, UiConfig *config);

// 把函数交到订阅者线程执行(例如框架的主线程)。可从任意线程调用。
using UiPoster = std::function<void(std::function<void()>)>;

struct UiHandlers {
    std::function<void(uint64_t seq, ui::v1::DisplayState, ui::v1::DisplayFailure)> sceneResult;
    std::function<void()> cancelRequested;                  // 用户点了语音面板上的取消
    // 用户用鼠标点了选择卡的第 index 项。scene_seq 是画着选择卡的那个 Scene 的 seq。
    std::function<void(uint64_t sceneSeq, uint32_t index)> choicePicked;
    std::function<void(const std::string &reason)> linkLost; // 辅助进程变得不可用;reason 是固定字符串,不含输入内容
};

class UiClient {
public:
    explicit UiClient(UiConfig config);
    ~UiClient();

    UiClient(const UiClient &) = delete;
    UiClient &operator=(const UiClient &) = delete;

    // 进程内共用的实例,按环境变量配置。界面被关掉时返回 nullptr。frontendId 以第一次调用的为准。
    static UiClient *shared(const std::string &frontendId);

    // 在后台开始连接(必要时拉起辅助进程)。重复调用无害;失败后短时间内不重试。第一次激活时调用,不阻塞。
    void warmUp();
    // 已连上、版本一致、能力够用。
    bool usable() const;
    // 辅助进程能覆盖显示,前端因此可以收起系统自带的界面。
    bool canReplaceSystemUi() const;
    // 辅助进程能显示悬浮工具栏、设置面板(HelperFeatures.toolbar、settings_panel)。老的辅助进程不报告,前端就不发 Toolbar、OpenSettings。
    bool supportsToolbar() const;
    bool supportsSettingsPanel() const;
    // 辅助进程能在系统托盘里显示服务状态(HelperFeatures.tray)。
    bool supportsTray() const;
    // 辅助进程还能按光标矩形摆放(HelperFeatures.caret_follow)。候选卡片要求它:卡片取代的系统候选窗是跟着光标的,
    // 换成不跟随的窗口是退步。语音面板不要求(它本来就在固定位置)。
    bool canFollowCaret() const;
    // 辅助进程能自己找到系统候选窗的位置并把卡片摆在那里(Wayland + KWin)。为真时前端在 Wayland 下也发候选卡片,但系统界面照常画。
    bool locatesSystemPopup() const;
    // 前端所在的平台(来自环境)。光标矩形是不是全局坐标取决于它:X11 是,Wayland 不是。
    ui::v1::Platform platform() const { return config_.platform; }

    // 订阅。返回的号用于 show、hide、unsubscribe。
    uint64_t subscribe(UiHandlers handlers, UiPoster poster);
    void unsubscribe(uint64_t subscription);

    // 悬浮工具栏:当前输入法是拼说(输入上下文里它被激活)。每个订阅者各记各的状态,任一订阅者为活动则整体活动;
    // 订阅者取消订阅时它的状态撤销。整体状态变化时发一条 Toolbar(不带 seq,不回话,不受 200 毫秒规则约束:没有工具栏输入照常),
    // 辅助进程重新连上时补发当前状态。是否真的显示取决于辅助进程里的用户设置。辅助进程不支持(没报告 toolbar)就不发。
    void setToolbarActive(uint64_t subscription, bool active);
    // 请求打开设置面板(page 是页面 id,空表示上次的或第一页)。已连上就直接发;没连上就先拉起(warmUp),连上后发,
    // 这次连接失败或辅助进程不支持就丢弃(不会在很久以后突然弹出)。
    void openSettings(const std::string &page = std::string());

    // 托盘的服务状态(Gateway 是否在线、各能力和各后端)。只记最近一次;已连上且辅助进程支持托盘就立即发,
    // 之后每次连上辅助进程都补发。不回话、不受 200 毫秒规则约束。辅助进程不支持(没报告 tray)就不发。
    // 从收到第一条状态起主动连接辅助进程,断开后会重试,即使状态没有变化。
    void setServiceOverview(const ui::v1::ServiceOverview &overview);

    // 发一个带面板的 Scene(seq 由这里分配)。返回 seq;返回 0 表示不可用,调用者此刻就要画系统自带的界面。
    // placement 不为空时,先于 Scene 发出(同一把锁内,中间不会插进别人的消息),面板出现时位置已经对了。
    uint64_t show(uint64_t subscription, ui::v1::Scene scene, const ui::v1::Placement *placement = nullptr);
    // 光标动了:只更新位置。只有当前拥有面板的订阅者才有效。
    void place(uint64_t subscription, const ui::v1::Placement &placement);
    // 收起面板。只有当前拥有面板的订阅者才有效,别人的收起请求被忽略(免得误收另一个输入上下文的面板)。
    void hide(uint64_t subscription, ui::v1::ExitStyle exit);

private:
    struct Link;
    struct Subscriber {
        UiHandlers handlers;
        UiPoster poster;
    };

    void run();
    void warmUpLocked();
    // 整体工具栏状态变了或刚连上:把当前状态发给辅助进程(要持有 mu_)。force 为真时即使与上次发的相同也发(新连接)。
    void pushToolbarLocked(bool force);
    // 把最近一次的托盘状态发给辅助进程(要持有 mu_)。没有状态或辅助进程不支持就什么也不做。
    void pushOverviewLocked();
    // 连一次并一直读到流结束。返回结束的原因(固定字符串)。
    std::string runConnection();
    bool connectChannel(std::shared_ptr<grpc::Channel> channel);
    void postLinkLost(const std::string &reason);

    const UiConfig config_;
    mutable std::mutex mu_;
    std::condition_variable cv_;
    bool stop_ = false;
    bool want_ = false;
    bool connecting_ = false;
    bool usable_ = false;
    bool canReplace_ = false;
    bool canFollow_ = false;
    bool locatesPopup_ = false;
    bool helperToolbar_ = false;
    bool helperSettings_ = false;
    bool helperTray_ = false;
    bool haveOverview_ = false;
    ui::v1::ServiceOverview overview_;  // 最近一次的托盘状态
    std::set<uint64_t> toolbarActive_;  // 报告"拼说是当前输入法"的订阅者
    bool toolbarSent_ = false;          // 当前连接上最后发出的整体状态
    bool settingsPending_ = false;      // 连上后要发 OpenSettings
    std::string settingsPage_;
    std::chrono::steady_clock::time_point retryAt_{};
    std::thread worker_;
    std::map<uint64_t, Subscriber> subscribers_;
    uint64_t nextSubscription_ = 1;
    uint64_t owner_ = 0;   // 当前拥有面板的订阅者
    uint64_t seq_ = 0;     // 当前连接上已发的最大 seq(每条流从 1 开始)
    std::map<uint64_t, uint64_t> seqOwner_; // seq -> 订阅者,用来把 SceneResult 交给发它的人
    std::shared_ptr<Link> link_;            // 当前已握手的连接
};

} // namespace pinshuo
