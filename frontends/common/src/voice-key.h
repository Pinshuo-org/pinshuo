// "按住说话"的键名。两个前端各自把它解析成自己框架的键值(fcitx5 的 KeySym、IBus 的 keyval),这里只管取到名字。
// 来源:环境变量 PINSHUO_VOICE_KEY(非空时只看它),否则配置目录里的 voice-key 文件(`~/.config/pinshuo/voice-key`,
// 设置面板的"快捷键"页写它)。名字是 X11 键名,如 `Alt_R`、`Shift_R`、`Pause`。
// 没有设置时返回空串,前端用默认的右 Alt(`Alt_R`)。
// 前端是长期运行的,所以不能只在加载时读一次:用 VoiceKeyWatcher 在处理按键时隔一小段时间再看一眼,设置面板里改了键,
// 下一次按键(最多等一个间隔)就生效,不用重启。环境变量在进程启动时就定了,改它仍然要重启。
#pragma once

#include <chrono>
#include <string>

namespace pinshuo {

inline constexpr char kVoiceKeyEnv[] = "PINSHUO_VOICE_KEY";
inline constexpr char kVoiceKeyFile[] = "voice-key";

// 把一段文字整理成键名:取第一个空白分隔的词;全是空白返回空串。
std::string parseVoiceKeyName(const std::string &text);

// 当前配置的键名;环境变量非空就用它(哪怕它无效,由前端回退到默认),否则读文件,都没有返回空串。
// `fromEnv` 不为空时,写入这个名字是不是来自环境变量(用于日志)。
std::string readVoiceKeyName(bool *fromEnv = nullptr);

// 隔一段时间重新读一次键名,名字变了才报告。不是线程安全的,放在处理按键的那个线程里用。
class VoiceKeyWatcher {
public:
    using Clock = std::chrono::steady_clock;
    static constexpr std::chrono::milliseconds kInterval{1000};

    // 第一次调用总是返回 true(给出启动时的键名,可能是空串)。之后距上次检查不到 kInterval 就直接返回 false;
    // 到了就重读,键名和上次返回的不同时返回 true 并写入 `*name`。
    bool changed(std::string *name, Clock::time_point now = Clock::now());

private:
    bool first_ = true;
    Clock::time_point checked_{};
    std::string last_;
};

} // namespace pinshuo
