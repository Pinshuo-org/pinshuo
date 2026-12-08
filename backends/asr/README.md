# 语音适配后端(backends/asr)

把台阶输入法(taijie-ime)一族的识别服务按拼说的引擎协议(`protocol/engine`)暴露出来。一个进程接一个识别服务,只声明语音能力,`engine_exclusive=false`。

已适配的服务(socket 在 `$XDG_RUNTIME_DIR/<服务名>/api.sock`,协议是 JSON 行):

| 引擎标识 | 服务名 | 说明 |
| --- | --- | --- |
| `local` | `local-asr-service` | 本地 SenseVoice(CPU) |
| `funasr` | `funasr-asr-service` | Fun-ASR-Nano(sherpa-onnx,CPU) |
| `azure` | `azure-speech-service` | Azure Speech SDK 流式识别 |
| `xunfei` | `xunfei-speech-service` | 讯飞 |
| `qwen` | `qwen-asr-service` | Qwen3-ASR |

豆包不走这里,仍用 `backends/doubao`(它要管 Wine 引擎和语音键)。

## 重启识别服务后

识别服务是 systemd 用户服务,用 `RuntimeDirectory=` 管 socket 目录:服务重启会把目录删掉重建,适配后端容器挂载的还是旧目录,那一路会一直不可用。重启了某个识别服务,要接着重启对应的适配容器(`podman restart pinshuo-asr-<引擎>` 或 `bash deploy/pinshuo.sh up`)。
实测:系统默认麦克风切换之后,讯飞服务一直听不到新的麦克风(没有结果也没有无语音),重启讯飞服务(再重启它的适配容器)后恢复。

## 运行

```bash
pinshuo-backend-asr --listen unix:/run/pinshuo/local.sock --engine-id local \
  --socket /run/user/1000/local-asr-service/api.sock \
  --level-command "parec --raw --format=s16le --rate=8000 --channels=1 --latency-msec=40"
```

`--level-command` 可选;设置后能力声明里 `speech_level` 为真,Gateway 会推输入电平(只算音量,不保存音频)。
容器和编排见 `Containerfile` 与 `deploy/pinshuo.sh`(`bash deploy/pinshuo.sh build asr`,`up` 会为每个存在 socket 的识别服务起一个容器)。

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
