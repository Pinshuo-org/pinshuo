# fcitx5 前端

**Rust cdylib + 最薄的 C++ 壳**(决策 `docs/decisions/0020-remaining-cpp-plan.md`):

- `core/`:Rust cdylib `libpinshuo_fcitx5_core.so`(crate `pinshuo-fcitx5-core`,根 Cargo 工作区成员)。Gateway 连接、拼音和语音状态机、热键、修饰键判断、界面辅助进程、线程和超时全在这里,建在 `frontends/core`(`pinshuo-frontend-core`)上。对外只有一份手写的 C ABI:`core/include/pinshuo_fcitx5.h`。
- `src/`:C++ 壳,242 行,没有逻辑:把 fcitx5 对象翻成 ABI 调用,把 ABI 回调翻成 fcitx5 调用。不链接 gRPC、protobuf,不依赖 `frontends/common`。
- `fake-gateway/`:测试用的假 Gateway(Rust 可执行文件,crate `pinshuo-fcitx5-fake-gateway`,根工作区成员)。
- 宿主不装 cmake 和 fcitx5 开发包,C++ 的构建和全部测试在 podman 容器里。

## 目录

```
frontends/fcitx5/
  CMakeLists.txt        调 cargo 构建核心,编译壳,安装(组件 common / pinyin / voice)
  Containerfile         构建和测试镜像(fedora:45 + fcitx5 开发包 + rust、cargo + rpm-build)
  Containerfile.debian  DEB 打包检查的镜像(debian:stable-slim + fcitx5 开发包 + rustup 装的 stable)
  cmake/PinshuoPackaging.cmake  打包(CPack RPM/DEB),本前端自己的一份(原来是 frontends/common/cmake 的副本,不再依赖它)
  icons/pinshuo.svg     输入法图标(属 common 组件)
  core/                 Rust cdylib(src/lib.rs ABI 入口 + catch_unwind;host.rs 壳回调和线程;pinyin.rs、voice.rs、card.rs)
    include/pinshuo_fcitx5.h  手写 C 头文件
  fake-gateway/         假 Gateway(有状态:会话、拼音候选、语音按住松开、几个"魔法字母"制造丢失组合和迟到的应答)
  src/                  C++ 壳(shell.h/.cpp 回调表和任务;pinyin.cpp 拼音引擎;voice.cpp 语音插件)
    pinshuo.conf.in  pinshuo-im.conf  pinshuo-voice.conf.in   addon 和输入法条目
  tests/                容器里的集成测试(见下)
  scripts/pinshuo-fcitx5.sh  本机安装和重启(见末尾)
```

## 运行测试

```
bash frontends/fcitx5/tests/run-in-container.sh all       # load + pinyin + voice + shell
bash frontends/fcitx5/tests/run-in-container.sh load|pinyin|voice|shell
bash frontends/fcitx5/tests/run-in-container.sh rust      # cargo test(核心和假 Gateway)
bash frontends/fcitx5/tests/run-in-container.sh package   # 构建 RPM 并按组件安装检查
bash frontends/fcitx5/tests/package-deb.sh               # 构建 DEB(Debian 13 镜像)并按组件安装检查,再跑加载和场景
```

环境变量:`PINSHUO_FCITX5_IMAGE`(镜像名,默认 `pinshuo-fcitx5-test`)、`PINSHUO_FCITX5_PREFIX`(容器和卷名前缀,默认 `pinshuo-fcitx5`)。构建阶段联网(cargo 下载缓存在命名卷),测试阶段 `--network=none`,每个场景一个进程;`core` 和 `ui-interop` 目标已退役(退出 2):框架无关的场景是 `frontends/core` 的 Rust 测试,与 pinshuo-ui 的联调见 `frontends/ui`。

