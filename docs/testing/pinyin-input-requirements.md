# 拼音输入的测试要求

这份文档把"超长输入、回滚、退格、回车等各种输入情况下结果符合预期"写成可检查的要求,并指出每条由哪个测试守着。
改拼音相关代码时,先看对应的要求有没有被改变;要求变了,先改这里,再改测试。

"暂存区"指用户已经敲下、还没上屏的内容:同步路径里是 Gateway 返回的预编辑和候选页,流式分段输入(决策 0021)里是前端本地的分段列表。
"预测效果"指系统替用户做的猜测:首选候选、候选排序、流式解析给每一段选中的文字,以及输入上下文对候选的重排(决策 0022)。

## 怎么跑

| 范围 | 命令 |
| --- | --- |
| 前端核心(按键矩阵、模型、长度边界) | `cargo test -p pinshuo-frontend-core --test segmented_keys --test segmented_model --test segmented_limits` |
| 万象后端引擎层(模拟输入法,不需要 librime) | `cargo test -p pinshuo-backend-wanxiang --test engine_model` |
| Gateway 端到端(真 Gateway + 假后端,走 gRPC) | `cargo test -p pinshuo-gateway --test client_pinyin -- long_input rolling_back random_key` |
| 候选重排的性质 | `cargo test -p pinshuo-gateway --lib context` |
| 个人词库(决策 0037):词库本身、日志隐私、重排、配置 | `cargo test -p pinshuo-gateway --lib -- lexicon context config personal_tests`(`cargo test` 一次只收一个过滤词,要几个就放在 `--` 后面) |
| 个人词库:Gateway 端到端(学习、补入、回滚、敏感) | `cargo test -p pinshuo-gateway --test client_multi_pinyin lexicon` |
| 个人词库:前端核心(退格撤销标记、只带类型的敏感上下文) | `cargo test -p pinshuo-frontend-core` |

以上都在 `.github/workflows/rust.yml` 的整包测试里,不需要单独加进 CI。随机序列的种子固定,失败信息里带种子和到失败为止的全部操作,可以原样复现。

## 要求和对应测试

### K 按键(前端,`frontends/core/tests/segmented_keys.rs`)

| 编号 | 要求 | 测试 |
| --- | --- | --- |
| K1 | 没有组合时只有字母开始组合;退格、回车、Esc、空格、方向键、数字、标点、Tab 全部交还应用,不上屏、不画、不发请求 | `key_matrix`、`keys_without_a_composition_leave_no_trace` |
| K2 | 回车把整个组合一次上屏:有解析结果的段上屏选中的候选,没有的上屏原始字母;尾部空格只是分隔,不上屏 | `key_matrix` |
| K3 | 回车只上屏一次;组合清空后的回车、退格交还应用,输入法不能吞掉应用里的换行和退格 | `a_repeated_enter_commits_once`、`held_backspace_stops_consuming_exactly_when_the_composition_is_empty` |
| K4 | 数字 1 到 5 选当前页对应行,没有那一行就吞掉;0 和 6 到 9 吞掉,组合不变;标点先上屏整个组合再交还按键 | `key_matrix` |
| K5 | 带 Ctrl 的键只有 Ctrl+←、Ctrl+→ 在组合中被接收,其余交还应用且不重画 | `ctrl_combinations` |
| K6 | 长按退格(自动重复几百次):恰好在最后一个字母删掉时结束组合,之后每一次都交还应用 | `held_backspace_stops_consuming_exactly_when_the_composition_is_empty` |

### Q 逐批确认(面板输入,决策 0047)

