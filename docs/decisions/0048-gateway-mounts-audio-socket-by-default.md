# 0048 Gateway 默认挂宿主机的音频 socket,并在不一致时警告

状态:已接受(2026-12-16)。补充 0045:协议和 Gateway 代码不变,只改 `deploy/pinshuo.sh` 的默认行为。

## 背景

0045 让识别容器(sensevoice、funasr、qwen、azure、xunfei)改用 `--audio-input`:它们不再自己读麦克风,音频由 Gateway 用 `parec` 采集后推给它们。`PINSHUO_AUDIO_INPUT=1` 这一个开关同时管两件事:识别容器带 `--audio-input` 且不挂音频 socket,以及 Gateway 挂宿主机的音频 socket。

只要重启 Gateway 时忘了带这个变量,Gateway 就没有音频 socket,采集起不来。按 0045 第 6 条,声明了 `audio-input` 的引擎这一段整体不可用,而且不会回退去读别的麦克风。这是静默的:Gateway 健康检查是绿的,拼音照常,只有按语音键才发现。2026-12-16 重启 Gateway 时靠观察旧容器的挂载才发现要带这个变量。

## 决定

1. **Gateway 默认挂音频 socket:宿主机上有 `PINSHUO_PULSE_SOCKET`(默认 `$XDG_RUNTIME_DIR/pulse/native`)就挂,没有就不挂,不报错。** 没有后端声明 `audio-input` 时 Gateway 不会起采集命令(`speech_audio_command`),多挂一个 socket 没有任何影响。
2. **`PINSHUO_AUDIO_INPUT` 对 Gateway 的含义:** 不设是上面的默认;`0` 明确不挂;`1` 要求 socket 必须存在,不存在就报错(与之前一致)。
3. **识别容器那一半不变。** `PINSHUO_AUDIO_INPUT=1` 才给识别容器加 `--audio-input`、不挂 socket;缺省仍是它们自己读麦克风。0045 要求识别容器镜像是新版,所以这一半不能默认打开。
4. **`up` 和 `restart-asr` 结束时检查一次:** 有识别容器已经是 `--audio-input`、而运行中的 Gateway 没有挂音频 socket 时,在标准错误打印警告,说明这些引擎的语音现在不可用以及怎么处理。只警告,不改任何容器;Gateway 没在运行时不说。

## 放弃了什么

- **把 `PINSHUO_AUDIO_INPUT` 整个默认为 1。** 会让用旧镜像新起识别容器的人直接没有声音。
- **让 Gateway 在采集失败时回退到别的麦克风。** 0045 第 6 条已经否决:同一次按住会有两路不同步的音频。
- **`compose.yaml` 没有改。** 它的 Gateway 服务另有挂载写法,这条只管 `deploy/pinshuo.sh`。

## 实现情况

2026-12-16:`deploy/pinshuo.sh` 的 Gateway 挂载、`asr_containers_with_audio_input`、`gateway_has_audio_socket`、`warn_audio_input_mismatch`,以及帮助文字。验证:

- 假 `podman` 下四种组合(没挂且是 `--audio-input` 会警告;已挂、不是 `--audio-input`、Gateway 没运行都不警告)。
- 真实环境只读检查:识别出 5 个 `--audio-input` 容器,Gateway 已挂,无警告。
- 不带 `PINSHUO_AUDIO_INPUT` 重启 Gateway:容器挂上了 `/tmp/pulse-native`,健康,语音可用。

没有自动化测试(脚本没有测试框架);`deploy/tests/probe-smoke.sh` 只覆盖校验程序。
