# Pinshuo(拼说)

[English](README.md) · 简体中文

拼说是一款结合拼音打字和语音听写的中文输入法。在 Linux 上配置语音后，打字时也能用语音补充。默认使用万象拼音。Windows 版有拼音和语音,语音还没在真机上试过。macOS 版有拼音和语音,真机只验收过一部分。

**[在浏览器里试用](https://pinshuo-demo.hagicode.com/)**(不用安装,语音和数据是编好的) · [文档](https://pinshuo.hagicode.com/)

## 在 Linux 上安装

在 x86_64 的 Fedora 44+、Debian 13+ 或 Ubuntu 25.04+ 上，可以用[发布页的安装脚本](https://github.com/Pinshuo-org/pinshuo/releases)搭配 fcitx5 或 IBus。先确认当前用户能运行 Podman 或 Docker。脚本会下载万象词库、启动后台服务并安装拼音输入法。

```bash
curl -fsSL https://github.com/Pinshuo-org/pinshuo/releases/latest/download/pinshuo-install.sh | bash -s -- install
```

1. 注销并重新登录，让输入法加载新配置。
2. 在 fcitx5 或 IBus 的输入法设置中添加**拼说**。
3. 在文本框里切到拼说，输入 `nihao`，在候选词里找「你好」。

**想用语音：** 在安装命令末尾加 `--with-voice`，装上语音输入组件。脚本不会启动语音识别服务，请按[部署指南](deploy/README.md#one-step-install-pinshuo-installsh)另行配置；所选服务可能需要模型文件或云服务凭据。

## 在 Windows 上安装

前往[发布页](https://github.com/Pinshuo-org/pinshuo/releases)下载并运行 `pinshuo-<版本>-windows-x86_64-setup.exe`。安装包未签名，Windows 可能会提示警告。在系统语言列表添加「中文（简体，中国）」，再在该语言的键盘设置中添加**拼说**。

打字所需的后台服务（Gateway 和万象拼音后端）以容器方式运行，所以要先安装并启动 [Docker Desktop](https://www.docker.com/products/docker-desktop/)（或 Podman）。安装包最后一页保持勾选**运行拼说设置**：它会下载万象数据（约 400 MB，按固定的 SHA-256 校验），启动两个容器，并让输入法连到它们。以后可以随时从开始菜单的「拼说设置」再运行一次，也可以运行同一发布页上的 `pinshuo-install.ps1`（`pinshuo-install.ps1 doctor` 会检查问题出在哪）。要用语音，运行 `pinshuo-install.ps1 install -Voice`，然后按住右 Alt 说话。请在 Docker Desktop 设置里打开「登录时启动」，否则重启后服务会消失。静默安装（`/S`）不会运行设置。详情见 [Windows 前端说明](frontends/tsf/README.md)、[部署指南](deploy/README.md)和[决策 0055](docs/decisions/0055-windows-one-click-install.md)。

## 在 macOS 上安装

先用 `pinshuo-install-macos.sh` 在容器(Docker Desktop、OrbStack 或 Podman)里起 Gateway 和万象,再装[发布页](https://github.com/Pinshuo-org/pinshuo/releases)的 `pinshuo-<版本>-macos-universal.pkg`,然后在「系统设置 > 键盘」里添加**拼说拼音**。安装包未签名。语音要在本机构建 SenseVoice 镜像,还没有用真实麦克风试过。步骤和验收范围见[在 macOS 上安装拼说](https://pinshuo.hagicode.com/user-guide/macos-install/)和 [macOS 前端说明](frontends/macos/README.md)。

## 更多资料

- [安装选项和故障排查](deploy/README.md#one-step-install-pinshuo-installsh)
- [各发行版安装包](packaging/README.md)
- [架构、目录和开发命令](AGENTS.md)

## 许可证

Apache-2.0,见 [LICENSE](LICENSE) 和 [NOTICE](NOTICE)。
