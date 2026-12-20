// Direct tests of the shell's callback table: without the Gateway, calls the shell's PinshuoHost callbacks directly (src/shell.cpp is compiled into this executable); tasks are made with the core's test hook pinshuo_test_task_new.
// Checks that the shell translates timers, returning to the main thread, and task ownership correctly. Needs the core built with the test-hooks feature (the release package does not include this feature).
//
// Usage: shell-harness <scenario> <build-dir>
//   timer-fires        an 80 ms timer fires after about 80 ms (precision argument 1 microsecond; with 0 fcitx5 delays it to about 200 ms); the task runs once, and is released only on cancel
//   timer-cancel       cancelled before it fires: the task does not run and is released exactly once
//   poster-thread      posted from another thread: does not run on the posting thread, runs once on the fcitx5 main thread, and is released once after running
//   poster-many        8 threads each post 50: all run once on the main thread and are released once
//   poster-ic-gone     posted after the input context is destroyed: the task does not run and is released once
//   poster-detached    posted after the dispatcher is torn down: the task does not run and is released when the dispatcher is destroyed
#include <atomic>
#include <deque>

#include "harness.h"
#include "shell.h"

extern "C" PinshuoTask *pinshuo_test_task_new(void (*run)(void *), void (*dropped)(void *), void *arg);

