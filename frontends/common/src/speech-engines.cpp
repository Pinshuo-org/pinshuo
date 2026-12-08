#include "speech-engines.h"

#include <cstdlib>

#include "config-files.h"

namespace pinshuo {
namespace {

bool isSeparator(char c) {
    return c == ',' || c == '+' || c == ' ' || c == '\t' || c == '\n' || c == '\r' || c == '\v' || c == '\f';
}

} // namespace

std::vector<std::string> parseSpeechEngines(const std::string &text) {
    std::vector<std::string> ids;
    std::string current;
    auto flush = [&]() {
        if (current.empty()) return;
        // 旧名字 "local" 是现在的 "sensevoice":已经写在用户文件或环境变量里的偏好照样认。
        if (current == "local") current = "sensevoice";
        bool seen = false;
        for (const auto &id : ids) {
            if (id == current) {
                seen = true;
                break;
            }
        }
        if (!seen) ids.push_back(current);
        current.clear();
    };
    for (char c : text) {
        if (isSeparator(c)) {
            flush();
        } else {
            current.push_back(c);
        }
    }
    flush();
    return ids;
}

std::vector<std::string> readSpeechEnginePreference() {
    const char *env = std::getenv(kSpeechEnginesEnv);
    if (env != nullptr) {
        std::vector<std::string> fromEnv = parseSpeechEngines(env);
        if (!fromEnv.empty()) return fromEnv;
    }
    std::string text;
    if (!readConfigFile(kSpeechEnginesFile, &text)) return {};
    return parseSpeechEngines(text);
}

} // namespace pinshuo
