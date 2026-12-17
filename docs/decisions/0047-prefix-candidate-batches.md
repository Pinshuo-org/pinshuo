# 0047 面板输入:选中只吃前缀的候选,剩下的字母另起一段,逐批确认

状态:提议(2026-12-16)。补充 0021 和 0046,不推翻它们:分段状态机、按修订号收结果、本地回显、整句精修都照用;这里补的是"选中候选之后,没被这个候选吃掉的字母怎么办",以及"确认过的段后面再打字怎么办"。**已实现并通过测试:** 协议字段 `consumed`、Gateway 带上它、前端核心的拆段和后备推断;**没有验证:** 真机和真实后端上的手感,见"实现情况"。

## 背景

用户在面板输入里一口气打完整句(比如四个字的拼音),候选里有整句,也有只对上前面几个字的(`你好`)。想要的是整句输入、逐批确认:选中前两个字,接着打字时,只判断后面的字母怎么组成,前面已经选好的不再被动。

之前的行为(0021、0046)有两个缺口:

1. **选中候选只给这一段打个"已选"的标记,光标跳到段末。** 接着打字,字母追加进同一段,`Segment::edited` 作废选择、整段重新解析。前面选好的被淘汰,整串又一起判断。
2. **前端分不清整段候选和只吃前缀的候选。** `segment_resolved` 只有 `texts`。Gateway 的分段路径本来只放整段候选(`consumed` 等于字母数),但后端不报 `consumed_lens` 时 `normalize_consumed` 把所有候选都当整段,前缀候选就混进来了(0046 第 4 条在运行中的 Gateway 上看到的正是这个)。前端把"你好"当成 `nihaoshijie` 整段的文字,上屏时 `shijie` 凭空消失。

## 决定

1. **协议:`PinyinSegmentResolved` 加可选字段 `repeated uint32 consumed = 7`。** 与 `texts` 等长,每项是选中该候选后消耗的字母数,等于这一段字母数的是整段候选,小于的只吃前缀。长度不符、缺失、某项为 0 或超过字母数,一律当整段。新增字段、不复用字段号,旧前端忽略它,旧 Gateway 不发它。
2. **Gateway 放开分段路径的整段过滤。** 原先 `pinyin_segments.rs` 只留消耗等于整段的候选;现在只丢空文字,前缀候选也推,带着 `consumed`。融合排序不变:整段的 A 级在前,前缀的在后(0018、0009)。所以首页候选不会被前缀候选挤掉,前端要的"逐批"候选在后面几页。
3. **前端后备推断(后端没报消耗字数时)。** 字母能干净切成 `m` 个音节(没有打了一半的尾巴)、候选全是汉字、只有 `n < m` 个字时,它不可能拼出全部字母(一个字一个音节,`m` 是最少的音节数),按前 `n` 个音节算它的消耗。含英文、标点、更长的词(预测)、没打完的音节(`nihaosh`)和简拼(`nhsj`)一律不动。这是对"一字一音节"的启发式,与 0046 第 4 条的对齐同一个前提,不依赖后端。
4. **选中只吃前缀的候选:拆成左右两段。** 左段是原字母的前 `k` 个,带着选中的文字,状态"锁定",之后不再被重新判断;它的候选页是原候选里同样吃 `k` 个字母的那些(它们整段对得上左段的字母),不用再向后端要。右段是剩下的字母,新建,向后端要候选,光标落在它的末尾。接着打字或再选词只影响右段,可以一批一批确认。旧段的未回结果请求被取消,迟到的结果因段号不存在被丢弃。这条在流式模式和面板输入里都生效(原来前缀候选会丢字母,是缺陷,不是 0021 的设计)。
5. **选中整段候选后,面板输入里接着打字另起一段。** 自动切块开着、光标在已确认(选中过或空格确认过)的段末,新字母开新段,不追加进去。前面的选择不会被作废。没开自动切块的流式模式仍是 0021 的行为:追加进同一段,选择作废,这条不动。要回头改已确认的段,用退格(段首并入前一段并重新解析)或点格子,和 0046 一致。
6. **高亮一个前缀候选还没确认时,字母不丢。** `Segment::display()` 在选中项只吃前缀时,在文字后面接上没吃掉的字母(`你好shijie`),预编辑、空格上屏、回车上屏都用它,所以任何路径上屏都不会让字母消失。吃前缀的段不按字分格(对不上字数)、不作为整句精修的上下文。
7. **整句精修照旧。** 拆段之后右段的左邻是锁定段,0046 第 8 条会用整句候选里能接上左边文字的那一截,把右段的候选排到最前(例如左边选了"你好",右段"shijie"的候选里"世界"排第一)。