| 目标 | 内容 |
| --- | --- |
| `load` | 5 个模式:unix、tcp、地址缺失、地址无效、Gateway 不在;另有只装语音、只装拼音;两个插件共用进程里同一份核心(`/proc/self/maps` 里只映射一次,`dlopen(RTLD_NOLOAD)` 两次得到同一个实例) |
| `pinyin` | 15 个场景:composing、highlight-paging、backspace-escape、modifiers、unhandled、click、focus-out、app-reset、destroy、switch-im、settings-action、lost-async、gateway-down、timeout、log |
| `voice` | 13 个场景:hold-release、tap、cancel-esc、during-composing、pinyin-after-voice、app-reset、focus-out、destroyed-before-event、modifiers、hotkey-env、hotkey-invalid、hotkey-live-change、privacy |
| `shell` | 6 个场景(要 `-DPINSHUO_TEST_HOOKS=ON`,仅测试构建):timer-fires、timer-cancel、poster-thread、poster-many、poster-ic-gone、poster-detached。验证壳的任务和定时器规则,不经过 Gateway |
| `package` | 3 个 RPM 的文件列表、依赖、`rpm -V`、只装语音/加装拼音/只装拼音/卸载无残留;不含 gRPC、protobuf、abseil 依赖;核心导出 C ABI、没有 `pinshuo_test_*`、soname 和 NODELETE |

退出码:通过 0,失败 1,用法错误 2。

测试的分工:断言的是假 Gateway 收到的请求和假输入框的状态。fcitx5 的行为(`filterAndAccept`、`commitString`、预编辑、`scheduleWithContext`、定时器精度、输入上下文销毁)由这里的 C++ 集成测试验证;键映射、会话生命周期、超时、失败处理等不依赖 fcitx5 的逻辑由 `frontends/core/tests/*.rs` 和 `core/src` 的 Rust 测试验证,这里不重复。

## C ABI 和线程

- 进程里只有一个核心实例:pinyin 和 voice 两个插件 `dlopen` 同一个 `libpinshuo_fcitx5_core.so`(同目录同 soname,链接 `-z nodelete`),按输入上下文地址共用一个 Gateway 会话(拼音与语音的互斥发生在同一个会话里)。
- 入口:`pinshuo_core_*`(取得、释放、能力查询)、`pinshuo_plugin_*`(登记壳的回调表、关闭)、`pinshuo_pinyin_*`、`pinshuo_voice_*`(每输入上下文一个对象)、`pinshuo_task_run/free`。回调表 `PinshuoHost`:`render`、`commit`、`caret_rect`、`start_timer`、`cancel_timer`、`poster_new/post/free`、`log`、`keysym_from_name`、`program`(输入上下文所属程序的标识,语音后缀黑名单用)。
- 所有入口都在 `catch_unwind` 里(`panic = "unwind"`),panic 不越过 ABI,返回 0 或 NULL 并往 stderr 写函数名。
- 除 `poster_post` 和 `poster_free` 外都在 fcitx5 主线程。后台(tokio)任务经 `poster_post` 把任务交回主线程,壳用 `EventDispatcher::scheduleWithContext`;输入上下文已销毁时不运行,只释放。
- 卸载:壳在析构里先销毁所有输入上下文的对象,再调 `pinshuo_plugin_close`:之后核心不再调壳的回调,并等正在进行的投递全部返回,然后才拆调度器、卸壳库。
- 定时器用 `addTimeEvent(CLOCK_MONOTONIC, ..., accuracy = 1 微秒)`:精度给 0 时 fcitx5 5.1.23 里 80 毫秒的定时器实测在约 305 毫秒触发(`shell` 的 timer-fires 能抓到)。
- 壳的库用 `-fvisibility=hidden`;核心库只导出 `pinshuo_*`。
- 日志只写方法名、状态码、错误码,不写拼音、候选和识别文字。

## 输入法的行为

插件是真正的输入法(`Category=InputMethod`,输入法名"拼说",图标 `pinshuo`,标签"拼"),拼音插件的类派生自 `fcitx::InputMethodEngineV2`(普通 `AddonInstance` 会让 fcitx5 5.1.23 的 `loadDynamicEntries` 段错误)。