namespace {
using namespace pt;
using pinshuo::Ic;
using pinshuo::Shell;

struct Probe {
    std::atomic<int> runs{0}, drops{0};
    std::thread::id ranOn;
    std::atomic<long long> ranAt{0};
};
PinshuoTask *task(Probe &p) {
    return pinshuo_test_task_new(
        [](void *a) {
            auto *q = static_cast<Probe *>(a);
            q->ranOn = std::this_thread::get_id();
            q->ranAt = nowMs();
            ++q->runs;
        },
        [](void *a) { ++static_cast<Probe *>(a)->drops; }, &p);
}

struct World {
    std::unique_ptr<Shell> shell;
    std::unique_ptr<Ic> ic;
    const PinshuoHost &host = Shell::hostOps;
    Probe probe;
    std::deque<Probe> many{400};
    long long startedAt = 0;
    void *handle = nullptr; // timer or poster
} world;

void setup(Ctx &c) {
    char err[256] = {};
    PinshuoCore *core = pinshuo_core_acquire(err, sizeof err);
    check(core != nullptr, "the core was acquired");
    world.shell = std::make_unique<Shell>(c.instance, core);
    world.ic = std::make_unique<Ic>(*world.shell, c.ic.get(), false);
}
void teardown(Ctx &) {
    world.ic.reset();
    world.shell.reset();
}

std::vector<Step> timerFires() {
    return {{0, [](Ctx &c) {
                 setup(c);
                 world.startedAt = nowMs();
                 world.handle = world.host.start_timer(world.ic.get(), 80000, task(world.probe));
             }},
            {400, [](Ctx &) {
                 const long long took = world.probe.ranAt - world.startedAt;
                 check(world.probe.runs == 1, "the timer ran its task once");
                 check(took >= 70 && took <= 140, "an 80 ms timer fired after " + std::to_string(took) + " ms (accuracy 1 µs; with accuracy 0 fcitx5 takes 200 ms or more)");
                 check(world.probe.ranOn == std::this_thread::get_id(), "the task ran on the fcitx5 main thread");
                 check(world.probe.drops <= 1, "the task was not freed more than once by firing");
                 world.host.cancel_timer(world.handle);
                 check(world.probe.drops == 1, "cancelling the fired timer freed the task exactly once");
             }},
            {0, teardown}};
}

std::vector<Step> timerCancel() {
    return {{0, [](Ctx &c) {
                 setup(c);
                 world.handle = world.host.start_timer(world.ic.get(), 80000, task(world.probe));
             }},
            {20, [](Ctx &) {
                 check(world.probe.runs == 0 && world.probe.drops == 0, "before the deadline the task neither ran nor was freed");
                 world.host.cancel_timer(world.handle);
                 check(world.probe.drops == 1, "cancelling freed the task exactly once");
             }},
            {300, [](Ctx &) {
                 check(world.probe.runs == 0, "the cancelled timer never ran its task");
                 check(world.probe.drops == 1, "the task was not freed again");
             }},
            {0, teardown}};
}

std::vector<Step> posterThread() {
    return {{0, [](Ctx &c) {
                 setup(c);
                 world.handle = world.host.poster_new(world.ic.get());
                 std::thread([] { world.host.poster_post(world.handle, task(world.probe)); }).join();
                 check(world.probe.runs == 0, "the posting thread did not run the task itself");
             }},
            {150, [](Ctx &c) {
                 check(world.probe.runs == 1, "the task ran once, from the main thread's event loop");
                 check(world.probe.ranOn == c.mainThread, "it ran on the fcitx5 main thread, not the posting thread");
                 check(world.probe.drops == 1, "the task was freed exactly once after running");
                 world.host.poster_free(world.handle);
             }},
            {0, teardown}};
}

std::vector<Step> posterMany() {
    return {{0, [](Ctx &c) {
                 setup(c);
                 world.handle = world.host.poster_new(world.ic.get());
                 std::vector<std::thread> threads;
                 for (int t = 0; t < 8; ++t)
                     threads.emplace_back([t] {
                         for (int i = 0; i < 50; ++i) world.host.poster_post(world.handle, task(world.many[t * 50 + i]));
                     });
                 for (auto &t : threads) t.join();
             }},
            {500, [](Ctx &c) {
                 int ran = 0, dropped = 0, onMain = 0;
                 for (auto &p : world.many) {
                     ran += p.runs == 1;
                     dropped += p.drops == 1;
                     onMain += p.ranOn == c.mainThread;
                 }
                 check(ran == 400, "all 400 tasks from 8 threads ran exactly once (" + std::to_string(ran) + ")");
                 check(onMain == 400, "all of them ran on the main thread");
                 check(dropped == 400, "all of them were freed exactly once");
                 world.host.poster_free(world.handle);
             }},
            {0, teardown}};
}

std::vector<Step> posterIcGone() {
    return {{0, [](Ctx &c) {
                 setup(c);
                 world.handle = world.host.poster_new(world.ic.get());
                 c.ic.reset(); // input context destroyed
                 std::thread([] { world.host.poster_post(world.handle, task(world.probe)); }).join();
             }},
            {150, [](Ctx &) {
                 check(world.probe.runs == 0, "a post for a destroyed input context is not run");
                 check(world.probe.drops == 1, "its task was freed exactly once");
                 world.host.poster_free(world.handle);
             }},
            {0, teardown}};
}

std::vector<Step> posterDetached() {
    return {{0, [](Ctx &c) {
                 setup(c);
                 world.handle = world.host.poster_new(world.ic.get());
                 world.shell->dispatcher.detach();
                 std::thread([] { world.host.poster_post(world.handle, task(world.probe)); }).join();
             }},
            {150, [](Ctx &) {
                 check(world.probe.runs == 0, "a post after the dispatcher was detached is not run");
                 world.host.poster_free(world.handle);
                 world.ic.reset();
                 world.shell.reset(); // dispatcher destroyed: queued closures are released together with their tasks
                 check(world.probe.drops == 1, "its task was freed exactly once when the dispatcher went away");
             }}};
}

// The field kind callback (voice is refused in kind 6): password and sensitive map to 6, the others to their protocol values, and a plain field is 1.
std::vector<Step> fieldKind() {
    return {{0, [](Ctx &c) {
                 setup(c);
                 using fcitx::CapabilityFlag;
                 const auto base = c.ic->capabilityFlags();
                 auto kindWith = [&](CapabilityFlag f) {
                     c.ic->setCapabilityFlags(base | f);
                     return world.host.field_kind(world.ic.get());
                 };
                 c.ic->setCapabilityFlags(base);
                 check(world.host.field_kind(world.ic.get()) == 1, "a plain field is kind 1 (normal)");
                 check(kindWith(CapabilityFlag::Password) == 6, "a password field is kind 6 (sensitive)");
                 check(kindWith(CapabilityFlag::Sensitive) == 6, "a sensitive-content field is kind 6");
                 check(kindWith(CapabilityFlag::Url) == 2, "a URL field is kind 2");
                 check(kindWith(CapabilityFlag::Email) == 3, "an email field is kind 3");
                 check(kindWith(CapabilityFlag::Number) == 4, "a number field is kind 4");
                 check(kindWith(CapabilityFlag::Terminal) == 5, "a terminal is kind 5");
                 c.ic->setCapabilityFlags(base | CapabilityFlag::Url | CapabilityFlag::Password);
                 check(world.host.field_kind(world.ic.get()) == 6, "sensitive wins when flags combine");
                 c.ic->setCapabilityFlags(base);
             }},
            {0, teardown}};
}

// The local read path (ADR 0062 phase 2): the characters right before the cursor, counted in characters not bytes, never more than asked, and 0 when the application gives no surrounding text.
std::vector<Step> textBeforeCursor() {
    return {{0, [](Ctx &c) {
                 setup(c);
                 char out[64];
                 auto read = [&](uint32_t n, size_t cap = sizeof out) { return world.host.text_before_cursor(world.ic.get(), n, out, cap); };
                 c.ic->setCapabilityFlags(c.ic->capabilityFlags() & ~fcitx::CapabilityFlags{fcitx::CapabilityFlag::SurroundingText});
                 check(read(4) == 0, "without the surrounding-text capability there is no answer");
                 c.ic->setCapabilityFlags(c.ic->capabilityFlags() | fcitx::CapabilityFlag::SurroundingText);
                 c.ic->surroundingText().setText("拼说测试文字", 4, 4); // the cursor is after the fourth character
                 c.ic->updateSurroundingText();
                 check(read(2) == 1 && std::string(out) == "测试", "two characters before the cursor, in characters not bytes");
                 check(read(100) == 1 && std::string(out) == "拼说测试", "more than there is: everything before the cursor, and not the text after it");
                 check(read(0) == 1 && std::string(out).empty(), "zero characters is an empty string");
                 check(read(4, 12) == 0, "a cap that is too small for the characters plus the NUL refuses, it does not cut");
                 check(read(4, 13) == 1 && std::string(out) == "拼说测试", "the exact size fits");
                 c.ic->surroundingText().setText("拼说", 0, 0);
                 c.ic->updateSurroundingText();
                 check(read(3) == 1 && std::string(out).empty(), "the cursor at the start: an empty string, but an answer");
                 c.ic->surroundingText().invalidate();
                 c.ic->updateSurroundingText();
                 check(read(3) == 0, "an invalidated surrounding text gives no answer");
             }},
            {0, teardown}};
}

struct Scenario {
    const char *name;
    std::vector<Step> (*steps)();
};
const std::vector<Scenario> kScenarios = {{"timer-fires", timerFires},           {"timer-cancel", timerCancel},         {"poster-thread", posterThread},
                                          {"poster-many", posterMany},           {"poster-ic-gone", posterIcGone},      {"poster-detached", posterDetached},
                                          {"field-kind", fieldKind}, {"text-before-cursor", textBeforeCursor}};
} // namespace

int main(int argc, char **argv) {
    if (argc < 3) {
        std::cerr << "usage: shell-harness <scenario> <build-dir>\n";
        return 2;
    }
    const Scenario *scenario = nullptr;
    for (const Scenario &s : kScenarios)
        if (std::string(argv[1]) == s.name) scenario = &s;
    if (!scenario) {
        std::cerr << "unknown scenario: " << argv[1] << "\n";
        return 2;
    }
    Sandbox box(argv[2], false);
    setenv("PINSHUO_GATEWAY_ADDR", ("unix:" + (box.dir / "nobody-listens.sock").string()).c_str(), 1);
    Ctx ctx;
    const std::string fcitxLog = runSteps(ctx, box.dir, scenario->steps());
    check(!has(fcitxLog, "internal error"), "no panic was caught in the core");
    if (failures > 0) std::cout << "--- fcitx5 log ---\n" << fcitxLog << "--- end ---\n";
    std::cout << "shell " << scenario->name << (failures == 0 ? ": passed" : ": " + std::to_string(failures) + " failure(s)") << "\n";
    return failures == 0 ? 0 : 1;
}
