// 配置目录和里面的单个设置文件(`$XDG_CONFIG_HOME/pinshuo/`,没有 XDG_CONFIG_HOME 时用 `~/.config/pinshuo/`)。
// 与界面辅助进程的 `frontends/ui/src/settings.rs` 读写同一个目录。
#pragma once

#include <string>

namespace pinshuo {

// 配置目录;XDG_CONFIG_HOME 和 HOME 都没有时返回空串。
std::string configDirectory();

// 读配置目录里的一个文件的全部内容;没有配置目录、没有文件或读不了返回 false。
bool readConfigFile(const char *name, std::string *out);

} // namespace pinshuo
