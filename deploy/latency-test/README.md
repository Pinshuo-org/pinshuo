# 延迟对比测试:Gateway 在本机还是在 NAS

比较"本机输入法连本机 Gateway"和"本机输入法连 NAS 上的 Gateway"的按键延迟。两边用同一套容器:Gateway(带 `socat` 转发)加万象拼音后端,同一份 `gateway.toml`,同一份万象数据(不含用户词库)。

## 文件

| 文件 | 用途 |
| --- | --- |
| `gateway.toml` | 最小 Gateway 配置,只登记 `wanxiang` |
| `compose.yaml` | 本机版编排,变量 `PINSHUO_LT_DIR`、`PINSHUO_LT_PORT` |
| `compose.nas.yaml` | NAS 版(Coolify 服务),路径和端口 `30601` 写死 |
| `gateway-lt.Containerfile`、`gateway-lt-entrypoint.sh` | Gateway 镜像加 `socat` 转发,两头 `nodelay` |
| `results/2026-12-09/` | 本次测量的 JSON |

探针是 `gateway/examples/latency_probe.rs`:

```text
cargo build --release -p pinshuo-gateway --example latency_probe
./target/release/examples/latency_probe --addr tcp:主机:端口 --label 名字 --rounds 60 --json out.json
./target/release/examples/latency_probe --addr tcp:主机:端口 --status     # 查后端为什么不可用
```

## 结果(2026-12-09,控制机有线连 NAS,`ping` 往返平均 0.35 ms)

每个词 60 轮,`key_first` 300 个样本,`key_next` 2340 个样本,单位毫秒,A、B 交替各跑两次:

| 项目 | 本机 p50 | NAS p50 | 本机 p95 | NAS p95 | 本机 p99 | NAS p99 |
| --- | --- | --- | --- | --- | --- | --- |
| `transport`(最小 RPC) | 0.1 | 0.8 到 0.9 | 0.2 | 1.0 到 1.1 | 0.2 到 0.3 | 1.1 到 1.3 |
| `key_first` | 13.5 到 15.2 | 17.0 到 18.1 | 23.3 到 26.4 | 21.2 到 22.1 | 37.3 到 57.2 | 23.0 到 23.9 |
| `key_next` | 16.0 到 17.6 | 17.2 到 18.9 | 25.2 到 30.2 | 25.4 到 26.2 | 39.6 到 63.4 | 28.5 到 29.5 |

读法:

- 中位数 NAS 慢约 1 到 3 ms,其中传输只占约 0.7 ms,其余是 NAS 的 CPU(2014 年的 i7-4712MQ)跑 `wanxiang` 比本机慢一点。
- 尾部本机反而更差:测试时控制机上同时跑着十多个别的容器,本机的 p99 被它们的争用拉高;NAS 上只有这两个容器,尾部更稳。
- 只覆盖拼音按键和有线网络。语音(音频由本机引擎读麦克风)、商业后端(只能在本机)和 Wi-Fi 没有测。

## 踩到的坑

1. **`socat` 转发要 `nodelay`。** 不加时,经容器端口发布的 TCP 每个请求多出约 41 ms(Nagle 加延迟确认),`transport` 的 p50 从 0.1 变成 41。`deploy/windows/gateway-win-entrypoint.sh` 的转发没有 `nodelay`,Docker Desktop 的端口转发下可能同样受影响,没有验证。
2. **`podman save` 把两个镜像存进同一个 docker-archive,`docker load` 后两个标签指向同一个镜像。** 本次 NAS 上的 `wanxiang` 容器因此跑成了 Gateway。要一个镜像存一个文件。
3. **`pinshuo-gateway:win` 和 `pinshuo-backend-wanxiang:local` 版本不一致时,后端返回 `Internal`。** 用 `gateway-lt.Containerfile` 基于当前的 `pinshuo-gateway:local` 重建。
4. **万象首次启动要部署方案,NAS 上要一两分钟。** `--status` 里 Pinyin 变成 `usable=true` 再测。
5. **Coolify 会给容器改名。** 容器名是 `<服务名>-<服务 uuid>`,按名字过滤会找不到。

## NAS 上的清理

2026-12-09 测完后已经清理:Coolify 服务 `pinshuo-lt` 和 `pinshuo-lt-loader` 已删除,目录 `/mnt/default/downloads/pinshuo-lt/` 已删除,NAS 上的两个测试镜像已删除,端口 `30601` 已关闭。重新测的话,按本文件的"踩到的坑"重做:镜像一个一个 `docker save`、`docker load`,再用 `compose.nas.yaml` 建 Coolify 服务。