## 放弃了什么

- **左段不重新向后端要候选。** 只有原候选里恰好吃 `k` 个字母的那些;如果用户回头想换左段的词,候选比一次全新解析少。要更多可以删掉左段的文字重打。以后需要时,在拆段时另发一次请求(`Segment::seeded`)即可,不改协议。
- **前缀候选的分页不单独排序。** 完全沿用 Gateway 融合后的顺序。
- **没有给前缀候选加视觉区分。** 卡片上整段候选和前缀候选看起来一样,选中后才看出分段;是否需要标出"只对上前几个字"留到真机试用后。

## 后果

- 要付出:协议多一个可选字段;Gateway 分段路径的候选变多(整段在前,单次最多 `MAX_TEXTS` 个不变);前端核心多一个后备推断和一个拆段动作。`Segment::display()` 返回 `Cow<str>`。
- 没有改变:`classic` 路径、同步组合(`PinyinKey`、`PinyinSelect`)、整段候选的行为、后端协议。
- 隐私:推断和拆段全在前端内存里,不记日志;Gateway 的日志仍不含拼音和候选文字。

## 实现情况

2026-12-16。

- 协议:`protocol/client/client.proto` 的 `PinyinSegmentResolved.consumed`,冻结清单 `crates/pinshuo-proto/tests/client_contract.rs`,`protocol/client/README.md`。
- Gateway:`gateway/src/frontend/pinyin_segments.rs`(去掉整段过滤,`emit` 带 `consumed`)。测试 `segment_results_say_how_many_letters_each_candidate_consumes`(`gateway/tests/client_multi_pinyin.rs`)。
- 前端核心:`frontends/core/src/segments.rs`(`Resolution::consumed`、`normalize` 里的后备推断、`select_in_page` 返回要执行的事并按前缀拆段、`type_letter` 在已确认段末另起一段、`display` 带上没吃掉的字母),`syllables::all_han`,`segment_input.rs`、`pinyin.rs` 接线。单元测试 10 个(`segments.rs` 末尾,含坏的 `consumed`、后备推断、不猜没打完的音节和简拼);按键层 2 个(`segmented_keys.rs` 的 `panel_picking_a_prefix_candidate_then_typing_only_re_resolves_the_rest`、`panel_can_pick_batch_after_batch`)。
- `cargo test -p pinshuo-frontend-core -p pinshuo-gateway -p pinshuo-proto -p pinshuo-config -p pinshuo-fcitx5-core` 通过。

**没有实现、没有验证:**

- 真机上的手感:选前两个字、接着打字、再选、空格上屏,在 KDE Wayland 的真实应用里走一遍(`frontends/ui/tests/real-desktop.sh`,按 `AGENTS.md` 只在用户同意时跑);fcitx5 容器集成场景(`frontends/fcitx5/tests/run-in-container.sh pinyin`)和 IBus 容器单元测试这次没有跑。
- 2026-12-16 用 `long_input_probe` 在运行中的万象上查 `nihaoyanizhidaoma`:100 个候选,前三个是 `你好呀你知道吗`、`你好呀你知道`、`你好呀`,后两个字数少于 7 个音节,会被当作只吃前缀;核心里用同样的句子复现并通过(`panel_picking_the_first_words_of_a_long_sentence_keeps_the_rest`)。本机当时装的 fcitx5 插件和 Gateway 容器都早于这次改动,要重装后才生效。
- 真实后端(万象、搜狗等)报的 `consumed_lens` 与后备推断的出入:推断只在字数少于最少音节数时介入,与后端报的不冲突,但没有在真实数据上统计过误判。
- TSF(Windows)前端没有接面板输入,所以不受影响,也没有验证。
