# Pinshuo(拼说)

[English](README.md) · 简体中文

拼音和语音共用一个会话、后端可替换的输入法。开源部分的前端、后端和相关内容都在本仓库;商业授权输入法的后端不在公开仓库里,见 [AGENTS.md](AGENTS.md)。

*One session for pinyin and voice. Swap the engines behind it.*

## 目录

- `frontends/`:原生前端。`fcitx5/`、`ibus/`、`tsf/`(Windows),`core/` 是共用的 Rust 核心,`ui/` 是界面辅助进程。
- `gateway/`:Gateway 容器,聚合拼音与语音候选,路由到后端。
- `backends/`:后端容器(万象拼音、语音识别服务等)。
- `protocol/`:前端、Gateway、后端之间的契约。
- `crates/`、`tools/`:共用的 Rust crate 与开发工具。`tools/pinshuo-cli` 是命令行 `pinshuo`,管理语音热词、语音术语、设置和个人拼音词库。
- `skills/`:给 AI 代理用的 skill(`skills/pinshuo/` 教它用命令行)。
- `deploy/`:容器编排(`pinshuo.sh`、`compose.yaml`)和 Gateway 配置。
- `records/`:记录中心,只读统计 API 和统计页面(`records/web/`,PWA),读收集服务的数据。
- `packaging/`:发行版打包(RPM、DEB、APT、Arch 和 PPA 源码包)。
- `docs/`:架构图、决策记录和测试要求。

## 运行与测试

- 容器编排:`bash deploy/pinshuo.sh build|up|down|status|logs`,说明见 `deploy/README.md`。
- Gateway 配置在 `deploy/gateway.toml`,字段说明见 `deploy/gateway.example.toml`。
- 前端核心测试:`cargo test -p pinshuo-frontend-core`。
- 命令行:`cargo build --release -p pinshuo-cli`,用法 `pinshuo --help`;测试 `cargo test -p pinshuo-config -p pinshuo-cli`。
- 本机(Fedora)直接构建各个前端和后端:依赖和命令见 [docs/local-build.md](docs/local-build.md)。
- 其余组件的构建和测试命令见 [AGENTS.md](AGENTS.md) 的"命令"一节。

## 许可证

Apache-2.0,见 [LICENSE](LICENSE) 和 [NOTICE](NOTICE)。
