// 测试用假界面辅助进程:一个 C++ gRPC UiService 服务端,监听 Unix socket,行为可调。
// 它和真辅助进程(frontends/ui)说同一份契约 protocol/ui/ui.proto,所以前端走的是真实的流、Hello 和 SceneResult。
//
// 可调:Hello 里的协议版本和 overlay 能力;对每个带面板的 Scene 回 SHOWN、回 FAILED、或不回(用来测 200 毫秒规则);
// 主动推 CancelRequested 和 ChoicePicked;从服务端关流。记录收到的 Hello 和 Scene(只记测试要看的字段)。
#pragma once

#include <atomic>
#include <condition_variable>
#include <cstdint>
#include <memory>
#include <mutex>
#include <string>
#include <vector>

#include <grpcpp/server.h>

#include "ui/ui.grpc.pb.h"

namespace pinshuo {
namespace test {

enum class HelperReply { Shown, Failed, Silent };

// 多引擎通道(VoicePanel.lanes)的一项。
struct SeenLane {
    std::string engineId;
    int state = 0;
    std::string text;
    float level = 0;
};

// 多引擎选择卡(VoicePanel.choice)。
struct SeenChoice {
    std::vector<std::string> engineIds; // 每项的引擎,用 + 连接
    std::vector<std::string> texts;
    uint32_t highlight = 0;
    uint32_t countdownMs = 0;
    uint32_t countdownTotalMs = 0;
    uint32_t autoIndex = 0;
    uint32_t differences = 0;
};

// 选中率条的一项(VoicePanel.record)。
struct SeenRecord {
    std::string engineId;
    uint32_t picks = 0;
    uint32_t won = 0;
};

struct SeenScene {
    uint64_t seq = 0;
    bool hasVoice = false;
    bool hasCard = false;
    std::vector<SeenLane> lanes;
    std::vector<SeenRecord> record;
    bool hasChoice = false;
    SeenChoice choice;
    int phase = 0;
    std::string draft;
    float level = 0;
    int outcome = 0;
    std::string finalText;
    int exit = 0;
    // 候选卡片(hasCard 时有效)。
    std::string cardPreedit;
    std::string cardRun;
    std::vector<std::string> cardTexts;
    std::vector<std::string> cardSources; // 每个候选的来源引擎,逗号连接
    std::vector<std::string> cardLanes;   // 每个拼音后端:"id" 在参与,"id!" 已退出
    int cardPreferred = 0;
    uint32_t cardHighlight = 0;
};

// 收到的 Placement,以及它之前已经收到几个 Scene(用来检查"先位置后 Scene")。
struct SeenPlacement {
    bool known = false;
    float x = 0, y = 0, width = 0, height = 0;
    int scenesBefore = 0;
};

// 收到的 ServiceOverview(托盘状态):gateway 的取值(ui::v1::GatewayLink),以及能力、后端的数量和后端标识。
struct SeenOverview {
    int gateway = 0;
    int capabilities = 0;
    std::vector<std::string> backendIds;
    std::string detail;
};

// 收到的 Toolbar。
struct SeenToolbar {
    bool active = false;
    std::string badge;
    std::string busyLabel;
};

class FakeHelper final : public ui::v1::UiService::Service {
public:
    ~FakeHelper() override;

    // 监听 socketPath(绝对路径)。失败返回 nullptr。
    static std::unique_ptr<FakeHelper> Start(const std::string &socketPath);

    // 以下设置影响之后的新连接(version、overlay)或之后的 Scene(reply)。
    std::atomic<uint32_t> version{1};
    std::atomic<bool> overlay{true};
    std::atomic<bool> caretFollow{true};
    std::atomic<bool> locatesPopup{false}; // Hello 里的 locates_system_popup(Wayland + KWin)
    std::atomic<bool> toolbar{true};       // Hello 里的 toolbar(能显示悬浮工具栏)
    std::atomic<bool> settingsPanel{true}; // Hello 里的 settings_panel
    std::atomic<bool> tray{true};          // Hello 里的 tray(能在托盘显示服务状态)
    std::atomic<HelperReply> reply{HelperReply::Shown};

    // 给当前流推一个 CancelRequested。返回是否有流可推。
    bool pushCancel();
    // 给当前流推一个 ChoicePicked(模拟鼠标点了选择卡的第 index 项)。sceneSeq 是 Scene 的 seq。返回是否有流可推。
    bool pushChoicePicked(uint64_t sceneSeq, uint32_t index);
    // 服务端关掉当前流(模拟辅助进程崩溃或退出)。
    void dropStream();

    int streams() const { return streams_.load(); }
    std::vector<SeenScene> scenes() const;
    int sceneCount() const;
    std::vector<SeenPlacement> placements() const;
    std::vector<SeenToolbar> toolbars() const;
    std::vector<std::string> openedSettings() const; // 收到的 OpenSettings,每条是它的 page
    std::vector<SeenOverview> overviews() const;      // 收到的 ServiceOverview
    int helloCount() const { return hellos_.load(); }
    std::string lastFrontendId() const;
    bool anyContentIn(const std::string &needle) const; // 记录里是否出现过 needle(隐私检查用)

    grpc::Status Session(grpc::ServerContext *context,
                         grpc::ServerReaderWriter<ui::v1::HelperMessage, ui::v1::FrontendMessage> *stream) override;

private:
    FakeHelper() = default;

    std::unique_ptr<grpc::Server> server_;
    mutable std::mutex mu_;
    std::vector<SeenScene> scenes_;
    std::vector<SeenPlacement> placements_;
    std::vector<SeenToolbar> toolbars_;
    std::vector<std::string> openedSettings_;
    std::vector<SeenOverview> overviews_;
    std::string frontendId_;
    grpc::ServerContext *context_ = nullptr;
    grpc::ServerReaderWriter<ui::v1::HelperMessage, ui::v1::FrontendMessage> *stream_ = nullptr;
    std::atomic<int> streams_{0};
    std::atomic<int> hellos_{0};
};

} // namespace test
} // namespace pinshuo
