# 界面辅助进程(pinshuo-ui)

用 Qt Quick 绘制候选卡片、语音面板和能力状态提示的独立进程。输入法前端(fcitx5、IBus、TSF 代理、macOS)拉起它,经本机 socket 说 `protocol/ui/` 的界面协议。它只显示,不处理按键,也不连 Gateway。决策见 `docs/decisions/0005`、`0006`。

当前是**原型**:协议、渲染和安全规则可用;Linux 上有覆盖层(不抢焦点、置顶、点击穿透)和光标跟随。候选卡没有鼠标点选;语音的多引擎选择卡可以点一项(见"多引擎")。音量条的数据由前端按 `VoicePanel.level` 送来(来源见 0006)。Hello 里它按实际模式报告 `overlay`、`caret_follow`,并用 `mouse_pick` 报告能否接收鼠标点选(现在为真):Wayland 且合成器有 wlr-layer-shell(KDE、sway 等)或 X11 时为真;GNOME、weston 等没有 layer-shell 的合成器,或拿不到覆盖层时为假,前端据此保留系统自带候选窗。Windows(覆盖层模式 3:`Tool`、无边框、置顶、不接收焦点的窗口,光标矩形是屏幕物理像素,辅助进程按屏幕换算成逻辑像素;管道 `\\.\pipe\pinshuo-ui-<用户名>`;托盘用 Qt 自带的原生实现,不换平台主题,换成 generic 会在 qwindows 里崩溃)由 TSF 代理使用,构建和打包见 `scripts/package-windows.ps1`,端到端测试见 `frontends/tsf/README.md`。macOS 的窗口薄壳没做。

## 构成

