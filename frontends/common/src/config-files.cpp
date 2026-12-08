#include "config-files.h"

#include <cstdlib>
#include <fstream>
#include <sstream>

namespace pinshuo {

std::string configDirectory() {
    const char *xdg = std::getenv("XDG_CONFIG_HOME");
    if (xdg != nullptr && *xdg != '\0') return std::string(xdg) + "/pinshuo";
    const char *home = std::getenv("HOME");
    if (home == nullptr || *home == '\0') return std::string();
    return std::string(home) + "/.config/pinshuo";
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
