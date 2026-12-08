#include "speech-engines.h"

#include <cstdlib>
#include <fstream>
#include <sstream>

namespace pinshuo {
namespace {

bool isSeparator(char c) {
    return c == ',' || c == '+' || c == ' ' || c == '\t' || c == '\n' || c == '\r' || c == '\v' || c == '\f';
}

// 配置目录:$XDG_CONFIG_HOME/pinshuo,没有就 $HOME/.config/pinshuo。两者都没有返回空串。
std::string configDirectory() {
    const char *xdg = std::getenv("XDG_CONFIG_HOME");
    if (xdg != nullptr && *xdg != '\0') return std::string(xdg) + "/pinshuo";
    const char *home = std::getenv("HOME");
    if (home == nullptr || *home == '\0') return std::string();
    return std::string(home) + "/.config/pinshuo";
}

// 文件内容;没有或读不了返回 false。
bool readWholeFile(const std::string &path, std::string *out) {
    std::ifstream in(path, std::ios::binary);
    if (!in) return false;
    std::ostringstream buffer;
    buffer << in.rdbuf();
    if (in.bad()) return false;
    *out = buffer.str();
    return true;
}

} // namespace

std::vector<std::string> parseSpeechEngines(const std::string &text) {
    std::vector<std::string> ids;
    std::string current;
    auto flush = [&]() {
        if (current.empty()) return;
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
    const std::string dir = configDirectory();
    if (dir.empty()) return {};
    std::string text;
    if (!readWholeFile(dir + "/" + kSpeechEnginesFile, &text)) return {};
    return parseSpeechEngines(text);
}

} // namespace pinshuo