| 编号 | 要求 | 测试 |
| --- | --- | --- |
| Q1 | 选中只吃前缀的候选:拆成左右两段,左段带着选中的文字锁定,剩下的字母另起右段去解析,光标在右段末尾;之后打字只重新解析右段,左段的文字和修订号不变,不会有整串的请求 | `segments.rs` 的 `picking_a_prefix_candidate_splits_off_the_rest_and_typing_only_touches_the_rest`、`segmented_keys.rs` 的 `panel_picking_a_prefix_candidate_then_typing_only_re_resolves_the_rest` |
| Q2 | 可以一批一批确认,每一批都不影响已经定下的;整句精修借左边已选的文字排右段的候选 | `panel_can_pick_batch_after_batch`、`panel_picking_the_first_words_of_a_long_sentence_keeps_the_rest`(整句 `nihaoyanizhidaoma` 选 `你好呀` 后剩下的 `nizhidaoma` 仍在) |
| Q3 | 选中整段候选不拆段;面板输入里光标在已确认段末再打字另起新段,没开自动切块的流式模式仍追加并作废选择(0021) | `picking_a_whole_candidate_does_not_split`、`typing_after_a_confirmed_segment_starts_a_new_one_only_in_panel_mode` |
| Q4 | 高亮一个前缀候选还没确认时,预编辑、空格和回车上屏都带着没吃掉的字母,字母永远不丢;吃前缀的段不按字分格 | `highlighting_a_prefix_candidate_never_drops_the_rest_of_the_letters`、`a_prefix_candidate_is_not_chunked_or_used_as_refinement_context` |
| Q5 | `consumed` 缺失、长度不符、为 0 或超过字母数,一律当整段;后端没报时,汉字数少于最少音节数的候选按前缀推断,英文、更长的词、没打完的音节、简拼不动;后到的更新里按(文字,消耗长度)跟上用户选的候选 | `a_bad_consumed_list_is_read_as_whole_segments`、`candidates_with_fewer_characters_than_syllables_are_read_as_prefixes_when_nothing_was_reported`、`an_unfinished_syllable_or_initials_are_never_guessed_as_prefixes`、`a_later_update_keeps_a_chosen_prefix_candidate_by_text_and_length` |
| Q6 | Gateway 的分段结果带 `consumed`,整段候选等于字母数,前缀候选等于它吃的字母数 | `gateway/tests/client_multi_pinyin.rs` 的 `segment_results_say_how_many_letters_each_candidate_consumes`、冻结清单 `client_contract.rs` |

### S 暂存区(前端,`segmented_model.rs`)

| 编号 | 要求 |
| --- | --- |
| S1 | 预编辑里的字母永远等于用户敲下、没删掉的字母,一个不多一个不少;没有解析结果的段显示原始字母 |
| S2 | 一段只要字母变了,旧的解析结果和用户选择立刻作废:界面上不会出现属于别的字母的候选 |
| S3 | 迟到、乱序、重复的解析结果不能改变画面:修订号不是当前的、快照号不更高的一律丢弃 |
| S4 | 回车上屏的文字 = 逐段"选中的候选,没有就是字母";上屏后组合为空,没有残留的请求 |
| S5 | 用户挑过的候选不会因为后到的更新消失 |
| S6 | 请求纪律:字母变了的段恰好发一个新修订的请求并取代还没回来的旧请求;没变的段不重发;段没了就取消它还没回来的请求 |
| S7 | 窗口策略只上屏最前面、已有解析、光标不在其中的段,上屏的文字等于它们显示的文字,已上屏加留在组合里的等于打过的全部 |

测试方法:随机按键序列(字母、空格、退格、Delete、方向键、Ctrl 方向键、Home、End、高亮、翻页、选词、答复、回车、Esc)对拍一个"字母加空格的扁平字符串加光标"的参考模型,
每一步检查上面的不变量。`random_key_sequences_agree_with_the_flat_model` 跑 600 个种子,`long_random_sessions_stay_consistent` 跑 12 个 4000 步的长序列。

### L 长输入

