# AGENTS.md

给在本仓库工作的代理看的说明。面向人的介绍见 `README.md`。

## 架构

原生前端 → Gateway 容器 → 多个后端容器(拼音、语音)。Gateway 负责聚合、优选、排序,把结果交回前端;同时把数据异步向外发出,给以后的 Reducer 和下游记录中心(历史消息汇总、AI 学习、数据统计)。除前端外,全部以容器部署。前端能用原生方式实现的,就用原生方式实现。

架构图、用例图和多引擎语音的时序图在 `docs/architecture/`(图改了,同步复制到 `Pinshuo.Docs` 的 `src/assets/architecture/`)。决策记录在 `docs/decisions/`。

## 布局

目录按需创建:有第一份内容时才建,不放空目录和占位文件。标"计划"的目录还不存在。

- `docs/architecture/`:架构图、用例图和多引擎语音时序图(svg 和 png)。
- `docs/decisions/`:决策记录,一个决定一个文件,文件名 `NNNN-短名.md`。
- `docs/compliance/`:第三方许可证核对和合规清单、发行包体积测量(目前是 Qt 辅助进程)。
- `docs/testing/`:测试要求。`pinyin-input-requirements.md` 把超长输入、回滚、退格回车和暂存区、预测效果的要求按编号对应到测试;改拼音相关代码前先看它,要求变了先改文档再改测试。
- `docs/commercial-backend-prompt.md`:给用户自己的 AI 助手用的中英文提示词,用来在本机把商业输入法接成后端。只写边界、要读的公开文档和交付要求,不写具体接法;不要往里加具体输入法的内部做法。各后端目录下的 `PROMPT.md` 是同一份提示词的预填版本。
- `protocol/`:四份契约,独立于任何一种语言。
  - `protocol/client/`:前端与 Gateway。
  - `protocol/engine/`:Gateway 与拼音、语音后端。这份契约决定后端能不能替换。后端的声明是版本加仿 Kubernetes 的标签和注解,能力都是注解里的特性,规范和登记表在 `protocol/engine/features.md`(决策 0023)。新增能力先登记特性,不新增 `GetCapabilitiesResponse` 字段。
  - `protocol/ui/`:输入法前端与界面辅助进程(候选卡片、语音面板)。决策 0005、0006。
  - `protocol/ingest/`:预留。Gateway 向外发数据的契约,这一期只留说明。