| 文件 | 作用 |
| --- | --- |
| `src/server.rs` | `UiService` 的 gRPC 服务,不依赖 Qt。校验 Hello 和版本,按 seq 过滤过期的 Scene,每个 Scene 回一条 SceneResult,流关闭时收起界面。界面一侧只通过 `Sink` 接口,测试用假实现。 |
| `src/view.rs` | 把 Scene 展平成 QML 能直接用的状态(候选用 U+001F 连成一个字符串、高亮越界截断、音量限幅、能力提示文字;多引擎的通道和选择卡 JSON)。 |
| `src/diff.rs` | 多引擎选择卡用的字级差异:标点不算差异,LCS 对齐,按台阶的锚点和区域算法;列对齐、折叠分三档(前后各留 3 字、1 字、0 字,`FOLD_LEVELS`)。纯逻辑,有单元测试。 |
| `src/engines.rs` | 引擎 id 到台阶的名字和颜色(六个引擎),未知 id 用中性灰。 |
| `src/bridge.rs` | cxx-qt 的 `UiBridge`:属性即界面状态;`Sink` 的 Qt 实现经 `qt_thread().queue` 把更新排回主线程。 |
| `src/verify.rs` | 校验动画用的草稿与最终文字对比(移植台阶的 `verify_segments()`),`src/settings.rs`:大小、位置、屏幕偏好、提示音开关的文件与环境变量(纯逻辑;配置目录的规则用 `pinshuo-config` 的)。 |
| `qml/main.qml` | 台阶风格的候选卡片(数字徽标、空格标签、预编辑字母动画、弹簧高亮方块、累计行与待确认词、翻页脚注)、语音胶囊(圆点光环、7 根条、完成对勾、失败抖动)、多引擎通道和选择卡(差异、折叠、倒计时、按键提示)、提示条;配色、字体、动画速度来自 `ui.theme`。对照清单见 `docs/ui-parity-taijie.md`。`PINSHUO_UI_SNAPSHOT_DIR` 设置后每个 Scene 渲染成 `scene-<seq>.png`。 |
| `src/toolbar.rs`、`qml/Toolbar.qml`、`qml/ToolbarPill.qml`、`qml/ToolbarGhost.qml` | 悬浮工具栏(移植自台阶的 `taijie-toolbar`):输入法活动时(前端发 `Toolbar{active}`)屏幕上常驻的深色胶囊,有抓手、“拼”标、名字、忙碌文字(蓝点脉动)、齿轮(打开设置面板)、关闭钮(把 `~/.config/pinshuo/toolbar` 写成 `off`)和角标。鼠标停在四个按钮(全/半、标点、齿轮、关闭)上时,名字那一格临时换成这个按钮的说明(“切为全角符号”等;窗口只盖住胶囊,画不出系统提示框,格子宽度不变,所以胶囊和窗口不变大小);按下有按下态。齿轮和 ✕ 是 `qml/Icon.qml` 画出来的图标,不靠字体里有没有这两个字符。可拖动,位置在松手时写进 `toolbar-pos`(`<屏幕> <左> <上>`,`PINSHUO_TOOLBAR_POS` 可换路径),没存过时距右 48、距底 140 像素。layer-shell 下窗口只盖住胶囊(Top 层、锚左上、边距即位置、无键盘焦点),跨屏拖动靠一个点击穿透的“幽灵”窗口;X11 是绕过窗口管理器的置顶窗口;没有覆盖层能力时是普通工具窗口(系统移动,位置不存)。输入法停用后等 0.8 秒才收起(fcitx5 切焦点是先停用再启用,不等会闪);用户在设置里关掉则立即收起。位置、屏幕、状态机在 `toolbar.rs` 里不依赖 Qt,有单元测试(移植自台阶的 `toolbar.test.py`);`PINSHUO_UI_SNAPSHOT_DIR` 设置后写 `toolbar.png` 和 `toolbar-state.json`。 |
| `src/settings_panel.rs`、`qml/SettingsPanel.qml` | 设置面板(移植自台阶的 `taijie-settings`):独立窗口,左边页面列表和搜索,右边分组的卡片和各种行(分段选择、开关、屏幕图、只读文字、键帽)。页面和设置项见 `settings_panel.rs` 顶部的表:语音输入(面板大小、识别引擎开关(按 Gateway 里有语音能力的后端生成,连不上时先显示六个常见的)、位置、屏幕、上屏后缀、提示音开关、音色、音量)、拼音输入(候选窗样式:拼说自己的候选卡片(默认)或系统自带;候选卡片配色:主题样张和明暗)、词表(语音热词和语音术语的列表:添加、批量添加、删除、筛选,写词表目录里的文件,`src/vocabulary_panel.rs`,决策 0043)、悬浮工具栏(显示开关)、快捷键(只读)、通用(配置文件夹、正在生效的环境变量覆盖)。注册表和读写逻辑(`Model`)不依赖 Qt,有单元测试;QML 只靠 `QtQuick`(不用 Layouts、Controls,免得多一条包依赖)。改动立即写文件,环境变量覆盖着的项会注明。`OpenSettings`(前端状态区的“设置…”)和工具栏的齿轮打开它;关闭只是收起。 |
| `art/` | 状态面板标题区的四种神态(`mood-*.png`,编进 Qt 资源)、链路每一环名字前和"打开设置…"按钮上的小插画(`glyph-*.png`,同样编进 Qt 资源)和托盘图标(`tray-*.png`,`src/tray.rs` 用 `include_bytes!` 编进程序)。用 Codex 生成,来历、提示词和后处理见 `art/README.md`。 |
| `src/theme.rs` | 读 `~/.config/kdeglobals`、fcitx5 的 `classicui.conf`,按台阶的算法算出调色板和字体(纯逻辑,按文件时间戳缓存),`Appearance` 的覆盖项优先。候选卡片主题:五套(黛青、靛蓝、琥珀、胭脂、苔绿),每套深色和浅色成对,在设置面板“拼音输入 → 候选卡片配色”里选主题和明暗(`candidate-theme`:`system` 默认或主题 id;`candidate-scheme`:`auto` 默认、`light`、`dark`,两个文件都在 `~/.config/pinshuo/`,卡片每次出现时重读)。明暗优先级:设置 > `Appearance` > 系统;选了主题后配色(含强调色)由主题定。每个角色的对比度(文字 ≥ 7,次要文字、强调色 ≥ 4.5)在单元测试里对十个版本逐一核对。 |
| `src/sound.rs` | 提示音:九种音色(木鱼、正弦、水滴、钟琴、气泡、马林巴、轻点、玻璃、五度,各有开始音和完成音)和三档音量,音色音量每次播放前从文件重读;`Preview` 供设置面板试听,写缓存 WAV,交给 `pw-play`、`paplay`、`aplay` 之一播放;不阻塞,失败静音。 |
| `src/locator.rs`、`kwin/pinshuo-caret.js` | Wayland + KWin 定位:把脚本经 D-Bus 装进 KWin(`$XDG_RUNTIME_DIR` 下写出脚本文件),脚本把系统候选窗的位置报给 `org.pinshuo.Ui /caret Locate`。只在 layer-shell 模式下启动;连不上会话总线或没有 KWin 就不启用,Hello 里 `locates_system_popup` 为假。 |
| `cpp/overlay.{h,cpp}`、`src/overlay.rs` | 覆盖层薄壳:启动时探测合成器是否有 layer-shell(模式 0 普通窗口、1 layer-shell、2 X11),把窗口接到 layer-shell 或 X11,按坐标移动。 |
| `src/real_tests.rs`、`tests/real-desktop.sh` | 真实 KDE Wayland 会话里的覆盖层验证(每块输出、不同缩放),全部 `#[ignore]`。 |
| `src/overlay_tests.rs` | 覆盖层与跟随光标的测试:无头 sway(2 块屏)、Xvfb、weston(无 layer-shell)。全部 `#[ignore]`,由 `run-in-container.sh overlay` 运行。 |
| `src/session_tests.rs` | 启动真实进程(Qt offscreen、软件渲染),经 Unix socket 说协议的端到端测试。 |

