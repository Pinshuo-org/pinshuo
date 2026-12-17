# 0045 Gateway 统一采集麦克风,经 `SpeechAudio` 把音频推给后端

状态:已接受(2026-12-16)。改写 0007 里"各识别服务各管各的麦克风读取"的做法,并改写 `AGENTS.md` 和 `protocol/engine/README.md` 里"音频不经过前端和 Gateway / 这份契约"的约定。协议和 Gateway 一侧的实现已经做完(见后果),各后端的实现:asr(本地模型)、搜狗、豆包(后两者在 `pinshuo-ime-adapters`;豆包没有无响应重试,只做写入虚拟麦克风和松开前放完)都有 `--audio-input` 开关(缺省关闭,不影响旧部署),见后果。

## 背景

现在每个语音引擎自己读麦克风:四个 asr 容器(sensevoice、funasr、azure、qwen)和搜狗容器各挂一份宿主机的 PulseAudio 套接字,豆包、讯飞走各自的路。Gateway 只发 `SpeechPress`、`SpeechRelease`,轮询文字,另外为音量条在每个 asr 后端里再起一个 `parec`(`backends/asr/src/level.rs`)。0007 当时接受了这个代价:"多个引擎同时读麦克风"。

这带来三个实际问题:

1. **重试补不回音频。** 搜狗的语音助手(Wine 里的 Electron)直接读系统麦克风,偶尔在开始录音后 0.1 到 1.3 秒内报"连不上识别服务器"(`sdkCode:-1000`)。后端现在的做法是松开再按下热键重新录音(`backends/sogou/src/speech.rs` 的 `drive_retry`),失败之前说的那一段、加上探测和退避的时间(约 1 到 2 秒)就丢了,用户得重说。后端碰不到音频,所以补不了。`wine/NOTES.md` 把它记成了已知限制。
2. **Gateway 以后想对音频做事情,没有入口。** 比如 VAD、降噪、增益、录音回放、同一段音频喂给多个引擎做对比评测、说话前后的预录。音频在各个容器里,Gateway 看不到。
3. **每个引擎各读一遍。** 多引擎并存时(0007)同一个麦克风被读 N 次,电平又被读一次;每个容器都要挂宿主机的音频套接字。

## 决定

1. **改成 Gateway 统一采集麦克风。** 一次按住只有一条采集,Gateway 把音频缓存在内存里,并按引擎推送。原先"音频不经过 Gateway"的约定改写,但不是一刀切(见第 2 条)。
2. **新增可选特性 `audio-input`(修订号 1,要求 `speech`)和 RPC `SpeechAudio`,引擎协议 `minor` 3 → 4。** 声明了它的后端只用 Gateway 推来的音频,不再自己读麦克风;没声明的后端(例如豆包)完全不变,仍然自己读。协议只增不改,`major` 不变,旧 Gateway 连新后端、新 Gateway 连旧后端都照常工作。
3. **`SpeechAudio` 是每个语音会话一条的双向流**(正文在 `protocol/engine/engine.proto` 的"音频输入"一节):
   - Gateway → 后端:`open`(会话 id、格式、起始偏移),按顺序的 `chunk`(字节偏移加 PCM),松开时的 `end`(总字节数)。
   - 后端 → Gateway:`replay{from_offset}`,要求从缓存里从某个偏移起重发,然后接着发实时的。
   - 格式固定一种:16 kHz、s16le、单声道(`AUDIO_FORMAT_PCM_S16LE_16K_MONO`)。这和现有识别服务的 `SAMPLE_RATE = 16000` 一致。以后要别的格式就加枚举值。
   - 偏移是会话内的字节偏移,0 是按下的那一刻,只增不减。后端以偏移为准,不按到达顺序拼接,所以重发不会重复拼进去。
   - 顺序:Gateway 在 `SpeechPress` 成功之后打开流;松开时先发 `end`,再调 `SpeechRelease`。
