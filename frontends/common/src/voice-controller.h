// 语音输入的状态机,不依赖任何输入法框架(决策 0004)。
//
// 它管:按下、松开、取消;SessionEvents 流的开关和事件处理;点按不闪(按下后延迟 kVoiceShowDelay 才画浮层);
// 草稿、最终结果、"没听清"、"语音不可用"等短提示。
// 它不管:热键从哪里来、预编辑怎么画、文字怎么上屏、定时器和线程怎么调度。这些由框架适配层经 VoiceHost 提供:
//   fcitx5 的适配在 voice-addon.cpp(AddonVoiceHost),IBus 的在 ibus/src/engine.cpp(IbusVoiceHost)。
// 面板画在哪里(界面辅助进程还是预编辑)由 VoiceView 决定,控制器只说"此刻面板应是什么"。
// 它对会话持有一份使用权(SessionLease):语音第一次用到会话时取得,shutdown 时放手。
//
// 线程:除 SessionEvents 的后台读线程外,所有方法都在框架的主线程上调用。后台线程只经 VoiceHost::mainThreadPoster 返回的函数把事件交回主线程。
#pragma once

#include <chrono>
#include <cstdint>
#include <functional>
#include <memory>
#include <string>

#include "gateway-session.h"
#include "pinyin-client.h"

namespace pinshuo {

class UiClient;
class VoiceView;

// 按下语音键后多久才画"正在聆听"。这之前松开是点按,不画(台阶输入法的 kTapMaxUs,同为 150 ms)。
inline constexpr std::chrono::milliseconds kVoiceShowDelay{150};
// 短提示("没听清"、"语音不可用"……)停留多久。
inline constexpr std::chrono::milliseconds kHintDuration{1500};
// 打开 SessionEvents 流并等待服务端响应头的上限。
inline constexpr std::chrono::milliseconds kStreamReadyTimeout{500};

// 定时器句柄:销毁即取消。
class VoiceTimer {
public:
    virtual ~VoiceTimer() = default;
};

// 框架适配层。所有方法都在主线程上被调用(mainThreadPoster 返回的函数除外,它可以从任意线程调用)。
class VoiceHost {
public:
    virtual ~VoiceHost() = default;

    // 当前输入上下文里拼音是否有组合。有组合时语音键交还应用(Gateway 也会拒绝:PINYIN_COMPOSING)。
    virtual bool pinyinComposing() const = 0;
    // 在预编辑位置显示一行带下划线的文字,光标在末尾。空文字等于清空。
    virtual void showPreedit(const std::string &text) = 0;
    // 清掉语音画出的预编辑(拼音没有组合时才会被调用)。
    virtual void clearPreedit() = 0;
    // 把识别结果上屏到当前输入框。
    virtual void commit(const std::string &text) = 0;
    // Gateway 丢弃了拼音组合:适配层清空自己的组合和候选窗。
    virtual void pinyinCompositionLost() = 0;
    // 一次性定时器:delay 之后在主线程上调用 fn。返回的句柄销毁时取消。
    virtual std::unique_ptr<VoiceTimer> startTimer(std::chrono::milliseconds delay, std::function<void()> fn) = 0;
    // 返回一个"把 fn 交到主线程执行"的函数。本方法在主线程上调用;返回的函数可从任意线程调用(事件流的后台线程用它),
    // 输入上下文已经销毁时可以丢弃 fn。框架里只能在主线程上取的东西(例如 fcitx5 的 InputContext 弱引用)在这里取。
    virtual std::function<void(std::function<void()>)> mainThreadPoster() = 0;
    // 日志:只含方法名、状态码、错误码,不含识别文字。
    virtual void logInfo(const std::string &message) = 0;
    virtual void logWarn(const std::string &message) = 0;
};

class VoiceController {
public:
    // ui 不为空时,语音面板优先画在界面辅助进程里(VoiceView);辅助进程不可用时画在预编辑里,与 ui 为空一样。
    VoiceController(GatewaySession &session, VoiceHost &host, UiClient *ui = nullptr);
    ~VoiceController();