## 运行

```
pinshuo-ui [--listen <socket 路径>]      默认 $XDG_RUNTIME_DIR/pinshuo-ui.sock
```

在 KDE Plasma 等支持系统托盘的桌面上，输入法前端启动后，托盘图标是拼说的橙色气泡加右下角一枚状态徽标（绿色的勾：正常，黄色的感叹号：降级或有后端没运行，红色的叉：不可用或 Gateway 连不上，灰色的问号：未知；用形状加颜色区分，图在 `art/`）表示拼说的整体状态。**右键点图标打开或关闭拼说自己画的状态面板**，左键点图标没有任何效果。面板画成一张链路图：顶部是总体状态（同一个气泡的状态形象，按状态换神态，底下垫状态色的圆盘，状态变化时跳一下；一句摘要、一句说明哪里不对），下面是前端 → Gateway → 拼音、语音 → 各个后端（Provider）的链路，每一环有名字和状态词，后端用引擎自己的颜色做卡片、挂在它服务的能力下面（服务两种能力的在两处各出现一次，资源占用只在第一处）。一个后端一张卡：头一行是状态点、名字、状态词，右边写后端的托管方式和位置（"容器 · 本地"、"进程 · 远程"），来自 Gateway 配置里 `[[backend]]` 的 `hosting`、`location` 声明（见 `deploy/gateway.example.toml`），没声明就写"未知"，托盘提示里同样带这一段。连线跟着状态变色：正常时有光点缓慢流过，不可用时断成虚线，未知时是灰色点线。面板开着时状态变了就地刷新（颜色渐变，不重建），面板里有"打开设置…"。打开时站点依次浮现，圆点荡开一圈；面板不可见时动画全部停下。托盘不再有原生菜单，设置入口在面板里。Gateway 断开时会清除旧的后端状态，重连后自动恢复。设置 `PINSHUO_UI_TRAY=off` 可关闭托盘。辅助进程默认用 Qt 通用平台主题（`QT_QPA_PLATFORMTHEME=generic`，在进程内设置）：KDE 的平台主题（KStatusNotifierItem）会替托盘处理点击，应用收不到右键的上报，状态面板就打不开。`PINSHUO_UI_PLATFORMTHEME=<名字>` 可换主题，`keep` 保留会话里的设置。

