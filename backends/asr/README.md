# 语音适配后端(backends/asr)

把台阶输入法(taijie-ime)一族的识别服务按拼说的引擎协议(`protocol/engine`)暴露出来。一个进程接一个识别服务,只声明语音能力,`engine_exclusive=false`。

五个识别服务(`sensevoice`、`funasr`、`qwen`、`azure`、`xunfei`)都已容器化:一个容器里同时跑识别服务和适配后端(见下文"容器化的引擎"),不依赖宿主机上的 systemd 用户服务。适配后端二进制本身仍支持 `--socket` 接一个自己运行的识别服务(协议是 JSON 行),但仓库不再提供只含适配后端的镜像;要这样用,自己编译或在别的镜像里带上二进制。

已适配的服务:

| 引擎标识 | 服务名 | 说明 |
| --- | --- | --- |
| `sensevoice` | `local-asr-service` | 本地 SenseVoice(CPU),**已容器化** |
| `funasr` | `funasr-asr-service` | Fun-ASR-Nano(sherpa-onnx,CPU),**已容器化** |
| `azure` | `azure-speech-service` | Azure Speech SDK 流式识别,**已容器化**(音频上传到 Azure) |
| `xunfei` | `xunfei-speech-service` | 讯飞官方 Linux 客户端,**已容器化**(基础镜像要用户自己构建) |
| `qwen` | `qwen-asr-service` | Qwen3-ASR(ONNX,CPU),**已容器化** |

豆包不走这里,仍用 `backends/doubao`(它要管 Wine 引擎和语音键)。

## 容器化的引擎

`sensevoice`、`funasr`、`qwen`、`azure` 共用一份 `services/Containerfile`,用构建参数 `ENGINE` 选引擎;`xunfei` 基础镜像不同,用自己的 `services/xunfei/Containerfile`(`bash deploy/pinshuo.sh build asr-sensevoice|asr-funasr|asr-qwen|asr-azure|asr-xunfei`,`build asr` 全部构建,缺讯飞基础镜像时跳过 `xunfei`),每个引擎一个镜像 `pinshuo-backend-asr-<引擎>:local`:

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
  - 词表目录 `PINSHUO_VOCABULARY_DIR`(默认 `$XDG_DATA_HOME/taijie-ime/vocabulary`)可选,挂到 `/vocabulary`,里面 `voice-terms/`、`hotwords/` 的词作为短语提示交给 Azure(最多 500 条);目录不存在就不挂,识别照常,只是没有短语表。Gateway 自己也读这份词表,并在连接上整表下发(`SetVocabulary`,适配后端用 `--vocabulary` 声明,转成识别服务的 `vocabulary.set`;入口脚本只对 azure 打开)。收到过 Gateway 的词表之后以它为准(空表也算),没收到过时仍读这个目录。`sensevoice`、`funasr`、`qwen`、`xunfei` 的识别服务没有热词接口,不声明,词表对它们只有 Gateway 的本地替换(决策 0008)。
  - 这一路会把录音上传到 Azure,和宿主机上的 `azure-speech-service` 一样。
- **xunfei 不嵌套 podman。** 以前宿主机上的外壳脚本用 `podman run` 起一个讯飞运行时容器,再用它的 stdin/stdout 说 JSON 行。现在直接把那个运行时镜像当基础镜像:
  - **基础镜像要先在本机。** `PINSHUO_XUNFEI_RUNTIME_IMAGE`(默认 `localhost/taijie-xunfei-runtime:2.0.51`)是 Ubuntu 20.04 + Xvfb + fcitx4 + PyQt5 + 官方 `com.iflytek.iflyime`,由台阶输入法的 `doubao-input-service/xunfei-install.sh` 用你自己的讯飞安装包(`.deb`)构建。安装包是讯飞的专有软件,不在本仓库里,本仓库也不构建这个基础镜像。
  - 我们的镜像在它上面加三样:适配后端二进制、`services/xunfei/xunfei_service.py`(外壳,改为在容器里直接把 `container_bridge.py` 作为子进程拉起,不再调 `podman`)、`services/xunfei/container_bridge.py`(与基础镜像里的相同,放进仓库是为了可审查)。
  - 适配后端用 Debian 11 的 Rust 镜像编译(glibc 2.31),因为基础镜像是 Ubuntu 20.04,glibc 比其他引擎用的 Debian 12 旧,新编译的二进制在上面跑不起来。
  - **容器里以 root 运行**(不加 `--userns=keep-id`),和原来的运行时容器一样:Xvfb、dbus、fcitx4、iflyime 都按 root 装;rootless podman 里容器的 root 就是宿主机当前用户,仍能读宿主机的音频 socket、写共享 socket 目录。
- 入口脚本 `services/entrypoint.sh` 先起识别服务,再起适配后端,任何一个退出整个容器就退出。识别服务的 socket 在容器私有目录 `/tmp/asr`,不挂到宿主机,所以不会有"识别服务重启后适配容器挂着旧目录"的问题(见下一节)。
- 容器读宿主机的 PulseAudio/PipeWire 套接字录音,和其他引擎一样,音频不经过前端和 Gateway。
- 不再需要宿主机上对应的 `local-asr-service`、`funasr-asr-service`、`qwen-asr-service`、`azure-speech-service`、`xunfei-speech-service`(以及它拉起的 `taijie-xunfei-runtime` 容器);它们还在运行时只是多占内存(Qwen 约 3 GB),Azure 还会重复上传音频,可以停掉。`deploy/pinshuo.sh up` 在模型文件(azure 是 `credentials.env`,xunfei 是已构建的镜像)存在时就启动这五个引擎,不再检查宿主机 socket。

## 已知现象

实测:系统默认麦克风切换之后,讯飞服务一直听不到新的麦克风(没有结果也没有无语音),重启讯飞容器(`podman restart pinshuo-asr-xunfei`)后恢复。

## 运行

```bash
pinshuo-backend-asr --listen unix:/run/pinshuo/sensevoice.sock --engine-id sensevoice \
  --socket /run/user/1000/local-asr-service/api.sock \
  --level-command "parec --raw --format=s16le --rate=8000 --channels=1 --latency-msec=40"
```

`--level-command` 可选;设置后能力声明里 `speech_level` 为真,Gateway 会推输入电平(只算音量,不保存音频)。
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

用假 JSON 服务测协议部分(10 个)。真实识别服务只验证了测试机上运行的那几个,没有运行的(讯飞、Qwen)没有端到端验证。