| 编号 | 要求 | 测试 |
| --- | --- | --- |
| L1 | 一段里连续打 1、2、63、64、65、200、1000 个字母,回显、回车上屏、退格到空、Esc 都不丢字母,回到空时没有残留请求 | `segmented_keys.rs` 的 `one_long_segment_commits_every_letter_and_leaves_nothing_behind`;`engine_model.rs` 的 `very_long_input_is_kept_letter_for_letter_and_backspaces_down_to_empty`;`client_pinyin.rs` 的 `long_input_keeps_every_letter_and_backspaces_to_empty_exactly` |
| L2 | 很多短段(最多 250 段)按序上屏;窗口策略下边打边上屏,合起来等于打过的全部 | `many_short_segments_commit_in_order`、`window_policy_conserves_everything_while_typing_a_very_long_text` |
| L3 | 在长段中间插入和删除,其余字母不动,旧候选作废 | `long_input_in_the_middle_of_a_segment_edits_in_place` |
| L4 | Gateway 一段最多接受 64 个字母。前端不发超过 64 个字母的解析请求(那一段保持显示字母),也不能因为被拒绝而重试把后台队列堵住;删回 64 以内重新解析 | `segmented_limits.rs` |
| L5 | 每个键的耗时不随组合变长而跳变(1000 个字母时每键平均小于 12 毫秒) | `client_pinyin.rs` 的 `long_input_keeps_every_letter_and_backspaces_to_empty_exactly` |
| L6 | 5000 个字母本地输入在十秒内完成,没有二次方爆炸 | `typing_five_thousand_letters_is_fast` |

### B 后端引擎(`backends/wanxiang/tests/engine_model.rs`)

| 编号 | 要求 |
| --- | --- |
| B1 | 预编辑里的拼音(去掉分隔符)永远等于还没被选走、没被删掉的字母 |
| B2 | 退格删最后一个字母,删空那一次是 `CANCELLED`,没有组合时 `UNHANDLED`;Esc 同理;回车上屏原始拼音 |
| B3 | 部分选词当场上屏所选文字,剩余拼音留在预编辑,候选按剩余拼音重新生成;选完最后一段结束组合 |
| B4 | 字母守恒:敲下的 = 退格删掉的 + Esc 或重置丢弃的 + 回车上屏的 + 选词消耗的 + 还在预编辑里的 |
| B5 | 每次返回候选的结果都换更大的快照号;旧快照选词一律 `STALE_SNAPSHOT` 且状态不变;越界下标 `INVALID_CANDIDATE` |
| B6 | 回滚:退格 k 次再敲回去,预编辑和候选与之前完全一致;重置加重放与全新会话完全一致(脏状态包括打错的字母、更长的残留、已退格、已部分选词) |
| B7 | 两个会话交错输入,互不影响 |

### G Gateway 端到端(`gateway/tests/client_pinyin.rs`)

| 编号 | 要求 | 测试 |
| --- | --- | --- |
| G1 | 超长输入经过 Gateway 一个字母不丢;逐个退格恰好在最后一个字母时结束组合,再退一次交还应用 | `long_input_keeps_every_letter_and_backspaces_to_empty_exactly` |
| G2 | 回滚:退格再敲回去、翻页之后回滚、重置加重放,页、候选、总数、高亮都和全新输入一致,快照号换新,旧快照被拒绝 | `rolling_back_by_backspace_or_reset_gives_the_same_page_as_typing_fresh` |
| G3 | 随机按键序列(字母、退格、Esc、翻页、数字选词、重置)对拍参考模型,每一步预编辑、候选页、上屏文字一致;内置覆盖计数,序列偏离时测试自己失败,不会空转 | `random_key_sequences_agree_with_the_reference_model` |

### P 预测:候选重排(`gateway/src/frontend/context.rs` 的单元测试)

| 编号 | 要求 |
| --- | --- |
| P1 | 重排是一个排列:不丢、不重、不改每个候选的内容和来源 |
| P2 | 只在组内换序:每个位置的组(消耗字母数、是否 ASCII)不变,覆盖度优先不被破坏 |
| P3 | 返回值诚实:有候选换了位置才返回真 |
| P4 | 组内:加分不低于 0.2 的按加分降序排前面,同分保持原顺序;其余保持原顺序排后面;没有够强的信号就一个不动 |
| P5 | 幂等:重排两次等于一次(翻页时重排不会让候选跳来跳去) |
| P6 | 首项只可能被同组、信号够强且比它更强的候选取代 |
| P7 | 一百万字的上下文只留最后 256 字,两千个候选重排在两秒内 |
| P8 | 信号只看光标附近:256 字之外出现过的词不是信号 |

