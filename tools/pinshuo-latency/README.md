# pinshuo-latency

延迟测量程序。经客户端协议([`protocol/client/`](../../protocol/client/README.md))连上 Gateway,量三件事,每件重复多轮,输出 p50、p95、最大值(毫秒):

| 项目 | 量什么 |
| --- | --- |
| `rtt(GetCapabilities)` | 一次空请求的往返,只含传输和 Gateway 的最小处理,是下限 |
| `key <拼音>` | 同步组合里,每个字母键从发出 `PinyinKey` 到收到应答。分每个键、首键、末键三行 |
| `resolve <拼音>` | 分段流式输入里,从 `PinyinResolve` 发出到 `PinyinEvents` 推来第一个结果、最后一个结果(`done`) |

最后还列出逐键应答里每个拼音后端的参与率(`ACTIVE/出现次数`):多后端时,每个键要等参与的后端,所以最慢的那路决定了这一行的数,
看到延迟高时先看这里是哪一路在拖。不输出候选文字,只有耗时、数量和引擎 id。

```sh
cargo run --release -p pinshuo-latency -- unix:/run/user/1000/pinshuo/gateway.sock
cargo run --release -p pinshuo-latency -- tcp:127.0.0.1:50151 --rounds 50 --pinyin nihao --json
# Windows 版(在 Linux 上交叉编译,不需要 Windows):
cargo xwin build --release --target x86_64-pc-windows-msvc -p pinshuo-latency
```

选项:`--rounds`(每串拼音的轮数,缺省 30)、`--warmup`(预热轮数,缺省 5,不计入)、`--pinyin`(可重复;缺省 `nihao`、`zhongwenshuru`、`jintiantianqihenhao`)、
`--timeout-ms`、`--json`。地址写法与 Gateway 一致;`unix:` 只在 Unix 上可用,TCP 连接开 `TCP_NODELAY`(和前端一样)。
会开一个输入会话并逐键输入,不要在有人正用输入法时跑。

## 直连后端引擎(`--engine`)

多后端时逐键延迟混着传输、融合和别的后端,看不出是哪一路慢。加 `--engine`,地址写成后端自己的套接字(绕过 Gateway,走 `protocol/engine`),只量这一路:

```sh
cargo run --release -p pinshuo-latency -- unix:/run/user/1000/pinshuo/wanxiang.sock --engine --rounds 30
```

| 项目 | 量什么 |
| --- | --- |
| `rtt(GetHealth)` | 一次空请求的往返,不进输入法,是下限 |
| `key <拼音>` | 每个字母键从发出 `PinyinKey` 到收到应答,分每个键、首键、末键 |

输出末尾还有健康状态和每个键应答的候选数平均值。不量分段解析(`resolve`)。会占用后端一个会话 `latency-engine`,每轮和结束时都重置;只发字母键,不选词、不上屏,不写用户词库。后端没有就绪时直接报错退出。

这样量出来的数字是"这一路自己"的:同一个后端,Gateway 里逐键由最慢的参与路决定,直连数字比它低说明慢的是别的路或融合。

2026-12-13 的一个教训:`pinshuo-wanxiang` 容器连续运行两天后,直连逐键 p50 是 260 到 380 毫秒(进程里 `wanxiang-lts-zh-hans.gram` 驻留约 400 MB,一个工作线程在算);用同一份数据和镜像新起一个容器是 6 到 9 毫秒,重启线上容器后也回到 7 到 9 毫秒。所以万象的延迟要在容器运行了一段时间之后再量,不能只看刚部署的数字。原因没有查清。

## 一次测量(2026-12-09)

同样 8 个容器、同样的 Gateway 配置,都是真实的拼音后端。
Linux:Gateway 在 Podman 里,程序走 unix socket。Windows(win01):Docker Desktop,程序在宿主机上走 `127.0.0.1:50151`(经容器内的转发)。
两台机器的硬件不同,没有做归一化,下面只说量级。

| 项目(`zhongwenshuru`,p50 ms) | Linux | Windows |
| --- | --- | --- |
| rtt | 0.08 | 0.4 到 0.5 |
| 逐键(4 路都参与) | 51 | 136 到 145 |
| 逐键(最慢的一路被淘汰,3 路) | | 27 |
| resolve 首个结果 | 114 到 118 | 193 到 275 |
| resolve done | 354 | 360 到 389 |

- 传输不是瓶颈:Windows 的往返 0.5 毫秒,比 Linux 多的不到 0.5 毫秒。
- 逐键延迟由最慢的参与后端决定。Windows 上最慢的一路参与时是 140 毫秒上下,被 Gateway 淘汰后降到 27 毫秒,比 Linux 的 51 毫秒还低;
  这一路在 Windows 上时进时出(参与率 169/260 到 252/260),所以两次测量的逐键延迟会差几倍。看到这里要先看参与率再比较。
- `done` 两边都由慢后端的时限决定(约 350 毫秒,最大值 600 毫秒是时限),不反映传输。
