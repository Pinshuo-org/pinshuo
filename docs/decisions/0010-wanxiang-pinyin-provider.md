# 0010 万象拼音后端:librime 驱动万象方案,容器运行

状态:已接受(2026-12-08)。不推翻前面的决定;按 0001 和 0003 新增一个拼音后端容器,按 0009 通过 `pinyin_engines` 接入 Gateway。

## 背景

拼说原有的拼音能力只有 `backends/doubao`(Wine 豆包引擎,拼音与语音互斥)。决策 0009 已经让 Gateway 支持同时配置多个拼音后端(`pinyin_engines`)并融合候选。用户希望引入万象拼音输入法(`rime_wanxiang`,运行在 Rime 引擎上的拼音方案)作为一个独立的拼音提供者,在容器里运行,既可以单独使用,也可以和豆包并存做多引擎融合。

万象方案依赖三个前提:

1. 需要带 Lua 插件和八元语法模型插件(`librime-lua`、`librime-octagram`)的 `librime`,才能加载万象的 Lua 脚本与 `.gram` 语法模型。
2. 方案文件、词典、语法模型(`.gram`)体积较大且带有用户自己的 `.custom.yaml` 补丁,运行期还会写部署产物(`build/`)和学习到的用户词库(`*.userdb`)。
3. librime 的默认交互习惯与拼说引擎协议(`protocol/engine/engine.proto`)有两处差异:部分选词时 librime 把已选文字留在预编辑开头而不是当场上屏,且在音节之间用空格分隔而不是撇号。

## 决定

1. **新建后端 `backends/wanxiang`(Rust + 薄 C 垫片调 `librime`)。**(C 垫片已被决策 0017 取代:下面关于 `cc`、`csrc/pw_rime.c` 和"不手写布局"的几条不再成立,其余照旧。)
   - `build.rs` 查找 `rime_api.h`(环境变量 `PINSHUO_RIME_INCLUDE`、`/usr/include`、`/usr/local/include`):找到时用 `cc` 编译 `csrc/pw_rime.c` 并链接 `librime`,打开 `cfg(pinshuo_rime)`;找不到时以"无引擎"占位方式通过编译,启动后健康状态报 `DependencyMissing`。这样宿主没有安装 `librime-devel` 时,根 Cargo 工作区的构建和测试不会被卡住。
   - 不使用 `bindgen`,只用 `csrc/pw_rime.c` 包一层薄 C 函数调用 `rime_get_api()`,结构体布局直接由系统 `rime_api.h` 保证。librime 的会话接口不保证并发安全,Rust 侧用一把互斥锁串行访问,并在 gRPC 层用 `tokio::task::spawn_blocking` 隔离同步阻塞调用。
   - 协议层(`src/engine.rs`)只依赖 `Ime` trait,测试替身 `MockIme` 与真实 `RimeIme` 共用同一套会话状态、快照和结果码转换。

2. **容器化以 Fedora 45 为基础镜像,万象数据不打进镜像。**
   - `backends/wanxiang/Containerfile` 使用 `registry.fedoraproject.org/fedora:45`,直接从发行版仓库安装 `librime`、`librime-lua`、`librime-octagram`(构建阶段加 `rust`、`cargo`、`gcc`、`librime-devel`),不需要额外的 `rime-data`。
   - 镜像只放二进制和运行时库,以非 root 用户 `pinshuo`(uid 1000)运行。万象数据目录(`wanxiang.schema.yaml`、`lua/`、`wanxiang-lts-zh-hans.gram`、`*.custom.yaml`)在运行时通过 `PINSHUO_WANXIANG_DIR`(默认 `~/.local/share/pinshuo/wanxiang`)以读写方式挂载到 `/var/lib/pinshuo/wanxiang`,部署产物 `build/` 和 `*.userdb` 留在宿主机卷里持久保存。容器不指向正在使用的桌面 `fcitx5/rime` 目录,避免词库锁和状态互相污染。
   - 先启动 gRPC 服务并报 `HealthReason::Starting`("万象方案正在部署"),再在后台阻塞线程部署方案并挂上引擎;缺少 `wanxiang.schema.yaml` 时报 `DependencyMissing`,不影响 Gateway 启动和其他后端。

3. **能力声明与会话模型。**
   - 只声明 `CAPABILITY_PINYIN`,`engine_exclusive = false`(每个 `session_id` 对应独立的 librime 会话,上限 32 个,超出时淘汰空闲会话),`speech_level = false`,`supports_vocabulary = false`。语音和 `SetVocabulary` RPC 返回 `UNIMPLEMENTED`。
   - 每次按键最多取 `max_candidates` 个候选(默认 100,CLI 范围 `1..=1000`),与协议的"全表返回"和 Gateway 的分页模型匹配。

