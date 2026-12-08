#include "fake-helper.h"

#include <chrono>

#include <grpcpp/grpcpp.h>

namespace pinshuo {
namespace test {

FakeHelper::~FakeHelper() {
    if (server_) server_->Shutdown(std::chrono::system_clock::now() + std::chrono::seconds(2));
}

std::unique_ptr<FakeHelper> FakeHelper::Start(const std::string &socketPath) {
    std::unique_ptr<FakeHelper> helper(new FakeHelper());
    grpc::ServerBuilder builder;
    builder.AddListeningPort("unix:" + socketPath, grpc::InsecureServerCredentials());
    builder.RegisterService(helper.get());
    helper->server_ = builder.BuildAndStart();
    if (!helper->server_) return nullptr;
    return helper;
}

grpc::Status FakeHelper::Session(grpc::ServerContext *context,
                                 grpc::ServerReaderWriter<ui::v1::HelperMessage, ui::v1::FrontendMessage> *stream) {
    ui::v1::FrontendMessage message;
    if (!stream->Read(&message) || !message.has_hello()) return grpc::Status(grpc::StatusCode::FAILED_PRECONDITION, "hello first");
    ++streams_;
    ++hellos_;
    {
        std::lock_guard<std::mutex> lock(mu_);
        frontendId_ = message.hello().frontend_id();
        context_ = context;
        stream_ = stream;
    }
    ui::v1::HelperMessage hello;
    hello.mutable_hello()->set_protocol_version(version.load());
    hello.mutable_hello()->set_helper_version("fake");
    hello.mutable_hello()->mutable_features()->set_overlay(overlay.load());
    hello.mutable_hello()->mutable_features()->set_caret_follow(caretFollow.load());
    hello.mutable_hello()->mutable_features()->set_locates_system_popup(locatesPopup.load());
    hello.mutable_hello()->mutable_features()->set_toolbar(toolbar.load());
    hello.mutable_hello()->mutable_features()->set_settings_panel(settingsPanel.load());
    hello.mutable_hello()->mutable_features()->set_tray(tray.load());
    {
        std::lock_guard<std::mutex> lock(mu_);
        stream->Write(hello);
    }
    // 版本不同时不主动关流:一个不管版本的辅助进程,前端必须自己关。
    while (stream->Read(&message)) {
        if (message.has_placement()) {
            SeenPlacement where;
            where.known = message.placement().caret_known();
            where.x = message.placement().caret().x();
            where.y = message.placement().caret().y();
            where.width = message.placement().caret().width();
            where.height = message.placement().caret().height();
            std::lock_guard<std::mutex> lock(mu_);
            where.scenesBefore = static_cast<int>(scenes_.size());
            placements_.push_back(where);
            continue;
        }
        if (message.has_toolbar()) {
            SeenToolbar seenToolbar;
            seenToolbar.active = message.toolbar().active();
            seenToolbar.badge = message.toolbar().badge();
            seenToolbar.busyLabel = message.toolbar().busy_label();
            std::lock_guard<std::mutex> lock(mu_);
            toolbars_.push_back(seenToolbar);
            continue;
        }
        if (message.has_overview()) {
            SeenOverview seen;
            seen.gateway = static_cast<int>(message.overview().gateway());
            seen.capabilities = message.overview().capabilities_size();
            for (const auto &backend : message.overview().backends()) seen.backendIds.push_back(backend.backend_id());
            seen.detail = message.overview().detail();
            std::lock_guard<std::mutex> lock(mu_);
            overviews_.push_back(std::move(seen));
            continue;
        }
        if (message.has_open_settings()) {
            std::lock_guard<std::mutex> lock(mu_);
            openedSettings_.push_back(message.open_settings().page());
            continue;
        }
        if (!message.has_scene()) continue;
        const auto &scene = message.scene();
        SeenScene seen;
        seen.seq = scene.seq();
        seen.hasVoice = scene.has_voice();
        seen.hasCard = scene.has_card();
        seen.phase = scene.voice().phase();
        seen.draft = scene.voice().draft();
        seen.level = scene.voice().level();
        seen.outcome = scene.voice().outcome();
        seen.finalText = scene.voice().final_text();
        for (const auto &lane : scene.voice().lanes()) {
            SeenLane out;
            out.engineId = lane.engine_id();
            out.state = lane.state();
            out.text = lane.text();
            out.level = lane.level();
            seen.lanes.push_back(out);
        }
        for (const auto &record : scene.voice().record()) {
            SeenRecord out;
            out.engineId = record.engine_id();
            out.picks = record.picks();
            out.won = record.won();
            seen.record.push_back(out);
        }
        seen.hasChoice = scene.voice().has_choice();
        if (seen.hasChoice) {
            const auto &choice = scene.voice().choice();
            for (const auto &item : choice.items()) {
                std::string engines;
                for (const auto &id : item.engine_ids()) engines += (engines.empty() ? "" : "+") + id;
                seen.choice.engineIds.push_back(engines);
                seen.choice.texts.push_back(item.text());
            }
            seen.choice.highlight = choice.highlight();
            seen.choice.countdownMs = choice.countdown_ms();
            seen.choice.countdownTotalMs = choice.countdown_total_ms();
            seen.choice.autoIndex = choice.auto_index();
            seen.choice.differences = choice.differences();
        }
        seen.exit = scene.exit();
        seen.cardPreedit = scene.card().preedit();
        seen.cardRun = scene.card().run_text();
        for (const auto &text : scene.card().page().texts()) seen.cardTexts.push_back(text);
        seen.cardHighlight = scene.card().page().highlight_in_page();
        for (const auto &one : scene.card().page().sources()) {
            std::string joined;
            for (const auto &id : one.engine_ids()) joined += (joined.empty() ? "" : ",") + id;
            seen.cardSources.push_back(joined);
        }
        for (const auto &lane : scene.card().page().lanes())
            seen.cardLanes.push_back(lane.engine_id() + (lane.state() == pinshuo::client::v1::PINYIN_LANE_STATE_ACTIVE ? "" : "!"));
        seen.cardPreferred = scene.card().page().preferred();
        {
            std::lock_guard<std::mutex> lock(mu_);
            scenes_.push_back(seen);
        }
        const HelperReply mode = reply.load();
        if (mode == HelperReply::Silent && (seen.hasVoice || seen.hasCard)) continue;
        ui::v1::HelperMessage result;
        result.mutable_scene_result()->set_seq(scene.seq());
        if (!seen.hasVoice && !seen.hasCard) {
            result.mutable_scene_result()->set_state(ui::v1::DISPLAY_STATE_HIDDEN);
        } else if (mode == HelperReply::Failed) {
            result.mutable_scene_result()->set_state(ui::v1::DISPLAY_STATE_FAILED);
            result.mutable_scene_result()->set_failure(ui::v1::DISPLAY_FAILURE_NO_OVERLAY_SUPPORT);
        } else {
            result.mutable_scene_result()->set_state(ui::v1::DISPLAY_STATE_SHOWN);
        }
        std::lock_guard<std::mutex> lock(mu_);
        if (!stream->Write(result)) break;
    }
    std::lock_guard<std::mutex> lock(mu_);
    context_ = nullptr;
    stream_ = nullptr;
    return grpc::Status::OK;
}

bool FakeHelper::pushCancel() {
    std::lock_guard<std::mutex> lock(mu_);
    if (!stream_) return false;
    ui::v1::HelperMessage message;
    message.mutable_cancel_requested();
    return stream_->Write(message);
}

bool FakeHelper::pushChoicePicked(uint64_t sceneSeq, uint32_t index) {
    std::lock_guard<std::mutex> lock(mu_);
    if (!stream_) return false;
    ui::v1::HelperMessage message;
    message.mutable_choice_picked()->set_scene_seq(sceneSeq);
    message.mutable_choice_picked()->set_index(index);
    return stream_->Write(message);
}

void FakeHelper::dropStream() {
    std::lock_guard<std::mutex> lock(mu_);
    if (context_) context_->TryCancel();
}

std::vector<SeenScene> FakeHelper::scenes() const {
    std::lock_guard<std::mutex> lock(mu_);
    return scenes_;
}

std::vector<SeenPlacement> FakeHelper::placements() const {
    std::lock_guard<std::mutex> lock(mu_);
    return placements_;
}

std::vector<SeenToolbar> FakeHelper::toolbars() const {
    std::lock_guard<std::mutex> lock(mu_);
    return toolbars_;
}

std::vector<SeenOverview> FakeHelper::overviews() const {
    std::lock_guard<std::mutex> lock(mu_);
    return overviews_;
}

std::vector<std::string> FakeHelper::openedSettings() const {
    std::lock_guard<std::mutex> lock(mu_);
    return openedSettings_;
}

int FakeHelper::sceneCount() const {
    std::lock_guard<std::mutex> lock(mu_);
    return static_cast<int>(scenes_.size());
}

std::string FakeHelper::lastFrontendId() const {
    std::lock_guard<std::mutex> lock(mu_);
    return frontendId_;
}

bool FakeHelper::anyContentIn(const std::string &needle) const {
    std::lock_guard<std::mutex> lock(mu_);
    for (const auto &s : scenes_) {
        if (s.draft.find(needle) != std::string::npos || s.cardPreedit.find(needle) != std::string::npos ||
            s.cardRun.find(needle) != std::string::npos) {
            return true;
        }
    }
    return false;
}

} // namespace test
} // namespace pinshuo