### M 个人词库(决策 0037,`gateway/src/lexicon.rs`、`context.rs`、`config.rs` 的单元测试和 `gateway/tests/client_multi_pinyin.rs`)

下面的测试名已按实际代码逐个核对过存在(2026-12-14),并在整包测试里跑过。

| 编号 | 要求 | 测试 |
| --- | --- | --- |
| M1 | 学习:没有明确选词就没有条目;第一次选词只记录、没有加分;分几次选的长句每次各是一个条目;键是消耗的那段字母,撇号和大小写不产生新条目 | `lexicon.rs` 的 `no_entry_without_learning`、`first_selection_records_without_bonus`、`apostrophes_and_case_share_one_entry`、`each_piecewise_selection_is_its_own_entry`;`client_multi_pinyin.rs` 的 `lexicon_prefix_selection_is_keyed_by_consumed_letters` |
| M2 | 学习门:纯 ASCII、单字、等于字母回显、超过最大长度、字母为空、会话标了不学,都不写入;唯一写入口是 `consider` | `lexicon.rs` 的 `gates_reject_each_excluded_case` |
| M3 | 衰减和容量:得分按半衰期减半;超容量淘汰得分最低的;再次选词计数加一并更新时间 | `lexicon.rs` 的 `score_halves_over_the_half_life`、`eviction_removes_the_lowest_score_first`、`count_grows_and_last_used_updates` |
| M4 | 回滚:撤销最近一次写入(新建的删掉,重复的减一);更新的写入之后、超过 5 秒之后都不能撤销 | `lexicon.rs` 的 `rollback_removes_a_new_entry`、`rollback_decrements_a_repeated_entry`、`rollback_refused_after_a_newer_write`、`rollback_refused_after_the_window`;`client_multi_pinyin.rs` 的 `lexicon_retract_rolls_back_and_a_newer_write_blocks_it`、`lexicon_retract_without_a_lexicon_or_a_write_is_harmless` |
| M5 | 删除:删一个条目、清空,内存和文件都没有,不会从文件里回来;离线命令拒绝在 Gateway 持有锁时运行,只打印数量 | `lexicon.rs` 的 `forget_removes_one_entry`、`clear_removes_all_entries`;`gateway/tests/lexicon_cli.rs` 的 `lexicon_cli_forget_and_clear_edit_the_file`、`lexicon_cli_refuses_while_the_lock_is_held` |
| M6 | 存储:重启往返;衰减在重启后继续;文件 0600、目录 0700;损坏的文件留成 `.bak` 并从空词库开始;后台刷新不挡查词;写失败不影响返回 | `lexicon.rs` 的 `restart_round_trip`、`decay_continues_across_restart`、`file_and_directory_are_private`、`corrupt_file_is_kept_as_bak`、`flush_does_not_block_a_lookup`、`a_failing_flush_is_only_a_status` |
| M7 | 个人视图:字母是前缀、`count >= 2` 的条目才进视图;count 为 1 没有条目;撇号不影响匹配 | `lexicon.rs` 的 `view_matches_prefix_entries_with_count_two_or_more`、`count_one_gives_no_view_entry`、`view_ignores_apostrophes` |
| M8 | 隐私:学习、回滚、删除、淘汰、刷新失败之后,日志里没有学到的文字和它的字母(加一行打印条目的日志,这条测试必须失败) | `lexicon.rs` 的 `logs_never_contain_learned_text_or_letters` |
| M9 | 重排:`None` 和空词库与以前完全一致(0022 的测试不改);count 为 1 没加分;不跨组;弱信号不动;低于首位阈值不能改首位、到阈值可以;上下文加分和个人加分相加;随机候选和词库下规则恒成立 | `context.rs` 的 `personal_none_is_identical_to_the_old_path`、`no_personal_entries_leaves_order_unchanged`、`personal_signal_never_crosses_groups`、`weak_personal_signal_keeps_order`、`below_the_first_position_threshold_the_head_stays`、`at_the_first_position_threshold_the_head_is_replaced`、`context_and_personal_bonus_add`、`rerank_rules_hold_for_random_candidates_and_lexicon` |
| M10 | 自学习后端:全部来源都自学习才乘系数,混合来源拿全额,未知后端按不学习;`client_multi_pinyin` 里配置的假自学习后端的候选不被加分 | `lexicon.rs` 或 `pinyin_multi.rs` 的 `self_learning_factor_applies_only_when_every_source_learns`、`mixed_sources_get_the_full_bonus`、`unknown_backend_is_non_learning`;`client_multi_pinyin.rs` 的 `lexicon_self_learning_backend_gets_no_boost` |
| M11 | 范围:反复选的词在下一次组合里排前(第 3 次选择起稳定生效,见决策 0037 的校准一节;选到阈值的词取代首项);单后端路径和 `PinyinResolve` 不变;关闭时没有文件、顺序不变 | `client_multi_pinyin.rs` 的 `lexicon_word_selected_repeatedly_moves_earlier`、`lexicon_entry_reaching_the_first_position_threshold_becomes_the_first_candidate`、`lexicon_single_backend_and_resolve_are_unchanged`、`lexicon_disabled_creates_no_file_and_changes_nothing` |
| M12 | 补入:`count >= 2` 且引擎没给出才补;引擎给了的不重复;count 为 1 不补;按组放末尾,过阈值才到首位;数量有上限;模式 `off`、`full`、`prefix` 各自的范围;没有来源的候选不让任何读 `sources` 的地方崩溃 | `pinyin_multi.rs` 的 `injects_what_the_engines_missed`、`does_not_duplicate_an_engine_candidate`、`count_one_is_not_injected`、`injected_candidates_sit_at_the_end_of_their_group`、`injected_head_needs_the_threshold`、`injection_is_bounded`、`injection_modes_limit_what_is_injected`;`pinyin_merge.rs` 的 `a_lexicon_candidate_has_no_primary_source` |
| M13 | 选补入的候选:整个预编辑——上屏文字、重置所有路、不叫后端选词;前缀——上屏、按序重放剩余字母、下一批候选是剩余字母的;引擎状态稳定(没有路停在组合里、成功后 `lane_dirty` 为空、重置失败下次组合前重试);慢的次要路离开组合;各路重放都失败时文字照样上屏、组合结束;旧快照被拒绝;计数增加并可回滚 | `client_multi_pinyin.rs` 的 `lexicon_injects_a_whole_preedit_candidate_and_selecting_it_commits`、`lexicon_injected_prefix_candidate_replays_the_remaining_letters`、`lexicon_engine_state_stays_clean_after_an_injected_select`、`lexicon_slow_secondary_lane_leaves_the_composition`、`lexicon_replay_failing_everywhere_commits_and_ends_the_composition`、`lexicon_stale_snapshot_on_an_injected_candidate_is_rejected`、`lexicon_injected_selection_counts_and_rolls_back`、`lexicon_injected_prefix_replay_is_batched_where_the_backend_declares_key_batch` |
| M14 | 敏感:标记敏感的组合(即使 `context_rerank = false`)不产生条目,之后的正常组合照常学习;敏感标记只带类型,没有程序标识和文字 | `client_multi_pinyin.rs` 的 `lexicon_sensitive_marker_creates_no_entry_even_with_context_rerank_off`;前端核心 `input_context.rs`(单元测试)的 `sensitive_field_sends_the_kind_only`、`kind_only_is_for_sensitive_fields_alone`;`frontends/core/tests/retract_commit.rs` 的 `a_sensitive_kind_only_context_rides_on_the_first_key`;fcitx5 壳场景 `pinyin` 的 `context-sensitive`(验证没有泄露程序标识和文字;fcitx5 不把密码框的键交给输入法,所以类型本身只在核心测试里验证) |
| M15 | 撤销标记:只有上屏之后紧接着的退格才发 `retract_last_commit`,其余不发;之后退格仍还给应用 | `frontends/core/tests/retract_commit.rs` 的 `retract_flag_is_sent_only_for_the_immediate_backspace`、`another_key_between_the_commit_and_backspace_closes_the_window`、`backspace_while_composing_is_not_a_retract`、`a_failing_retract_does_not_block_the_backspace`;冻结字段表 `crates/pinshuo-proto/tests/client_contract.rs` 含 `retract_last_commit` |
| M16 | 配置:默认值、非法值被拒绝、`lexicon_path = "off"` | `config.rs` 的 `lexicon_defaults`、`lexicon_invalid_values_are_rejected`、`lexicon_path_off_keeps_it_in_memory` |
| M17 | 重放评测:`pinyin_eval replay` 在一份记录上打印"只用第一路、融合词库关、融合词库开"三行的 top-1、top-5,按"全部/第一次见/重复"分组;不连后端 | 手工运行(命令见决策 0037 的校准一节,结果记在那里);没有自动化测试,因为它要采集到的原始候选 |
| M18 | 整句修正(决策 0044):投票的句子不被替换,词库写法的修正候选紧跟其后;分数达到首位阈值才排第一;count 为 1 不修正;可关;引擎已给出同文字的不重复;列表已满时修正候选不被截掉;字母对不上的句子不修正;选中修正候选后上屏的是修正后的整句并结束组合 | `lexicon_correct.rs` 的 8 个单元测试;`pinyin_multi.rs` 的 `a_correction_follows_the_voted_sentence_and_does_not_replace_it`、`a_correction_takes_the_first_place_only_at_the_first_threshold`、`a_count_of_one_gives_no_correction`、`corrections_can_be_switched_off`、`an_engine_candidate_with_the_same_text_is_not_duplicated`、`a_correction_survives_when_the_list_is_already_full`、`a_sentence_with_other_letters_is_not_corrected`;补入不被截断线丢掉:`an_injected_word_survives_when_engines_fill_the_list`、`a_full_list_without_injected_words_is_cut_as_before`、`injected_words_beyond_the_line_never_displace_the_first_item`;补入的位置:`an_injected_word_takes_the_last_slot_of_the_first_page`、`a_short_group_gets_the_injected_word_at_its_end`;`client_multi_pinyin.rs` 的 `lexicon_correction_adds_the_personal_spelling_after_the_voted_sentence`、`lexicon_correction_stays_second_while_the_entry_is_below_the_first_threshold`、`lexicon_correction_takes_the_first_place_at_the_first_threshold`、`lexicon_correction_can_be_switched_off`;真机:隔离 Gateway 接真实后端,开关对照(结果记在决策 0044) |

