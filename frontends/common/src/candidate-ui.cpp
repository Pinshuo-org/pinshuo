#include "candidate-ui.h"

#include <cstdlib>
#include <fstream>
#include <sstream>

namespace pinshuo {
namespace {

// 配置目录:$XDG_CONFIG_HOME/pinshuo,没有就 $HOME/.config/pinshuo。两者都没有返回空串。
std::string configDirectory() {
    const char *xdg = std::getenv("XDG_CONFIG_HOME");
    if (xdg != nullptr && *xdg != '\0') return std::string(xdg) + "/pinshuo";
    const char *home = std::getenv("HOME");
    if (home == nullptr || *home == '\0') return std::string();
    return std::string(home) + "/.config/pinshuo";
}

} // namespace

bool candidateUiIsSystem(const std::string &fileText) {
    std::istringstream words(fileText);
    std::string word;
    if (!(words >> word)) return false;
    return word == "system";
}

bool customCandidatesEnabled() {
    const std::string dir = configDirectory();
    if (dir.empty()) return true;
    std::ifstream in(dir + "/" + kCandidateUiFile, std::ios::binary);
    if (!in) return true;
    std::string text;
    std::getline(in, text); // 只看第一行:第一个词在里面
    return !candidateUiIsSystem(text);
}

} // namespace pinshuo