状态面板的内容是 `qml/StatusPanelView.qml`，只依赖 QtQuick，不碰窗口和平台，供各平台复用；面板宽 440 像素（所在屏幕可用宽度更小时收窄，最窄 300），后端卡片的头一行（状态、托管方式、数据目录、进程数）和 CPU、内存条都能一行放下；窗口宿主是 `qml/StatusPanel.qml`（Linux：KDE Wayland 的 layer-shell、X11、没有 layer-shell 的合成器里的普通窗口），Windows 和 macOS 的宿主以后另写。托盘在 Wayland 上不报告图标位置，所以 KDE 下右键时由一次性 KWin 脚本（`kwin/pinshuo-cursor.js`）报告鼠标位置，面板摆在指针旁边（图标在下半屏就在上方）；取不到时（不是 KDE、没有 KWin）layer-shell 下面板贴所在输出的右下角（避开桌面面板），X11 贴可用区右下角，没有覆盖层能力的合成器交给窗口系统摆放，总是能打开。关闭：再右键点图标、面板里的 ✕、Esc、面板拿过焦点后又失去焦点（点了别处）、点"打开设置…"。layer-shell 下面板的键盘交互是 OnDemand，不抢正在打字的应用的焦点，所以 Esc 和点别处收起要等用户先点过面板才生效。面板里的 ✕ 和“打开设置…”也能用 Tab 走到,回车或空格触发,有焦点环。

设置面板的快照模式:`--settings-snapshot <目录>`(或 `PINSHUO_UI_SETTINGS_SNAPSHOT`)让设置窗口自己显示,依次渲染每一页、搜索、一次改动,PNG 和状态 JSON 写进目录,最后写 `done`;读写 `<目录>/config/`(设置)和 `<目录>/vocabulary/`(词表)而不碰真实配置,不试听;`--sample-screens`(或 `PINSHUO_UI_SAMPLE_SCREENS`)用三块虚构的屏幕。**没有 `--listen` 时辅助进程会占用真实的套接字,快照要和 `--listen <临时路径>` 一起用。**`run-in-container.sh shots` 跑它,图在 `target-shots/settings/`。

在「语音输入 → 上屏后缀」填写说明文字，打开「添加语音后缀」。例如填写“这段信息来自于语音识别”，说“你好”时，应用收到“你好（这段信息来自于语音识别）”。前端每次上屏时读取 `voice-suffix-enabled` 和 `voice-suffix-text`。默认关闭，关闭时保留内容。内容为空或只有空白时不加后缀。「不加后缀的程序」（`voice-suffix-blacklist`）填程序标识，多个用逗号分隔（例如 `qq`，不分大小写、整串相等）：当前程序在里面时语音上屏不加后缀，压过开关和“尾”钮；程序标识是 fcitx5 报的 Wayland app_id 或 X11 WM_CLASS，IBus 和 Windows 取不到，名单在那里不起作用。悬浮工具栏上的“尾”钮可以临时开或关后缀，不改设置里的默认值：它写运行时目录里的 `$XDG_RUNTIME_DIR/pinshuo/voice-suffix-override`（内容 `on` 或 `off`，登出或重启即清空），前端上屏前先看它，没有再看 `voice-suffix-enabled`；点的结果与默认值相同时删掉该文件。没有 `XDG_RUNTIME_DIR` 的环境（Windows）里这个钮不起作用。