- **按键映射**由 `frontends/core/src/pinyin.rs` 拥有,对齐 Gateway 的键路径(`gateway/src/frontend/pinyin.rs` 的 `key_locked`):空格发 `PinyinKey(0x20)`、数字 1–5 发 `PinyinSelect`(页内下标 + 快照)、PgUp/PgDn 发键而不调 `PinyinPage`、Esc 由 Gateway 清空组合。壳只做归一化后的键符号和原始修饰键的传递;Shift、Ctrl、Alt、Super 组合键和抬起事件交还应用。
- 候选窗每次只显示 Gateway 给的一页(标签 1–5);点击一行与按对应数字键相同。
- **会话**:一个输入上下文一个会话,第一个字母(或第一次按语音键)时才打开,最后一个使用者放手时关闭。失焦或切换输入法:拼音在组合中先 `PinyinReset` 再放手;应用重置输入框:拼音 `PinyinReset`、语音 `SpeechCancel`,会话保留;输入上下文销毁:各自放手。
- **失败**:能力不可用、传输失败、超时:按键交还应用,本地组合丢弃,下一次重试;`UNKNOWN_SESSION` 下次重开;结果带 `composition_lost` 时先清空再应用新结果。每次调用有限时(`gateway_down_returns_within_bounded_time` 等见核心测试),迟到的应答在截止时间按未处理交还应用。
- **地址**:`PINSHUO_GATEWAY_ADDR` 只接受 `unix:/绝对路径` 和 `127.0.0.1:端口`;缺失或无效时两个插件各自拒绝加载,日志写出变量名,不回退到默认地址。

**语音**(`pinshuo-voice` 插件,决策 0004;已接到核心,`pinshuo_voice_wired()` 为 1):

- 独立的 `AddonInstance`,在 `PreInputMethod` 阶段拦截热键,所以拼说不是当前输入法、甚至没装拼音插件时也可用;反过来拼音也可单独用。
- 热键默认右 Alt(`Alt_R`)。用环境变量 `PINSHUO_VOICE_KEY`(非空时优先)或设置面板写的 `~/.config/pinshuo/voice-key` 更换;键名无效时回退 `Alt_R` 并在日志里警告。文件改动最多隔一秒就生效(按着时不换)。键名到键值的表是 fcitx5 自己的,核心经回调 `keysym_from_name` 向壳要,不抄一份。
- 按下/松开/点按不闪(150 毫秒)/Esc 取消/拼音组合中不处理/选择卡打开时键盘归选择卡/双击录音键重新打开上一次的选择卡(决策 0030):都由核心判断(`frontends/core/src/voice.rs` 和 `core/src/voice.rs`)。壳只传"归一化键"、"原始键"和原始修饰键。
- 失焦停掉事件流并放手会话;识别草稿和最终结果只在内存和输入上下文中传递,不写日志。
- 已知限制:语音草稿画在预编辑里,另一个输入法正在显示自己的预编辑时会被覆盖。

**界面辅助进程**:辅助进程能覆盖显示时语音面板和拼音候选卡片画在它里面,否则画在预编辑和系统候选窗里;环境变量见 `frontends/core` 和 `frontends/ui` 的文档。

## 打包

`cmake --install <构建目录> --component common|pinyin|voice`:

| 组件 | 内容 |
| --- | --- |
| `common` | `libpinshuo_fcitx5_core.so`(Rust 核心,两个插件共用)和图标 |
| `pinyin` | `libpinshuo.so`、addon 配置、输入法条目 |
| `voice` | `libpinshuo-voice.so`、addon 配置 |

RPM:`pinshuo-fcitx5-common`、`-pinyin`、`-voice`;`pinyin` 和 `voice` 各依赖同版本的 `common`,彼此不依赖,两者建议(Suggests)`pinshuo-ui`。构建:`cmake -S frontends/fcitx5 -B build -DCMAKE_INSTALL_PREFIX=/usr -DCMAKE_BUILD_TYPE=Release -DPINSHUO_TEST_HOOKS=OFF && cmake --build build && (cd build && cpack)`。需要 cargo(`find_program` 先找 PATH 里的 cargo;用 rustup 的话传 `-DCARGO=$HOME/.cargo/bin/cargo`)和能联网下载 crate 的环境(或预先填好 `CARGO_HOME`)。包没有签名,发行前要签。RPM 由 `run-in-container.sh package` 验证;DEB 由 `tests/package-deb.sh` 验证(Debian 13 镜像,Rust 用 rustup 装 stable,因为 tonic 要 rustc 1.88,Debian 自带的太旧):构建 `cpack -G DEB` 三个包(构建时要 `-DPINSHUO_PACKAGE_MAINTAINER`,否则 cpack 失败),检查文件清单和依赖(核心只依赖 libc 和 libgcc-s1,没有 gRPC、protobuf),只装语音、只装拼音、都装,用装好的文件跑 `load-harness`(voice-only、unix、pinyin-only)和 `pinyin-harness composing`,最后卸载无残留。构建段联网,检查段 `--network=none`;环境变量同 `run-in-container.sh`,`PINSHUO_FCITX5_PREFIX` 为前缀(镜像 `<前缀>-deb-test`,卷 `<前缀>-deb-work`、`<前缀>-deb-cargo`)。DEB 的 fcitx5 是 Debian 稳定版的 5.1.12,与上面 RPM 的 Fedora 5.1.23 不同。

