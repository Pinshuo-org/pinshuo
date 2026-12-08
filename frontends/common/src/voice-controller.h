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
#include <optional>
#include <string>
#include <vector>

#include "gateway-session.h"
#include "pinyin-client.h"
#include "ui-host.h"

namespace pinshuo {

class UiClient;
class VoiceView;

// 按下语音键后多久才画"正在聆听"。这之前松开是点按,不画(台阶输入法的 kTapMaxUs,同为 150 ms)。
inline constexpr std::chrono::milliseconds kVoiceShowDelay{150};
// 短提示("没听清"、"语音不可用"……)停留多久。
inline constexpr std::chrono::milliseconds kHintDuration{1500};
// 打开 SessionEvents 流并等待服务端响应头的上限。
inline constexpr std::chrono::milliseconds kStreamReadyTimeout{500};

using VoiceTimer = UiTimer;

// 框架适配层。所有方法都在主线程上被调用(mainThreadPoster 返回的函数除外,它可以从任意线程调用)。
// 定时器、回到主线程和日志来自 UiHost,与拼音的适配层共用。
class VoiceHost : public UiHost {
public:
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
};

// 选择卡打开时用户按下的键,与框架无关。键值用 X11 keysym(fcitx5 和 IBus 的键值都是它,见 choiceKeyFromKeysym)。
struct ChoiceKey {
    enum class Kind {
        Other,    // 其余键:打开的选择卡吞掉,不做事
        Modifier, // 单独的修饰键(Shift、Ctrl、Alt、Super 等):不吞,交还应用
        Digit,    // 数字 1 到 9(含小键盘),digit 为 1 到 9
        Next,     // Down、Right、Tab:高亮下一项
        Previous, // Up、Left、Shift+Tab:高亮上一项
        Confirm,  // Enter、KP_Enter:确认高亮项
        Cancel,   // Esc:取消语音(SpeechCancel)
    };
    Kind kind = Kind::Other;
    int digit = 0;
};

// 把一个按键(keysym、是否按着 Shift、是否按着 Ctrl/Alt/Super)翻译成 ChoiceKey。带 Ctrl/Alt/Super 的数字和方向键按 Other 处理。
ChoiceKey choiceKeyFromKeysym(uint32_t keysym, bool shift, bool chord);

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
    // 多引擎选择卡是否打开。打开时键盘归语音:见 handleChoiceKey。
    bool choiceActive() const { return choice_.has_value(); }
    // 选择卡打开时的一次按键。返回是否消费(吞掉)这个键;Modifier 返回假(交还应用),其余返回真。
    // 数字选中该项并确认;Next/Previous 移动高亮(本地立即变,同时发 SpeechChoose MOVE);Confirm 确认高亮项;
    // Cancel 走 cancel()(SpeechCancel,不上屏)。确认之后直到 SpeechFinal 到达之前,其余键都只吞掉。
    bool handleChoiceKey(const ChoiceKey &key);
    // 鼠标点了选择卡的第 index 项(0 起)。等同于按下对应数字键。界面的 ChoicePicked 经它进来。
    void pickChoice(uint32_t index);
    // 应用重置了输入框:若在语音中则取消语音。
    void resetByApplication();
    // 所在的输入法成为/不再是当前输入法(只有语音的引擎用;有拼音时由 PinyinController 管):悬浮工具栏随之显示或收起。无辅助进程时什么也不做。
    void setEngineActive(bool active);
    // 请求界面辅助进程打开设置面板。
    void openSettings(const std::string &page = std::string());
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
    // 多引擎:至少两条通道时才是多引擎视图(单引擎的 SpeechLanes 不改变任何显示)。
    bool multiLanes() const { return lanes_.size() >= 2; }
    void handleLanes(const client::v1::SpeechLanes &lanes);
    void handleChoice(const client::v1::SpeechChoice &choice);
    // 选择:移动高亮、确认一项。失败时的处理见 sendChoose。
    void moveHighlight(uint32_t index);
    void confirmChoice(uint32_t index);
    // 发 SpeechChoose。选择已不存在(UNKNOWN_SESSION)时清掉选择和语音,返回假。
    bool sendChoose(client::v1::ChooseAction action, uint32_t index);
    void clearChoice();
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
    // 浮层是否已经画出。按下后延迟 kVoiceShowDelay 才画:这之前松开是点按(右 Alt 平时是菜单和组合键的修饰键)。
    // Gateway 推来的阶段事件也受它控制。出现草稿(真的有人说话)时也置位。
    bool shown_ = false;
    // 按下语音键但 SpeechPress 失败(键已交还应用):按住期间不再因自动重复反复重试;松开时清除。
    bool failDown_ = false;
    // 短提示正在显示。显示期间 ENDED 不清面板,由 hintTimer_ 到时清除。
    bool hintActive_ = false;
    uint64_t hintEpoch_ = 0; // 画短提示时 GatewaySession::panelEpoch() 的值
    std::string draft_;      // 仅在内存中显示,绝不写入日志
    float level_ = 0;        // 最近一次录音电平(0 到 1),一段语音结束时归零
    // 多引擎(决策 0007,协议 client.proto 的 SpeechLanes / SpeechChoice)。单引擎时两者都为空。
    std::vector<client::v1::SpeechLane> lanes_;
    // 选中率条的数据(SpeechLanes.record / SpeechChoice.record 里最近一次带来的),随通道和选择卡一起交给面板。
    // 选择卡自己没带时沿用通道快照带来的。只有次数,没有文字。
    std::vector<client::v1::EngineRecord> record_;
    std::optional<client::v1::SpeechChoice> choice_; // 打开的选择卡(高亮、倒计时随 Gateway 的回推更新)
    uint64_t lastChoiceId_ = 0;   // 本会话见过的最大 choice_id;更小的是旧选择,忽略
    bool choicePending_ = false;  // 已发 CONFIRM,等 Gateway 推 SpeechFinal;这段时间键只吞掉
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
