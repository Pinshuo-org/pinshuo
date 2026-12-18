# Pinshuo (拼说)

English · [简体中文](README.zh-CN.md)

An input method for pinyin and voice that shares one session, with swappable backends. The open-source frontends, backends and related content are in this repository. The backend for the commercially licensed input method is not in the public repository; see [AGENTS.md](AGENTS.md).

*One session for pinyin and voice. Swap the engines behind it.*

## Layout

- `frontends/`: native frontends. `fcitx5/`, `ibus/` and `tsf/` (Windows). `core/` is the shared Rust core, and `ui/` is the UI helper process.
- `gateway/`: the Gateway container. It aggregates pinyin and voice candidates and routes them to backends.
- `backends/`: backend containers (Wanxiang pinyin, speech recognition services, and so on).
- `protocol/`: the contracts between frontends, the Gateway and backends.
- `crates/`, `tools/`: shared Rust crates and developer tools. `tools/pinshuo-cli` is the command-line `pinshuo`, which manages voice hotwords, voice terms, settings and the personal pinyin lexicon.
- `skills/`: skills for AI agents (`skills/pinshuo/` teaches an agent to use the command line).
- `deploy/`: container orchestration (`pinshuo.sh`, `compose.yaml`) and Gateway configuration.
- `records/`: the records center, a read-only statistics API and statistics page (`records/web/`, a PWA) that reads data from the collection service.
- `packaging/`: distribution packaging (RPM, DEB, APT, Arch and PPA source packages).
- `docs/`: architecture diagrams, decision records and testing requirements.

## Running and testing

- Container orchestration: `bash deploy/pinshuo.sh build|up|down|status|logs`. See `deploy/README.md`.
- The Gateway configuration is in `deploy/gateway.toml`. Field descriptions are in `deploy/gateway.example.toml`.
- Frontend core tests: `cargo test -p pinshuo-frontend-core`.
- Command line: `cargo build --release -p pinshuo-cli`, usage `pinshuo --help`. Tests: `cargo test -p pinshuo-config -p pinshuo-cli`.
- Building the frontends and backends directly on this machine (Fedora): dependencies and commands are in [docs/local-build.md](docs/local-build.md).
- Build and test commands for the other components are in the "Commands" section of [AGENTS.md](AGENTS.md).

## License

Apache-2.0. See [LICENSE](LICENSE) and [NOTICE](NOTICE).
