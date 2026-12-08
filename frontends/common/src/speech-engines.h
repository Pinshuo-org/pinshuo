// 每次按住语音键时,前端希望 Gateway 使用的语音引擎(多引擎时的"引擎切换",见 docs/decisions/0007)。
// 来源:环境变量 PINSHUO_SPEECH_ENGINES(非空时优先),否则配置目录里的 speech-engines 文件
// (`$XDG_CONFIG_HOME/pinshuo/speech-engines`,没有 XDG_CONFIG_HOME 时用 `~/.config/pinshuo/speech-engines`)。
// 内容是引擎 id(即 gateway.toml 里后端的 id),用 "," "+" 或空白分隔,例如 "doubao,sensevoice"。
// 每次按下都重新读取,设置改了下一次按下就生效。没有偏好时返回空表,Gateway 使用全部配置的引擎。
#pragma once

#include <string>
#include <vector>

namespace pinshuo {

inline constexpr char kSpeechEnginesEnv[] = "PINSHUO_SPEECH_ENGINES";
inline constexpr char kSpeechEnginesFile[] = "speech-engines";

// 把一段文字拆成引擎 id:按 "," "+" 和空白分隔,去掉两端空白,丢弃空项,按首次出现去重,保持原顺序。
// 不认识的 id 原样保留(后端 id 由用户定义),只做 trim 和去重。
std::vector<std::string> parseSpeechEngines(const std::string &text);

// 读取当前的偏好:环境变量解析出非空结果时用它;否则读配置文件;都没有或读不了返回空表。
std::vector<std::string> readSpeechEnginePreference();

} // namespace pinshuo
