#include "candidate-ui.h"

#include "config-files.h"

#include <cstdlib>
#include <fstream>
#include <sstream>

namespace pinshuo {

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
