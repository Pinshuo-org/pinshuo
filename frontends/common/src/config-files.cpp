#include "config-files.h"

#include <cstdlib>
#include <fstream>
#include <sstream>

namespace pinshuo {

std::string configDirectory() {
#ifdef _WIN32
    // Windows:%APPDATA%\pinshuo(漫游目录,与其他输入法的用户设置同处)。没有 APPDATA 时返回空串。
    const char *appData = std::getenv("APPDATA");
    if (appData == nullptr || *appData == '\0') return std::string();
    return std::string(appData) + "\\pinshuo";
#else
    const char *xdg = std::getenv("XDG_CONFIG_HOME");
    if (xdg != nullptr && *xdg != '\0') return std::string(xdg) + "/pinshuo";
    const char *home = std::getenv("HOME");
    if (home == nullptr || *home == '\0') return std::string();
    return std::string(home) + "/.config/pinshuo";
#endif
}

bool readConfigFile(const char *name, std::string *out) {
    const std::string dir = configDirectory();
    if (dir.empty()) return false;
    std::ifstream in(dir + "/" + name, std::ios::binary);
    if (!in) return false;
    std::ostringstream buffer;
    buffer << in.rdbuf();
    if (in.bad()) return false;
    *out = buffer.str();
    return true;
}

} // namespace pinshuo
