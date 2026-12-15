# 0039 拼音引擎方案:设置面板里一键换一组引擎

状态:已接受(2026-12-15)。补充 0025(拼音后端的偏好),不改它的契约和 Gateway 的选取规则。

## 背景

0025 让设置面板能逐个开关拼音后端。多引擎融合实验(`Pinshuo.Docs` 的 `experiments/fusion-eval/`,35000 条语料、10 个引擎)之后,哪几个引擎一起投票好,已经有数据可依:3 到 4 个最强的引擎好于全部引擎,万象的单键 p99 超过 150 毫秒限时,等等。但用户要自己对着十来个开关去凑,而且看不到每种组合的效果和代价。

## 决定

1. **内置五个方案,放在设置面板拼音页最上面的"方案"组。** 均衡(`rime-frost`、`libime`、`qqpinyin`,实验报告里"我们的选择")、效果优先(加万象)、首页优先(`rime-frost`、`rime-ice`、`qingjian`、`libime`、`qqpinyin`)、极速(`doubao`、`rime-frost`、`rime-ice`、`libime`)、单引擎(只有万象,对照)。方案表是 `frontends/ui/src/profiles.rs`,引擎 id 用后端 id。
2. **方案不是新的设置项,也不改契约。** 选一个方案就是把它的引擎列表整个写进 `pinyin-engines`(原来的列表不保留),和逐个开关写的是同一个文件。当前列表的引擎集合(不看顺序)等于某个方案,面板显示它被选中,否则显示"自定义"。逐个开关改动后同样重算。环境变量 `PINSHUO_PINYIN_ENGINES` 设着时不写,和逐个开关一致。
3. **方案里的引擎 Gateway 没有登记也允许选。** 卡片标出缺哪几路(`status`:`ready`、`missing`、`unknown`),说明"可以先选,现在只用已有的,它们登记后自动参与"。依据是 0025 第 3 条:Gateway 只用偏好与已登记后端的交集,交集为空或全连不上时忽略偏好、用全部可用的后端,输入不会因此失效。面板还没收到过 Gateway 的后端列表时(只有固定的四个常见后端),不据此说缺哪几路(`unknown`)。
4. **卡片上写实验里的数字,并写明它们是什么。** 首选(Top 1)、前三名加权、首页(Top 5)、最慢一路 p99、外部桥接数,抄自 `cost_subset.md` 的全样本表。它们是公开语料上的理想融合,延迟取自另一次单键测量,不是线上实测,不是对新数据的预测;万象的组合 p99 超过 150 毫秒限时,卡片用红字说明线上会丢键、实际效果低于数字。"均衡"是对默认组合的选择,不是已上线的默认:没有选方案时仍是 Gateway 配置的全部拼音后端。
5. **数字有两份,要一起改。** 一份在 `profiles.rs`(单元测试 `numbers_match_the_experiment_report` 固定它),一份在文档站的 `src/data/fusion-eval.ts` 和方案说明页 `research/pinyin-profiles`。实验重跑后先改文档站的数据,再改 `profiles.rs` 和这页正文。不做跨仓库的自动生成。
6. **"查看说明"链接按系统语言选文档。** QML 用 `Qt.locale().name`,`zh` 开头走 `https://pinshuo.hagicode.com/research/pinyin-profiles/`,其余走 `/en-US/research/pinyin-profiles/`(文档站只有这两种语言)。用 `Qt.openUrlExternally` 在系统浏览器里打开。设置面板其余文案仍是中文,不做界面本地化。
7. **引擎中文名放在 `profiles.rs` 里。** 白霜、雾凇、青简、libime 不加进 `engines.rs` 的 `DISPLAY_NAMES`,免得改变候选卡片上的显示名(`engines.rs` 的测试要求这几个 id 原样显示)。

## 后果

- 放弃了:把方案做成可编辑、可保存的用户自定义方案;命令行 `pinshuo` 里的方案(0038 说引擎启停暂不做)。
- 固定列表(`PINYIN_ENGINE_IDS`)没有改,没连上 Gateway 时方案卡片不判断缺不缺。
- 方案在同一批数据上挑出,引擎版本或语料变了要重跑实验并更新方案表;"均衡"在对话和问答场景低于十路全集,卡片上没有逐场景展开,文档里有。
- 验证:`profiles.rs` 和 `settings_panel.rs` 的单元测试;设置面板快照测试(`settings-pinyin-full`、`settings-pinyin-profile`,用 `PINSHUO_UI_SAMPLE_PINYIN_BACKENDS` 给一份缺 QQ拼音的虚构后端列表,PNG 肉眼检查过)。没有在真实 KDE 桌面上点过,也没有用真实的多个拼音引擎验证选方案后的候选。
