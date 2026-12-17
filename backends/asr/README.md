# 语音适配后端(backends/asr)

把台阶输入法(taijie-ime)一族的识别服务按拼说的引擎协议(`protocol/engine`)暴露出来。一个进程接一个识别服务,只声明语音能力(特性 `feature.pinshuo.dev/speech`),不声明 `feature.pinshuo.dev/exclusive`。

四个识别服务(`sensevoice`、`funasr`、`qwen`、`azure`)都已容器化:一个容器里同时跑识别服务和适配后端(见下文"容器化的引擎"),不依赖宿主机上的 systemd 用户服务。适配后端二进制本身仍支持 `--socket` 接一个自己运行的识别服务(协议是 JSON 行),但仓库不再提供只含适配后端的镜像;要这样用,自己编译或在别的镜像里带上二进制。

已适配的服务:

| 引擎标识 | 服务名 | 说明 |
| --- | --- | --- |
| `sensevoice` | `local-asr-service` | 本地 SenseVoice(CPU),**已容器化** |
| `funasr` | `funasr-asr-service` | Fun-ASR-Nano(sherpa-onnx,CPU),**已容器化** |
| `azure` | `azure-speech-service` | Azure Speech SDK 流式识别,**已容器化**(音频上传到 Azure) |
| `qwen` | `qwen-asr-service` | Qwen3-ASR(ONNX,CPU),**已容器化** |


## 容器化的引擎

`sensevoice`、`funasr`、`qwen`、`azure` 共用一份 `services/Containerfile`,用构建参数 `ENGINE` 选引擎(`bash deploy/pinshuo.sh build asr-sensevoice|asr-funasr|asr-qwen|asr-azure`,`build asr` 全部构建),每个引擎一个镜像 `pinshuo-backend-asr-<引擎>:local`:

- 镜像里有适配后端、共用的识别服务基类和该引擎的识别服务脚本(`services/common/`、`services/<引擎>/`,复制自台阶输入法,来源和改动见 `services/README.md`)、Python 虚拟环境(依赖见 `services/<引擎>/requirements.txt`)和读麦克风用的 `parec`。
- **模型不进镜像**,只读挂到容器的 `/models`,目录用 `PINSHUO_<引擎大写>_MODEL_DIR` 指定,默认是宿主机上台阶输入法已有的模型:

  | 引擎 | 默认模型目录(`$XDG_DATA_HOME` 下) | 约大小 |
  | --- | --- | --- |
  | `sensevoice` | `local-asr-service/models/sense-voice`(`model.int8.onnx`、`tokens.txt`) | 228 MB |
  | `funasr` | `funasr-asr-service/models/funasr-nano-int8`(三个 `.int8.onnx` 加 `Qwen3-0.6B/` 分词文件) | 963 MB |
  | `qwen` | `qwen-asr-service/models/qwen3-asr-0.6b`(`onnx_models/` 加 `onnx_inference.py`、`tokenizer.json`) | 2.5 GB |

  Qwen 的推理代码 `onnx_inference.py` 属于模型目录,不在镜像里。
- **azure 没有模型,要的是密钥和词表**,都是运行时只读挂载,镜像里没有密钥:
  - 密钥目录 `PINSHUO_AZURE_CONFIG_DIR`(默认 `$XDG_CONFIG_HOME/azure-speech-service`,里面要有 `credentials.env`,内容是 `AZURE_SPEECH_KEY` 和 `AZURE_SPEECH_REGION`)挂到容器的 `$XDG_CONFIG_HOME/azure-speech-service`。挂的是目录不是单个文件,这样编辑器替换文件后容器里读到的是新的。
  - 词表目录 `PINSHUO_VOCABULARY_DIR`(默认 `$XDG_DATA_HOME/taijie-ime/vocabulary`)可选,挂到 `/vocabulary`,里面 `voice-terms/`、`hotwords/` 的词作为短语提示交给 Azure(最多 500 条);目录不存在就不挂,识别照常,只是没有短语表。Gateway 自己也读这份词表,并在连接上整表下发(`SetVocabulary`,适配后端用 `--vocabulary` 声明,转成识别服务的 `vocabulary.set`;入口脚本只对 azure 打开)。收到过 Gateway 的词表之后以它为准(空表也算),没收到过时仍读这个目录。`sensevoice`、`funasr`、`qwen` 的识别服务没有热词接口,不声明,词表对它们只有 Gateway 的本地替换(决策 0008)。
  - 这一路会把录音上传到 Azure,和宿主机上的 `azure-speech-service` 一样。
