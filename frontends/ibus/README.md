# IBus 前端

IBus 引擎进程 `ibus-engine-pinshuo`(C++,链接 gRPC),经 `protocol/client/client.proto` 与 Gateway 通信。决策 0004。
独立的 CMake 工程;框架无关的核心在 `../common`(会话、语音状态机、拼音状态机),与 fcitx5 前端共用。全部在 podman 容器里构建和测试。

## 两个引擎,两个组件文件

IBus 的引擎是 `ibus-daemon` 启动的独立进程,同一时间只有一个当前引擎,所以拼音和语音在同一个进程里、共用一个会话。
一个可执行文件提供两个引擎,用 `--engine` 选,各有自己的组件文件,可以分开安装:

| 引擎 | 组件文件 | 行为 |
| --- | --- | --- |
| `pinshuo`(拼说) | `pinshuo.xml`(安装组件 `pinyin`) | 拼音加语音 |
| `pinshuo-voice`(拼说语音) | `pinshuo-voice.xml`(安装组件 `voice`) | 只有语音;其余按键全部放行(返回 FALSE),不影响正常输入 |

安装组件:`common`(引擎程序和 `libpinshuo_core.so`)、`pinyin`、`voice`。后两个的包依赖 `common`。
两个组件文件的 `<icon>` 写装好的图标的绝对路径(`share/icons/hicolor/scalable/apps/pinshuo.svg`,源文件 `common/icons/pinshuo.svg`,属 `common` 组件)。

`cmake --install <构建目录> --component common|pinyin|voice`;已在容器里核对三个组件各自装出的文件。

**发行包**(RPM):`pinshuo-ibus-common`、`pinshuo-ibus-pinyin`、`pinshuo-ibus-voice`,依赖关系同上;`voice` 和 `pinyin` 建议(Suggests)`pinshuo-ui`(界面辅助进程,另一个包,见 `frontends/ui/README.md`;两个前端共用它)。
构建:`cmake -S frontends/ibus -B build -DCMAKE_INSTALL_PREFIX=/usr -DCMAKE_BUILD_TYPE=Release && cmake --build build && (cd build && cpack)`。包没有签名,发行前要签。DEB:`cpack -G DEB`,配置时要给 `-DPINSHUO_PACKAGE_MAINTAINER="名字 <邮箱>"`;检查见 `frontends/common/tests/package-deb.sh ibus`(Debian 13 容器)。
`bash frontends/ibus/tests/run-in-container.sh package` 构建、检查,并按"只装语音、加装拼音、卸掉拼音、只装拼音"安装:每一步起真实 `ibus-daemon`,让它按装好的组件文件拉起装好的引擎进程,跑场景。

## 语音在 IBus 上不是全局的

这是 IBus 的限制,不是实现的缺口(决策 0004 第 5 条,有运行验证):守护进程只把键发给当前输入上下文的当前引擎,引擎不能注册自己的全局热键。
所以语音只在拼说或拼说语音是当前引擎时可用,换成别的 IBus 输入法,语音就没有入口。需要全局语音的用户用 fcitx5。

另一个观察,有源码依据:`SetEngine`(给单个输入上下文设引擎)在 `use-global-engine` 开启时被守护进程拒绝(`bus/inputcontext.c` 的 `_ic_set_engine`),
而全局引擎是默认模式,所以测试用 `SetGlobalEngine`。关掉全局引擎的用户走每个上下文各自的引擎,这条路径没有测试。

## 行为

- 热键:默认右 Alt,`PINSHUO_VOICE_KEY` 或配置文件 `~/.config/pinshuo/voice-key`(设置面板"快捷键"页写它)覆盖,环境变量优先(IBus 的键名,如 `Shift_R`),引擎启动时读一次,之后每次按键最多隔一秒再看一眼,所以设置面板里改了键不用重启(环境变量要重启引擎才变);按下 `SpeechPress`,松开 `SpeechRelease`,结果经 `SessionEvents` 上屏。点按不闪(150 ms)、出错有短提示、Esc 取消,与 fcitx5 一致(同一个 `VoiceController`)。
- 拼音:字母开始组合,空格和数字 1 到 5 选词,其余有虚拟键的键交给 Gateway;候选表只放 Gateway 给的一页。带 Shift、Ctrl、Alt、Super 的键交还应用。拼音组合中语音键交还应用。
- 会话:一个引擎实例一个会话;失焦、停用时拼音先 `PinyinReset` 再放手,语音停掉事件流并放手,最后一个放手的 `CloseSession`。
- 地址:`PINSHUO_GATEWAY_ADDR` 只接受 `unix:/绝对路径` 和 `127.0.0.1:端口`,缺失或无效时引擎不启动。守护进程启动引擎时把自己的环境传给它,所以要在启动 `ibus-daemon` 的环境里设这个变量。
- 界面辅助进程:语音面板在辅助进程能覆盖显示时画在它里面,否则画在预编辑里(环境变量见 `../common/README.md`)。引擎进程由 `ibus-daemon` 拉起,继承守护进程的环境,拉起辅助进程需要守护进程环境里有图形会话变量(`WAYLAND_DISPLAY`、`DISPLAY`),没有时退回预编辑。
- 日志只写方法名、错误码和状态,不写识别文字和拼音。

## 测试

```
bash frontends/ibus/tests/run-in-container.sh
```

每个场景起一个临时的 `ibus-daemon`(`dbus-run-session` 提供会话总线)和一个假 Gateway,引擎进程由守护进程按组件文件启动;不碰宿主的桌面会话。`tests/ibus-harness.cpp` 扮演应用:创建输入上下文、设全局引擎、发按键,记录引擎发回的上屏、预编辑和候选表信号,断言它们和 Gateway 收到的请求。

12 个场景:`voice-hold-release`、`voice-pass-through`(对其余按键放行、不碰 Gateway,带"引擎确实在线"的对照)、`voice-tap`、`voice-cancel`、`pinyin-compose`、`pinyin-blocks-voice`、`focus-out`(`PinyinReset` 先于 `CloseSession`)、`shared-session`(先语音后拼音只 `OpenSession` 一次)、`voice-ui-panel`(假辅助进程在默认 socket 上,语音面板不占预编辑)、多引擎选择卡的 `voice-choice-keys`(拼说引擎里,选择卡打开时数字、方向、Tab、Enter 归语音、字母不进拼音、修饰键放行)、`voice-choice-esc`(Esc 取消)、`voice-choice-ui`(假辅助进程报告鼠标点第 2 项,发出 CONFIRM)。
多引擎的键由 `engine_process_key_event` 先接住:选择卡打开时键盘归语音,修饰键交还应用,其余键按下时处理、抬起时吞掉。键值映射 `choiceKeyFromKeysym` 在 common 里,这里用 `static_assert` 核对 `IBUS_KEY_*` 与之同值。IBus 的选择卡没有候选表,鼠标点选只在辅助进程画着选择卡时有效(预编辑里没有可点的东西)。
对引擎做了两次变异检查,都被测试发现:语音引擎也创建拼音状态机;失焦不放手会话。

退出码:全部通过 0,有失败 1(跑完全部场景再返回);容器或构建失败返回对应的非零码。

没有验证的:真实应用里连续输入、与 IBus 切换键和面板的交互、Wayland 下的焦点、关闭全局引擎的模式。

## `experiment/`:按键分发试验

最早的运行试验(决策 0004):一个直通引擎,验证"键只发给当前引擎"和"直通不吞键"。真正的引擎测试已经覆盖这些,试验留作记录。

```
bash frontends/ibus/experiment/run-in-container.sh
```
