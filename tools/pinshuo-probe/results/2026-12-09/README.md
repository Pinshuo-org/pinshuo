# 校验结果 2026-12-09

用 `tools/pinshuo-probe` 对部署里登记的 8 个后端各跑一次的 JSON 结果,每个后端一个文件。结果:全部通过,0 警告,0 失败。

- 代码版本:`9f24b3c`(`target/debug/pinshuo-probe`)。
- 公共选项:`--strict --format json`;`--require` 与 `deploy/pinshuo.sh` 的 `probe_requires` 一致。
- 拼音后端(`doubao`、`xunfei`、`wanxiang`、`sogou`)另加 `--expect-candidate nihao=你好 --expect-candidate zhongguo=中国 --expect-candidate shurufa=输入法`,P14 三项都通过。
- `doubao`、`xunfei`、`azure` 的 S7 为 `skip`:检查期间没有声音输入,引擎判定无语音,会话已结束,不需要确认。真实识别质量不在这里测。
- 结果文件只有检查编号和状态,不含候选、上屏或识别文字(没有加 `--show-text`)。

| 后端 | 通过 | 跳过 |
| --- | --- | --- |
| `doubao` | 36 | 1 |
| `xunfei` | 37 | 1 |
| `sogou` | 24 | 0 |
| `wanxiang` | 23 | 0 |
| `sensevoice` | 19 | 0 |
| `funasr` | 19 | 0 |
| `qwen` | 19 | 0 |
| `azure` | 19 | 1 |

重跑:`bash deploy/pinshuo.sh probe`;逐个存 JSON 时直接调 `target/debug/pinshuo-probe unix:$XDG_RUNTIME_DIR/pinshuo/<id>.sock --strict --format json ...`。
