#include "voice-key.h"

#include <cstdlib>

#include "config-files.h"

namespace pinshuo {

std::string parseVoiceKeyName(const std::string &text) {
    const char *spaces = " \t\r\n\v\f";
    const auto begin = text.find_first_not_of(spaces);
    if (begin == std::string::npos) return std::string();
    const auto end = text.find_first_of(spaces, begin);
    return text.substr(begin, end == std::string::npos ? std::string::npos : end - begin);
}

std::string readVoiceKeyName(bool *fromEnv) {
    if (fromEnv != nullptr) *fromEnv = false;
    const char *env = std::getenv(kVoiceKeyEnv);
    if (env != nullptr) {
        std::string name = parseVoiceKeyName(env);
        if (!name.empty()) {
            if (fromEnv != nullptr) *fromEnv = true;
            return name;
        }
    }
    std::string text;
    if (!readConfigFile(kVoiceKeyFile, &text)) return std::string();
    return parseVoiceKeyName(text);
}

} // namespace pinshuo