环境变量:`PINSHUO_UI_SNAPSHOT_DIR`(渲染快照目录);`PINSHUO_VOICE_SOUND`(`off` 全关、`start` 只开始音、`done` 只完成音,其余为全开);`PINSHUO_VOICE_SIZE`(`small` 默认、`medium`、`large`:语音面板的大小);`PINSHUO_VOICE_SCREENS`(语音面板放在哪块屏:逗号分隔,数字是 `--list-screens` 里的序号,其他是输出名,取第一个连着的);`PINSHUO_UI_SNAPSHOT_MS`(快照前等多久,默认 650)。这几项也可以写成 `~/.config/pinshuo/` 里的文件 `voice-size`、`voice-screen`、`voice-sound-start`、`voice-sound-done`(后两个写 `off` 就关),环境变量非空时优先;语音面板每次出现时重读,改了下一次说话就生效。这些设置现在有设置面板(上表 `settings_panel.rs`);`PINSHUO_VOICE_POSITION`(`upper-middle` 默认、`middle`、`lower-middle`)和文件 `voice-position` 选语音面板的位置,另有 `voice-sound-style`、`voice-sound-volume`(提示音音色、音量,没有环境变量)和 `toolbar`,全表见 `settings.rs` 顶部。`symbol-width`(`half` 默认、`full`)和 `punctuation`(`english` 默认、`chinese`)是悬浮工具栏上两个切换钮("全/半"、"，。")写的文件:前端每次按符号键时读(`frontends/core/src/symbol_settings.rs`,转换规则在 `crates/pinshuo-symbols`),所以切换立即生效;只转符号(含 Shift 符号),数字、空格、字母不动;组合中的标点仍交给后端。`candidate-ui`(`custom` 默认、`system`)选拼音候选窗用谁画,由前端读(`frontends/core/src/candidate_ui.rs`),`system` 时前端不发候选卡片,只用输入法框架自带的候选窗。"按住说话"的键在前端读(`frontends/core/src/voice_key.rs`,fcitx5 和 IBus 共用):环境变量 `PINSHUO_VOICE_KEY` 非空时只看它,否则读文件 `voice-key`(X11 键名,默认右 Alt,即 `Alt_R`);键名无效就回到右 Alt。前端启动时读一次,之后每次按键最多隔一秒再读,所以在设置面板里改了不用重启(环境变量要重启输入法才变)。设置面板的快捷键页能从一组键(右 Alt、右 Ctrl、右 Shift、右 Super、菜单键、ScrollLock、Pause、F13)里选,写的就是 `voice-key`;环境变量盖着时只显示它。`PINSHUO_SPEECH_ENGINES`(识别引擎偏好,逗号、加号或空白分隔的 id)盖过文件 `speech-engines`,设置面板的"识别引擎"组显示它,此时开关不写文件。`PINSHUO_PINYIN_ENGINES`(拼音后端偏好,写法同上)盖过文件 `pinyin-engines`,设置面板拼音输入页的"拼音引擎"组显示它,此时开关不写文件;开关列表来自 Gateway 里有拼音能力的后端,改了下一段拼音组合就生效,不用重启(决策 0025)。`pinshuo-ui --list-screens` 列出屏幕(序号、输出名、大小)后退出。提示音在录音开始时响,那一刻麦克风是开着的:开始音不超过 200 毫秒,但它会不会被录进识别结果没有验证过。Qt 的平台、渲染后端用 Qt 自己的变量(`QT_QPA_PLATFORM`、`QT_QUICK_BACKEND`)。Linux 上辅助进程启动时默认设 `QML_DISABLE_DISTANCEFIELD=1`(`cpp/application.h`):Qt Quick 默认的距离场文字在卡片或语音面板文字变化时会涨到 GB 级内存和约 1 GB 显存,关掉后约 100 MB、显存几十 MiB;环境里已设这个变量则不覆盖。socket 权限 0600。

## 构建和测试

宿主只需要 podman;镜像是 Fedora 45 加 Qt 6.11、gcc、Rust(`Containerfile`)。

```
frontends/ui/tests/run-in-container.sh build   # 构建
frontends/ui/tests/run-in-container.sh test    # 全部测试
frontends/ui/tests/run-in-container.sh shots   # 会话测试和设置面板快照,PNG 留在 target-shots/<测试名>/ 和 target-shots/settings/
frontends/ui/tests/run-in-container.sh overlay # 覆盖层，以及 weston、sway 里通过 Wayland / D-Bus 验证托盘、状态面板（右键开关、左键无效果）
frontends/ui/tests/run-in-container.sh package     # RPM(Fedora 容器)+ 干净容器里装上并启动
frontends/ui/tests/run-in-container.sh package-deb # DEB(Debian 13 容器)+ 干净容器里装上并启动
frontends/ui/tests/real-desktop.sh             # 在你正在用的 KDE Wayland 会话里验证覆盖层(见下;会干扰当前界面,默认拒绝运行,要用户同意后设 `PINSHUO_ALLOW_REAL_DESKTOP=1`;UI 测试在容器外会直接失败,以容器为准)
```

