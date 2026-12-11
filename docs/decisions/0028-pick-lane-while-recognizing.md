# 0028 多引擎语音:识别还在进行时点对比面板的一路,立即选用它此刻的文字

状态:已接受(2026-12-10)。补充 0007:选择卡出现之前,对比面板(通道视图)里的一路也能点。

## 背景

多引擎语音在识别过程中,界面画的是"通道视图":每个引擎一行,显示它此刻的草稿或最终文字。这个视图原来是点击穿透的(覆盖层模式下窗口带 `WindowTransparentForInput`),只有选择卡出现之后窗口才接收鼠标。

用户在识别中直接点对比面板时,点击落到下面的应用,应用重置输入框,前端按"应用重置了输入框"取消语音,整句丢掉。用户的本意是选这一路的结果,并且希望立即生效,不必等所有引擎结束、等选择卡和倒计时。

## 决定

1. **新增 `SpeechChoose` 动作 `PICK_LANE`(`client.proto`,`SpeechChooseRequest.engine_id` 字段 5)。** 只用 `engine_id`,`choice_id`、`index` 忽略。Gateway(`speech_multi::pick_lane`)在段处于录音中或等结果时受理:
   - 取这一路此刻的文字:已有最终文字的按原样(已按词表替换),只有草稿的按词表替换一次。
   - 推 `SpeechFinal`,然后走 `end_segment`:其余通道按引擎取消,录音随之停止,推 `ENDED`。
   - 这一路没有文字、已失败或没有听到:`INVALID_REQUEST`,段照常继续。没有这一路:`INVALID_REQUEST`。不在识别中(没有段、单引擎、选择卡已出现):`UNKNOWN_SESSION`。
2. **不计入选中率记录。** 草稿不是最终文字,不能和选择卡上的人工选择放在一起算"这个引擎被选中的次数"(0007 第 7、8 条)。
3. **界面协议新增 `HelperMessage.lane_picked`(字段 8,`LanePicked{scene_seq, index}`)。** `index` 与 `VoicePanel.lanes` 同序。前端只认画着通道视图(`lanes` 至少两条、没有选择卡)的 `Scene`(`voice_view.rs` 的 `lane_scenes`)的点击,过期或别的 `scene_seq` 忽略。
4. **前端核心(`VoiceController::pick_lane`)** 把点击转成 `speech_pick_lane`:这一路没有文字、选择卡已打开、或已经发出一次点选等 `SpeechFinal`(`lane_pending`)时什么也不做。按住语音键时点选之后,键的抬起只吞掉,不再发 `SpeechRelease`(段已经结束)。
5. **辅助进程窗口:** 对比面板里至少有一路已有文字(状态不是失败、没有听到)时,窗口接收鼠标(`lanePickable`),并保持不接受键盘焦点;全都没有文字时仍然穿透。没有文字的通道行点不了。`HelperFeatures.mouse_pick` 的含义扩到这一条,不新增特性位。

## 后果

- 识别中点对比面板不再穿到下面的应用,不会再因为点击而丢掉整句。
- 只有草稿时点选,上屏的是草稿:可能比最终文字短或有错字。这是用户"立即生效"的代价,面板上看到的就是上屏的。
- 窗口在通道视图里只要有一路有文字就接收整个卡片窗口的鼠标(含四周透明的阴影边),与选择卡一致。点在标题行等空白处不起作用,也不会穿透。
- 验证:`gateway/tests/client_multi_speech.rs`(草稿点选、已就绪的一路点选不等落后的通道、没有文字或不存在的通道被拒绝且段继续、选择卡出现后点通道被拒绝、按住时没有文字被拒绝);`frontends/core/tests/voice_choice.rs` 的 `lane_mouse_picks_that_engine_at_once`;`crates/pinshuo-proto/tests/ui_contract.rs` 冻结 `LanePicked` 和字段号。
- **没验证:** 真实桌面里的鼠标点击(KDE Wayland 的 layer-shell 上运行时切换输入穿透、不抢应用的键盘焦点);按住语音键的同时用鼠标点选的手感;Windows、IBus 前端里的实际效果。
