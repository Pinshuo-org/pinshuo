# 0012 搜狗拼音后端:旧镜像里的 fcitx4 加搜狗 Linux 版,容器运行

状态:已接受(2026-12-07)。不推翻前面的决定;按 0001 和 0003 新增一个拼音后端容器,按 0009 通过 `pinyin_engines` 接入 Gateway。

## 背景

用户希望引入搜狗拼音 Linux 版(<https://shurufa.sogou.com/linux/guide>)作为一个拼音提供者,并要求用旧镜像构建。现有的拼音后端是 `backends/doubao`(Wine 豆包)和 `backends/wanxiang`(librime,决策 0010)。

搜狗 Linux 版有三个限制:

1. 它是 fcitx4 的输入法插件,依赖 2018 年前后的 Qt5 和 fcitx4。当前 Fedora 和 Debian 已经没有 fcitx4,所以只能放进旧发行版的镜像。
2. 它没有可调用的库接口。候选不经过 fcitx 的候选表、kimpanel、DBus 或无障碍接口,只画在它自己的 Qt 窗口里。
3. 它是专有软件,安装包不能进入本仓库,也不能随镜像分发。

## 决定

1. **运行时镜像用 Ubuntu 20.04,由用户用自己的安装包构建。**
   - `backends/sogou/runtime/Containerfile` 基于 `ubuntu:20.04`,装 fcitx4、PyQt5、xdotool、Xvfb、dbus,再装搜狗 `.deb`。`build-runtime.sh` 把安装包只读挂进构建容器,产出 `localhost/pinshuo-sogou-runtime:4.2.1.145`。
   - 后端镜像 `backends/sogou/Containerfile` 以它为基础(`--build-arg SOGOU_RUNTIME_IMAGE`)。Rust 二进制在 `rust:1-bullseye` 里编译,保证 glibc 不高于 20.04;绘制垫片(现为 Rust 的 cdylib,见决策 0019)原先在运行时镜像里编译,用和搜狗相同的 Qt5 头文件。

2. **从绘制调用里读候选。**
   - `shim/src/lib.rs`(原为 C++ 的 `qtext.cpp`,决策 0019 改成 Rust)以 LD_PRELOAD 钩住 `QPainter::drawText(QRect,int,QString,QRect*)`,把每帧绘制的文字追加进容器内的日志。一帧里第一项是预编辑,带 `N.` 前缀的是候选。
   - `bridge/container_bridge.py` 在容器里带起 Xvfb、dbus、fcitx4、搜狗服务和一个 PyQt5 输入框,用 `xdotool` 发键,按窗口名 `SogouKeyboardUIWnd` 加高度(不低于 45 像素)认出候选窗。每次按键读前 N 页候选(默认 2 页、10 个),再翻回第一页。就绪前先打一个字母、按 Esc 预热。
   - Rust 进程和桥接之间用标准输入输出的行协议(`KEYS`、`RESET`、`STATE`、`QUIT`),协议层与 `backends/wanxiang` 相同结构,`Channel` trait 让契约测试可以换成脚本化的假桥接。

3. **能力与会话。**
   - 只声明 `CAPABILITY_PINYIN`,`engine_exclusive = false`,引擎名 `sogou`;语音和 `SetVocabulary` 返回 `UNIMPLEMENTED`。
   - 容器里只有一个输入上下文。后端记住当前会话,另一个会话按键时先 `RESET`,原会话的组合丢失。
   - 部分选词照 0010 的做法:拆出已选文字作为上屏,`RESET` 后用一次 `KEYS` 请求重放剩余字母。`consumed_lens` 留空。
   - 桥接退出时健康状态变成 `Failed`,不自动重启。

4. **编排与隐私。**
   - `deploy/compose.yaml` 新增 `sogou` 服务,放在 `profiles: [sogou]` 下,默认不启动;`network_mode: none`;容器内以 root 运行(rootless podman 下映射为当前用户)。`deploy/gateway.example.toml` 给出被注释的登记示例,启用时要同时写 `pinyin_engines`。
   - 拼音、预编辑、候选和上屏文字不写进后端日志;垫片的绘制日志只留在容器内。

## 后果

- **放弃了:**
  - 全表候选。每次按键只读前 N 页,读得越多越慢(1 页约 50 ms,2 页约 135 ms,3 页约 180 ms)。
  - 多会话同时组合。切换会话会丢掉原来的组合。
  - 部分选词后的上下文联想和退格撤销选词(和 0010 相同)。
  - 学习结果的持久化。搜狗在容器里学到的选词随容器删除而丢失。
  - 让 `deploy/pinshuo.sh` 管理搜狗容器。这一步没有做,目前用 `podman compose --profile sogou` 启动。
- **要付出:**
  - 一个新的 Workspace crate(`backends/sogou`)和两个镜像(运行时镜像、后端镜像),运行时镜像要用户自己构建。
  - 依赖搜狗窗口的绘制细节。升级搜狗版本后要重新验证垫片和候选窗识别。
  - 每键约 135 ms,接近副路等待时间 `pinyin_lane_wait_ms`(默认 150);和其他拼音后端融合时可能偶尔赶不上。
- **验证情况:**
  - `cargo test -p pinshuo-backend-sogou --locked`:单元测试和 gRPC 契约测试(脚本化假桥接)。
  - `bash backends/sogou/tests/smoke-real-sogou.sh`:在真实搜狗容器里打字、选词、部分选词、Esc、延迟上限,最慢一次 345 ms。
  - 用 `pinshuo-gateway:local` 和 `pinyin_engines = ["sogou"]` 手工端到端:Gateway 报告拼音可用、路由到 `sogou`,打 `nihao` 每键约 137 ms,选第一个候选上屏"你好"。
  - **未验证:** 与 `backends/doubao`、`backends/wanxiang` 组成多拼音融合的端到端输入;fcitx5 或 IBus 前端里的实际打字。
