# Pinshuo(拼说)

拼音和语音共用一个会话、后端可替换的输入法。前端、后端和相关内容都在本仓库。

*One session for pinyin and voice. Swap the engines behind it.*

## 接入商业输入法

本仓库不含把商业授权输入法接成后端的做法和代码。想自己接,可以用 [`docs/commercial-backend-prompt.md`](docs/commercial-backend-prompt.md) 里的中英文提示词,交给你自己的 AI 助手在本机完成;`backends/sogou/`、`backends/xunfei/`、`backends/doubao/` 下各有一份预填好名称的 `PROMPT.md`。

*This repository does not include how to connect a commercially licensed IME as a backend. To do it yourself, hand the Chinese or English prompt in [`docs/commercial-backend-prompt.md`](docs/commercial-backend-prompt.md) to your own AI assistant and let it work on your machine.*

## 许可证

Apache-2.0,见 [LICENSE](LICENSE) 和 [NOTICE](NOTICE)。
