# 0013 讯飞后端:拼音和语音合在一个容器里,从 kimpanel 读候选

状态:已接受(2026-12-08)。不推翻前面的决定;按 0001 和 0003 在已有的讯飞语音容器上加拼音能力,按 0009 通过 `pinyin_engines` 接入 Gateway。拼音一侧的结构照 0012(搜狗),候选的读法不同。

## 背景

用户要把讯飞输入法的拼音接进来,作为一个拼音提供者。语音侧已经有 `backends/asr/services/xunfei`:容器里用官方 Linux 讯飞输入法(`com.iflytek.iflyime` 2.0.51)的语音功能,运行时镜像 `localhost/taijie-xunfei-runtime:2.0.51`。

讯飞输入法没有公开的拼音接口,这里指的是官方 Linux 客户端,不是讯飞开放平台的云端接口。它和搜狗一样是 fcitx4 插件,专有软件,安装包不能进入本仓库。和搜狗不同的是:搜狗的候选只画在自己的窗口里,讯飞的 fcitx4 插件把预编辑和候选表通过 kimpanel 协议(DBus)发给输入法面板。语音桥接已经注册了 `org.kde.impanel`(为了读语音按钮的状态),所以这条路是现成的。

2026-12-08 在运行时镜像里实测:fcitx 看到会话 dbus 上有 `org.kde.impanel` 后,每个按键都发出 `UpdatePreeditText`、`UpdateLookupTable`(5 个候选一页,带是否有上一页和下一页)、`ShowPreedit`、`ShowLookupTable`;`Next` 和 `Prior` 翻页,数字键选词上屏,部分选词后预编辑变成"已选文字加剩余拼音"。

这个决定的第一版把拼音做成独立的后端(`xunfei-pinyin`,另一个容器、另一个 socket、`network_mode: none`)。用户随后要求合成一个容器,本文按合并后的设计重写;独立版从未提交过。

## 决定

1. **一个容器、一个后端、一套讯飞输入法实例。**
   - 后端 id、socket、容器、compose 服务、镜像名都沿用语音后端原来的:`xunfei`、`xunfei.sock`、`pinshuo-asr-xunfei`、`asr-xunfei`、`pinshuo-backend-asr-xunfei:local`,所以已经在用的部署和 Gateway 配置不用改,只需要把 `xunfei` 加进 `pinyin_engines`。
   - 声明 `CAPABILITY_PINYIN` 和 `CAPABILITY_SPEECH`,`engine_exclusive = true`(0007 的语义:共用一个引擎,同一时间只有一个会话)。
   - 新 crate `backends/xunfei`(`pinshuo-backend-xunfei`)替代容器里的 `pinshuo-backend-asr`:语音和 `SetVocabulary` 原样交给 `pinshuo-backend-asr` 的 `Service`,拼音由本 crate 的 `engine.rs` 和 `bridge.rs` 处理。二进制在容器里装成 `/usr/local/bin/pinshuo-backend-asr`,命令行是语音适配后端的超集,所以入口脚本 `entrypoint.sh` 不用改。
   - 不再保留单独的拼音容器:两个容器各带一套讯飞输入法,占内存,而且两套各自学习选词。

2. **服务和桥接各加一块拼音。**
   - `container_bridge.py` 的输入框有拼音模式:提交串取为上屏文字,没处理的按键以按键文字到达;读候选走 kimpanel 四个信号;常驻 `xdotool -` 发键。语音模式保持原来的文本变化路径。桥接在 `ready` 之前先预热一次拼音。
   - `xunfei_service.py` 多一个 `pinyin` 方法:请求 `{"method":"pinyin","line":<行协议>}`,应答 `result.line`;`status` 的 `features` 多一项 `pinyin`。拼音请求一次处理一个。
   - 后端在启动时等服务就绪(`status` 里要有 `pinyin` 这项,没有说明镜像里的服务脚本太旧),然后挂上拼音。每次按键读前 N 页候选(`--pages`,默认 2 页、10 个)。选第 i 个候选 = 翻页 i/5 次再按数字 i%5+1(与 0012 相同)。
   - 等稳定用事件驱动:发完按键后收到第一个事件再静默 20 毫秒;没有事件最多等 120 毫秒。F24 一类的"栅栏键"试过,讯飞会因它重发候选表,键到达输入框也很晚,没有采用。

