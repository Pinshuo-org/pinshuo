# 识别服务(backends/asr/services)

已容器化的语音引擎。一份 `Containerfile` 加构建参数 `ENGINE` 构建出 `sensevoice`、`funasr`、`qwen`、`azure` 的镜像(`xunfei` 基础镜像不同,用自己的 `xunfei/Containerfile`),镜像里同时有识别服务和适配后端(`backends/asr`),一个容器就是一个完整的语音后端。

```text
services/
  Containerfile      构建参数 ENGINE 选引擎
  entrypoint.sh      先起识别服务,再起适配后端
  common/            共用的识别服务基类 local_asr_service.py
  sensevoice/        requirements.txt(使用基类自带的 SenseVoice 引擎)
  funasr/            funasr_asr_service.py、requirements.txt
  qwen/              qwen_asr_service.py、requirements.txt
  azure/             azure_service.py、requirements.txt(不用共用基类)
  xunfei/            xunfei_service.py、container_bridge.py、Containerfile(基础镜像不同,见下)
```

| 引擎 | 识别 | 状态 |
| --- | --- | --- |
| `sensevoice` | SenseVoice(sherpa-onnx,CPU) | 已容器化 |
| `funasr` | Fun-ASR-Nano int8(sherpa-onnx,CPU) | 已容器化 |
| `qwen` | Qwen3-ASR-0.6B(ONNX Runtime,CPU) | 已容器化 |
| `azure` | Azure Speech SDK(云服务,音频上传) | 已容器化 |
| `xunfei` | 讯飞官方 Linux 客户端(Ubuntu 20.04 运行时) | 已容器化,基础镜像要用户自己构建 |

## 来源

脚本复制自台阶输入法的识别服务(安装在 `~/.local/share/<服务名>/`),**不再随上游同步**:改动在本仓库里做。

| 文件 | 来源 | 改动 |
| --- | --- | --- |
| `common/local_asr_service.py` | `funasr-asr-service/local_asr_service.py`(与 `qwen-asr-service` 里的相同,比 `local-asr-service` 里的新:可传入引擎、`serve` 可指定 socket 和标签,草稿间隔为 0 时不做草稿) | 无,原样复制。三个引擎共用这一份 |
| `funasr/funasr_asr_service.py` | `funasr-asr-service/funasr_asr_service.py` | 无 |
| `qwen/qwen_asr_service.py` | `qwen-asr-service/qwen_asr_service.py` | 无 |
| `azure/azure_service.py` | `azure-speech-service/azure_service.py` | 无 |
| `xunfei/xunfei_service.py` | `xunfei-speech-service/xunfei_service.py`(与 `doubao-input-service/xunfei_service.py` 相同) | `PodmanBridge` 换成 `ProcessBridge`:直接在本容器里把 `container_bridge.py` 作为子进程拉起,不再调 `podman`;`probe` 改为检查桥接脚本;环境变量 `XUNFEI_CONTAINER_IMAGE`、`XUNFEI_CONTAINER_NAME` 去掉,加 `XUNFEI_BRIDGE_COMMAND`(测试用) |
| `xunfei/container_bridge.py` | `doubao-input-service/xunfei/container_bridge.py`(与基础镜像里的相同) | 无 |

socket、模型目录、草稿间隔用环境变量指定(`LOCAL_ASR_*`、`FUNASR_ASR_*`、`QWEN_ASR_*`、`AZURE_SPEECH_SOCKET`),由入口脚本设置;azure 的密钥和词表位置用 `XDG_CONFIG_HOME=/config`、`TAIJIE_VOCABULARY_DIR=/vocabulary` 指给脚本(挂载见 `deploy/pinshuo.sh`)。草稿间隔默认 2 秒,和台阶输入法的 systemd 单元一致。
识别服务可以多支持一个套接字方法 `vocabulary.set`(`params.phrases`,整表替换,空表清空,返回 `accepted`),目前只有 azure 实现;适配后端带 `--vocabulary` 时才会把 Gateway 下发的词表转给它(决策 0008)。

## 约定

- 模型和密钥不进镜像,运行时只读挂载;镜像要能在没有它们的机器上构建(azure 的密钥目录和词表目录同理)。
- 识别服务的 socket 放在容器私有目录,不挂到宿主机。
- 入口脚本里识别服务和适配后端任何一个退出,容器就退出,由编排重启。
- 新增一个引擎 = 加 `services/<引擎>/`(脚本和 `requirements.txt`),在入口脚本、`deploy/pinshuo.sh`、`deploy/compose.yaml` 里登记。

## 讯飞的基础镜像

`xunfei` 不基于通用 Python 镜像,而基于已构建的讯飞运行时镜像 `PINSHUO_XUNFEI_RUNTIME_IMAGE`(默认 `localhost/taijie-xunfei-runtime:2.0.51`):Ubuntu 20.04 + Xvfb + dbus + fcitx4 + PyQt5 + 官方 `com.iflytek.iflyime`。它由台阶输入法的 `doubao-input-service/xunfei-install.sh` 用用户自己的讯飞安装包构建,安装包是专有软件,不进本仓库。适配后端因此用 Debian 11 的 Rust 镜像(glibc 2.31)编译,以便在 Ubuntu 20.04 上运行;容器以 root 运行,不加 `--userns=keep-id`。