## 发行包

单个包 `pinshuo-ui`(`CMakeLists.txt`,CPack 生成 RPM 和 DEB;CMake 只是包一层 `cargo build --release --locked`)。包里是 `/usr/bin/pinshuo-ui`、`LICENSE`、`NOTICE`、`THIRD-PARTY-NOTICES.md`(在 `packaging/`),以及图标 `share/icons/hicolor/scalable/apps/pinshuo-ui.svg` 和桌面条目 `share/applications/pinshuo-ui.desktop`(`NoDisplay=true`,不进菜单)。设置窗口在 Wayland 上的 app id 是程序名 `pinshuo-ui`,桌面靠这个桌面条目给它配图标;图标和输入法前端是同一份设计,但文件名不同,因为前端的包已拥有 `pinshuo.svg`,两个包不能拥有同一个路径。Qt 动态链接,依赖发行版自己的 Qt 6:RPM 需要 `qt6-qtwayland`、`layer-shell-qt`,DEB 需要 `qml6-module-qtquick`、`qt6-wayland`、`layer-shell-qt`,其余共享库依赖由 rpmbuild、`dpkg-shlibdeps` 按 ELF 算出。DEB 的 Maintainer 是必填字段,仓库里不替发行者写:配置时给 `-DPINSHUO_PACKAGE_MAINTAINER="名字 <邮箱>"`。

`package` 和 `package-deb` 分两段:第一段在构建容器里检查包里装了什么、依赖什么、`ldd` 里有没有仅 GPL 的 Qt 库(名单见 `docs/compliance/qt-lgpl.md`)、安装卸载后什么都不留;第二段在一个**干净**的容器里只按包声明的依赖安装,启动辅助进程(offscreen),确认 socket 建立、日志里没有 QML 或平台插件错误。DEB 还有一个负对照:去掉 `qml6-module-qtquick` 后辅助进程必须起不来,证明这条依赖是必要的。

Debian 13 自带的 rustc 是 1.85,比 cxx、tonic 需要的 1.88 低,所以 Debian 的构建镜像(`Containerfile.debian`)以官方 `rust:1-trixie` 为底,再装 Qt 6 开发包。Debian 13 的 layer-shell-qt 是 6.3.4,没有 `setWantsToBeOnActiveScreen` 和 `setScreen`(6.4 起才有);`cpp/overlay.cpp` 按编译期可用的接口选,6.3 下指定屏幕的能力较弱。

**没验证的:** 覆盖层在 layer-shell-qt 6.3.4 上的实际行为(Debian 上只编译、打包、起进程,没有跑 `overlay` 那组桌面测试);包没有签名;Ubuntu 等其他发行版;装好后在真实桌面上用;`Cargo.lock` 里 Rust 依赖的许可证没有扫描(`THIRD-PARTY-NOTICES.md` 里如实写了不完整)。

`real-desktop.sh` 在容器里只构建,测试在宿主上跑,辅助进程用真的 KWin:会在屏幕上短暂弹出卡片和语音面板,约一分钟,不改设置、不点击、不输入。位置不靠截图量(真实桌面的内容在变),而是让 KWin 经一个只读的脚本报告窗口几何(`src/real_tests.rs`)。需要宿主有 Qt 6 运行库、`layer-shell-qt`、`kscreen-doctor`、`busctl`、`dbus-monitor`。

多引擎面板另有 `real_kwin_multi_engine_panel_shows_and_can_be_captured`(`PINSHUO_REAL_FILTER=real_kwin_multi_engine`):通道视图、选择卡、四引擎合并卡各弹出一次,断言只有一个窗口,并用 `spectacle` 整屏截图到 `PINSHUO_REAL_SHOTS`(默认当前目录的 `multi-shots`)供肉眼核对;截图是整个桌面,含你屏幕上的其他内容,不要外传。
多拼音后端的候选卡片另有 `real_kwin_multi_pinyin_card_shows_and_can_be_captured`(`PINSHUO_REAL_FILTER=real_kwin_multi_pinyin`,决策 0014):三路都在、高亮第二项、一路退出各弹出一次,断言只有一个窗口且大小合理,并用 `spectacle` 整屏截图到 `PINSHUO_REAL_SHOTS`(默认当前目录的 `pinyin-shots`);同样含整个桌面,不要外传。

