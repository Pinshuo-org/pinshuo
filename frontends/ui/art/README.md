# 美术素材

状态面板和系统托盘用的插画。十四张图都是用 Codex 的内置生图工具(`image_gen`,经 img-gen 技能的 `codex-image.mjs` 调用)画的,再抠掉背景、统一画布。素材是 PNG,不是矢量;要改就重新生成,不要在这里手改像素。

| 文件 | 尺寸 | 用在哪 |
| --- | --- | --- |
| `tray-ok.png`、`tray-warn.png`、`tray-down.png`、`tray-unknown.png` | 64×64 | 系统托盘图标,`src/tray.rs` 用 `include_bytes!` 编进程序,启动时写进运行目录交给 Qt |
| `mood-ok.png`、`mood-warn.png`、`mood-down.png`、`mood-unknown.png` | 192×144 | 状态面板标题区的形象,`build.rs` 编进 Qt 资源,QML 里是 `qrc:/qt/qml/pinshuo/ui/art/mood-<级别>.png`(`qml/StatusPanelView.qml`) |
| `glyph-frontend.png`、`glyph-gateway.png`、`glyph-pinyin.png`、`glyph-speech.png`、`glyph-backends.png` | 64×64 | 面板链路里前端、Gateway、拼音、语音、其他后端各一枚,画在名字前(18 像素,2 倍屏用 36 像素) |
| `glyph-settings.png` | 64×64 | "打开设置…"按钮上的齿轮(16 像素) |

文件名里的级别就是 `overview.rs` 的 `Level`:`ok` 正常、`warn` 降级、`down` 不可用、`unknown` 未知。

## 设计

- 主角是拼说的气泡:橙色(`#F97316`)的椭圆气泡,左下一个小尾巴,深青色(`#134E4A`)描边,和 `icons/pinshuo.svg` 同一个造型和配色。
- **托盘**:气泡里是三根奶油色(`#FFF7ED`)声波条,右下角叠一枚圆形状态徽标。四个级别靠徽标里的**形状**区分,不只靠颜色:勾(正常,绿 `#3FB950`)、感叹号(降级,黄 `#E3B341`)、叉(不可用,红 `#F85149`)、问号(未知,灰 `#8B949E`)。徽标颜色与 `StatusPanelView.qml` 的 `levelColors` 一致,`tray.rs` 的测试检查这一点。托盘图标只有 22 到 44 像素,所以只做粗描边和大色块,没有脸。
- **面板正文的小插画**:只用橙、青、奶油三色,**不用状态色**,和状态色的色点、状态词分工:插画说"这是哪一环",颜色和文字说"它怎么样"。不可用的环插画调淡到 75%、未知调到 50%,但状态不靠它传达(去掉插画,面板的信息一点不少)。后端卡片(引擎自己的颜色)不加插画。
- **面板**:同一个气泡长出表情,四种神态:正常是笑着的,声波是弧线;降级是皱眉冒汗,声波参差;不可用是闭着眼睡着、额头贴了创可贴,声波躺平成两道短横(温柔,不责怪);未知是睁大眼睛朝一边看,颜色淡一些,旁边飘一个问号。每种神态都带一个状态色的小记号(绿色火花、黄色汗滴、红色创可贴、灰色问号)。形象底下垫一个状态色的淡色圆盘,面板标题区的底色也是状态色的淡染,所以状态是"形象加颜色加文字"三重表达,状态词和无障碍名称不变。

## 怎么生成的

三次生成,都是自然语言提示词,画布 1024×1024,纯品红(`#FF00FF`)背景(Codex 不出透明背景,所以在纯色背景上画,再抠掉)。Codex 每次出的图都不同,不能按种子复现;下面的提示词是方向,不保证出同一张。

托盘(四个图标排成 2×2):

> A sheet of four flat vector app status icons for a desktop system tray, arranged in a 2 by 2 grid ... on a perfectly flat solid magenta (#FF00FF) background. All four icons share one base: a speech bubble shaped as a wide rounded ellipse with a small tail at its lower left, filled warm orange (#F97316), with a bold uniform deep teal (#134E4A) outline. Inside the bubble sit three cream (#FFF7ED) vertical rounded bars of different heights, like a sound wave. Each icon has a round status badge overlapping the bubble's lower right corner ... top left: green (#3FB950) badge with a check mark; top right: amber (#E3B341) badge with an exclamation mark; bottom left: red (#F85149) badge with a cross; bottom right: gray (#8B949E) badge with a question mark. Style: flat colors, thick simple shapes, no gradients, no 3D, no glow, no text or letters, simple enough to stay readable when shrunk to 22 pixels.

面板(同一个形象的四种神态,2×2):

> A character sheet of one friendly mascot shown in four expressions ... The mascot is a speech bubble creature: a wide rounded ellipse body with a small tail at its lower left, filled warm orange (#F97316), with a bold uniform deep teal (#134E4A) outline ... Flat vector sticker style ... top left, normal: smiling ... a tiny green sparkle; top right, degraded: uneasy, one eyebrow raised, a small wobbly mouth, the bars uneven, an amber sweat drop; bottom left, unavailable: asleep and gentle, eyes closed as two calm flat lines, a small sad-but-soft mouth, the tail drooping a little, the three bars lying flat as short dashes, a small red plaster patch on the body; bottom right, unknown: looking sideways with curious wide eyes, the body a paler washed orange, a gray question mark floating beside it.

第一次生成的"不可用"那格看起来像在生气(红色裂纹像怒筋),换成了"睡着加创可贴"重新生成,挑了两次里更好的那张。

小插画(六个图标排成 3×2):

> A sheet of six small flat vector sticker icons for a software status panel, arranged in a grid of 3 columns and 2 rows ... on a perfectly flat solid magenta (#FF00FF) background. All six share one style: chunky simple shapes, a bold uniform deep teal (#134E4A) outline, flat fills only in warm orange (#F97316), teal (#0F766E) and cream (#FFF7ED), ... no green, yellow, red or gray fills. Each icon must stay readable when shrunk to 18 pixels ... 1 a computer keyboard with a small orange speech bubble above it; 2 a stone archway with two arrows passing through; 3 two jigsaw puzzle pieces joining, one orange and one teal; 4 a microphone with three sound wave arcs; 5 a stack of two shipping crates; 6 a gear with a round hole.

## 后处理

1. 按品红的比例算透明度,并把混进边缘的品红去掉(边缘像素 = 前景色与品红的混合)。
2. 按 2×2 切开,每格裁到不透明像素的包围盒。
3. 小插画:同一次生成跑了两遍,逐个挑 18 像素下最清楚的(键盘、话筒取第二遍,拱门、拼图、货箱、齿轮取第一遍),各自缩到最长边 60 像素放进 64×64 的透明画布。
4. 托盘:缩到 62 像素宽,放进 64×64 的透明画布;面板:四张按同一个比例缩放,放进同样大小的 192×144 画布(换神态时标题区不跳)。
5. 去掉元数据,PNG 压缩到最高。

检查:小插画在面板的纸色(`#F2F0EA`)和卡片色(`#FFFDF8`)上缩到 18 像素,六个都认得出;托盘图标缩到 22 像素和 44 像素,放在浅色(`#EFF0F1`)和深色(`#232629`)的托盘底上看过,四个级别都能分开,没有品红残边。

## 版权

素材由 Codex 的生图工具按上面的提示词生成,不含第三方素材。仓库许可证见根目录 `LICENSE`、`NOTICE`。
