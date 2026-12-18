# Pinshuo (拼说)

English · [简体中文](README.zh-CN.md)

Pinshuo is a Chinese input method that combines pinyin typing and voice dictation. With voice configured on Linux, you can type and dictate in the same input session. The default pinyin setup uses Wanxiang Pinyin. The Windows edition supports pinyin only.

## Install on Linux

On x86_64 Fedora 44+, Debian 13+ or Ubuntu 25.04+, use the [release installer](https://github.com/Pinshuo-org/pinshuo/releases) with fcitx5 or IBus. Make sure you can run Podman or Docker as your regular user. The script downloads the Wanxiang dictionary, starts the background services and installs the pinyin input method.

```bash
curl -fsSL https://github.com/Pinshuo-org/pinshuo/releases/latest/download/pinshuo-install.sh | bash -s -- install
```

1. Log out and back in so your input method can load the new configuration.
2. Add **Pinshuo** in the fcitx5 or IBus input settings.
3. Switch to Pinshuo in a text box and type `nihao`. Look for `你好` in the candidates.

**To use voice:** Add `--with-voice` to the install command to install the voice input package. It does not start a speech recognition service. Follow the [deployment guide](deploy/README.md#one-step-install-pinshuo-installsh) to set up a service; depending on which one you choose, you may need model files or cloud credentials.

## Install on Windows

Download `pinshuo-<version>-windows-x86_64-setup.exe` from [Releases](https://github.com/Pinshuo-org/pinshuo/releases) and run it. The installer is unsigned, so Windows may show a warning. Add Chinese (Simplified, China) to your Windows language list, then add **Pinshuo** under that language's keyboards.

The installer does not include the background typing services. You need a running Gateway with a pinyin backend and a [loopback connection configured for the Windows input method](docs/decisions/0015-windows-tsf-thin-dll-and-proxy.md). See the [Windows frontend guide](frontends/tsf/README.md) and [deployment guide](deploy/README.md) for details.

## More information

- [Installation options and troubleshooting](deploy/README.md#one-step-install-pinshuo-installsh)
- [Distribution packages](packaging/README.md)
- [Architecture, source layout and developer commands](AGENTS.md)

## License

Apache-2.0. See [LICENSE](LICENSE) and [NOTICE](NOTICE).