源码只读挂载;构建产物和 crates 缓存在 podman 命名卷里(`pinshuo-ui-target`、`pinshuo-ui-cargo`),不落到宿主仓库。构建要下载 crates,需要网络。`Cargo.lock` 单独以可写方式挂入,所以它会被更新,是要提交的文件。

## 多拼音后端(候选卡片)

Gateway 同时用两个以上拼音后端时(决策 0009),`CandidatePage` 带来源信息(`sources`、`lanes`、`preferred`,决策 0014),候选卡片据此画出多路并行的结果;单后端时这些为空,卡片和以前一样。`view.rs` 的 `pinyin_lanes_json`、`pinyin_sources_json` 把它们展平成 JSON(`candSources`、`pinyinLanes`、`pinyinPreferred` 三个属性),`qml/main.qml` 画:

- 候选行右侧的**圆点矩阵**:每个配置的引擎固定一列(实心给出、空心没给出、短横已退出),同一个引擎在每一行同一列;所有参与的引擎都给出的候选有淡淡的托底。
- 第一页第一项的**优选标签**:"优选 · 主引擎"或"优选 · 多数一致"。
- 底部的**引擎条**:高亮哪一行,给出它的引擎的芯片就亮;已退出的写"退出";引擎中途退出时芯片抖一下,重新加入时弹一下(减弱动效时不播)。
- 来源数与候选数对不上时不画圆点;`lanes` 少于两项时什么都不画。
- 候选文字很长时,那一行行尾的控件按"优选标签 → 圆点矩阵 → 空格标签"的顺序依次让位;全收了一行还是放不下,就在行内换行,显示全部内容(行高随之变化,高亮方块跟着)。判断按行进行,只看文字的自然宽度和卡片最大行宽,不随宽度动画变。多出来的行有上限:单个候选最多 9 行,所有行加起来最多多出 8 行(高亮的候选先分),再长才用省略号;窗口高度 `cardMaxH` 只在真有换行时才加高(每多一行加一行高,带保持窗口,快速打字时不抖),没有换行时和以前一样,所以短候选不会因此被翻到光标上方。底部的引擎条不受影响。场景 `a_long_first_candidate_gives_way_and_then_wraps`。

`shots` 渲染三个场景:`three_pinyin_lanes_show_who_gave_each_candidate`、`a_pinyin_lane_that_dropped_out_is_marked`、`single_backend_and_mismatched_sources_draw_nothing_extra`、`four_pinyin_lanes_on_a_light_card_over_two_pages`(浅色卡片、四路、两页)。

## 多引擎

`VoicePanel` 带两条以上 `lanes` 时每个引擎一条通道;带 `choice` 时出现选择卡(取代通道)。两者都由 `view.rs` 转成 JSON 交给 QML(`ui.voiceLanes`、`ui.voiceChoice`),单引擎时都是空的,界面与原来一致。

选择卡上点一项,QML 调 `ui.choicePick(index)`,桥把它发成 `ChoicePicked{scene_seq, index}`,经 `server.rs` 的 `Outbox` 写进当前打开的会话流(只有这个会话收得到)。倒计时用界面自己的时钟,按收到 Scene 的时刻往下数。