- `frontends/`:原生前端,`core/`(框架无关的 Rust 核心,决策 0020)、`fcitx5/`(Rust cdylib 加 C++ 薄壳,拼音和语音是两个插件)、`ibus/`(纯 Rust,一个引擎程序、两个引擎)、`tsf/`(Windows:薄 TSF DLL 加代理进程,第一版只含拼音,决策 0015;候选卡片、悬浮工具栏和托盘与 Linux 一样由界面辅助进程画,代理经命名管道连它,辅助进程不可用时回到 GDI 候选窗;Rust 实现,独立 Cargo 工作区,不属根工作区,决策 0016;发行用 NSIS 安装器 `installer/pinshuo.nsi`,不做 MSIX,决策 0024)、`macos/`(计划)。不容器化,各平台用自己的原生工具链打包。语音与拼音按能力分开打包(决策 0004,已接受)。语音面板和拼音候选卡片优先画在界面辅助进程里(`core/src/ui_client.rs`、`voice_view.rs`、`card_view.rs`),辅助进程不可用或不能覆盖时画在预编辑和系统候选窗里;候选卡片还要求能定位:X11 上前端有全局光标坐标;KDE Wayland 上由辅助进程装的 KWin 脚本报告系统候选窗的位置(Hello 的 `locates_system_popup`),卡片摆在它那里,系统候选窗保持绘制但被脚本设为透明;其他 Wayland 合成器仍然不画卡片。发行包是按组件拆的 RPM 和 DEB(`common`、`pinyin`、`voice`)。
- `frontends/ui/`:界面辅助进程(候选卡片、语音面板、悬浮工具栏、设置面板),Rust + cxx-qt + Qt Quick,不属根 Cargo 工作区(决策 0005、0006)。工具栏和设置面板移植自台阶输入法的 `taijie-toolbar`、`taijie-settings`,协议里是 `Toolbar`、`OpenSettings`(`protocol/ui/README.md`),对照见 `docs/ui-parity-taijie.md`。在容器里构建和测试,宿主只要 podman。
- `gateway/`:Gateway 容器(Rust、tonic):后端登记、能力发现、健康检查、路由,前端 gRPC 服务,拼音与语音合并上屏,多引擎语音(`src/frontend/speech_multi.rs`、`speech_merge.rs`,决策 0007),多拼音后端的候选聚合(`src/frontend/pinyin_multi.rs`、`pinyin_merge.rs`,决策 0009;每页候选带来源、各路状态和优选缘由给前端画出来,决策 0014),词表与语音修正(`src/vocabulary.rs`,最终文字本地替换并向声明了特性 `vocabulary` 的后端下发,决策 0008;日志不得出现词表和识别文字)。外发出口还没实现。
- `backends/`:后端容器,每个引擎一个目录,各带自己的 `Containerfile`:`doubao/`(拼音加语音,本机专用)、`wanxiang/`(拼音,librime 加万象方案,不互斥,数据运行时挂载,决策 0010)、`sogou/`(拼音,本机专用,运行时镜像由用户用自己的安装包构建,决策 0012)、`xunfei/`(拼音加语音,同一个后端、同一个容器,声明 `exclusive` 特性,本机专用;容器要联网;后端 id 就是语音原来的 `xunfei`,容器和 Containerfile 在 `asr/services/xunfei/`,决策 0013)、`asr/`(语音适配后端,一个进程接一个识别服务;`asr/services/<引擎>/` 是已容器化引擎的识别服务脚本和 `Containerfile`,五个引擎 `sensevoice`、`funasr`、`qwen`、`azure`、`xunfei` 都已容器化;`xunfei` 的基础镜像是用户自己用讯飞安装包构建的运行时镜像)、`fake/`(测试用)、`wine-base/`(Wine 精简基底镜像 `localhost/pinshuo-wine-slim:1`,要在容器里跑 Windows 程序的本机后端共用,已去掉 Wine 的调试符号,约 1.7 GB;本机构建,不进 CI,构建命令在它的 `Containerfile` 开头)。
- `crates/pinshuo-proto/`:由 `protocol/` 生成的 Rust 代码;`src/declaration.rs` 手写,是引擎声明的构造、读取和检查(特性键常量、`GetCapabilitiesResponse::new/with_*/feature_enabled/validate`),后端、Gateway、校验程序共用,不要手拼键。
- `tools/`:开发工具。`tools/pinshuo-probe/` 是后端校验程序(决策 0023)。`tools/pinshuo-latency/` 是延迟测量程序:经客户端协议连上 Gateway,量传输往返、逐键拼音和分段解析的耗时,输出分位数。
- `crates/pinshuo-symbols/`:符号转换(全角/半角、中英文标点)和设置文件 `symbol-width`、`punctuation` 的解析;纯逻辑,前端核心(fcitx5、IBus)、TSF 代理共用。悬浮工具栏写文件,前端每次按符号键读,没有协议消息。
- `.github/`:GitHub Actions。`workflows/rust.yml` 跑 Rust 测试(协议契约、Gateway、校验程序、fake、asr、wanxiang 模拟输入法、前端核心、符号转换)和 `deploy/tests/probe-smoke.sh`,每次推送和拉取请求都跑,不含商业后端、IBus、fcitx5 壳、界面辅助进程和 Windows 前端;`workflows/containers.yml` 构建服务镜像(Gateway、wanxiang、四个 asr 引擎)并在主分支推到 GHCR;`workflows/frontends.yml` 构建 Linux(fcitx5、IBus、ui 的 RPM 和 DEB)和 Windows(只发布 x86_64,zip 加 NSIS 安装器)前端包,推 `v*` 标签时把包挂到同名 GitHub Release(已存在就上传,没有就新建);`workflows/release-draft.yml` 在主分支推送时用 `HagiCode-org/hagi-release-drafter`(固定 `v0.6.1`)按 Conventional Commits 起草下一个 `vX.Y.Z` 的 Release 草稿,只起草不发布,发布草稿可以在 GitHub 页面上手动发布,发布时创建标签并触发上面两个工作流;`workflows/prompts.yml` 检查商业后端提示词并扫描已提交文件里有没有商业输入法的具体接法(只读文本,不构建);`workflows/release-publish-scheduled.yml` 每天太平洋时间 00:00 自动发布最新草稿,因为 `GITHUB_TOKEN` 创建的标签不触发 `v*` 推送,它会以新标签为 ref 显式派发 `frontends.yml` 和 `containers.yml`;`.github/scripts/package-linux.sh` 是 Linux 打包的入口,本机也能跑。商业授权的输入法后端(sogou、xunfei、doubao)的镜像不能由我们构建和发布,不进 CI,也不要加进 `containers.yml` 的矩阵,只在用户本机构建;macOS 前端还没有。工作流只在 GitHub 上跑(`github.server_url` 判断),中转库不跑。
- `deploy/`:编排脚本 `pinshuo.sh`、`compose.yaml` 和 Gateway 配置(`gateway.toml`、`gateway.example.toml`)。
- `tests/`(计划):跨组件的端到端测试。各组件自己的测试放在组件目录里。

