# vocab-corpus:带热词标注的合成语料

用来回答一个问题:**热词表加上 Gateway 的词表修正(决策 0008 精确替换、决策 0036 读音模糊匹配和多引擎共识),
能让识别结果里多出现多少该有的热词?** 做法:从热词造句、合成语音、用本机识别模型识别、再把识别文字交给 Gateway 的修正代码重放,数"期望的热词出现了没有"。

## 它不是什么

- **不是真人语音。** 合成音色干净、发音标准、没有口音和噪声。结果是"在理想声音下的上限参考",不是真实召回率。
- 两个识别引擎(SenseVoice、Fun-ASR-Nano)的错常常相同,"多引擎共识"这一列比真实多引擎更悲观也更乐观(共同错误被保护),别当成独立证据。
- 没有 qwen、azure、xunfei 的结果。
- 语料、音频、识别结果**不放进仓库**:一律写到 `~/.local/share/pinshuo/vocab-corpus/`(音频几百 MB)。仓库里只有生成它们的脚本和热词表。

## 文件

| 文件 | 作用 |
| --- | --- |
| `terms.tsv` | 84 个术语,四类:`en-special`(英文专名,`HagiCode`、`MkDocs`、`SQLite`)、`en-common`(常见英文词,`token`、`rebase`)、`zh-coined`(自造概念,`锁文件`、`作用域`)、`zh-short`(两字词)。含"念法"列(英文专名可有多种念法)。 |
| `vocabulary/hotwords/corpus.txt`、`vocabulary/voice-terms/corpus.txt` | 对应的热词表和术语表,格式同 `hotwords/`、`voice-terms/`(决策 0008)。 |
| `gen_corpus.py` | 确定性地生成句子:每个术语套 12 个中文和 4 个英文载体句,再加两个术语的拼接句,再加不含热词的负例(包含 `压缩文件`、`作用于` 这样读音相近的陷阱)。输出到标准输出。 |
| `synth.py` | 合成语音(`--tts melo` 本地 MeloTTS,或 `--tts edge` 在线 edge-tts)。 |
| `recognize.py` | 用本机 sherpa-onnx 模型识别(`sensevoice`、`funasr`),写 `results-<引擎>.jsonl`。 |
| `../../gateway/src/vocabulary_replay.rs` | 忽略的测试 `vocab_replay`:对每条识别结果依次做 原样 / 精确 / 模糊 / 多引擎对照 四种处理,按引擎和类别打表。 |

## 跑一遍

准备(一次):

```sh
uv venv ~/.local/share/pinshuo/vocab-corpus/venv
~/.local/share/pinshuo/vocab-corpus/venv/bin/pip install sherpa-onnx numpy edge-tts   # 另需 ffmpeg
# MeloTTS 模型(只有 --tts melo 要):
# https://github.com/k2-fsa/sherpa-onnx/releases/download/tts-models/vits-melo-tts-zh_en.tar.bz2  解压到一个新目录
# 识别模型:SenseVoice 和 Fun-ASR-Nano 的 int8 模型,路径见 recognize.py 顶部常量(用拼说的 sensevoice、funasr 服务同一份)。
```

```sh
D=~/.local/share/pinshuo/vocab-corpus; PY=$D/venv/bin/python
T=tools/vocab-corpus
mkdir -p $D/edge && python3 $T/gen_corpus.py > $D/corpus.jsonl && cp $D/corpus.jsonl $D/edge/
$PY $T/synth.py --tts edge --corpus $D/corpus.jsonl --out $D/edge --concurrency 3   # 联网;并发太高会连不上
$PY $T/recognize.py --engine sensevoice --dir $D/edge
$PY $T/recognize.py --engine funasr --dir $D/edge --threads 6

PINSHUO_VOCAB_DIR=$PWD/$T/vocabulary PINSHUO_REPLAY_DIR=$D/edge PINSHUO_REPLAY_OUT=$D/edge/replay-details.jsonl \
  cargo test -p pinshuo-gateway --lib vocab_replay -- --ignored --nocapture
```

`PINSHUO_REPLAY_OUT` 可省;它写出每条的原样、精确、模糊、对照文字(含识别文字,只在本机)。

## 隐私

- 合成用的句子是造出来的,不含任何真实内容。edge-tts 是微软的在线服务,只会收到这些合成句子。**不要**把真实录音或真实识别文字放进这条流水线送出去。
- 重放测试只在本机读写文件,不写日志。

## 读表

- **原样**:引擎吐出的文字里,期望的热词逐字出现(区分大小写)的比例。
- **宽松**:忽略大小写、空格、标点后出现的比例,用来区分"根本没认出来"和"认出来但写法不对"。
- **精确 / 模糊 / 多引擎对照**:依次叠加精确替换、读音模糊匹配、共识保护之后的比例。
- **误改句数**:负例句子里,词表里的某个词凭空出现(原样里没有)的句数。
