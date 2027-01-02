# Pinshuo (拼说)

English · [简体中文](README.zh-CN.md)

Pinshuo is a Chinese input method that combines pinyin typing and voice dictation. With voice configured on Linux, you can type and dictate in the same input session. The default pinyin setup uses Wanxiang Pinyin. The Windows edition has pinyin and voice; Windows voice has not been tried on real hardware. The macOS edition has pinyin and voice, and has only been partly verified on real hardware.

**[Try it in your browser](https://pinshuo-demo.hagicode.com/)** (nothing to install; voice and data are made up) · [Documentation](https://pinshuo.hagicode.com/en-US/)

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

The background typing services (the Gateway and the Wanxiang pinyin backend) run as containers, so [Docker Desktop](https://www.docker.com/products/docker-desktop/) (or Podman) must be installed and running first. On the installer's last page, leave **Run the Pinshuo setup** ticked: it downloads the Wanxiang data (about 400 MB, checked against a fixed SHA-256), starts the two containers and points the input method at them. You can run it again any time from the Start menu entry **Pinshuo setup**, or run `pinshuo-install.ps1` from the same release (`pinshuo-install.ps1 doctor` checks what is wrong). For voice, run `pinshuo-install.ps1 install -Voice`, then hold right Alt to speak. Turn on *Start Docker Desktop when you sign in*, or the services are gone after a restart. A silent install (`/S`) does not run the setup. See the [Windows frontend guide](frontends/tsf/README.md), the [deployment guide](deploy/README.md) and [decision 0055](docs/decisions/0055-windows-one-click-install.md).

## Install on macOS

Start the Gateway and the Wanxiang backend in containers (Docker Desktop, OrbStack or Podman) with `pinshuo-install-macos.sh`, install `pinshuo-<version>-macos-universal.pkg` from [Releases](https://github.com/Pinshuo-org/pinshuo/releases), then add **拼说拼音** in System Settings > Keyboard. The package is unsigned. Voice needs a SenseVoice image built on your Mac and has not been tried with a real microphone. Steps and what has been verified: [install on macOS](https://pinshuo.hagicode.com/en-US/user-guide/macos-install/) and the [macOS frontend guide](frontends/macos/README.md).

## More information

- [Installation options and troubleshooting](deploy/README.md#one-step-install-pinshuo-installsh)
- [Distribution packages](packaging/README.md)
- [Architecture, source layout and developer commands](AGENTS.md)

## License

Apache-2.0. See [LICENSE](LICENSE) and [NOTICE](NOTICE).
