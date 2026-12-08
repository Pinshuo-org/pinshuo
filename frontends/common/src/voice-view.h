// 语音视图:语音面板画在哪里。框架无关(决策 0004、0005、0006)。
//
// 两个去处:
//   - 界面辅助进程(pinshuo-ui,经 UiClient):独立的面板,不占应用的预编辑,所以不会盖掉别的输入法的预编辑。
//   - 预编辑(VoiceHost::showPreedit):系统自带的退回路径,辅助进程不可用时用。
// 规则(契约 protocol/ui/ui.proto 的"辅助进程必须回话"):
//   - 预编辑只在收到当前 Scene 的 SceneResult=SHOWN 之后才收起,而且辅助进程必须报告 overlay 能力(canReplaceSystemUi)。
//   - 没收到(kSceneResultTimeout 内)、收到 FAILED、流断了:立刻在预编辑里画当前内容。
//   - 辅助进程不可用时(没装、没拉起来、版本不同、不能覆盖)就是纯预编辑,与没有这一层时完全一样。
//
// 线程:全部在框架主线程上调用;UiClient 的回调经 VoiceHost::mainThreadPoster 回到主线程。
// 隐私:草稿和最终文字只放进 Scene 和预编辑,不写日志。
#pragma once

#include <cstdint>
#include <functional>
#include <memory>
#include <optional>
#include <set>
#include <string>
#include <vector>

#include "ui-client.h"
#include "voice-controller.h"

namespace pinshuo {

// 面板此刻应有的内容。text 是退回到预编辑时画的那一行(指示、草稿或短提示)。
struct VoiceViewContent {
    client::v1::SpeechPhase phase = client::v1::SPEECH_PHASE_LISTENING;
    std::string draft;
    float level = 0; // 录音中的输入电平 0 到 1;后端不能提供时恒为 0
    ui::v1::VoiceOutcome outcome = ui::v1::VOICE_OUTCOME_UNSPECIFIED; // phase 为 ENDED 时有效
    std::string text;
    // 多引擎(决策 0007):通道至少两条时才有 lanes;choice 有值时画选择卡。都为空时就是单引擎面板。
    std::vector<client::v1::SpeechLane> lanes;
    std::optional<client::v1::SpeechChoice> choice;
    // 选中率条:每个引擎近 90 天被人选中的次数(通道视图和选择卡都带);空则界面不画这一条。
    std::vector<client::v1::EngineRecord> record;
};

class VoiceView {
public:
    // ui 为空表示不用辅助进程(纯预编辑)。cancelRequested:用户点了面板上的取消。
    // choicePicked:用户用鼠标点了选择卡的第 index 项(只在辅助进程画着这张选择卡时才会发生)。
    VoiceView(VoiceHost &host, UiClient *ui, std::function<void()> cancelRequested,
              std::function<void(uint32_t index)> choicePicked = nullptr);
    ~VoiceView();

    VoiceView(const VoiceView &) = delete;
    VoiceView &operator=(const VoiceView &) = delete;

    // 第一次激活(按下语音键)时调用:让辅助进程开始连接。不阻塞。
    void warmUp();
    // 显示或更新面板。辅助进程没确认显示之前,同时画预编辑。
    void show(const VoiceViewContent &content);
    // 录音中的输入电平变了:只更新辅助进程的面板(音量条)。预编辑里没有音量条,所以辅助进程没在显示时什么也不做。
    void setLevel(float level);
    // 面板用完了:辅助进程按 LINGER 或 IMMEDIATE 离场;预编辑是我们画的就清掉。
    void clear(bool immediate = false);
    // 识别完成,最终文字已上屏:先把"草稿 + 最终文字"作为 ENDED/FINAL 面板交给辅助进程(它拿两者做校验动画),再按 LINGER 收起。
    // 辅助进程没在显示时等同 clear()。文字只放进 Scene,不写日志。
    void finish(const std::string &draft, const std::string &finalText);
    // 悬浮工具栏:所在输入法(只有语音的引擎,如 IBus 的 pinshuo-voice)是否为当前输入法。经 UiClient::setToolbarActive;激活时顺便开始连接。
    void setToolbarActive(bool active);
    // 请求打开设置面板(page 为页面 id)。
    void openSettings(const std::string &page = std::string());
    // 面板不再属于语音(失焦、被拼音接管):收起辅助进程的面板,但不碰预编辑。
    void dismiss();

    // 辅助进程此刻在显示语音面板,并且预编辑已收起(测试用)。
    bool helperShowing() const { return helperShown_; }

private:
    void ensureSubscribed();
    void drawPreedit(const std::string &text);
    void onSceneResult(uint64_t seq, ui::v1::DisplayState state, ui::v1::DisplayFailure failure);
    void onChoicePicked(uint64_t sceneSeq, uint32_t index);
    void onResultTimeout();
    void onLinkLost(const std::string &reason);
    void fallBack();

    VoiceHost &host_;
    UiClient *ui_;
    std::function<void()> cancelRequested_;
    std::function<void(uint32_t)> choicePicked_;
    uint64_t subscription_ = 0;
    // 画着选择卡的 Scene 的 seq。鼠标点击只认这些 Scene 上的选择(旧的或别的选择的点击忽略)。
    std::set<uint64_t> choiceScenes_;

    std::optional<VoiceViewContent> current_; // 此刻应显示的面板;空表示没有
    uint64_t latestSeq_ = 0;                  // 最近发出且还在等结果(或刚得到结果)的 Scene
    bool helperShown_ = false;                // 最近一个 Scene 的结果是 SHOWN,且能取代系统界面
    bool preeditDrawn_ = false;               // 预编辑里现在是我们画的
    std::unique_ptr<VoiceTimer> resultTimer_;
    // 订阅回调经 UiClient 的后台线程交回主线程;视图销毁后丢弃它们。
    std::shared_ptr<bool> alive_ = std::make_shared<bool>(true);
};

} // namespace pinshuo
