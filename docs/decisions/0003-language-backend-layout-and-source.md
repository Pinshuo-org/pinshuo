# 0003 语言、后端布局与代码来源

状态:已接受(2026-12-06)

系统托盘的范围由 [0011](0011-system-tray-status.md) 更新。

Windows 前端的实现语言由 [0016](0016-windows-frontend-in-rust.md) 改为 Rust;下面"前端是 C++"对 Windows 不再成立。

## 背景

0001 定下了原生前端、Gateway 和容器后端,并写明"实现语言还没选定,等第一份代码到位时另写一份决策记录"。0002 选定了 gRPC 作为传输,契约用 `.proto` 描述。现在要开始写代码,需要定下四件事:实现语言、后端目录怎么排、拼音和语音在豆包后端里怎么放、代码从哪里来。

这一期做 Linux 端到端的最小切片:fcitx5 前端经 gRPC 连 Gateway,Gateway 经引擎协议连后端容器。代码不是整体搬家,而是从台阶输入法(`newbe-mono/repos/taijie-ime`)和豆包输入服务(`newbe-mono/repos/doubao-input-service`)精选复制后演化。

## 决定

### 1. 实现语言:Rust;前端是 C++

- Gateway、假后端、豆包后端、探测工具都用 Rust,放在 `repos/pinshuo` 根的一个 Cargo 工作区里。RPC 用 tonic 和 prost。
- 工作区用 `protoc-bin-vendored` 提供 protoc,本机和容器里都不需要单独安装 protoc。
- `frontends/fcitx5/` 是原生 fcitx5 插件,用 C++ 和 CMake 构建,链接 gRPC C++。它是独立目录,不进 Cargo 工作区。构建和测试在 podman 容器里进行。

### 2. 后端目录布局:按引擎一个目录,能力以声明为准

`repos/pinshuo` 下的目录:

| 目录 | 内容 |
| --- | --- |
| `crates/pinshuo-proto` | 由 `protocol/` 生成的 Rust 代码 |
| `gateway/` | Gateway:后端登记、能力发现、健康检查、降级、前端 gRPC 服务 |
| `backends/fake/` | 假后端(拼音和语音,可注入延迟与失败),供全部自动测试使用 |
| `backends/doubao/` | 豆包后端:一个容器,同时声明拼音和语音能力 |
| `tools/probe/` | 延迟探测工具 |
| `deploy/` | Gateway 与假后端的容器镜像、编排示例、Gateway 配置示例 |
| `tests/e2e/` | 容器级端到端脚本 |
| `frontends/fcitx5/` | fcitx5 插件(C++,独立 CMake) |

规则:

- **按引擎一个目录。** 一个引擎一个目录,一个目录一个容器。
- **能力以声明为准。** 后端在引擎协议的能力声明里说明自己提供哪些能力(拼音、语音)。Gateway 只按声明路由,不按目录名或容器名推断能力。
- **豆包是一个容器、两种能力。** `backends/doubao/` 同时声明拼音和语音。两种能力共用同一个豆包引擎,引擎互斥:同一时间只有一个会话占用引擎(拼音和语音不能同时进行)。Gateway 不因此拆成两个容器。
- **这一期每种能力只路由到一个后端。** 多后端聚合、优选、排序不在本期。

### 3. 代码来源与精选清单

来源仓库(只读,不修改、不删除):

- `newbe-mono/repos/taijie-ime`,提交 `c748d01`。来源一,Linux 台阶输入法的 fcitx5 插件。
- `newbe-mono/repos/doubao-input-service`,提交 `86b8fb1`。来源二,豆包输入服务的 Rust 实现。

复制进本仓库的文件(精选):

来源二(`rust/src/`,进 `backends/doubao/`):

- `engine.rs`:豆包引擎的适配层和按键辅助。
- `service/mod.rs`:拼音组合和语音会话状态机。改为按引擎协议暴露,不沿用原来的 Unix socket 接口。
- `pinyin.rs`:拼音码和候选处理。
- `lines.rs`、`error.rs`、`paths.rs`:适配层的行协议、错误类型、运行时路径。

来源一(`src/fcitx5/`,进 `frontends/fcitx5/`):

- `candidate-paging.h`、`candidate-rules.h`:候选窗每页 5 个、翻页和选词规则。
- `speech-sessions.h`、`voice-hotkey.h`:语音会话和按住右 Alt 的热键。
- 测试底座参考 `tests/run-in-container.sh`、`tests/plugin-entry-harness.cpp`、`tests/plugin_entry_fixture.py`(真实插件在进程内 fcitx5 里,用假输入框测试)、`tests/candidate-paging-harness.cpp`、`tests/candidate-rules-harness.cpp`。

这些文件是复制后改写的,不是原样保留。各文件改动在提交说明里写明。

不迁移(本期不做):

- 来源二:`server.rs`(旧的 Unix socket 服务,由 gRPC 替代)、`cli.rs`、`usage.rs`、`events/`、`vocab/`(词表、输入事件、统计和命令行)。
- 来源一:`doubao-service-client.h` 和 `doubao-pinyin-transport.h`(旧 socket 客户端,由 gRPC 替代)、`rime-pinyin-backend.h`(Rime 后端)、`english-*`(英语练习)、`stats-events.h`、`doubao-stats-adapter.h`、`homophones.h`、`speech-correction.h`、`speech-metrics.h`、`speech-replay-backend.h`、`toolbar-visibility.h`(工具栏)、`fake-input-service.py`(由 `backends/fake/` 代替)。
- 候选卡片、语音浮窗、设置面板、KDE 托盘、讯飞、Azure、本地、Qwen、Fun-ASR 等引擎。

约定:

- 复制进来的代码必须能在本仓库独立构建和测试,不依赖来源仓库的路径。
- 日志不记录识别文字。
- 豆包安装包、运行时前缀、登录状态、`target/` 和 `build/` 不进仓库。
- 后来(2026-12-08)整个 `backends/doubao/` 也移出版本库,只在本机,见 `AGENTS.md` 的"约定"和决策 0012 的"范围";本记录里关于它的文件清单只说明当时的来源,不再对应版本库里的内容。

### 4. 与 0001、0002 的关系

- **0001 的"实现语言还没选定"由本记录补全。** 0001 的其他决定不变:前端原生、中间一个 Gateway、后端都是容器、三份契约、外发出口独立、本期不做 Reducer。本记录只补语言和布局,不改 0001 的正文。
- **0002 的 gRPC 传输是本记录的前提。** Rust 侧的 tonic/prost 与 C++ 侧的 gRPC 都来自 0002 选定的 gRPC。0002 的状态由 DOC2 在延迟原型通过后改为已接受,本记录不改它。
- **契约目录不变。** `protocol/client/` 和 `protocol/engine/` 仍由 0002 管,`.proto` 遵守不复用字段号、新增字段可选的规则。

## 后果

- 语言统一为 Rust,后端和 Gateway 共用一个工作区、一个 `Cargo.lock`。代价是 C++ 前端要单独维护构建(CMake 与容器)。
- 豆包后端的一个容器同时服务拼音和语音。代价是两种能力互斥,拼音与语音不能并行;好处是只有一份引擎和一套适配代码。
- 能力以声明为准,新增引擎只需要一个目录和一份声明,Gateway 不用改。
- 精选复制意味着两份来源代码会分叉,来源提交号写在本记录里,以便以后对照。
- 放弃了:整体搬迁来源仓库、在本期支持 Rime 和其他语音引擎、Windows 和 macOS 前端。