回放评测(决策 0037 第 3 档的进入条件)不是测试:`cargo run --release -p pinshuo-gateway --example pinyin_eval -- replay --corpus <语料> --raw <原始结果> --backends <后端,…> (--log <选词日志> | --synth <条数>)` 打印只用第一路、融合词库关、融合词库开三行的 top-1 和 top-5(M17)。

## 变异检验

这些测试在写完之后用故意改坏被测代码的办法检验过,确认它们抓得到:

- 状态机:编辑后不清旧结果、不检查修订号、快照不比较、段末 Delete 不并段、回车丢最后一段、删空段不取消请求、锁定的候选被覆盖,共 7 种,全部被抓到。
- 按键层:KP_Enter 不上屏、数字 0 交还应用、空组合退格被吞、Esc 变成上屏、Ctrl+Home 放行,共 5 种,全部被抓到。
- 引擎层:退格撤销已选而不是删字母、旧快照也能选、回车丢最后一个字母,3 种被抓到;"Esc 不清已选"没被抓到,它是等价变异(后端当场上屏部分选词,模拟输入法里的已选列表在引擎使用时始终为空)。
- Gateway:数字键行号错位、假后端退格不刷新候选(这一种最初漏掉了,原因是随机输入拼出来的拼音几乎都不在词表里;改成粘住一个词逐字母打并加覆盖计数之后被抓到)。
- 重排:组界忽略 ASCII、弱信号也参与排序、同分反序、重排丢候选,4 种全部被抓到。

