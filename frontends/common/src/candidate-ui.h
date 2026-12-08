// 拼音候选窗用谁画:设置项"候选窗样式"(设置面板的"拼音输入"页)。
// 来源:配置目录里的 candidate-ui 文件(`$XDG_CONFIG_HOME/pinshuo/candidate-ui`,没有 XDG_CONFIG_HOME 时用
// `~/.config/pinshuo/candidate-ui`),第一个词是:
//   custom(默认):拼说自己的候选卡片(界面辅助进程),卡片显示时系统自带的候选窗不再显示;
//   system:不用候选卡片,只用输入法框架自带的预编辑和候选窗。
// 没有文件、读不了、认不出的内容都是 custom。每次发卡片前重新读取,改了下一次按键就生效。
#pragma once

#include <string>

namespace pinshuo {

inline constexpr char kCandidateUiFile[] = "candidate-ui";

// 文件内容(第一个词)是不是 "system"(区分大小写,与设置面板一致)。其余一律当作自定义。纯函数,测试用。
bool candidateUiIsSystem(const std::string &fileText);

// 此刻是否用拼说自己的候选卡片(设置不是 system)。
bool customCandidatesEnabled();

} // namespace pinshuo