`reducer/` 这一期不建。Reducer 和下游记录中心不在本期范围,也不放进本仓库。

## 约定

- 商业授权的输入法(搜狗 sogou、讯飞 xunfei、豆包 doubao)的后端不在版本库里,也不发布:`backends/sogou/`、`backends/xunfei/`、`backends/doubao/`、`backends/asr/services/xunfei/` 只在本机,已被 `.gitignore` 忽略,历史里也已清除;例外是 `backends/sogou/`、`backends/xunfei/`、`backends/doubao/` 下的 `PROMPT.md`,它是给用户自己的 AI 用的提示词,不含接法,随仓库提交(通用说明见 `docs/commercial-backend-prompt.md`)。不要提交它们、它们的安装包、运行时前缀或镜像,也不要把它们的接法写进会提交的文件(要写就写在被忽略的本机文件里)。它们在本机挂在被忽略的 `backends/Cargo.toml` 工作区下,不属根工作区。下面布局和命令里提到这几个后端的地方,指的是本机上的那份。`deploy/pinshuo.sh` 在没有它们的源码时会跳过构建和启动;`deploy/compose.yaml` 里没有它们,它们的服务写在被忽略的 `deploy/compose.override.yaml`(本机专用,compose 自动合并),所以克隆下来的仓库直接 `up` 就行,本机照常 `up`;`gateway/` 和 `deploy/*.toml` 对它们的引用只是后端 id,Gateway 连不上时那一路显示失败,其余照常。
- Gateway 的外发出口与主流程分开:异步、单向、不等回复。下游慢或不在线,不能拖慢候选返回,也不能影响输入。
- 后端只通过 `protocol/engine/` 与 Gateway 交互。新增后端 = 一个新容器 + 在 Gateway 配置里登记。
- 契约先于实现。改动 `protocol/` 下的契约时,同一个提交里同步更新用到它的组件和说明。
- `protocol/client/`、`protocol/engine/`、`protocol/ui/` 用 gRPC,契约是 `.proto`(决策 0003 已按它实现;决策 0002 的状态仍是"提议",等延迟和 Windows 集成方式验证后再改)。写 `.proto` 时遵守 protobuf 的演进规则:不复用字段号,新增字段保持可选。
- 目录名和代码标识符用英文;说明文档以中文为主。
- 实现语言:Gateway 和后端用 Rust(根 Cargo 工作区),Linux 前端核心和 IBus 用 Rust,fcitx5 只剩一层 C++ 薄壳(fcitx5 的插件接口是 C++ 虚函数表,没有 C API,决策 0020),Windows 前端用 Rust(独立工作区,决策 0016),界面辅助进程用 Rust(独立工作区),决策 0003、0006。
- 音频不经过前端和 Gateway:豆包引擎和各识别服务自己读麦克风。

## 命令

