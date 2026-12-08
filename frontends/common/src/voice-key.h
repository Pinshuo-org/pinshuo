// "按住说话"的键名。两个前端各自把它解析成自己框架的键值(fcitx5 的 KeySym、IBus 的 keyval),这里只管取到名字。
// 来源:环境变量 PINSHUO_VOICE_KEY(非空时只看它),否则配置目录里的 voice-key 文件(`~/.config/pinshuo/voice-key`,
// 设置面板的"快捷键"页写它)。名字是 X11 键名,如 `Alt_R`、`Shift_R`、`Pause`。
// 没有设置时返回空串,前端用默认的右 Alt(`Alt_R`)。前端在加载时读一次,改了以后重新加载(切换输入法或重启)才生效。
#pragma once

#include <string>

namespace pinshuo {

inline constexpr char kVoiceKeyEnv[] = "PINSHUO_VOICE_KEY";
inline constexpr char kVoiceKeyFile[] = "voice-key";

// 把一段文字整理成键名:取第一个空白分隔的词;全是空白返回空串。
std::string parseVoiceKeyName(const std::string &text);

// 当前配置的键名;环境变量非空就用它(哪怕它无效,由前端回退到默认),否则读文件,都没有返回空串。
// `fromEnv` 不为空时,写入这个名字是不是来自环境变量(用于日志)。
std::string readVoiceKeyName(bool *fromEnv = nullptr);

} // namespace pinshuo
