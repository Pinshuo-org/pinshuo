# 0023 引擎声明改成版本加标签和注解

状态:已接受。

## 背景

引擎协议的能力声明是 `GetCapabilitiesResponse` 上的一组字段:一个整数 `protocol_version`,一个能力枚举,和三个布尔位
(`speech_level`、`supports_vocabulary`、`supports_candidate_depth`),外加 `engine_exclusive`。每加一个能力就要加一个字段号,
同时改 Gateway、所有后端和契约测试;版本只有一个整数,表达不了"协议没变,只是多了一项可选能力";能力枚举里出现 Gateway 不认识的值,
Gateway 会直接拒绝这个后端。

另外,没有任何办法在不启动 Gateway 的情况下确认一个后端具备我们探测和使用所需要的基础能力。契约测试散在各后端自己的 `tests/contract.rs` 里,
商业后端(只在本机)更是没有统一的尺子。

产品还没有正式发布,没有需要兼容的旧后端和旧 Gateway,所以这次可以直接重定规范。

## 决定

1. **声明改成** `protocol{major, minor}`、`engine_id`、`engine_version`、`labels`、`annotations`,写法照搬 Kubernetes 的标签和注解:
   键是 `前缀/名字`(必须带前缀),值是字符串,`pinshuo.dev` 和 `*.pinshuo.dev` 归项目保留,别人用自己的域名。
2. **版本分两层。** `major` 不同就是不兼容,Gateway 不路由;`minor` 只记录,不参与判断。能用什么看特性,不看 `minor`。
3. **能力都是特性。** 拼音、语音、互斥、输入电平、词表、读深,全部是注解 `feature.pinshuo.dev/<名字>`,值是修订号(正整数)。
   旧的 `Capability` 枚举和四个布尔字段删除(字段号不保留,协议未发布)。
4. **读声明的规则:** 未知的键、不认识的修订号一律忽略。要加新特性,只需登记一个键,旧 Gateway 照常工作。
5. **写声明的规则:** 声明了就必须实现对应 rpc;没声明的可选 rpc 返回 `UNIMPLEMENTED`;特性有依赖(如 `exclusive` 要求拼音和语音都声明)。
   规范正文在 `protocol/engine/features.md`,特性的登记表也在那里。
6. **声明的构造、读取和检查放在 `pinshuo-proto`**(`GetCapabilitiesResponse::new/with_*/feature_enabled/validate`),
   后端、Gateway 和校验程序共用,不各自拼键。
7. **新增校验程序** `tools/pinshuo-probe`(Rust,库加命令行):连上任意后端,按声明检查声明本身、健康和行为(拼音、语音状态机、互斥),
   支持 `--require` 断言期望的特性、`--expect-candidate` 做内容检查、json 输出和退出码,默认不输出任何文字内容。
   商业后端本机运行,不进 CI。

## 后果

- 放弃了:
  - 用强类型消息逐个声明特性。字符串键值少了编译期检查,靠 `validate()` 和校验程序补。
  - 任何兼容旧声明的过渡代码。没有发布过,没必要。
- 要付出:
  - 特性的值是字符串,每个特性的修订号语义要自己写进 `features.md`,不会自动随 `.proto` 变化。
  - `FROZEN_FIELDS` 里 `GetCapabilitiesResponse` 的清单重写了一次(这是未发布时的一次性重置),此后仍按"只增不改"。
- 之后:
  - 要限制某个后端必须具备哪些特性(例如隐私模式只允许本机后端),可以在 Gateway 配置里按标签选择后端,标签的规范已经就位,这次没有实现。
  - 各后端自己的 `tests/contract.rs` 里和声明、状态机重复的部分,可以逐步换成对 `pinshuo-probe` 库的调用。
