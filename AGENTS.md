# AGENTS.md

给在本仓库工作的代理看的说明。面向人的介绍见 `README.md`。

## 架构

原生前端 → Gateway 容器 → 多个后端容器(拼音、语音)。Gateway 负责聚合、优选、排序,把结果交回前端;同时把"一次决策"记进内存缓冲,供另一个容器里的收集服务来拉取(决策 0049),再往下是以后的 Reducer 和记录中心(历史消息汇总、AI 学习、数据统计)。除前端外,全部以容器部署。前端能用原生方式实现的,就用原生方式实现。

架构图、用例图和多引擎语音的时序图在 `docs/architecture/`(图改了,同步复制到 `Pinshuo.Docs` 的 `src/assets/architecture/`)。决策记录在 `docs/decisions/`。

## 布局

目录按需创建:有第一份内容时才建,不放空目录和占位文件。标"计划"的目录还不存在。

- `PRODUCT.md`:产品背景、用户和使用场景,格式为 impeccable 的 product-schema。目前描述的是记录中心的统计页面。
- `docs/architecture/`:架构图、用例图和多引擎语音时序图(svg 和 png)。
- `docs/decisions/`:决策记录,一个决定一个文件,文件名 `NNNN-短名.md`。
- `docs/compliance/`:第三方许可证核对和合规清单、发行包体积测量(目前是 Qt 辅助进程)。
- `docs/research/`:对外部项目的调研记录(来源、许可证结论、可借鉴点)。它不是决策;要做时另写 `docs/decisions/` 的决策记录。目前有 `bambooime.md`。
- `docs/testing/`:测试要求。`pinyin-input-requirements.md` 把超长输入、回滚、退格回车和暂存区、预测效果的要求按编号对应到测试;改拼音相关代码前先看它,要求变了先改文档再改测试。
- `protocol/`:五份契约,独立于任何一种语言。
  - `protocol/client/`:前端与 Gateway。
  - `protocol/engine/`:Gateway 与拼音、语音后端。这份契约决定后端能不能替换。后端的声明是版本加仿 Kubernetes 的标签和注解,能力都是注解里的特性,规范和登记表在 `protocol/engine/features.md`(决策 0023)。新增能力先登记特性,不新增 `GetCapabilitiesResponse` 字段。
  - `protocol/ui/`:输入法前端与界面辅助进程(候选卡片、语音面板)。决策 0005、0006。
  - `protocol/admin/`:命令行等管理工具与 Gateway(决策 0041)。`AdminService` 挂在 Gateway 前端的同一个监听上;个人拼音词库的 4 个 RPC,加上决策 0051 的 `EngineList`、`EngineRestart`(引擎容器的启停仍不在这里)。冻结清单测试 `crates/pinshuo-proto/tests/admin_contract.rs`。
  - `protocol/ingest/`:收集服务从 Gateway 拉取决策事件的契约(决策 0049)。`ExportService.Pull`,单独的监听(`export_listen`,缺省关闭),冻结清单测试 `crates/pinshuo-proto/tests/ingest_contract.rs`。