- 不再需要宿主机上对应的 `local-asr-service`、`funasr-asr-service`、`qwen-asr-service`、`azure-speech-service`;它们还在运行时只是多占内存(Qwen 约 3 GB),Azure 还会重复上传音频,可以停掉(这台机器上的 `funasr-asr-service`、`qwen-asr-service`、`azure-speech-service` 和 `xunfei-speech-service` 单元已在 2026-12-17 删除,`local-asr-service` 仍登记为临时、停用;单元登记在 fedora-service)。`deploy/pinshuo.sh up` 在模型文件(azure 是 `credentials.env`)存在时就启动这些引擎,不再检查宿主机 socket。

## 已知现象


## 运行

```bash
pinshuo-backend-asr --listen unix:/run/pinshuo/sensevoice.sock --engine-id sensevoice \
  --socket /run/user/1000/local-asr-service/api.sock \
  --level-command "parec --raw --format=s16le --rate=8000 --channels=1 --latency-msec=40"
```

`--level-command` 可选;设置后能力声明里有 `feature.pinshuo.dev/speech-level` 特性,Gateway 会推输入电平(只算音量,不保存音频)。

### 音频由 Gateway 推来(`--audio-input`,决策 0045)

加 `--audio-input` 后,后端声明 `feature.pinshuo.dev/audio-input`:麦克风由 Gateway 统一采集,经 `SpeechAudio` 流把每段语音的音频推给后端,
后端按字节偏移整理(去重、重排,空洞等 500 ms 后跳过),用识别服务的 `speech.audio` 方法(JSON 行里带 base64,每条至多 3000 字节)按序送进去。
识别服务不再用 `parec` 录麦克风(`ASR_AUDIO_INPUT=1` 时用 `PushRecorder`;容器入口脚本看到 `--audio-input` 会自己设),
所以容器**不需要挂宿主机的 PulseAudio socket**;输入电平由 Gateway 从同一份音频算,不能再带 `--level-command`(同时设置会启动失败)。

- 松开要等音频送完:`SpeechRelease` 到达后,后端等到 `end` 之后的音频全部送进识别服务(上限 `--audio-drain-max-ms`,默认 3000)才对服务发 `speech.release`;
  整个会话里 Gateway 从没打开过音频流时不等(旧 Gateway:识别服务收不到音频,会报 `no_audio` 失败)。**先升级 Gateway,再给容器加 `--audio-input`。**
- 本地模型不需要重发(`replay`):识别在松开后才开始,不存在"云端连不上、重新录音"的情形。
- 适用 sensevoice、funasr、qwen、azure(Azure 的推流输入直接收这份音频)和讯飞。讯飞的识别客户端自己读系统麦克风,收不了流,所以讯飞容器里起私有的 PulseAudio 当虚拟麦克风(null-sink `pinshuo_mic`,
  `xunfei_service.py` 的 `start_virtual_mic`),`speech.audio` 的音频由 `pacat` 按实时速度写进去;松开时先等这一段放完再通知桥接。容器同样不挂宿主机音频 socket。镜像要含 pulseaudio(私有仓库 pinshuo-ime-adapters 的 Containerfile 已装)。
- 识别服务的 `speech.audio` 只认会话号,不认连接;松开之后的音频被拒绝(`unknown_session`)。
容器和编排见 `services/` 与 `deploy/pinshuo.sh`(`bash deploy/pinshuo.sh build asr`,`up` 会为每个模型齐全的引擎起一个容器)。容器里的入口脚本会替你补上 `--socket`。

## 行为

- 每次语音会话占一条到识别服务的连接(识别服务的会话属于连接,断开即取消)。
- 识别服务的错误映射:`speech_busy` → `ENGINE_HELD_BY_SPEECH`,`unknown_session` → `UNKNOWN_SESSION`,`final_not_ready` → `FINAL_NOT_READY`,`recognition_failed` 和其他 → `ENGINE_UNAVAILABLE`。
- 健康:识别服务的 `status.state` 为 ready 是就绪,starting 是启动中,socket 连不上是 `DEPENDENCY_MISSING`。
- 拼音 RPC 返回 gRPC `UNIMPLEMENTED`。
- 多个引擎怎么合并、怎么选,见 `docs/decisions/0007-multi-engine-speech.md`。

## 测试

```bash
cargo test -p pinshuo-backend-asr
```

用假 JSON 服务测协议部分(10 个)。真实识别服务只验证了测试机上运行的那几个,没有运行的(Qwen)没有端到端验证。