- 前端核心:`cargo test -p pinshuo-frontend-core`(框架无关,自带假 Gateway 和假界面辅助进程)。
- fcitx5 前端:`frontends/fcitx5/tests/run-in-container.sh load|pinyin|voice|shell|rust|package|all`。`rust` 跑 cdylib 的单元测试,`load`、`pinyin`、`voice`、`shell` 是 C++ 壳加载真 fcitx5 的集成场景,`package` 构建 RPM 并按组件安装检查。
- 本机安装和重启 fcitx5 插件(KDE Wayland):`frontends/fcitx5/scripts/pinshuo-fcitx5.sh install|restart|status|rollback`;界面辅助进程用 `install-ui|restart-ui|rollback-ui`。不要手动 `fcitx5 -d`、`fcitx5 -r`,也不要只装 RPM:本机生效的是 `~/.local/share/pinshuo/fcitx5/` 里的库和 `~/.local/share/pinshuo/ui/pinshuo-ui`;杀掉 fcitx5 还会让 KWin 丢掉 `fcitx5-wayland-launcher`,Wayland 应用里就打不出字。脚本把这些都处理了。
- IBus 前端:`frontends/ibus/tests/run-in-container.sh [engine|package|package-deb]`(引擎需要 glib/libibus 开发库,所以不在根工作区的默认成员里,用 `-p pinshuo-ibus` 或容器构建)。
- Windows 前端(Rust,在 Linux 上交叉编译,不需要 Windows 和 Visual Studio):`frontends/tsf/scripts/build.sh [x86_64|i686|aarch64]` 构建到 `dist/<架构>/`;`cargo test --workspace`(在 `frontends/tsf/` 里)在 Linux 上跑逻辑和管道级测试;`scripts/register.ps1` 注册 DLL(管理员),`scripts/desktop-test.ps1` 在交互式桌面会话里端到端测试(加 `-Ui` 带上辅助进程,测卡片和工具栏)。`frontends/tsf/scripts/build-installer.sh [架构] [--ui <目录>]` 在 Linux 上构建 NSIS 安装器(要 `makensis`,签名钩子 `scripts/sign.sh`,用法见 `frontends/tsf/README.md`)。界面辅助进程的 Windows 版只能在 Windows 上建(Qt、MSVC):`frontends/ui/scripts/package-windows.ps1 -Qt <Qt 目录> -Out <目录>` 构建并用 `windeployqt` 收好 Qt 库,CI 的 `windows-ui` 一步做同样的事,产物并进发行 zip。细节见 `frontends/tsf/README.md`。
- DEB 打包检查(Debian 13 容器):`frontends/fcitx5/tests/package-deb.sh`、`frontends/ibus/tests/package-deb.sh`。
- 界面辅助进程:`frontends/ui/tests/run-in-container.sh build|test|shots|overlay|package|package-deb`。`overlay` 在无头 sway、Xvfb、weston 里测覆盖层和光标跟随;`package`、`package-deb` 构建 RPM、DEB,并在干净容器里装上、启动。`frontends/ui/tests/real-desktop.sh` 在真实的 KDE Wayland 会话里验证(会在屏幕上弹出卡片,只在用户同意时跑)。`shots` 把渲染出的 PNG 留在 `frontends/ui/target-shots/`(已忽略)供肉眼检查。
- Gateway:`cargo test -p pinshuo-gateway --test backends|client_pinyin|client_voice|client_multi_speech`。
- 后端校验程序:`cargo test -p pinshuo-probe`;校验一个运行中的后端用 `cargo run -p pinshuo-probe -- unix:/路径|tcp:主机:端口 [--profile pinyin|speech|full] [--require 特性键=修订号] [--strict]`,新写或改动后端后先跑它;商业后端在本机跑,不进 CI。
- 语音适配后端:`cargo test -p pinshuo-backend-asr`。
- 万象拼音后端:宿主机跑 `cargo test -p pinshuo-backend-wanxiang --locked`(模拟输入法);容器内跑真 librime 集成测试 `backends/wanxiang/tests/run-in-container.sh test|build`;真实万象数据手工冒烟 `backends/wanxiang/tests/smoke-real-wanxiang.sh <万象数据目录>`。
- 搜狗拼音后端:宿主机跑 `cargo test -p pinshuo-backend-sogou --locked`(假桥接);真实搜狗冒烟 `bash backends/sogou/tests/smoke-real-sogou.sh`(先按 `backends/sogou/README.md` 构建两个镜像)。
- 讯飞后端(拼音加语音):宿主机跑 `cargo test -p pinshuo-backend-xunfei --locked`(假桥接和假服务 socket);真实讯飞冒烟 `bash backends/xunfei/tests/smoke-real-xunfei.sh`(先 `deploy/pinshuo.sh build asr-xunfei`,基础镜像是用户自己构建的讯飞运行时镜像,见 `backends/xunfei/README.md`)。
- 商业后端提示词检查:`python3 .github/scripts/check-commercial-prompts.py`(需要 Python 3.11+,只读文本)。检查 `docs/commercial-backend-prompt.md` 和三个 `backends/*/PROMPT.md` 是否同步、是否与 `gateway/src/config.rs` 的默认值和 `deploy/gateway.toml` 的登记一致、是否混进具体接法,并扫描整个版本库已提交的文件(`frontends/` 除外),商业输入法的具体接法特征词不得出现;改了文档、部署文件或提示词后都要跑,CI 的 `workflows/prompts.yml` 每次推送和拉取请求也会跑。
- Linux 前端打包(RPM/DEB,只构建不做装包检查):`.github/scripts/package-linux.sh <fcitx5|ibus|ui> <rpm|deb> <输出目录>`;deb 需要 `PINSHUO_PACKAGE_MAINTAINER="名字 <邮箱>"`。
- 容器编排:`bash deploy/pinshuo.sh build|up|down|status|logs`。`bash deploy/pinshuo.sh probe [后端 id ...] [-- 校验程序选项]` 用 `pinshuo-probe` 校验 Gateway 配置里登记的后端(按后端类型带期望的特性,socket 不存在的跳过);语音检查会按下并松开录音键,在没人使用输入法时跑。它自己的冒烟测试:`bash deploy/tests/probe-smoke.sh`(只用假后端,不需要 podman)。
- 其余组件目前没有统一的构建和测试命令。
