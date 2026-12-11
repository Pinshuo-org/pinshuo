# 识别服务(backends/asr/services)

已容器化的语音引擎。一份 `Containerfile` 加构建参数 `ENGINE` 构建出 `sensevoice`、`funasr`、`qwen`、`azure` 的镜像,镜像里同时有识别服务和适配后端(`backends/asr`),一个容器就是一个完整的语音后端。

```text
services/
  Containerfile      构建参数 ENGINE 选引擎
  entrypoint.sh      先起识别服务,再起适配后端
  common/            共用的识别服务基类 local_asr_service.py
  sensevoice/        requirements.txt(使用基类自带的 SenseVoice 引擎)
  funasr/            funasr_asr_service.py、requirements.txt
  qwen/              qwen_asr_service.py、requirements.txt
  azure/             azure_service.py、requirements.txt(不用共用基类)
```

| 引擎 | 识别 | 状态 |
| --- | --- | --- |
| `sensevoice` | SenseVoice(sherpa-onnx,CPU) | 已容器化 |
| `funasr` | Fun-ASR-Nano int8(sherpa-onnx,CPU) | 已容器化 |
| `qwen` | Qwen3-ASR-0.6B(ONNX Runtime,CPU) | 已容器化 |
| `azure` | Azure Speech SDK(云服务,音频上传) | 已容器化 |

## 来源

脚本复制自台阶输入法的识别服务(安装在 `~/.local/share/<服务名>/`),**不再随上游同步**:改动在本仓库里做。

| 文件 | 来源 | 改动 |
| --- | --- | --- |
| `common/local_asr_service.py` | `funasr-asr-service/local_asr_service.py`(与 `qwen-asr-service` 里的相同,比 `local-asr-service` 里的新:可传入引擎、`serve` 可指定 socket 和标签,草稿间隔为 0 时不做草稿) | 无,原样复制。三个引擎共用这一份 |
| `funasr/funasr_asr_service.py` | `funasr-asr-service/funasr_asr_service.py` | 无 |
| `qwen/qwen_asr_service.py` | `qwen-asr-service/qwen_asr_service.py` | 无 |
| `azure/azure_service.py` | `azure-speech-service/azure_service.py` | 无 |

socket、模型目录、草稿间隔用环境变量指定(`LOCAL_ASR_*`、`FUNASR_ASR_*`、`QWEN_ASR_*`、`AZURE_SPEECH_SOCKET`),由入口脚本设置;azure 的密钥和词表位置用 `XDG_CONFIG_HOME=/config`、`TAIJIE_VOCABULARY_DIR=/vocabulary` 指给脚本(挂载见 `deploy/pinshuo.sh`)。草稿间隔默认 2 秒,和台阶输入法的 systemd 单元一致。
识别服务可以多支持一个套接字方法 `vocabulary.set`(`params.phrases`,整表替换,空表清空,返回 `accepted`),目前只有 azure 实现;适配后端带 `--vocabulary` 时才会把 Gateway 下发的词表转给它(决策 0008)。

## 约定

- 模型和密钥不进镜像,运行时只读挂载;镜像要能在没有它们的机器上构建(azure 的密钥目录和词表目录同理)。
- 识别服务的 socket 放在容器私有目录,不挂到宿主机。
- 入口脚本里识别服务和适配后端任何一个退出,容器就退出,由编排重启。
- 新增一个引擎 = 加 `services/<引擎>/`(脚本和 `requirements.txt`),在入口脚本、`deploy/pinshuo.sh`、`deploy/compose.yaml` 里登记。
