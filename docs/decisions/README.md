# 决策记录

一个决定一个文件,文件名 `NNNN-短名.md`,编号递增,写完不改。要推翻时,新建一份并在旧文件顶部标注"已被 NNNN 取代"。

每份记录包含:背景、决定、后果(包括放弃了什么)。

| 编号 | 标题 |
| --- | --- |
| [0001](0001-native-frontend-gateway-containers.md) | 原生前端、Gateway 与容器后端 |
| [0002](0002-grpc-transport.md) | 传输方式:gRPC(提议) |
| [0003](0003-language-backend-layout-and-source.md) | 语言、后端布局与代码来源 |
| [0004](0004-frontend-split-voice-pinyin-fcitx5-ibus.md) | 前端拆分:语音与拼音可分开安装,fcitx5 与 IBus 都适配(已接受) |
| [0005](0005-ui-qt-quick-helper-process.md) | 候选窗与语音面板的界面:Qt Quick 辅助进程 |
| [0006](0006-ui-helper-rust-and-ui-protocol.md) | 界面辅助进程:用 Rust 实现,契约是 protocol/ui |
| [0007](0007-multi-engine-speech.md) | 多引擎语音:同时识别,一致就合并,不一致让用户选 |
| [0008](0008-vocabulary-and-voice-correction.md) | 词表:热词和语音修正与引擎无关,Gateway 本地替换,再下发给能用的后端 |
| [0009](0009-multi-pinyin-provider-aggregation.md) | 多拼音后端:同时询问,按名次融合,首位锚定 |
| [0010](0010-wanxiang-pinyin-provider.md) | 万象拼音后端:librime 驱动万象方案,容器运行 |
| [0011](0011-system-tray-status.md) | 系统托盘显示 Gateway 和后端状态 |
| [0014](0014-multi-pinyin-visible-participation.md) | 多拼音后端的前端呈现:谁给出了候选、谁在参与、优选为什么是它 |
| [0015](0015-windows-tsf-thin-dll-and-proxy.md) | Windows 前端:薄 TSF DLL 加代理进程 |
| [0016](0016-windows-frontend-in-rust.md) | Windows 前端改用 Rust,淘汰其 C++ 实现 |
| [0017](0017-wanxiang-ffi-in-rust.md) | 万象后端去掉 C 垫片,Rust 直接调 librime 的函数表 |
| [0018](0018-multi-pinyin-coverage-first-and-progressive-pages.md) | 多拼音后端的排序:覆盖度优先、多数一致,逐页异步整合 |
| [0020](0020-remaining-cpp-plan.md) | 剩余的 C++:fcitx5 保留薄壳,其余改成 Rust |
| [0021](0021-segmented-streaming-composition.md) | 分段流式输入:按键不等应答,待定段可随机回到任意位置修改(提议) |
| [0022](0022-input-context-rerank.md) | 输入上下文:前端报告程序和光标前的文字,Gateway 本地给候选重排 |
| [0023](0023-engine-declaration-annotations.md) | 引擎声明改成版本加标签和注解,并新增后端校验程序 |
| [0024](0024-windows-installer-nsis-not-msix.md) | Windows 发行用 NSIS 安装器,不做 MSIX:包外进程加载不了包里的 TSF DLL,注册也进不了真实的 HKLM |
| [0025](0025-pinyin-engine-preference.md) | 拼音后端的偏好:设置面板里动态启用、禁用,照搬语音的做法 |
| [0026](0026-backend-resource-usage.md) | 后端自报资源占用(CPU、内存、数据目录),Gateway 折算后在托盘面板显示 |
| [0027](0027-speech-majority-default.md) | 多引擎语音:多数一致时默认选多数、倒计时缩短,选择卡折叠成一行,动方向键再展开 |
| [0029](0029-backend-auto-discovery.md) | 后端自动登记:扫描套接字目录,按后端声明的优先级生成引擎列表,配置可覆盖 |
| [0028](0028-pick-lane-while-recognizing.md) | 多引擎语音:识别还在进行时点对比面板的一路,立即选用它此刻的文字 |
| [0030](0030-reopen-last-choice.md) | 多引擎语音:双击录音键,重新打开上一次的对比面板再选一次(只插入新文字,不删旧的) |
| [0031](0031-open-source-pinyin-samples.md) | 开源拼音输入法样例:雾凇、白霜做成万象后端的实例,青简和 libime 各做成独立工作区里的原型 |
| [0032](0032-speech-slot-voting.md) | 多引擎语音:同音归并、按槽位对齐和投票、倒计时按不确定度;评测语料默认关闭 |
| [0033](0033-key-batch.md) | 批量按键 `more_keys`:给评测和压测用,特性 `key-batch` 门控,只允许字母和撇号 |
| [0034](0034-backend-call-traffic.md) | Gateway 量每个后端的调用统计(吞吐、延迟、出错、超时、放弃、在途),托盘面板显示;后端不用改 |
| [0035](0035-backend-periodic-rescan.md) | 后端周期重扫:登记只增不减,引擎列表按登记动态生成,写了的列表保留(部分取代 0029) |
| [0036](0036-fuzzy-hotword-correction.md) | 热词的读音模糊匹配:Gateway 本地把读起来像热词的片段改回热词(默认关闭);LLM 受限纠错暂不做 |
| [0037](0037-pinyin-personal-lexicon.md) | 个人拼音词库:Gateway 学习用户明确选过的词,给多拼音后端的候选重排和补词;分词、整句等只记选项 |
| [0038](0038-cli-file-channel.md) | 命令行 `pinshuo`:读写设置和词表文件管理热词、术语、设置;读写规则收进 `pinshuo-config` 库;引擎启停暂不做;Skill 放在本仓库 |
| [0039](0039-pinyin-engine-profiles.md) | 拼音引擎方案:设置面板里五个内置方案一键换一组引擎,卡片写实验数据和缺哪几路,缺的也能选;链接到按系统语言选的文档 |
| [0040](0040-repeated-diff-shown-once.md) | 选择卡:各引擎读法完全相同的重复差异只展示一次,"N 处不同"按不同的读法数;Gateway 的字符级处数不动 |
| [0041](0041-admin-service.md) | 管理服务 `AdminService`:命令行经 Gateway 改运行中的个人拼音词库(不用停 Gateway),连不上再改文件;引擎启停以后加在这里 |
| [0042](0042-lexicon-on-by-default.md) | 个人拼音词库默认打开:只在两个及以上拼音后端时学习、写文件,单后端时什么也不做;`lexicon = false` 关闭(改写 0037 的默认值) |
| [0043](0043-settings-vocabulary-page.md) | 设置面板加"词表"页:直接读写词表文件,界面辅助进程依赖 pinshuo-config |
| [0044](0044-lexicon-sentence-correction.md) | 个人词库的整句修正:在投票得到的句子上把词库里的写法替进去,作为紧跟其后的候选;分数过首位阈值才排第一;`lexicon_correct` 开关,缺省打开 |
| [0045](0045-gateway-owns-microphone.md) | Gateway 统一采集麦克风,经 `SpeechAudio` 双向流推给声明了 `audio-input` 的后端,缓存按下以来的音频供后端重试时重发(已接受;改写 0007 的各引擎自读麦克风) |
| [0046](0046-panel-input-auto-chunk.md) | 面板输入:设置项 `pinyin-input=panel` 打开 0021 的流式模式并自动按字切块(本地音节切分,一个字对一个音节),点分段条上的一个字把它隔出来、左右锁定,只改这一块;默认 `classic`(提议,补充 0021) |
| [0047](0047-prefix-candidate-batches.md) | 面板输入:选中只吃前缀的候选时按消耗的字母数拆段,左段锁定、剩下的字母另起一段继续解析,确认过的段后面再打字另起新段;协议 `PinyinSegmentResolved` 加可选字段 `consumed`,Gateway 放开前缀候选,前端按字数和音节数后备推断(提议,补充 0021、0046) |
| [0048](0048-gateway-mounts-audio-socket-by-default.md) | `deploy/pinshuo.sh` 默认把宿主机音频 socket 挂给 Gateway(有才挂),`PINSHUO_AUDIO_INPUT=0` 才不挂;`up` 和 `restart-asr` 在识别容器已是 `--audio-input` 而 Gateway 没挂时警告(已接受,补充 0045) |
| [0049](0049-ingest-pull-export.md) | 决策事件导出:Gateway 把"一次决策"(拼音选词、语音选定、退格更正)记进内存有界环形缓冲,经单独监听上的 gRPC `ExportService.Pull` 由收集服务来取,不主动推送;开启即视为同意,密码框不记;这一期收集服务与 Gateway 同机(改写 0001 第 5 条、补全 0002) |
| [0050](0050-records-center.md) | 记录中心 `records/`:Rust 只读 API 加 React 统计页面,只读收集服务的事件文件,按天统计输入(拼音字母数、语音段数)和输出(上屏字数),合并撤销和重选更正,API 只给计数不给文字;补充 0049 里"页面不在本仓库" |
| [0051](0051-scheduled-engine-restart.md) | 引擎定时重启:引擎容器用监督程序 `pinshuo-init` 做 PID 1,经 `<id>.ctl` 控制 socket 只重启引擎进程;Gateway 读设置目录里用户设的固定时刻(本地时间),到点逐个重启并等恢复;管理服务加 `EngineList`、`EngineRestart`(提议,补充 0041、0043) |
