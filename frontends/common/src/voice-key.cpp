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

bool VoiceKeyWatcher::changed(std::string *name, Clock::time_point now) {
    if (!first_ && now - checked_ < kInterval) return false;
    const std::string current = readVoiceKeyName();
    checked_ = now;
    if (!first_ && current == last_) return false;
    first_ = false;
    last_ = current;
    if (name != nullptr) *name = current;
    return true;
}

} // namespace pinshuo