## 测试发现并已修复的问题

1. **超过 64 个字母的段把后台队列堵住。** Gateway 对超长的 `PinyinResolve` 回 `INVALID_REQUEST`,前端的解析器把这个错误当作"事件流还没登记好"重试 20 次(约 1 秒),
   每多一个字母堵一秒,同一队列里别的段和取消请求都被拖住。修复:`frontends/core/src/segment_resolver.rs` 里超过 `MAX_RESOLVE_LETTERS`(64)的段不发请求。
   没有改的是产品行为:超长的段仍然只显示字母、不解析,要不要在 64 个字母处自动拆段,是产品决定,见下。
2. **后端的 TCP 服务端没关 Nagle。** 组合超过几百个字母后,每个键固定多出 20 多毫秒(假后端上 1000 个字母的测试要 60 多秒,关掉之后几秒)。
   Gateway 自己的监听和连后端的连接早已关了 `TCP_NODELAY`(`gateway/src/frontend/transport.rs`、`gateway/src/backend.rs` 里有说明),
   假后端(`backends/fake/src/server.rs`)和万象后端(`backends/wanxiang/src/server.rs`)的 TCP 监听没有。已补上。
   通过 Unix socket 连的后端不受影响。
3. 测试用的假 Gateway(`frontends/core/tests/common/fake_gateway.rs`)现在像真 Gateway 一样校验解析请求的字母(1 到 64 个 a-z),否则上面第 1 条在测试里永远碰不到。

