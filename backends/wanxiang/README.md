# 万象后端(backends/wanxiang)

拼说的万象拼音后端。用 `librime` 驱动万象拼音方案(`rime_wanxiang`),只声明拼音能力(`feature.pinshuo.dev/pinyin`),不声明独占(没有 `feature.pinshuo.dev/exclusive`):多个会话可以同时组合。语音与 `SetVocabulary` RPC 一律返回 `UNIMPLEMENTED`。

- 对外:按 `protocol/engine/engine.proto` 提供 gRPC 服务 `pinshuo.engine.v1.EngineService`。
- 对内:直接用 Rust 调 `librime` 的 C API(`rime_get_api()` 返回的函数表,`src/rime.rs`),没有 C 代码(决策 0017);协议层(`src/engine.rs`)把部分选词转换成"当场上屏 + 清空重放剩余拼音",并将预编辑里的音节空格换成撇号(`'`),与 Gateway 多拼音重放约定一致(决策 0010)。

## 自动测试覆盖什么,没有覆盖什么

**已覆盖**(宿主机与 Fedora 45 工具链容器):

- 宿主机无 `librime-devel` 时的编译与降级:`build.rs` 找不到 `rime_api.h` 时不链接 librime、以占位构建,启动后健康状态报告 `DependencyMissing`。
- 协议层单元测试(`src/engine.rs`、`src/keymap.rs`)与 gRPC 契约测试(`tests/contract.rs`,使用确定性替身 `MockIme`):能力声明、健康状态转换、按键映射、全表候选、快照递增与失效、部分选词当场上屏、回车上屏原始拼音、Esc/退格取消、多会话独立、空闲会话淘汰(上限 32)、业务错误码、语音/词表 `UNIMPLEMENTED`。
- 真实 `librime` 集成测试(`tests/real_rime.rs`、`tests/real_rime_cap.rs`,在 Fedora 45 容器里使用最小方案 `tests/data/mini.schema.yaml`):部署、打字、全表与 `max_candidates` 上限、部分选词拆出上屏与剩余拼音重放、退格、回车、Esc、会话独立与重置。
- 容器构建与编排入口:`Containerfile` 构建 `pinshuo-backend-wanxiang:local`,`deploy/pinshuo.sh` 的启动与缺失数据跳过检查。

**没有覆盖**(依赖用户自备的真实万象数据):

- 真实万象方案的 Lua 插件、`wanxiang-lts-zh-hans.gram` 语法模型与个人 `.custom.yaml` 补丁在容器内的首次部署耗时、选词排序与延迟,需要用真实万象数据运行手工冒烟脚本 `tests/smoke-real-wanxiang.sh`。
- 与 Gateway在真实容器编排下与其他拼音后端组成 `pinyin_engines` 的端到端多引擎聚合输入。

## 构建与测试

在仓库根 `repos/pinshuo` 运行:

```bash
# 宿主机(不需要 librime-devel,跑单元测试与 MockIme gRPC 契约测试)
cargo test -p pinshuo-backend-wanxiang --locked

# Fedora 45 工具链容器(含真实 librime 集成测试)
backends/wanxiang/tests/run-in-container.sh test
backends/wanxiang/tests/run-in-container.sh build

# 直接构建运行时镜像(或通过编排脚本:bash deploy/pinshuo.sh build wanxiang)
podman build -f backends/wanxiang/Containerfile -t pinshuo-backend-wanxiang:local .
podman run --rm pinshuo-backend-wanxiang:local --help
```

- 构建和包的来源是 `registry.fedoraproject.org/fedora:45`(自带 `librime`、`librime-lua`、`librime-octagram`),可用 `--build-arg BASE_IMAGE=...` 覆盖。运行镜像从 `scratch` 起:`dnf --installroot` 只装 `librime` 及两个插件,不带完整的 Fedora 基础层,也没有 shell(入口是二进制本身)。二进制用 `--profile container` 构建(去符号、LTO,见根 `Cargo.toml`)。
- 镜像以非 root 用户 `pinshuo`(uid 1000)运行,只包含二进制和 `librime` 运行时库,不包含万象方案数据或词库。

### 升级 librime 之后:重新量一次布局

`src/rime.rs` 里 librime 的 C 结构体和 `RimeApi` 函数表是手写的(决策 0017)。换了 librime 版本或基础镜像之后,用 C 的 `offsetof`、`sizeof` 在新的 `rime_api.h` 上量一遍,和 `rime::real::layout` 测试里的数比对。在工具链容器里(`run-in-container.sh shell`)写一个临时的 C 文件(不要提交),`#include <rime_api.h>` 和 `<stddef.h>`,对 `RimeTraits`、`RimeCommit`、`RimeContext`、`RimeCandidateListIterator` 打印 `sizeof`,对测试里列出的字段打印 `offsetof(类型, 字段)`,`gcc` 编译运行即可。数不一致就改 Rust 的声明和测试,再跑 `run-in-container.sh test`。

## 准备万象数据

