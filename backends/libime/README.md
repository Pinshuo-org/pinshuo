# libime 后端(backends/libime,原型)

拼说的 libime 后端。用 [`libime`](https://github.com/fcitx/libime)(fcitx5 拼音输入法的引擎库,C++)驱动整句拼音,只声明拼音能力(`feature.pinshuo.dev/pinyin`),不声明独占。语音与词表 RPC 一律返回 `UNIMPLEMENTED`。

这是**原型**:它证明"换一个 C++ 引擎、换一个完全不同的数据来源"能走通拼说的引擎协议。已知缺口见下。

## 怎么接的

- 协议层(gRPC 服务、会话、候选快照、结果码)直接复用 `backends/wanxiang` 的库,这里只实现它的 `Ime` 接口(`src/ime.rs`)。
- libime 只有 C++ 接口,所以有一个很薄的 C++ 壳 `cpp/shim.cpp`:把"载入词库和语言模型、建上下文、输入字母、退格、取预编辑和候选、选词"包成 C 函数,每个函数都不让异常越过边界。`build.rs` 用 `cc` 编译它,Rust 一侧(`src/ffi.rs`)是安全封装。
- 一个进程里一份 `PinyinIME`(系统词库 `sc.dict`、语言模型 `zh_CN.lm` 和内存里的输入历史),每个拼说会话一个 `PinyinContext`。libime 不是线程安全的,所有访问放在一把锁里。
- 部分选词:libime 把已选文字留在预编辑开头(和 librime 一样),所以 `sel_start` 报已选文字的字节数,协议层"当场上屏已选文字、清空、重放剩余拼音"。整段选完时本层调用 `learn()`、清空并把整句交给上屏。
- 预编辑用拼音分词形式(`ni hao`),协议层把空格换成撇号。回车上屏原始拼音,Esc 清空不上屏。
- 候选最多取 100 个,页大小报 5。拼音、候选和上屏文字不写日志。
- 引擎标识 `libime`,拼音优先级 28(决策 0031):排在万象 20、白霜 22、雾凇 24、青简 26 之后,搜狗 30 之前。

## 许可证

libime 是 LGPL-2.1-or-later。本后端**动态链接**发行版的 `libime` 包,不改它、不静态链接,所以适配代码(`src/`、`cpp/`、`tests/`)仍是 Apache-2.0,镜像里附发行版包自带的许可证文本。

- 它是**独立的 Cargo 工作区**(`Cargo.toml` 里有自己的 `[workspace]`,根 `Cargo.toml` 的 `exclude` 里列了它),原因不是许可证,是构建:C++ 壳要 `libime-devel` 和 `fcitx5-devel`,宿主机不一定有。没有这两个开发包时它以"无引擎"方式构建,健康状态报告缺少依赖。
- 运行镜像从 `scratch` 起:`dnf --installroot` 只装 `libime`、`libime-data`(许可证文本随包保留),不带完整的 Fedora 基础层,也没有 shell;二进制用 `--profile container` 构建(去符号、LTO,本目录是独立工作区,profile 写在本目录的 `Cargo.toml`)。镜像约 92 MB(之前约 281 MB)。
- 镜像里的数据(`sc.dict`、`zh_CN.lm`)是 Fedora `libime-data` 包的,不进本仓库。它的许可证以包元数据为准,发布前按 `docs/compliance/open-source-pinyin-samples.md` 核对。
- 如果以后改成静态链接,或者自己改 libime,要提供重新链接的办法和对应源码。

## 构建与测试

宿主机只要 podman:

```bash
# 构建镜像
podman build -f backends/libime/Containerfile -t pinshuo-backend-libime:local .

# 适配测试:在工具链阶段里跑(用 Fedora 的真词库和语言模型)
podman build --target toolchain -t pinshuo-libime-toolchain:local -f backends/libime/Containerfile .
podman run --rm -v "$PWD":/src:Z -v pinshuo-libime-cargo:/usr/local/cargo-home -v pinshuo-libime-target:/target \
  -e CARGO_HOME=/usr/local/cargo-home -e CARGO_TARGET_DIR=/target \
  -w /src/backends/libime pinshuo-libime-toolchain:local cargo test
```

没有 libime 开发包或数据时,适配测试会打印"跳过"并直接通过(宿主机上 `cargo test` 不应失败);要确认真的跑了,在工具链容器里加 `-- --nocapture`,输出里不该有"跳过"。

用探针验证引擎协议(在能跑 `cargo` 的环境里):

```bash
podman run -d --name pinshuo-libime -v /run/user/1000/pinshuo:/run/pinshuo pinshuo-backend-libime:local
cargo run -p pinshuo-probe -- unix:/run/pinshuo/libime.sock --profile pinyin --strict
```

## 运行与参数

| 参数 | 默认值 | 说明 |
| --- | --- | --- |
| `--listen` | 必填(镜像默认 `unix:/run/pinshuo/libime.sock`) | `unix:/绝对路径` 或 `tcp:127.0.0.1:端口` |
| `--engine-id` | `libime` | 写在能力声明里的引擎标识 |
| `--pinyin-priority` | `28` | 拼音优先级,越小越优先,`0..=10000`(决策 0029、0031) |
| `--dict` | `/usr/share/libime/sc.dict` | libime 的二进制系统词库 |
| `--lm` | `/usr/lib64/libime/zh_CN.lm` | libime 的语言模型 |

套接字放进 Gateway 的 `discover` 目录就会自动登记(决策 0029)。用 compose 时加 `--profile libime`。

## 已验证与已知缺口

已验证(Fedora 45,libime 1.1.17):

- 适配测试 6 项(打字出候选、整段选词上屏、部分选词保留已选文字、回车上屏拼音、退格和 Esc、会话独立)。
- 运行时镜像(约 277 MB)起得来,`pinshuo-probe --profile pinyin --strict` 22 项全部通过;空闲时容器内存约 13 MB 量级(启动后的读数,载入词库后会增长,没有长期观测)。
- 没有 libime 开发包时能以"无引擎"方式构建。

缺口:

- **学习不落盘**:`learn()` 只改进程内存里的输入历史,重启就丢,也没有用户词库文件。libime 的 `UserLanguageModel` 有 `load`/`save`,还没接。
- **学习是全进程共享的**:所有会话共用一份历史,多用户场景要按用户拆实例。
- **只处理小写字母、撇号、退格、Esc、回车**:双拼、模糊音、纠错、辅码、联想预测(`PinyinPrediction`)、英文模式和标点都没暴露给拼说协议。
- **没有 `consumed_lens`**:候选不报消耗的拼音字母数,和别的后端并存时靠 Gateway 的重置加重放对齐(决策 0009)。
- **没有延迟和质量数据**,只有行为测试和探针。
- **C++ 壳是要维护的一小块代码**:libime 升级后接口变了要跟着改(壳只用了 `PinyinContext` 的十来个方法)。