3. **谁占着输入法由服务裁决。**
   - 语音占着时,拼音请求被服务以 `speech_busy` 拒绝;后端把它当作"按键没有处理",不改健康状态。
   - 拼音正在组合时按下语音,服务返回 `pinyin_busy`,语音适配后端翻译成 `ENGINE_HELD_BY_PINYIN`(`asr/src/service.rs` 的 `refusal()` 里加一行)。
   - 拼音超过 120 秒没有请求,视为被放弃,按下语音前先取消它的组合;拼音的连接断开时同样取消。
   - 部分选词、`consumed_lens`、单输入上下文的做法照 0010、0012:拆出已选文字作为上屏,`RESET` 后用一次 `KEYS` 请求重放剩余字母;另一个会话按键时先 `RESET`。

4. **编排与隐私。**
   - 容器需要网络:语音要连讯飞云,所以不用 `network_mode: none`。`deploy/compose.yaml` 去掉 `xunfei-pinyin` 服务;`deploy/gateway.example.toml` 给出把 `xunfei` 写进 `pinyin_engines` 的示例。`deploy/gateway.toml` 是否启用拼音由用户决定。
   - 抓包(2026-12-08,容器有网络):讯飞输入法首次打字时向 `ossp.voicecloud.cn:80` 发一个 118 字节的 HTTP POST(不透明的二进制 protobuf,看不到明文拼音),此后每个按键都没有网络流量。独立拼音版靠 `network_mode: none` 挡掉了这个请求;合并后不再能挡,这是合并的代价之一。
   - 拼音、预编辑、候选、上屏文字和识别文字不写进后端日志。桥接只有设了 `PINSHUO_XUNFEI_TRACE=1` 才把收到的拼音事件写到标准错误,仅用于排查。

## 后果

- **放弃了:**
  - 拼音一侧的"不联网":拼音和语音在同一个容器里,网络只能整体开。
  - 拼音和语音同时用:共用一套输入法,互斥。语音时敲拼音没有处理;拼音组合中按语音被拒绝。
  - 全表候选。每次按键只读前 N 页,读得越多越慢。
  - 多会话同时组合,以及部分选词后的上下文联想和退格撤销选词(和 0010、0012 相同)。
  - 学习结果的持久化。讯飞学到的选词和配置在 `/root/.config/iflytek`,随容器删除而丢失。
- **要付出:**
  - 依赖讯飞插件继续走 kimpanel、`Next`/`Prior` 继续翻页。升级讯飞版本后要重新验证。
  - 一个与 `backends/sogou` 近乎重复的拼音协议层。两处几乎一样,以后改一处要想到改另一处;抽公共库留作后续,以免动已经验证过的搜狗后端。
  - 镜像里的 `xunfei_service.py` 和 `container_bridge.py` 与后端要一起更新;后端发现服务没有 `pinyin` 特性时,拼音一侧报失败,语音不受影响。
- **验证情况:**
  - `cargo test -p pinshuo-backend-xunfei --locked`:单元测试和 gRPC 契约测试(脚本化的假拼音桥接、假讯飞服务 socket)。
  - 合并后的容器镜像在本机构建并启动(约 3 秒就绪),`smoke_live` 冒烟通过(打字、选词、部分选词、Esc、空格),最慢一次请求约 163 毫秒;用服务 socket 手工验证了 `pinyin_busy`、`speech_busy`、`RESET` 之后再按语音、语音结束后拼音可用,语音按下再松开得到 `no_speech`(没有说话)。
  - 桥接的延迟:读 1 页约 25 毫秒,2 页约 70 毫秒,3 页约 95 毫秒。
  - **未验证:** 经 Gateway 的端到端打字和 `ENGINE_HELD_BY_PINYIN` 在前端的表现;与 `backends/doubao`、`backends/wanxiang`、`backends/sogou` 组成多拼音融合(独立版做过隔离 Gateway 的融合试验,合并版没有重做);有人真正说话时的语音识别结果;fcitx5 或 IBus 前端里的实际打字;长时间运行的稳定性。