    VoiceController(const VoiceController &) = delete;
    VoiceController &operator=(const VoiceController &) = delete;

    // 语音热键按下(适配层已经确认修饰键合适)。返回是否消费了这个键;为假时键交还应用。
    bool pressed();
    // 语音热键松开。返回是否消费了这个抬起;为假时抬起交还应用。
    bool released();
    // 识别期间用户按了取消键(Esc)。有会话时发 SpeechCancel 并清掉语音界面,返回 true;没有会话返回 false。
    bool cancel();
    // 应用重置了输入框:若在语音中则取消语音。
    void resetByApplication();
    // 失焦或销毁:停掉事件流和定时器,清掉所有语音状态,放手会话(最后一个使用者放手时会话关闭)。不画任何界面。
    void shutdown();

    // 语音段进行中(按住、等待识别或等待结果)。同一个值镜像在 GatewaySession::voiceActive(),拼音一侧读它。
    bool active() const { return active_; }

private:
    bool start();
    bool ensureEventStream();
    void closeEventStream();
    void setActive(bool active);
    // 短提示是否仍然有效:拼音重画过面板(面板版本变了)就失效。
    bool hintShown();
    // 清掉语音面板(辅助进程的和预编辑里的),同时让短提示失效。
    void clearPanel(bool immediate = false);
    void handleEvent(const std::string &sessionId, const client::v1::SessionEvent &event);
    void handleStreamEnded(const std::string &sessionId, bool ok);
    void renderUi(bool listening, bool recognizing);
    void endLocal();
    void showHint(const std::string &text);
    void showPanel(client::v1::SpeechPhase phase, const std::string &text);
    void scheduleTimer(std::function<void()> action);
    // 语音一段没有结果就结束时,按浮层是否画出过决定:画过就给提示,否则(点按)什么都不画。
    void endWithoutResultShown(bool shown, const std::string &hint);

    GatewaySession &session_;
    VoiceHost &host_;
    std::unique_ptr<VoiceView> view_; // 语音面板画在哪里(voice-view.h)

    bool keyDown_ = false;
    bool active_ = false;
    // 浮层是否已经画出。按下后延迟 kVoiceShowDelay 才画:这之前松开是点按(右 Shift 平时就是打大写用的)。
    // Gateway 推来的阶段事件也受它控制。出现草稿(真的有人说话)时也置位。
    bool shown_ = false;
    // 按下语音键但 SpeechPress 失败(键已交还应用):按住期间不再因自动重复反复重试;松开时清除。
    bool failDown_ = false;
    // 短提示正在显示。显示期间 ENDED 不清面板,由 hintTimer_ 到时清除。
    bool hintActive_ = false;
    uint64_t hintEpoch_ = 0; // 画短提示时 GatewaySession::panelEpoch() 的值
    std::string draft_;      // 仅在内存中显示,绝不写入日志
    float level_ = 0;        // 最近一次录音电平(0 到 1),一段语音结束时归零
    uint64_t lastEventSeq_ = 0;
    // 当前事件流属于哪个会话。会话 id 变了(别处遗忘或重开了会话)时旧流作废,重新打开。
    std::string streamSessionId_;
    SessionLease lease_;
    std::unique_ptr<VoiceTimer> timer_;     // 延迟画浮层 / 延迟画"语音不可用"
    std::unique_ptr<VoiceTimer> hintTimer_; // 短提示到时清除
    std::unique_ptr<SessionEventStream> stream_;
    // 事件流的后台线程只持有它的弱引用:控制器销毁后,交回主线程的事件看到它已失效就丢弃。
    std::shared_ptr<bool> alive_ = std::make_shared<bool>(true);
};

} // namespace pinshuo