## 还没覆盖的

- **真实 librime。** `backends/wanxiang/tests/real_rime*.rs` 需要 librime-devel,宿主机没有,这一轮没有在容器里跑,也没有扩展。
  引擎层的模型测试用的是 `MockIme`,它复刻了 librime 的会话语义,但长输入、随机序列在真 librime 上的表现(比如超长拼音的候选数、耗时)没有验证。
- **输入法适配层的端到端。** IBus、fcitx5、TSF 的场景测试里退格、回车、Esc 和长输入仍然很少(IBus 只有一个拼音场景,TSF 的代理测试里没有),
  键从框架 keysym 变成核心按键这一层的映射没有按键矩阵守着。
- **同步路径的前端。** `PinyinController` 在同步路径(默认路径)里用脚本化的假 Gateway,测的是路由,不是结果;结果由 Gateway 层的 G3 间接守着。
- **多拼音后端路径的随机对拍。** `client_multi_pinyin.rs` 仍是示例式测试。多后端合并、慢后端淘汰的组合在随机序列下没有对拍。
- **`backends/asr` 的 TCP 监听。** 同样没有关 Nagle(`backends/asr/src/main.rs`),这一轮没有改:语音路径不是逐键请求,影响小,而且没有测试量过它。要不要改,等有语音侧的延迟数据再定。
- **产品决定:** 流式分段输入里,同一段超过 64 个字母时是自动拆段、提示用户,还是保持现状(只显示字母)。流式模式目前只能由代码打开(`PinyinController::set_streaming`),适配层还没接,所以这个问题现在只影响开了流式的前端。
- **第 2、3 档预测**(决策 0022 暂不做的下发后端和本地语言模型)没有测试,因为没有实现。

## 后端长输入实测(2026-12-10,本机正在运行的后端)

两个探针都在 `gateway/examples/`:`long_input_probe` 直连后端 socket,逐键输入同一句 190 个字母的测试句,量每键耗时和首选候选;
`long_resolve_probe` 经 Gateway 发 `PinyinResolve`,量首个结果、全部返回的时间和各路是否被放弃。流式分段的解析是"重置、逐键重放整段、读候选",
所以一段 n 个字母的解析耗时约等于 n 个按键耗时之和。测量时机器负载约 4,数字只作量级参考。