- `frontends/`:原生前端,`core/`(框架无关的 Rust 核心,决策 0020)、`fcitx5/`(Rust cdylib 加 C++ 薄壳,拼音和语音是两个插件)、`ibus/`(纯 Rust,一个引擎程序、两个引擎)、`tsf/`(Windows:薄 TSF DLL 加代理进程,第一版只含拼音,决策 0015;候选卡片、悬浮工具栏和托盘与 Linux 一样由界面辅助进程画,代理经命名管道连它,辅助进程不可用时回到 GDI 候选窗;Rust 实现,独立 Cargo 工作区,不属根工作区,决策 0016;发行用 NSIS 安装器 `installer/pinshuo.nsi`,不做 MSIX,决策 0024)、`macos/`(计划)。不容器化,各平台用自己的原生工具链打包。语音与拼音按能力分开打包(决策 0004,已接受)。语音面板和拼音候选卡片优先画在界面辅助进程里(`core/src/ui_client.rs`、`voice_view.rs`、`card_view.rs`),辅助进程不可用或不能覆盖时画在预编辑和系统候选窗里;候选卡片还要求能定位:X11 上前端有全局光标坐标;KDE Wayland 上由辅助进程装的 KWin 脚本报告系统候选窗的位置(Hello 的 `locates_system_popup`),卡片摆在它那里,系统候选窗保持绘制但被脚本设为透明;其他 Wayland 合成器仍然不画卡片。发行包是按组件拆的 RPM 和 DEB(`common`、`pinyin`、`voice`)。
- `frontends/ui/`:界面辅助进程(候选卡片、语音面板、悬浮工具栏、设置面板),Rust + cxx-qt + Qt Quick,不属根 Cargo 工作区(决策 0005、0006)。工具栏和设置面板移植自台阶输入法的 `taijie-toolbar`、`taijie-settings`,协议里是 `Toolbar`、`OpenSettings`(`protocol/ui/README.md`),对照见 `docs/ui-parity-taijie.md`。设置面板有"词表"页(语音热词、语音术语,直接读写词表目录里的文件,不连 Gateway,决策 0043;个人拼音词库不在面板里)。**UI 测试(会话、快照、覆盖层、托盘、打包)一律在容器里跑**(宿主只要 podman):在本机跑会拉起窗口、读开发机的配置,干扰正在使用的桌面和输入法。只有纯编译(`cargo build`)可以在本机做(Fedora 依赖见 `docs/local-build.md`);不要在本机跑 `cargo test`、`desktop_`、`real_` 这类会弹窗口的测试。脚本已经拦了:测试在容器外会直接失败(`session_tests::require_container`,除非设 `PINSHUO_UI_TEST_ALLOW_HOST=1`),`real-desktop.sh` 不设 `PINSHUO_ALLOW_REAL_DESKTOP=1` 就拒绝运行(只在用户明确同意时才设)。启动辅助进程的测试要把 `XDG_CONFIG_HOME`、`APPDATA` 指到临时目录,否则会读开发机的 `kdeglobals` 和 pinshuo 设置(`session_tests.rs` 的 `Helper` 已经这么做)。
- `gateway/`:Gateway 容器(Rust、tonic):后端登记、能力发现、健康检查、路由,语音音频的统一采集和推送(`src/audio.rs`,决策 0045,已接受:声明了 `audio-input` 的后端才用),前端 gRPC 服务,拼音与语音合并上屏,多引擎语音(`src/frontend/speech_multi.rs`、`speech_merge.rs`,决策 0007;读音归并、槽位对齐投票和评测语料在 `speech_phonetic.rs`、`speech_align.rs`、`speech_corpus.rs`,决策 0032:评测语料默认关闭,是"日志和记录里不出现识别文字"的唯一例外,只记人确认过的段、只写本机文件,重放用 `pinshuo-gateway --eval-corpus <文件>`),多拼音后端的候选聚合(`src/frontend/pinyin_multi.rs`、`pinyin_merge.rs`,决策 0009;每页候选带来源、各路状态和优选缘由给前端画出来,决策 0014),词表与语音修正(`src/vocabulary.rs`,最终文字本地替换并向声明了特性 `vocabulary` 的后端下发,决策 0008;`src/vocabulary_fuzzy.rs` 按读音把像热词的片段改回热词,默认关闭,评测集 `gateway/testdata/vocab-eval.tsv`,决策 0036;日志不得出现词表和识别文字)。个人拼音词库(`src/lexicon.rs`,决策 0037、0042,默认打开,只在两个及以上拼音后端时学、写文件;`lexicon = false` 关闭):Gateway 把用户明确选过的词按(消耗的字母,文字)记在本机文件里,给多后端融合的候选重排、补入引擎没给出的词;敏感输入框不学,上屏后紧接着的退格撤销那次计数;日志不得出现学到的文字和字母,离线删除用 `--lexicon-forget`、`--lexicon-clear`,运行时改用管理服务(`src/frontend/admin.rs`,决策 0041,命令行 `pinshuo lexicon`;决策 0051 加了 `EngineList`、`EngineRestart`);引擎定时重启在 `src/restart.rs`(决策 0051:读 `settings_dir` 里的 `engine-restart-times`、`engine-restart-engines`,本地时间固定时刻,逐个经 `<id>.ctl` 重启并等健康检查恢复;Gateway 容器要挂设置目录和本地时区);`pinyin_eval replay` 重放选词记录评测。后端调用流量统计(吞吐、延迟、失败,`src/traffic.rs`,决策 0034)显示在状态和托盘面板里。决策事件的导出缓冲在 `src/export.rs`,拉取服务在 `src/frontend/export_service.rs`,采集点在 `src/frontend/decision_log.rs`(决策 0049:拉取不推送,内存有界环形缓冲,开启即视为同意,密码框不记;缓冲占用经 `WatchStatus` 的 `StatusOverview.export` 一路传到状态面板的 Gateway 一站;面板输入的分段选词没接:分段和上屏都在前端,要记得靠前端报告,是客户端协议的改动,见 0049)。
- `backends/`:后端容器,每个引擎一个目录,大多各带自己的 `Containerfile`(asr 例外,见下):`wanxiang/`(拼音,librime 加万象方案,不互斥,数据运行时挂载,决策 0010;同一个镜像也跑雾凇、白霜两个 Rime 方案样例,换数据目录、`--schema`、`--engine-id` 和 `--pinyin-priority`,决策 0031;数据用 `backends/wanxiang/scripts/prepare-rime-data.sh` 取)、`qingjian/`(拼音,青简 `qingjian-core` 驱动的原型,独立 Cargo 工作区、独立镜像、按 GPL-3.0-or-later 分发,青简源码按 `QINGJIAN_REF` 检出到 `backends/qingjian-src`,不进仓库,决策 0031)、`libime/`(拼音,fcitx5 的 libime 经 C++ 薄壳驱动的原型,独立 Cargo 工作区、独立镜像,动态链接 LGPL 的发行版包,适配代码 Apache-2.0,决策 0031)、`asr/`(语音适配后端,一个进程接一个识别服务;`asr/services/<引擎>/` 是已容器化引擎的识别服务脚本,四个引擎 `sensevoice`、`funasr`、`qwen`、`azure` 都已容器化,镜像共用 `asr/services/Containerfile`,用 `ENGINE` 构建参数选引擎)、`fake/`(测试用)、`wine-base/`(Wine 精简基底镜像 `localhost/pinshuo-wine-slim:1`,要在容器里跑 Windows 程序的本机后端共用,已去掉 Wine 的调试符号,约 1.7 GB;本机构建,不进 CI,构建命令在它的 `Containerfile` 开头)。
- `crates/pinshuo-proto/`:由 `protocol/` 生成的 Rust 代码;`src/declaration.rs` 手写,是引擎声明的构造、读取和检查(特性键常量、`GetCapabilitiesResponse::new/with_*/feature_enabled/validate`),后端、Gateway、校验程序共用,不要手拼键。
- `tools/`:开发工具。`tools/pinshuo-probe/` 是后端校验程序(决策 0023)。`tools/pinshuo-init/` 是引擎容器里的监督程序(决策 0051):做 PID 1,看管引擎进程,经控制 socket `<id>.ctl` 响应 `restart`、`status`,让 Gateway 能只重启引擎进程;非计划退出照旧带退出码退出,由 `--restart on-failure` 处理;`--control auto` 从 `--listen unix:…/<id>.sock` 推出控制 socket 名。`wanxiang`、`qingjian`、`libime` 和识别服务镜像用它做入口(私有仓库 `pinshuo-ime-adapters` 的各适配后端也接入了),没接入的引擎不参与定时重启;测试起真二进制(`cargo test -p pinshuo-init`)。`tools/pinshuo-healthcheck/` 是容器健康检查程序:连上后端的 Unix socket 调 `GetHealth`,按状态给退出码。`tools/pinshuo-latency/` 是延迟测量程序:经客户端协议连上 Gateway,量传输往返、逐键拼音和分段解析的耗时,输出分位数。 `tools/pinshuo-cli/` 是命令行 `pinshuo`(决策 0038):管理语音热词、语音术语、设置和个人拼音词库,读写的是前端和 Gateway 读的文件,不连 Gateway(个人拼音词库先经 Gateway 的管理服务改,连不上再改文件,决策 0041);引擎只有 `engine list|restart`(决策 0051,只经 Gateway,重启引擎进程,不管容器启停);没有拼音热词(没有程序读,见决策 0038);还没有装进安装包。`tools/pinshuo-collector/` 是决策事件的参考收集服务(决策 0049):从 Gateway 的导出服务拉事件,按天写 JSON Lines,记游标,有自己的 Containerfile。`tools/vocab-corpus/` 是带热词标注的合成语料流水线(造句、合成语音、本机识别、`vocab_replay` 重放,说明见它的 README;产物写到 `~/.local/share/pinshuo/vocab-corpus/`,不进仓库)。
- `crates/pinshuo-symbols/`:符号转换(全角/半角、中英文标点)和设置文件 `symbol-width`、`punctuation` 的解析;纯逻辑,前端核心(fcitx5、IBus)、TSF 代理共用。悬浮工具栏写文件,前端每次按符号键读,没有协议消息。
- `crates/pinshuo-config/`:设置文件和词表文件的读写规则(决策 0038):配置目录、词表目录、20 个设置项的取值和校验(读宽松、写严格)、两份词表(语音热词 `hotwords/`、语音术语 `voice-terms/`)的增删、个人拼音词库 `lexicon.jsonl` 的列出、添加、调整、删除(文件的格式与锁同 `gateway/src/lexicon.rs`,Gateway 的测试 `files_and_lock_agree_with_the_cli_library` 对齐两边;Gateway 运行时命令行改词库走 `AdminService`)。纯逻辑;命令行 `pinshuo` 用它,前端核心的 `config_files.rs` 复用其中的目录规则。语音后缀的临时覆盖在 `suffix_override.rs`:工具栏的"尾"钮写运行时目录里的 `voice-suffix-override`(内容 `on` 或 `off`),不改设置里的默认值。界面辅助进程(独立工作区)也依赖它:配置目录规则直接用它的,设置面板的"词表"页读写热词和语音术语用它的 `vocabulary` 模块(决策 0043);面板里仍有自己的取值表(`frontends/ui/src/settings.rs`、`settings_panel.rs`),改设置项的合法取值要两处一起改,面板的测试 `panel_choices_and_defaults_agree_with_the_shared_settings_table` 对照两边,不一致会失败。
- `crates/pinshuo-resources/`:后端读自己的资源占用(cgroup v2 的 CPU、内存、进程数,加数据目录大小),填进健康检查的 resources(决策 0026)。
- `.github/`:GitHub Actions。`workflows/rust.yml` 跑 Rust 测试(协议契约、Gateway、校验程序、fake、asr、wanxiang 模拟输入法、前端核心、符号转换)和 `deploy/tests/probe-smoke.sh`,主分支推送和所有拉取请求都跑,不含 IBus、fcitx5 壳、界面辅助进程和 Windows 前端;`workflows/containers.yml` 构建服务镜像(Gateway、wanxiang、四个 asr 引擎)并在主分支推到 GHCR(`latest` 和提交标签;带版本号的发布镜像由 `release.yml` 推);`workflows/packaging.yml` 在 `packaging/`、`.copr/` 或 `.github/actions/podman-setup/` 改动时(或手动触发)在容器里构建并检查 RPM、DEB、PPA 源码包和 Arch 包,DEB 还检查 APT 仓库拒收未签名和被改动的包;不上传,不需要机密;`workflows/frontends.yml` 构建 Linux(fcitx5、IBus、ui 的 RPM 和 DEB)和 Windows(只发布 x86_64,zip 加 NSIS 安装器)前端包,存成工作流产物,不发布;`workflows/release-draft.yml` 在主分支推送时用 `HagiCode-org/hagi-release-drafter`(固定 `v0.6.1`)按 Conventional Commits 起草下一个 `vX.Y.Z` 的 Release 草稿,只起草不发布;`workflows/release-publish-scheduled.yml` 每天太平洋时间 00:00 自动发布最新草稿并显式派发 `release.yml`(`GITHUB_TOKEN` 创建的标签不触发别的工作流),在 GitHub 页面上手动发布草稿也会触发 `release.yml`;`workflows/release.yml` 是发布的全部:构建安装包(版本取自标签,经 `PINSHUO_VERSION` 传给 `.github/scripts/package-linux.sh` 和 Windows 安装器脚本;`Cargo.toml` 和 CMake 里的 `0.1.0` 是占位,不为发布去改)、挂到 Release、核对资产(`.release/assets.expect`)、推 GHCR 镜像(清单 `.release/images.conf`)、再推 COPR、AUR、APT 仓库(GitHub Pages)和 Launchpad PPA。与平台无关的步骤全部由 `Pinshuo-org/pinshuo-release-kit`(`bin/release`)完成,`release.yml` 里的 `RELEASE_KIT_REF` 把它固定到一个版本标签(现为 `v0.1.0`),升级就改这个标签;各渠道缺机密或变量时跳过,不让发布失败(机密和变量见 `packaging/README.md`);`.github/scripts/package-linux.sh` 是 Linux 打包的入口,本机也能跑;`.github/actions/podman-setup` 是容器类任务的公共准备。macOS 前端还没有。工作流只在 GitHub 上跑(`github.server_url` 判断),中转库不跑。
- `skills/pinshuo/`:给 AI 代理用的 skill(`SKILL.md`、`references/settings.md`、`scripts/preflight.sh`),教它用命令行 `pinshuo`。格式照 `local-cat` 的 `skills/local-cat/`;别的项目用符号链接引用,不复制;不随命令行或安装包发布。命令行的命令或设置项改了,同步改它(`references/settings.md` 由 `pinshuo config list --json` 生成)。
- `packaging/`:发行版打包,说明和一次性准备(账号、密钥、机密、变量)见 `packaging/README.md`。`make-source.sh` 出源码包和 `vendor/`(根工作区加 `frontends/ui`,打包环境没有网络);`rpm/`(`pinshuo.spec` 一个源码包出七个子包、COPR 的 `copr-srpm.sh`、`build-rpm.sh` 在 Fedora 45 容器里构建并检查装卸);`deb/`(`debian/` 源码包、`build-deb.sh` Debian 13、`build-ppa-source.sh` 和 `test-ppa.sh` 对应 Launchpad);`apt/`(APT 仓库测试);`arch/`(AUR 三个包 `pinshuo-fcitx5`、`pinshuo-ibus`、`pinshuo-ui`,各含该前端的全部组件,另有跟 main 的 `-git` 版)。包名和组件拆分以 CMake 的 CPack 为准(`pinshuo-{fcitx5,ibus}-{common,pinyin,voice}`、`pinshuo-ui`),改了要同步 spec、`debian/control`、PKGBUILD 和 `.release/assets.expect`。fcitx5 的包拥有 `pinshuo.svg`,IBus 的装成 `ibus-pinshuo.svg`,两个前端才能同时装。
- `.copr/`:COPR 的 `make srpm` 入口(`Makefile`,调 `packaging/rpm/copr-srpm.sh`)。
- `.release/`:发布清单,由 `release.yml` 交给发布工具:`assets.expect`(发布上必须有的资产)、`images.conf`(要推的镜像)。
- `.gitea/`:Gitea 工作流。`workflows/sync-main.yml` 把 `main` 快进同步到 GitHub(不强推、不镜像),需要密钥 `GH_SYNC_TOKEN` 和带 `ubuntu-latest` 标签的 runner。
- `deploy/`:编排脚本 `pinshuo.sh`(本地构建)、`compose.yaml` 和 Gateway 配置(`gateway.toml`、`gateway.example.toml`);`pinshuo-install.sh` 是发行的一键部署脚本(拉镜像、下万象数据、装前端包,随发布挂出,`DEFAULT_VERSION` 在发布时写成版本号),测试在 `deploy/tests/install-dry-run.sh`(不联网)和 `install-smoke.sh`(起真容器,发布前在 `release.yml` 的 `images` 任务里跑)。
- `records/`:记录中心(决策 0050),见下面的说明。
- `tests/`(计划):跨组件的端到端测试。各组件自己的测试放在组件目录里。