万象方案数据、语法模型和用户词库在运行时以**可写**方式挂载到容器的 `/var/lib/pinshuo/wanxiang`。**请准备一份专用拷贝,不要直接指向正在使用的桌面 `~/.local/share/fcitx5/rime`**,以免两者同时读写 `*.userdb` 或 `build/` 造成锁冲突或词库互相污染。

数据目录(默认 `~/.local/share/pinshuo/wanxiang`,可用环境变量 `PINSHUO_WANXIANG_DIR` 覆盖)里需要有:

- `wanxiang.schema.yaml` 及方案依赖的字典/配置文件
- `lua/` 目录(万象 Lua 插件)
- `wanxiang-lts-zh-hans.gram`(octagram 语法模型,如有使用)
- 你自己的 `*.custom.yaml` 补丁(如有)

建议从现有可用的万象目录复制一份并清理旧部署与用户词库(首次启动容器时会自动重新部署):

```bash
mkdir -p ~/.local/share/pinshuo/wanxiang
cp -a ~/.local/share/fcitx5/rime/* ~/.local/share/pinshuo/wanxiang/
rm -rf ~/.local/share/pinshuo/wanxiang/*.userdb ~/.local/share/pinshuo/wanxiang/build
```

## 关闭"无感造词"(建议)

镜像默认 `PINSHUO_WANXIANG_AUTO_PHRASE=false`:启动时只从万象的 `engine/filters` 移除
`lua_filter@*wanxiang.auto_phrase`,其余过滤器和配置保留。雾凇、白霜不受影响。
设置容器环境变量 `PINSHUO_WANXIANG_AUTO_PHRASE=true` 后重建容器,即可还原镜像生成的覆盖;
`deploy/pinshuo.sh` 和 `deploy/compose.yaml` 都支持传入这个变量。直接运行二进制默认保留,
也可用 `--auto-phrase false|true` 显式覆盖环境变量。无效值会导致参数错误。

关闭时会原子写入 `wanxiang.custom.yaml`,YAML 排版和注释会被规范化;原文件的完整内容保存在同目录
`.pinshuo-auto-phrase-backup.json`,开启时原样还原。不要在覆盖生效期间直接编辑 custom:
请先开启并重建容器,再修改配置。检测到外部编辑时启动失败并报告冲突,不会覆盖修改。
用户自定义的完整 `engine/filters` 列表会保留其他项;列表增删或嵌套补丁须先合并成完整列表。
以前手动运行下面脚本生成的覆盖不属于镜像备份,需要先用脚本的 `--restore` 还原。

万象方案的 `engine/filters` 里有 `lua_filter@*wanxiang.auto_phrase`。它在每个候选上都过一遍 Lua,即使没有开启造词(`add_user_dict/enable_auto_phrase` 默认关闭)也一样。
实测同一台机器、同一份数据、前 20 个输入共 447 键:每键耗时 p50 从 353 毫秒降到 12 毫秒,p99 从 552 毫秒降到 50 毫秒;
前 100 个输入的 30 个候选 99 条完全一致,首选 100% 一致(详见 `Pinshuo.Docs` 的 `experiments/fusion-eval/results/latency.md`)。

```bash
backends/wanxiang/scripts/disable-auto-phrase.sh            # 写入 wanxiang.custom.yaml,然后重启万象容器
backends/wanxiang/scripts/disable-auto-phrase.sh --restore  # 还原
```