多引擎面板的版式、尺寸、配色和动效是按台阶 `taijie-voice-hud` 的双引擎卡片逐项移植的(2026-12-07 重做,对着台阶 `--snapshot` 的图并排核对过):
- **通道视图**:标题行是圆点(两圈光环)、7 根条和"聆听中/识别中",右边是"n/N 已就绪";每个引擎一条横行,左列是色点加名字、5 根跳动的条(聆听)或三个点(识别)或绘出的对勾(就绪)加状态字,右边是文字(最多 2 到 3 行,更早的行向上滚出并渐隐);行的边框上有一段沿边跑的光(`EdgeLight`,聆听慢、识别快、就绪时跑一遍后歇着),每来一个字胀一下;高度随档位(small/medium/large)变。
- **选中率条**(标题行和通道之间):每个引擎一格,近 90 天它的文字被你选中的比例(数字加各自的 0 到 100% 的条)和次数;没有记录写"无记录",不写 0%。数据来自 `VoicePanel.record`(`ui.voiceRecord`,Gateway 记录、前端透传);都没有记录时整条不画。选择卡上高亮那一行的引擎读得最亮、带绿框,卡上没有文字的引擎变暗。
- **选择卡**:标题行有"选择更合适的结果"、倒计时文字和细条、"差异聚焦 | 完整全文"两态开关、"N 处不同";每行左列是引擎名(合并的项用各自的颜色连起来并铺成渐变底色和渐变边框)、编号徽标、"N 处不同"或字数;右边是按对齐的差异列排的文字,改动格子有琥珀色框,同一处改动在各行之间有一道竖轨,没改动的字退后;三路以上时,每处改动按各路的读法分强弱:多数一致的淡一档、不划线,持平的和个别的加粗划线,个别的框最亮,所以"谁和大家不一样"一眼能看出;一行折叠了没改动的部分时有"全文/聚焦"小药丸;对齐列折叠时,各行下面多一条"整句"阅读条,写高亮那一路的完整句子(改动照样标出),那一行自己展开成全文时不重复;一个绿框的选择框在行间滑动;页脚是按键提示和"都不使用 Esc"。卡片宽度随对齐列的总宽从档位宽度长到屏幕的 70%(上限 1800 像素);对齐列放不下时先换更紧的折叠档(`foldLevel`:每处改动两边留 3 字、1 字、0 字,最紧一档只剩改动,其余是"…"),各路因此尽量保持一行、改动竖着对齐;最紧的一档也放不下才改成换行的全文(此时改动字垫底色,多数一致的淡一档)。
- **和台阶不同的地方**:台阶在放不下时把列折成"带"(band)分段并可滚动,这里放不下就退回全文(可滚);通道里点一路提前选用拼说自己做了(决策 0028:有文字的一路点了就立即选用它此刻的文字,窗口在这时接收鼠标);"都不使用"只是显示,按键由前端处理;阴影是叠几层半透明圆角矩形(软件渲染也能画),不是 `MultiEffect`。

`shots` 会渲染十一个多引擎场景:`two_lanes_show_each_engines_draft`(两条通道,聆听)、`one_lane_ready_and_one_failed`、`three_lane_choice_with_second_highlighted`(三项选择卡,高亮第 2 项)、`choice_countdown_at_about_half`、`merged_choice_lists_both_engines_on_one_item`、`choice_gives_way_to_the_final_text`、`single_engine_panel_has_no_multi_engine_state`,以及台阶同一幕的对照:`lanes_with_the_record_strip_like_taijie`、`choice_with_the_record_strip_like_taijie`、`merged_choice_with_four_engines_and_the_record_strip`、`lanes_and_choice_follow_the_large_size`。PNG 在 `target-shots/<测试名>/`。

没有验证的:真实鼠标点击选择卡;前端 `common/src/ui-client.*` 还不处理 `ChoicePicked`,也没有 `SpeechChoose` 的发送路径;协议 `ui.proto` 里 `mouse_pick` 的注释还写"候选可点",需要收窄;覆盖层模式下选择卡出现时切换输入穿透,没在 layer-shell 上实测。

## 已知事项

- 本 crate 有自己的 `[workspace]`,不在仓库根工作区里:根工作区的 `cargo build` 不需要 Qt。
- cxx-qt-build 会往源码目录写 `.qmlls.ini`(给编辑器的 QML 语言服务用,已被忽略)。容器脚本先在宿主建一个空文件,让它跳过。
- 单元测试的可执行文件被 cxx-qt-build 放在 `target/debug/build/` 深处,会话测试靠 `CARGO_TARGET_DIR` 找 `target/debug/pinshuo-ui`,所以脚本先 `cargo build` 再 `cargo test`。
- 日志不记录预编辑、累计行、候选文字、草稿、最终文字(协议的隐私约定)。