`reducer/` 不建。最小的参考收集服务在 `tools/pinshuo-collector/`(拉取、按天写 JSON Lines、记游标,compose 里 `--profile collector`,决策 0049)。记录中心在 `records/`(决策 0050):Rust(axum)只读 API 加 `records/web/` 的 React 统计页面,读收集服务的数据目录,按天统计输入输出(口径见决策 0050 和 `records/README.md`),本机由 `deploy/pinshuo.sh` 管(`build records`、`restart-records`,随 `up` 和收集服务一起起),compose 里 `--profile records`;页面是 PWA(`web/public/` 下的清单和 `sw.js`,`/api/` 不缓存),经本机 Traefik 代理成 `pinshuo.n.pro` 的路由文件在 `deploy/traefik/`;API 只给计数,不给用户输入的文字,改它不要让响应带上文字。页面用 pnpm:`cd records/web && pnpm install && pnpm test && pnpm build`。更远的 Reducer 和下游存储仍不在本仓库。

## 约定

- Gateway 的导出出口与主流程分开:拉取而不推送,事件进内存有界缓冲,写入不阻塞、不失败,Gateway 不等下游、不重试。下游慢或不在线,不能拖慢候选返回,也不能影响输入。新增采集点只调用 `frontend/decision_log.rs`,不直接拼协议消息;事件里是用户的输入记录,不得写进日志。
- 后端只通过 `protocol/engine/` 与 Gateway 交互。新增后端 = 一个新容器 + 在 Gateway 配置里登记。
- 契约先于实现。改动 `protocol/` 下的契约时,同一个提交里同步更新用到它的组件和说明。
- `protocol/client/`、`protocol/engine/`、`protocol/ui/` 用 gRPC,契约是 `.proto`(决策 0003 已按它实现;决策 0002 的状态仍是"提议",等延迟和 Windows 集成方式验证后再改)。写 `.proto` 时遵守 protobuf 的演进规则:不复用字段号,新增字段保持可选。
- 目录名和代码标识符用英文;说明文档以中文为主。
- 实现语言:Gateway 和后端用 Rust(根 Cargo 工作区),Linux 前端核心和 IBus 用 Rust,fcitx5 只剩一层 C++ 薄壳(fcitx5 的插件接口是 C++ 虚函数表,没有 C API,决策 0020),Windows 前端用 Rust(独立工作区,决策 0016),界面辅助进程用 Rust(独立工作区),决策 0003、0006。
- 音频输入(决策 0045、0048,已接受):Gateway 统一采集麦克风(`[gateway] speech_audio_command`,缺省 `parec`),经引擎协议的 `SpeechAudio` 推给声明了特性 `audio-input` 的后端;没开 `--audio-input` 的后端仍然自己读麦克风,该开关缺省关闭。共用代码在 `crates/pinshuo-audio-input`(搜狗、豆包、讯飞、asr 共用)。
- Gateway、万象、libime、qingjian 四个镜像的运行阶段从 `scratch` 起,用 `dnf --installroot` 装最小根文件系统,二进制用 `[profile.container]` 构建(根 `Cargo.toml` 有一份;libime、qingjian 是独立工作区,各自的 `Cargo.toml` 里也有一份,不继承根的;`cargo build --release` 不变,RPM、DEB 和 Windows 安装器不受影响)。Gateway 镜像只有 `glibc`、`libgcc`,并删掉了 bash、`ldconfig`、iconv 数据和 rpmdb(所以镜像扫描工具认不出里面的包版本);万象后端镜像只有 `librime` 及两个插件;libime 镜像是 `libime`、`libime-data`;qingjian 镜像和 Gateway 一样只有 `glibc`、`libgcc`。入口都是二进制本身,**镜像里没有 shell,`podman exec <容器> sh` 用不了**。要在镜像里多一个命令或库,加到 `rootfs` 阶段;要在 Gateway 镜像上叠加脚本或工具(如 `deploy/windows`、`deploy/latency-test` 加 socat),用多阶段构建把需要的文件复制进去,不要在里面跑 `dnf`。asr 和前端镜像没有按这个方式精简(asr 是 Python 镜像,收益有限;前端是打包和测试用的工具链容器)。