Rime 的补丁不能删列表中的一项,所以脚本读用户目录里的 `wanxiang.schema.yaml`,把去掉 `auto_phrase` 的 `engine/filters` 整体写进 `wanxiang.custom.yaml`(带标记,可重复运行)。升级万象后重新运行一次即可。
代价:万象自带的英文造词(输入以 `\` 结尾再上屏时记入英文词库)不再工作;中文造词本来就是关的。只影响 `wanxiang` 方案,不影响 rime-ice、rime-frost。

## 运行与参数

容器默认入口为 `pinshuo-backend-wanxiang`,主要命令行参数如下:

| 参数 | 默认值 | 说明 |
| --- | --- | --- |
| `--listen` | `unix:/run/pinshuo/wanxiang.sock` | `unix:/绝对路径` 或 `tcp:127.0.0.1:端口`(只允许回环地址) |
| `--engine-id` | `wanxiang` | 写在能力声明里的引擎标识 |
| `--pinyin-priority` | `20` | 拼音优先级(`param.pinshuo.dev/pinyin-priority`),越小越优先,`0..=10000`(决策 0029) |
| `--user-data-dir` | `/var/lib/pinshuo/wanxiang` | 读写的用户数据目录:方案文件、部署产物 `build/` 与用户词库都在这里 |
| `--shared-data-dir` | 同 `--user-data-dir` | 可选只读共享数据目录 |
| `--schema` | `wanxiang` | 要加载的 Rime 方案标识 |
| `--max-candidates` | `100` | 每次按键最多返回的候选数(`1..=1000`) |
| `--depth-pages` | `0` | 读深最多读几页(`0..=20`,一页 5 个)。大于 0 时按键只返回第 1 页,更深的候选由 Gateway 在停顿后经 `PinyinCandidates` 读;默认关:librime 在进程内,取全表几乎不花时间,让 Gateway 第一次融合就看到全表,多路优选的第 1 页更准 |
| `--rime-log-level` | `2` | librime 日志级别(`0` 信息、`1` 警告、`2` 错误、`3` 致命),只输出到 stderr,不写磁盘日志文件 |
| `--full-check` | 假 | 部署时强制完整检查并重编全部方案 |
| `--auto-phrase` | 镜像 `false`,二进制 `true` | 是否保留万象无感造词过滤器;环境变量 `PINSHUO_WANXIANG_AUTO_PHRASE`,命令行优先 |

退出码:`0` 正常结束;`1` 启动或运行失败;`2` 参数或取值无效(未启动)。

## 接入 Gateway 与编排

1. 构建镜像并准备上文的 `PINSHUO_WANXIANG_DIR`:
   ```bash
   bash deploy/pinshuo.sh build wanxiang
   ```
2. 在 `deploy/gateway.toml` 中同时启用两处(只登记后端而不写 `pinyin_engines` 会与其他后端的拼音能力冲突):
   - 在 `[gateway]` 下设置 `pinyin_engines = ["<其他拼音后端 id>", "wanxiang"]`(若只用万象则写 `["wanxiang"]`)。
   - 取消文件末尾 `[[backend]] id = "wanxiang"` 一节的注释。
3. 启动编排(`deploy/pinshuo.sh up` 检测到 `$PINSHUO_WANXIANG_DIR/wanxiang.schema.yaml` 存在时会自动拉起 `pinshuo-wanxiang`;使用 `deploy/compose.yaml` 时加上 `--profile wanxiang`)。

## 其他 Rime 方案样例:雾凇、白霜(决策 0031)

万象后端其实是"librime 加一份方案数据"。换数据目录、`--schema`、`--engine-id` 和 `--pinyin-priority`,同一个镜像就能跑雾凇 `rime-ice`、白霜 `rime-frost`,各是一个容器、一个套接字,可以和万象同时参与多拼音融合(决策 0009)。

```bash
# 1. 取数据(浅克隆到 ~/.local/share/pinshuo/rime-ice、rime-frost;可写的专用拷贝,不进镜像)
backends/wanxiang/scripts/prepare-rime-data.sh all        # 或 ice、frost

# 2. 起来:deploy/pinshuo.sh up 在数据目录里有 rime_ice.schema.yaml、rime_frost.schema.yaml 时自动启动它们
bash deploy/pinshuo.sh build wanxiang
bash deploy/pinshuo.sh up
# 用 compose:podman compose --profile rime-ice --profile rime-frost up -d

# 3. 验证真实数据(默认 wanxiang;其他方案传方案标识)
backends/wanxiang/tests/smoke-real-wanxiang.sh ~/.local/share/pinshuo/rime-ice rime_ice
backends/wanxiang/tests/smoke-real-wanxiang.sh ~/.local/share/pinshuo/rime-frost rime_frost
```

| 实例 | 引擎标识 | 方案 | 数据目录变量 | 优先级 | 首次部署 |
| --- | --- | --- | --- | --- | --- |
| 万象 | `wanxiang` | `wanxiang` | `PINSHUO_WANXIANG_DIR` | 20 | 约十几秒 |
| 白霜 | `rime-frost` | `rime_frost` | `PINSHUO_RIME_FROST_DIR` | 22 | 约 29 秒(实测) |
| 雾凇 | `rime-ice` | `rime_ice` | `PINSHUO_RIME_ICE_DIR` | 24 | 约 15 秒(实测) |

注意:三个实例都是 librime 的整句,候选高度相似,融合时"多数一致"的信号会被放大;它们的价值在验证多实例配置,不在融合质量。许可证不同(万象 CC-BY-4.0,雾凇、白霜 GPL-3.0),见 `docs/compliance/open-source-pinyin-samples.md`。

## 手工冒烟脚本

用真实万象数据在独立临时容器里跑完整 gRPC 打字冒烟测试(默认忽略,不进自动门禁):

```bash
backends/wanxiang/tests/smoke-real-wanxiang.sh /path/to/wanxiang-data-copy
```

脚本会构建运行时与工具链镜像,挂载 `<万象数据目录>` 启动临时容器,等待方案部署就绪后执行 `cargo test -p pinshuo-backend-wanxiang --locked --test smoke_live -- --ignored --nocapture`,验证中文打字、整句上屏、部分选词当场上屏、预编辑格式、回车上屏原始拼音和单次按键延迟(< 500 ms)。

## 隐私

- 后端代码不将拼音、预编辑、候选或上屏文字写入日志,只打印启动状态、数量与文件路径。
- librime 最小日志级别默认为 `2`(仅错误),且日志目录传空串,不向用户目录落日志文件。