| 后端 | 每键 p50 | 预编辑上限 | 超过上限时 |
| --- | --- | --- | --- |
| doubao | 5 到 7 ms | 64 | 候选停在 64 个字母处,后面的字母被吞 |
| wanxiang | 48 ms | 无(测到 190) | 正常,但每键成本不随长度下降 |
| sogou | 19 到 39 ms | 63 | 第 64 个字母起只剩原始字母一个候选,不再转换 |
| xunfei | 24 ms | 60 | 后面的字母被吞 |
| qqpinyin | 16 到 21 ms | 64 | 后面的字母被吞 |
| baidu | 15 ms | 63 | 之后每个键固定 600 ms(后端等一个不会来的变化),190 个字母要 76 秒 |
| wetype | 7 ms | 60 | 后面的字母被吞;个别轮在 128 个字母后有 170 ms 的尖峰 |

经 Gateway 的 `PinyinResolve`(默认 7 个后端、`pinyin_segment_deadline_ms` = 600):

| 字母数 | 还在的后端 |
| --- | --- |
| 8 | 7 个全在 |
| 16 | wanxiang、sogou 被放弃,剩 5 个 |
| 24 | 加上 xunfei,剩 4 个 |
| 32 | 加上 qqpinyin,剩 3 个 |
| 40 到 56 | 加上 baidu,剩 2 个(doubao、wetype) |
| 64 | 只剩 doubao,候选只有 2 个 |

结论:64 不是各后端各自的瓶颈(它们自己的上限就是 60 到 64,wanxiang 之外的后端放宽也没有用),
真正限制多后端融合的是"重放整段 × 600 ms 期限":段长超过约 16 个字母,融合就开始少后端。

### 增量追加之后(同一天,本机 7 个拼音后端,逐字母打字)

`long_resolve_probe --typing`:同一段,每次多一个字母,等到上一次 `done` 再发下一个。旧 Gateway(整段重放)和新 Gateway(增量追加)各跑 2 轮:

| 字母数 | 旧:还在的后端 | 新:还在的后端 | 新:全部返回 |
| --- | --- | --- | --- |
| 8 | 2 到 6 个 | 7 个 | 约 150 ms |
| 16 | 2 到 5 个 | 7 个 | 约 150 ms |
| 32 | 3 个 | 7 个 | 约 150 ms |
| 48 | 2 个 | 7 个 | 约 150 ms |
| 56 | 2 个 | 7 个 | 约 170 ms |
| 64 | 1 个(只剩 doubao) | 4 个 | 600 ms |

64 个字母时 `xunfei`、`wetype`(预编辑上限 60)和 `baidu`(63)自己吞字母,预编辑对不上,所以仍会掉;这是后端自己的上限,不是期限。
首结果约 10 ms(原先 80 到 520 ms):先到的是锚定后端,其余后端在 150 ms 内陆续并入。
一次测量里 `doubao` 在第一轮的 8 到 32 个字母处被放弃过,之后重跑 20 多次没有再出现,原因没有查清(可能当时它被语音占着)。

对应测试(`gateway/tests/client_multi_pinyin.rs`):逐字母打一个词每个后端只收到 5 个键(整段重放是 15 个);增量结果与全新整段重放逐项相同;
中间编辑、删字母、换会话、被中止的任务之后都重放;空闲、取消、关会话后保留的组合被放掉;同步按键不被保留的组合挡住;
60 步随机编辑序列(追加、删末尾、中间插入、换整段、换段、别的会话插入)每一步都和全新后端上的整段重放对拍,并断言增量和重放都真的发生过。
故意改坏的检查:不检查前缀、同步按键前不放掉、不重置前一个主人、空闲不放、取消不放、关会话不放,6 种全部被抓到;
"键在途中不标不确定"没有被抓到:假后端的延迟发生在处理之前,中止总落在"键还没生效"的一侧,造不出"键已生效但回复没收到"的状态,所以这条保护没有测试守着。
