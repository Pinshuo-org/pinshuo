# 青简后端(backends/qingjian,原型)

拼说的青简后端。用 [`qingjian-core`](https://github.com/qingjian-team/qingjian)(青简输入法的平台无关核心,Rust)驱动整句、简拼、纠错和学习,只声明拼音能力(`feature.pinshuo.dev/pinyin`),不声明独占。语音与词表 RPC 一律返回 `UNIMPLEMENTED`。

这是**原型**:它证明"换一个完全不同的引擎族"能走通拼说的引擎协议,不是成品。已知缺口见下。

## 怎么接的

- 协议层(gRPC 服务、会话、候选快照、结果码)直接复用 `backends/wanxiang` 的库,这里只实现它的 `Ime` 接口(`src/ime.rs`):
  - 一个进程里一个 `Engine`(词库和学习数据只有一份),每个拼说会话是一份 `EngineSession`,每次操作先 `swap_session` 换进来再换出去;`Engine` 是 `Send` 不是 `Sync`,整个放在一把锁里。
  - 选词时关掉 `hold_selections`:候选比输入短(`kaifazhe` 选了"开发")时,青简立刻返回选中的文字,剩余拼音留在它的缓冲区,正是拼说协议要的"部分选词当场上屏"。所以 `sel_start` 恒为 0,不需要万象后端那条"取出已选文字、清空、重放剩余拼音"的路。
  - 回车上屏原始拼音(`take_raw`),Esc 清空不上屏,退格交给青简(没有组合时交还应用)。
  - 候选最多取 100 个,页大小报 5。拼音、候选和上屏文字不写日志。
- 引擎标识 `qingjian`,拼音优先级 26(决策 0031):排在万象 20、白霜 22、雾凇 24 之后,搜狗 30 之前。

## 许可证

青简 Core 是 GPL-3.0-or-later。本后端链接了它,所以**这个二进制和镜像按 GPL-3.0-or-later 分发**;适配代码本身(`src/`、`tests/`)也按 GPL-3.0-or-later 提供。因此:

- 它是**独立的 Cargo 工作区**(`Cargo.toml` 里有自己的 `[workspace]`),不属于根工作区(Apache-2.0);根工作区的构建和测试不会拉进青简(根 `Cargo.toml` 的 `exclude` 列出了 `backends/qingjian` 和 `backends/qingjian-src`)。
- 青简源码不进本仓库:构建时按 `QINGJIAN_REF` 检出到 `backends/qingjian-src`(已忽略)。
- 运行镜像从 `scratch` 起:`dnf --installroot` 只装 `glibc`、`libgcc`,不带完整的 Fedora 基础层,也没有 shell;二进制用 `--profile container` 构建(去符号、LTO,本目录是独立工作区,profile 写在本目录的 `Cargo.toml`)。镜像约 14 MB(之前约 209 MB)。
- 发布镜像要附带许可证文本(镜像里在 `/usr/share/licenses/pinshuo-backend-qingjian/`)并提供对应源码(源码就是 `QINGJIAN_REF` 指的那个提交加本目录)。发布前按 `docs/compliance/open-source-pinyin-samples.md` 逐项确认。
- 青简自己说它的雾凇数据与它不兼容已经移除了,所以不要往青简里放雾凇词库。

## 构建与测试

宿主机只要 podman(青简要 Rust 1.100,Fedora 45 自带):

```bash
# 取青简源码(要联网;QINGJIAN_GIT_URL 可换成镜像或本地克隆)
backends/qingjian/scripts/fetch-qingjian.sh

# 构建镜像(Containerfile 里自己再取一次源码)
podman build -f backends/qingjian/Containerfile -t pinshuo-backend-qingjian:local .

# 适配测试:在工具链阶段里跑(用青简自带的样例词库)
podman build --target toolchain -t pinshuo-qingjian-toolchain:local -f backends/qingjian/Containerfile .
podman run --rm -v "$PWD/backends":/src/backends -v "$PWD/crates":/src/crates:ro -v "$PWD/protocol":/src/protocol:ro \
  -v "$PWD/Cargo.toml":/src/Cargo.toml:ro -v "$PWD/Cargo.lock":/src/Cargo.lock:ro \
  -w /src/backends/qingjian pinshuo-qingjian-toolchain:local cargo test
```

## 运行与词库

镜像里只带青简仓库的**样例词库**(很小,只够演示和测试)。要像样地用,取真词库:青简的 `tools/release/dicts-fetch.py` 从它的词库仓库下载 `.qj`,放到宿主机某目录,只读挂到容器的 `/data`:

```bash
podman run --rm -v /run/user/1000/pinshuo:/run/pinshuo -v /path/to/dicts:/data:ro \
  pinshuo-backend-qingjian:local --listen unix:/run/pinshuo/qingjian.sock --dict /data/dict.qj
```

| 参数 | 默认值 | 说明 |
| --- | --- | --- |
| `--listen` | 必填 | `unix:/绝对路径` 或 `tcp:127.0.0.1:端口` |
| `--engine-id` | `qingjian` | 写在能力声明里的引擎标识 |
| `--pinyin-priority` | `26` | 拼音优先级,越小越优先(决策 0029、0031) |
| `--dict` | `/usr/share/pinshuo/qingjian/dict.tsv` | 词库,`.qj` 或 `.tsv` |

套接字放进 Gateway 的 `discover` 目录就会自动登记(决策 0029)。

## 已知缺口

- **没有学习落盘**:用户词频、个人 n-gram 都只在进程内存里,重启就丢(青简的 `FrequencyLearner` 能落盘,还没接)。
- **没有本地神经重排和云联想**:青简的整句神经重排(含章·通变、知意)和云联想没接,只有词库、整句和纠错。
- **只处理小写字母、退格、Esc、回车**:英文模式、标点、辅码、双拼和九宫格都没暴露给拼说协议。
- **没有 `consumed_lens`**:候选不报消耗的拼音字母数,和别的后端并存时靠 Gateway 的重置加重放对齐(决策 0009)。
- **没有真词库的延迟和质量数据**,只有样例词库上的行为测试。
