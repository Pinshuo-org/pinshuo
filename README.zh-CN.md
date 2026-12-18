# Pinshuo(拼说)

[English](README.md) · 简体中文

拼说是一款结合拼音打字和语音听写的中文输入法。在 Linux 上配置语音后，打字时也能用语音补充。默认使用万象拼音。Windows 版目前只支持拼音。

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

安装包不包含打字所需的后台服务。还需要单独启动 Gateway 和拼音后端，并为 Windows 输入法[配置本机连接](docs/decisions/0015-windows-tsf-thin-dll-and-proxy.md)。详情见 [Windows 前端说明](frontends/tsf/README.md)和[部署指南](deploy/README.md)。

## 更多资料

- [安装选项和故障排查](deploy/README.md#one-step-install-pinshuo-installsh)
- [各发行版安装包](packaging/README.md)
- [架构、目录和开发命令](AGENTS.md)

## 许可证

Apache-2.0,见 [LICENSE](LICENSE) 和 [NOTICE](NOTICE)。