4. **缓存与重发(这是解决问题 1 的关键)。** Gateway 在内存里保留会话从按下起的音频,到会话结束(ack、cancel、no_speech)为止,上限 `[gateway] speech_audio_max_secs`(默认 60 秒,约 1.9 MB)。后端的识别连接失败重试之后,发 `replay{from_offset: 0}`,Gateway 把之前说过的整段重发,再接上实时音频。要求的偏移早于缓存时,Gateway 从缓存里最早的位置发,`chunk.offset` 自然大于要求的偏移,后端不需要回执。这相当于"重试成功时,中断当前内容,把之前累积的语音发过去"。
5. **采集源可插拔,第一期只做命令源。** Gateway 内部抽象一个音频来源,第一期实现是子进程(默认 `parec --raw --format=s16le --rate=16000 --channels=1 --latency-msec=20`,可以在 `[gateway]` 里换命令),方式和现在 `level.rs` 读电平一样。前端经客户端协议上传音频(给 Windows、macOS 前端)留给以后的决策,这里不做。
6. **采集失败不静默回退。** 有声明了 `audio-input` 的引擎在场、而采集起不来时,那一路的语音是不可用(`ENGINE_UNAVAILABLE`),多引擎里按 0007 的规则只算那一路失败。不让引擎悄悄去读别的麦克风,否则同一次按住会有两路不同步的音频。
7. **电平改在 Gateway 算。** 采集到的每块音频算一次峰值,经现有的客户端协议 `SpeechLevel` 事件给界面;`speech-level` 特性保留给仍自己读麦克风的后端。以后 asr 后端声明 `audio-input` 之后,可以删掉它里面的 `parec` 电平读者。这一步放在实现阶段。
8. **隐私:** 音频只在内存里,不落盘,不写日志(日志只记字节数、偏移、时长和错误码),不进评测语料(0032 的评测语料例外只覆盖识别文字,不覆盖音频)。`SpeechAudioChunk.pcm` 在协议里标明是音频内容,不得保存或写入日志。录音回放这类功能以后要另写决策。

### 搜狗怎么用它(第二阶段,不在这份协议草案里实现)

搜狗语音助手只会读系统麦克风,收不了流。所以搜狗容器里要起一个私有的 PulseAudio(null-sink 加它的 monitor 作虚拟麦克风),语音助手的 `PULSE_SOURCE` 指向这个虚拟麦克风;后端把 Gateway 推来的 `chunk` 按偏移写进 null-sink。搜狗容器因此不用再挂宿主机的音频套接字。重试时:`drive_retry` 检测到 -1000 并松开再按下热键之后,发 `replay{from_offset: 0}`,把缓存的音频(按下以来的全部)灌进虚拟麦克风,再接上实时音频。松开之后才发现失败的情况(按得很短)也可以同样补发一次,不再按无语音处理。

## 后果

- **这批改动里已经有的:** `engine.proto` 的 `SpeechAudio` 和相关消息;特性登记表 `features.md`;`pinshuo-proto` 里的 `feature::AUDIO_INPUT`、依赖规则(要求 `speech`)和 `minor = 4`;冻结清单测试(新 RPC、消息、字段、枚举值,以及"只有 `SpeechAudio` 是流式"的检查);所有 `EngineService` 实现(fake、asr、wanxiang、测试桩)的占位 `SpeechAudio`,返回 `UNIMPLEMENTED`(`pinshuo_proto::speech_audio_unimplemented`)。`pinshuo-proto` 因此多了对 `tokio-stream` 的正式依赖。
- **Gateway 一侧已经实现(2026-12-16):** `gateway/src/audio.rs`(采集子进程、带上限的内存缓冲、每个引擎一个推送任务、`replay` 处理、电平)和它在单引擎、多引擎两条路径里的接入。
  - 按下:有声明了 `audio-input` 的引擎在场就先起采集,再按下引擎;按下成功后给它开 `SpeechAudio` 流。采集起不来:单引擎这一段不可用(不按下引擎),多引擎只让那些通道失败,其余通道照常。
  - 松开:先 `finish`(杀采集进程、读完管道、等每个推送任务把 `end` 发出去,总共最多约 2 秒),再调 `SpeechRelease`。
  - 电平:有 Gateway 采集时,电平事件直接从采集算,不再向后端取 `SpeechLevel`。
  - 配置:`[gateway] speech_audio_command`(缺省 `parec` 16 kHz s16le 单声道)、`speech_audio_max_secs`(缺省 60,范围 1 到 600),见 `deploy/gateway.example.toml`。
  - 测试:`gateway/tests/client_audio.rs`(真 Gateway 加真 gRPC 桩,7 个:顺序和 `end` 先于 `SpeechRelease`、`replay`、采集失败、未声明的引擎不受影响、电平、多引擎的两种情况)和 `audio.rs` 里的单元测试;`pinshuo-probe` 新增检查 S13、S14。
  - 已知不足:推送流中途被后端关掉后,Gateway 不会重新打开(协议允许,实现暂时没做);`pinshuo-probe` 的 S13(声明了 `audio-input` 的路径)还没有自动化测试对着真后端跑过,Gateway 的桩测试覆盖了同样的消息序列。