## 命令

- 本机构建:Fedora 上的依赖包、Rust 目标和各组件的本机命令见 `docs/local-build.md`。下面写"在容器里"的组件,多数也能直接在本机构建;容器路径是 CI 和打包检查用的。
- 前端核心:`cargo test -p pinshuo-frontend-core`(框架无关,自带假 Gateway 和假界面辅助进程)。
- fcitx5 前端:`frontends/fcitx5/tests/run-in-container.sh load|pinyin|voice|shell|rust|package|all`。`rust` 跑 cdylib 的单元测试,`load`、`pinyin`、`voice`、`shell` 是 C++ 壳加载真 fcitx5 的集成场景,`package` 构建 RPM 并按组件安装检查。
- 本机安装和重启 fcitx5 插件(KDE Wayland):`frontends/fcitx5/scripts/pinshuo-fcitx5.sh install|restart|status|rollback`;界面辅助进程用 `install-ui|restart-ui|rollback-ui`。不要手动 `fcitx5 -d`、`fcitx5 -r`,也不要只装 RPM:本机生效的是 `~/.local/share/pinshuo/fcitx5/` 里的库和 `~/.local/share/pinshuo/ui/pinshuo-ui`;杀掉 fcitx5 还会让 KWin 丢掉 `fcitx5-wayland-launcher`,Wayland 应用里就打不出字。脚本把这些都处理了。
- IBus 前端:`frontends/ibus/tests/run-in-container.sh [engine|unit|scenarios|package|package-deb]`(引擎需要 glib/libibus 开发库,所以不在根工作区的默认成员里,用 `-p pinshuo-ibus` 或容器构建)。
- Windows 前端(Rust,在 Linux 上交叉编译,不需要 Windows 和 Visual Studio):`frontends/tsf/scripts/build.sh [x86_64|i686|aarch64]` 构建到 `dist/<架构>/`;`cargo test --workspace`(在 `frontends/tsf/` 里)在 Linux 上跑逻辑和管道级测试;`scripts/register.ps1` 注册 DLL(管理员),`scripts/desktop-test.ps1` 在交互式桌面会话里端到端测试(加 `-Ui` 带上辅助进程,测卡片和工具栏)。`frontends/tsf/scripts/build-installer.sh [架构] [--ui <目录>]` 在 Linux 上构建 NSIS 安装器(要 `makensis`,签名钩子 `scripts/sign.sh`,用法见 `frontends/tsf/README.md`)。界面辅助进程的 Windows 版只能在 Windows 上建(Qt、MSVC):`frontends/ui/scripts/package-windows.ps1 -Qt <Qt 目录> -Out <目录>` 构建并用 `windeployqt` 收好 Qt 库,CI 的 `windows-ui` 一步做同样的事,产物并进发行 zip。细节见 `frontends/tsf/README.md`。
- DEB 打包检查(Debian 13 容器):`frontends/fcitx5/tests/package-deb.sh`、`frontends/ibus/tests/package-deb.sh`。
- 界面辅助进程:`frontends/ui/tests/run-in-container.sh build|test|shots|overlay|package|package-deb`。`overlay` 在无头 sway、Xvfb、weston 里测覆盖层和光标跟随;`package`、`package-deb` 构建 RPM、DEB,并在干净容器里装上、启动。`frontends/ui/tests/real-desktop.sh` 在真实的 KDE Wayland 会话里验证(会在屏幕上弹出卡片,会干扰正在用的界面,只在用户明确同意时跑,默认不跑)。`shots` 把渲染出的 PNG 留在 `frontends/ui/target-shots/`(已忽略)供肉眼检查。
- 设置与词表的读写规则、命令行:`cargo test -p pinshuo-config -p pinshuo-cli`(命令行的测试真的跑二进制,目录都在临时目录里)。本机用:`cargo build --release -p pinshuo-cli`,产物 `target/release/pinshuo`;不要在测试或试验里用真实的配置目录和词表目录,用 `--config-dir`、`--vocabulary-dir`。
- Gateway:`cargo test -p pinshuo-gateway --test backends|client_pinyin|client_voice|client_multi_speech`。
- 后端校验程序:`cargo test -p pinshuo-probe`;校验一个运行中的后端用 `cargo run -p pinshuo-probe -- unix:/路径|tcp:主机:端口 [--profile pinyin|speech|full] [--require 特性键=修订号] [--strict]`,新写或改动后端后先跑它;需要真实引擎的后端在本机跑,不进 CI。
- 语音适配后端:`cargo test -p pinshuo-backend-asr`。
- 青简后端(原型):`backends/qingjian/README.md`;先 `backends/qingjian/scripts/fetch-qingjian.sh` 取源码,再在 Fedora 45 容器里 `cargo test`(命令见它的 README)。它不属根工作区,根的 `cargo test` 不含它。
- libime 后端(原型):`backends/libime/README.md`;在 Fedora 45 容器里(要 `libime-devel`、`fcitx5-devel`)`cargo test`,命令见它的 README。它也不属根工作区。
- 万象拼音后端:宿主机跑 `cargo test -p pinshuo-backend-wanxiang --locked`(模拟输入法);容器内跑真 librime 集成测试 `backends/wanxiang/tests/run-in-container.sh test|build`;真实万象数据手工冒烟 `backends/wanxiang/tests/smoke-real-wanxiang.sh <万象数据目录>`。
- Linux 前端打包(RPM/DEB,只构建不做装包检查):`.github/scripts/package-linux.sh <fcitx5|ibus|ui> <rpm|deb> <输出目录>`;deb 需要 `PINSHUO_PACKAGE_MAINTAINER="名字 <邮箱>"`。
- 容器编排:`bash deploy/pinshuo.sh build|up|down|status|logs`。`bash deploy/pinshuo.sh probe [后端 id ...] [-- 校验程序选项]` 用 `pinshuo-probe` 校验 Gateway 配置里登记的后端(按后端类型带期望的特性,socket 不存在的跳过);语音检查会按下并松开录音键,在没人使用输入法时跑。它自己的冒烟测试:`bash deploy/tests/probe-smoke.sh`(只用假后端,不需要 podman)。`PINSHUO_AUDIO_INPUT=1` 让识别容器改用 `--audio-input` 并要求 Gateway 挂上音频 socket;不设时 Gateway 有 `PINSHUO_PULSE_SOCKET`(默认 `$XDG_RUNTIME_DIR/pulse/native`)就挂,`=0` 明确不挂。识别容器已是 `--audio-input` 而 Gateway 没挂时,`up` 和 `restart-asr` 会警告(决策 0048)。环境变量 `PINSHUO_WANXIANG_AUTO_PHRASE`(默认 `false`,改后重建容器)开关万象无感造词过滤,细节见 `backends/wanxiang/README.md`;容器内存上限只在 `deploy/limits.env` 里配。
- Windows 前端锁文件检查(与 CI `frontends.yml` 同一条命令):`frontends/tsf/scripts/check-lock.sh`。推送前由 `.githooks/pre-push` 运行,每个克隆启用一次:`git config core.hooksPath .githooks`。过期就在 `frontends/tsf/` 里运行 `cargo metadata --offline` 并提交 `Cargo.lock`。
- 其余组件目前没有统一的构建和测试命令。

