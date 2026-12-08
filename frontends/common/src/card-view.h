// 候选卡片视图:拼音的候选窗画在哪里。框架无关(决策 0004、0005、0006),与语音视图(VoiceView)并列。
//
// 两个去处:
//   - 界面辅助进程(pinshuo-ui,经 UiClient):候选卡片,带累计行(本轮连续输入已上屏的文字),跟着光标走。
//   - 系统自带的预编辑和候选窗(PinyinHost::render):退回路径。
//
// 什么时候用辅助进程(都满足才发 Scene):
//   0. 设置里的"候选窗样式"不是"系统自带"(candidate-ui.h,默认是拼说自己的)。选了系统自带就不发,系统候选窗照常画。
//   1. 辅助进程已连上,并且报告 overlay 和 caret_follow 都为真。卡片取代的系统候选窗是跟着光标的;
//      换成一个不能盖在别的窗口上、或不跟光标的窗口,是退步,不是升级。
//   2. 前端能给出全局坐标的光标矩形:X11(fcitx5 和 IBus 在 X11 下给的是根窗口坐标)。
//      Wayland 下输入法框架给的矩形是相对应用窗口的,换算不出全局位置;但如果辅助进程报告 locates_system_popup
//      (KDE:它经 KWin 脚本知道系统候选窗在哪),就照发,不带光标,并且**系统界面照常画、不收起**(合成器要看到它才能定位,
//      辅助进程定位成功后自己让它透明)。否则 Wayland 下不发,系统候选窗照旧。
//   语音面板不受这两条限制:它本来就在固定位置,没有"系统候选窗"可比。
// 规则(契约的"辅助进程必须回话"):
//   - 系统界面只在收到当前 Scene 的 SceneResult=SHOWN 之后才收起(helperShowing() 为真)。
//   - 没收到(kSceneResultTimeout 内)、收到 FAILED、流断了、条件不再满足:立刻改回系统界面,经 systemUiChanged 通知控制器重画。
//   - 这意味着每一轮输入的第一个 Scene 发出到收到 SHOWN 之间,系统候选窗会被画出来一瞬;之后同一轮里的 Scene 不会再闪。
//
// 累计行:前端累计(契约),辅助进程只显示。一轮 = 从第一次组合到停下来:每次上屏的文字接到累计行后面;两个词之间
// 卡片只剩累计行(退场方式 LINGER)。一轮在这些时候结束:组合结束但没有上屏(Esc、退格到空)、非字母键直接交给应用、
// 失焦或应用重置、停了 kRunIdle 没有新的组合。结束时累计行清空。
//
// 线程:全部在框架主线程上调用;UiClient 的回调经 UiHost::mainThreadPoster 回到主线程。
// 隐私:预编辑、候选、累计行只放进 Scene,不写日志。
#pragma once

#include <chrono>
#include <cstdint>
#include <functional>
#include <memory>
#include <optional>
#include <string>

#include "pinyin-view.h"
#include "ui-client.h"
#include "ui-host.h"

namespace pinshuo {

// 两个词之间,累计行在辅助进程里停留的时间(与辅助进程的 LINGER 相同),也是一轮输入的空闲上限。
inline constexpr std::chrono::milliseconds kRunIdle{1500};

class CardView {
public:
    // ui 为空表示不用辅助进程。systemUiChanged:helperShowing() 因为异步原因变了(SHOWN、超时、失败、断流),控制器要重画系统界面。
    CardView(UiHost &host, UiClient *ui, std::function<void()> systemUiChanged);
    ~CardView();

    CardView(const CardView &) = delete;
    CardView &operator=(const CardView &) = delete;

    // 第一次组合时调用:让辅助进程开始连接。不阻塞。
    void warmUp();
    // 拼说成为/不再是当前输入法(输入上下文里被激活/停用)。经辅助进程的悬浮工具栏显示出来(UiClient::setToolbarActive),
    // 激活时顺便让辅助进程开始连接。不受卡片的 SceneResult 规则约束。视图销毁时状态自动撤销。
    void setToolbarActive(bool active);
    // 请求打开设置面板(输入法状态区的"设置…")。
    void openSettings(const std::string &page = std::string());
    // 拼音状态变了。committed 是这次结果上屏的文字(没有就空),接到累计行后面。caret 是此刻的光标矩形(拿不到就空)。
    void show(const PinyinView &view, const std::string &committed, const std::optional<CaretRect> &caret);
    // 光标动了(窗口移动、应用重新报告)。没有卡片在显示时只记下来。
    void caretMoved(const std::optional<CaretRect> &caret);
    // 这一轮结束:收起卡片(immediate 为假时按 LINGER 淡出),累计行清空。
    void endRun(bool immediate = true);

    // 辅助进程此刻在显示候选卡片,系统的预编辑和候选窗应该收起。
    bool helperShowing() const { return helperShown_; }
    // 累计行的字数以外不暴露内容;测试和日志只需要知道有没有。
    bool hasRun() const { return !runText_.empty(); }

private:
    struct Content {
        std::string preedit;
        uint32_t cursor = 0;
        CandidatePageView page;
        bool betweenWords = false;
    };

    void ensureSubscribed();
    bool eligible() const;
    bool locatorMode() const; // Wayland:卡片按系统候选窗的位置摆放,系统界面照常画
    void send(bool notify);
    void retire(bool notify);
    void setShown(bool shown, bool notify);
    void onSceneResult(uint64_t seq, ui::v1::DisplayState state, ui::v1::DisplayFailure failure);
    void onResultTimeout();
    void onLinkLost(const std::string &reason);
    void fallBack();
    ui::v1::Placement placement() const;

    UiHost &host_;
    UiClient *ui_;
    std::function<void()> systemUiChanged_;
    uint64_t subscription_ = 0;

    std::optional<Content> content_;   // 此刻应显示的卡片;空表示没有
    std::string runText_;
    std::optional<CaretRect> caret_;
    std::optional<CaretRect> lastSentCaret_;
    uint64_t latestSeq_ = 0;           // 最近发出且还在等结果(或刚得到结果)的 Scene
    bool helperShown_ = false;         // 最近一个 Scene 的结果是 SHOWN,且能取代系统界面
    bool outstanding_ = false;         // 辅助进程那边有我们的卡片(发过 Scene,还没收起)
    std::unique_ptr<UiTimer> resultTimer_;
    std::unique_ptr<UiTimer> idleTimer_;
    std::shared_ptr<bool> alive_ = std::make_shared<bool>(true);
};

} // namespace pinshuo