- **搜狗一侧已经实现(2026-12-16,在 `pinshuo-ime-adapters`,带 `--audio-input` 时生效,缺省不变):** 容器里起私有 PulseAudio(null-sink `pinshuo_mic`),语音助手读它的 monitor;
  后端按偏移整理 Gateway 推来的音频,用 `pacat` 以实时速度写进去;松开热键等音频放完;重试时先发 `replay{from_offset:0}` 再松开再按下热键,按下后从头放整段;
  热键松开之后才发现 -1000 也能救(再按下、重发、放完再松开)。测试:偏移整理和引擎状态机的单元测试、对着真 gRPC 服务的 `tests/speech_audio.rs`,以及一个对着真 `pacat` 的手动冒烟(`--ignored real_pacat`,在隔离的 PipeWire 上跑过:
  整段按实时速度放完、monitor 里录到整段、重发后又完整放了一遍)。**没有在容器里和真实的搜狗语音助手一起验证**:镜像里的 `pulseaudio` 包和起法、winepulse 是否选中虚拟麦克风、云端识别对这路音频的结果。
  这一侧要先把本仓库的改动提交并推送,adapters 才能把三个 pinshuo 依赖的 `rev` 升到新提交(它还一并需要给 adapters 里所有 `EngineService` 实现补上 `SpeechAudio` 的占位)。