## 本机安装和重启(KDE Wayland)

`scripts/pinshuo-fcitx5.sh` 把本机的安装和重启做成可重复的步骤:

| 子命令 | 作用 |
| --- | --- |
| `install [--force] [--no-restart]` | 在 Fedora 容器里构建三个库(Rust 核心加两个壳库;构建要联网下载 crate,缓存在命名卷 `pinshuo-fcitx5-cargo`),备份到 `bak-YYYYmmdd-HHMMSS/`(保留最近 5 个),先写 `.new` 再改名替换,检查依赖(缺库从 `/usr/lib64` 补,补不上就回滚;核心已不依赖 gRPC、protobuf),补写 addon 配置,最后重启。库没有变化时什么都不做 |
| `restart` | 检查 Gateway 套接字,把 `PINSHUO_GATEWAY_ADDR` 写进 systemd 用户环境,`fcitx5-remote -e` 退出后由 DBus 激活重新启动,让 KWin 重新拉起 `fcitx5-wayland-launcher`,再检查两个插件和语音键;拼说从 `profile` 里丢了就还原 |
| `install-ui [--force] [--no-restart]` | 在容器里构建界面辅助进程 `pinshuo-ui`(沿用 `frontends/ui` 的镜像和 cargo 缓存),备份到 `~/.local/share/pinshuo/ui/pinshuo-ui.bak-YYYYmmdd-HHMMSS`(保留最近 3 个),替换 `~/.local/share/pinshuo/ui/pinshuo-ui`,把 `PINSHUO_UI_BIN` 写进 systemd 用户环境,重启辅助进程并确认套接字由这个二进制持有。构建结果每次字节不同,所以几乎总会替换并重启 |
| `restart-ui` | 只重启界面辅助进程。fcitx5 的客户端按需连接,下次有语音或候选事件时自动重连 |
| `rollback-ui [文件]` | 换回上一次 `install-ui` 前的二进制,然后重启辅助进程 |
| `status` | 只读:库的哈希、进程、环境、启动器、语音键、辅助进程的二进制和进程是否一致 |
| `rollback [目录]` | 换回上一次 `install` 前的库,然后重启 |

踩过的坑,脚本都已处理:

- 本机生效的是 `~/.local/share/pinshuo/fcitx5/`(`addon/*.conf` 里 `Library=` 是绝对路径),只装 RPM 不会让新代码生效。三个库是 `libpinshuo_fcitx5_core.so`(Rust 核心)、`libpinshuo.so`、`libpinshuo-voice.so`;旧的 `libpinshuo_core.so` 不再使用,留着无害。
- 手动 `fcitx5 -d`、`fcitx5 -r` 起的进程没有 `PINSHUO_GATEWAY_ADDR`,拼说插件加载失败,fcitx5 还会把拼说从 `profile` 里删掉。
- 杀掉 fcitx5 会让 `fcitx5-wayland-launcher` 退出,KWin 不会自己再拉起它。要改 `kwinrc` 的 `InputMethod` 并带通知(`kwriteconfig6 --notify`),否则 Wayland 应用里打不出字。
- 界面辅助进程由 fcitx5 按需拉起(`pinshuo-ui --listen $XDG_RUNTIME_DIR/pinshuo-ui.sock`),命令默认走 `PATH`,会找到 `/usr/bin` 里的 RPM 版。套接字被旧进程占着时,装了新二进制也不会生效。`install-ui` 用 `PINSHUO_UI_BIN` 指向本机二进制,并在重启后检查持有套接字的进程确实是它。