4. **预编辑规范化与部分选词上屏模拟。**
   - **预编辑音节分隔符:** librime 在音节之间插入空格,后端输出时替换为撇号(`ctx.preedit.replace(' ', "'")`),长度不变、字节光标 `cursor` 不变,与 `backends/doubao` 和 Gateway 多拼音重放(`call_realign` 只接受字母和撇号)对齐。
   - **部分选词:** librime 选中词组前缀后默认留在组合里(`sel_start > 0`,预编辑变成"已选文字 + 剩余拼音")。后端检测到 `commit` 为空且 `sel_start > 0` 时,按 `sel_start` 在字符边界拆出已选文字作为 `commit_text`,取出剩余拼音字母与撇号,清空 librime 当前组合并重放剩余拼音,再以 `PinyinCode::Committed` 连同新的预编辑与候选一并返回。
   - **`consumed_lens` 留空:** 不逐个候选推断前缀消耗长度,留空表示"每个候选消耗整段预编辑"(符合 `engine.proto` 约定);选到部分候选时由万象后端自己拆出上屏并重放剩余拼音,Gateway 随后对其余拼音路重放对齐。

5. **编排与隐私。**
   - `deploy/compose.yaml` 新增 `wanxiang` 服务(置于 `profiles: [wanxiang]`,默认不启动);`deploy/pinshuo.sh` 支持 `build wanxiang`、`logs wanxiang`,并在 `up` 时检查 `PINSHUO_WANXIANG_DIR` 里是否存在 `wanxiang.schema.yaml`,有才启动万象容器,没有则跳过。
   - `deploy/gateway.toml` 与 `deploy/gateway.example.toml` 提供被注释的万象后端登记示例。因为只登记不写 `pinyin_engines` 会触发拼音能力冲突,启用万象需要同时取消后端登记和 `pinyin_engines` 的注释。
   - 拼音、预编辑、候选和上屏文字不写入后端日志;librime 最小日志级别默认设为 `2`(仅错误)且 `log_dir` 传空串(不落盘到用户目录)。

## 后果

- **放弃了:**
  - 部分选词后的句子级上下文联想和退格撤销选词。因为清空并重放剩余拼音之后,librime 只看到剩余拼音,不再保留刚上屏的前半句上下文,退格也只编辑剩余拼音。如果要保留这两项,就必须改动 `protocol/engine` 让前端和 Gateway 理解"预编辑里的已选定前缀",违背后端可替换与单后端路径稳定的原则。
  - 把万象方案和语法模型打进容器镜像。这样镜像小、不涉及词库版权与个人 `.custom.yaml` 补丁分发,代价是首次使用前需要用户在宿主机准备一份专用万象数据拷贝,首次启动部署方案需要十几秒。
  - 逐候选计算 `consumed_lens`。与多拼音聚合(0009)共用时,如果万象给出短前缀词而豆包也给出同字短词,两者的 `(文字, 消耗长度)` 键不会合并,但不影响选词后的对齐正确性。
- **要付出:**
  - 增加一个 Workspace crate(`backends/wanxiang`)和一个可选容器(`pinshuo-backend-wanxiang:local`),运行时依赖用户挂载可写的万象数据目录。
  - 若与豆包并存,必须在 `gateway.toml` 里配置 `pinyin_engines`。
- **验证情况:**
  - `cargo test -p pinshuo-backend-wanxiang --locked`(含单元测试与 gRPC 契约测试 `MockIme`)。
  - Fedora 45 工具链容器内(`backends/wanxiang/tests/run-in-container.sh test` 与 `build`):编译 C 垫片并链接真实 `librime`,运行单元测试、契约测试与真实 librime 集成测试(`tests/real_rime.rs`、`tests/real_rime_cap.rs`,使用最小测试方案 `mini`)。
  - `cargo test -p pinshuo-gateway --locked` 与 `cargo check --workspace --locked`。
  - 使用本机万象数据(`18.1.11` 拷贝,清理用户词库与 `build/` 后)在真实容器内通过 `backends/wanxiang/tests/smoke-real-wanxiang.sh` 冒烟验证(部署、中文打字、整句上屏、部分选词当场上屏与只留字母/撇号预编辑、回车上屏原始拼音、按键延迟)。
  - **未验证:** 万象容器与 Gateway、`backends/doubao` 在真实编排(`deploy/pinshuo.sh up`)下组成 `pinyin_engines = ["doubao", "wanxiang"]` 的端到端多拼音输入。