- **共用部分(2026-12-16):** 三个后端共用 pinshuo 里的 `crates/pinshuo-audio-input`:`serve`(`SpeechAudio` 流的校验和分发,实现 `AudioStreamHandler` 即可)、`Assembler`(按偏移去重重排)、`AudioInput`(实时写进 PulseAudio null-sink 的虚拟麦克风,带 replay/resume/drain,搜狗和豆包用)。
- **asr 后端已经实现(带 `--audio-input` 时生效,缺省不变):** 后端把整理好的音频经识别服务新增的 JSON 行方法 `speech.audio`(base64,每条至多 3000 字节,另开一条连接专送)交给 sensevoice、funasr、qwen、azure 的 Python 服务,服务在 `ASR_AUDIO_INPUT=1` 时用 `PushRecorder` 代替 `parec`(Azure 的推流输入直接收)。声明 `audio-input` 时不再声明 `speech-level`(带 `--level-command` 同时设置会拒绝启动),容器不挂宿主机音频 socket。松开先等 `end` 之后的音频送完(`--audio-drain-max-ms`,缺省 3000)再发 `speech.release`。本地模型没有重发需求(识别在松开之后才开始)。测试:Rust 的 `tests/audio.rs`(假识别服务,6 条)、Python 的 `common/test_push_audio.py`(5 条)。没在真容器里跑过:真实 sherpa-onnx/funasr/qwen/Azure 对推送音频的识别、镜像构建、`deploy/pinshuo.sh` 的 `PINSHUO_AUDIO_INPUT=1`。
- **Gateway 镜像的采集(2026-12-16):** 镜像加了 `pulseaudio-utils`(只为 `parec`),`deploy/pinshuo.sh` 在 `PINSHUO_AUDIO_INPUT=1` 时把宿主机音频 socket 挂给 Gateway;采集命令仍是 `speech_audio_command`(缺省 `parec`)。已升级本机的 Gateway(14 个后端都重新连上)。
- **冒烟(2026-12-16):** 隔离的带 `--audio-input` 的 sensevoice 容器 + 进程内 Gateway(`gateway/tests/real_engine_audio.rs`,`--ignored`,用 `cat` 代替麦克风灌一段 espeak 合成语音):整段音频无损到达,最终文字与直接对同一份音频跑识别服务的 `transcribe` 完全一致。Gateway 容器里真实的 `parec` 采集麦克风、Sogou/Doubao 容器里的私有 PulseAudio 还没在真机上验证。
- **本机切换(2026-12-16):** sensevoice、funasr、azure 三个容器已用 `PINSHUO_AUDIO_INPUT=1 bash deploy/pinshuo.sh restart-asr ...` 换成 `--audio-input`(旧镜像留作 `:prev` 可回滚),Gateway 里都显示 `audio-input=1`、不再有 `speech-level`。各自对同一段合成语音的识别文字与直接跑服务的 `transcribe` 一致(funasr、sensevoice),azure 云端识别正常。Gateway 容器里的 `parec` 能从宿主机音频 socket 读到数据;真人对着麦克风说话的整条链路由你来确认。
- **本机全部切换(2026-12-16):** 在上面三个之外,qwen 和讯飞也换成 `--audio-input`(讯飞镜像新增 pulseaudio 和 `xunfei_service.py` 的虚拟麦克风,旧镜像留作 `:prev`),搜狗和豆包用 `:audio` 镜像重建(`PINSHUO_SOGOU_VIRTUAL_MIC=1` / `PINSHUO_DOUBAO_VIRTUAL_MIC=1`,不再挂宿主机 PulseAudio 套接字,旧镜像留作 `:before-audio-input`)。Gateway 日志里七个语音引擎都显示 `audio-input=1`。对着合成语音经 `gateway/tests/real_engine_audio.rs` 端到端:qwen、搜狗(Wine 的 winepulse 确实读了 `PULSE_SOURCE`)、豆包都识别出文字。讯飞在容器里输入完整(虚拟麦克风 monitor 上的音频与源文件逐段一致),但它的云端识别对这段合成语音不稳定:同一段音频即使绕过后端、直接用 pacat 写进虚拟麦克风,也约四分之一的次数返回 `no_speech`、文字也有出入,所以这不是推送链路的问题。真人说话、搜狗 -1000 的重放由使用者实测。
- **probe 认识 audio-input(2026-12-16):** 声明了 `audio-input` 的后端,`pinshuo-probe` 在按下之后当 Gateway 推一小段静音、松开前发 `end`,所以 S6 不再因为"没有音频"失败;另有 S13、S14 检查流本身。同时修了一处偏差:没声明电平(没有 `--level-command`)的 asr 后端和豆包后端,`SpeechLevel` 现在返回 UNIMPLEMENTED(之前是 ENGINE_UNAVAILABLE),S3 警告消失。这处修改在重建镜像后才生效,本机运行中的容器还是旧行为。
- **还没做:**豆包一侧见 `pinshuo-ime-adapters` 的说明;给 asr 的 `level.rs` 在全部部署都切换后删掉。
- **兼容:** 老后端不受影响。老 Gateway 不认识新特性,按"未知键忽略、不识别的修订号当作没声明"处理,所以带 `audio-input` 的新后端放在老 Gateway 下会没有音频,而它又不会自己读麦克风:部署时 Gateway 要先于这类后端升级。
- **Gateway 镜像要带音频采集能力。** 现在 Gateway 镜像从 `scratch` 起,只有 `glibc`、`libgcc`,没有 `parec`,也没有挂音频套接字。第一期要么往镜像里加一个很小的 PulseAudio 客户端(`pulseaudio-utils` 或 `pipewire-utils`)并挂套接字,要么单独起一个只做采集、经 Unix socket 把 PCM 交给 Gateway 的小容器。倾向后者,Gateway 镜像保持最小,但这是实现阶段才定的事,不在这个决策里写死。
- **麦克风变成"Gateway 所在机器的麦克风"。** 现在 Gateway、前端和后端容器都在同一台机器上,这没有问题。Gateway 以后如果部署在别的机器上,采集源就要换成"前端上传"那一种(见决定 5)。
- **延迟:** 多一跳(麦克风 → Gateway → 后端)。预计增加几十毫秒的缓冲,对按住说话的识别没有影响;对流式草稿的影响要在实现时量。
- **搜狗的未决风险:** 云端识别是否接受比实时更快的音频,没验证过。现在的实现按实时速度重发(不抢跑),重试后的延迟等于已经说过的时长;要抢跑,调大 `AudioConfig::bytes_per_sec` 并实测识别结果。
- **没有选择的做法:**
  - 后端自己缓存音频再重试。省得改 Gateway,但每个后端都得各写一份缓存和重放,Gateway 也还是看不到音频。
  - 让后端从 Gateway 拉音频(Gateway 做 gRPC 服务端)。方向和现有的"Gateway 是客户端、后端是服务端"相反,Gateway 要多开一个监听。
  - 单向的客户端流(没有反向的 `replay`)。后端要重发就得让 Gateway 另开一条新流,而 Gateway 不知道后端什么时候需要,只能靠轮询的结果间接触发,绕。
- **Gateway 的音频 socket 默认挂(2026-12-16,决策 0048):** `deploy/pinshuo.sh` 不再要求带 `PINSHUO_AUDIO_INPUT=1` 才给 Gateway 挂宿主机的音频 socket,有就挂;识别容器那一半的开关不变。