## 自定义 systemd 单元

本机自己定义的 systemd 单元(`.service`、`.timer`、drop-in,无论临时还是永久)统一在 `~/repos/justin/newbe-mono/repos/fedora-service` 仓库登记和管理,以那里登记的副本为准;`skills/fedora-service/SKILL.md` 说明怎么创建、登记和核对。

- 本仓库相关的单元:`pinshuo-stack`(`deploy/pinshuo.sh up`)、`pinshuo-commercial`(商业拼音后端容器)。`deploy/pinshuo-install.sh autostart` 会写 `pinshuo-install.service`,目前没有安装;安装后要登记。
- ASR 服务已容器化。宿主机上的 `azure-speech-service`、`funasr-asr-service`、`qwen-asr-service`、`xunfei-speech-service` 已在 2026-12-17 删除并在 `fedora-service` 标为 `retired`,不要重新装回来。`local-asr-service` 仍登记为临时、停用。
- 新增、修改或删除单元时,在同一次变更里到 `fedora-service` 登记(`fedora_service.py register|install|status`,先跑 `status` 看有没有漂移或未登记的单元)。本仓库里的安装脚本和模板只是安装手段,不是单元的唯一来源。
- 单元文件里不放密钥,用仓库外的 `EnvironmentFile=`。不要擅自启用、启动系统级单元或运行 `sudo`。
