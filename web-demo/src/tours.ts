/**
 * The guided tours, run by `@hagicode/ui/demo-tour`. A step names an element by its `data-tour` attribute. A tour's id
 * is part of published links, so it is never renamed.
 */
import type { DemoTour, DemoTourCatalog, DemoTourLabels, DemoTourStep } from "@hagicode/ui/demo-tour";
import { Keyboard, Languages, LayoutDashboard, Mic, Palette, Scale } from "lucide-react";
import type { Locale } from "./strings";

type Page = "playground" | "records";

type Text = readonly [zh: string, en: string];

interface Flow {
  id: string;
  page: Page;
  catalog: "typing" | "voice" | "records";
  level: "beginner" | "basic" | "advanced";
  icon: DemoTour["icon"];
  tag: Text;
  title: Text;
  summary: Text;
  steps: { target: string; act?: DemoTourStep["act"]; title: Text; body: Text }[];
}

const press = { type: "press" } as const;

export const FLOWS: Flow[] = [
  {
    id: "type-pinyin",
    page: "playground",
    catalog: "typing",
    level: "beginner",
    icon: Keyboard,
    tag: ["拼音", "Pinyin"],
    title: ["打拼音上屏", "Type pinyin"],
    summary: ["打一个词，再打一整句", "A word first, then a whole sentence"],
    steps: [
      { target: "sample-nihao", act: press, title: ["打 nihao", "Type nihao"], body: ["点“下一步”，演示替你打出 nihao。", "Press Next and the demo types nihao for you."] },
      { target: "card", title: ["候选窗", "The candidate window"], body: ["上面是切分好的拼音，下面是候选。圆点表示哪几个引擎给出了这个词。", "The split pinyin on top, the candidates below. The dots show which engines offered a word."] },
      { target: "candidate-0", act: press, title: ["上屏", "Commit it"], body: ["点“下一步”选第一个。用键盘时按空格。", "Press Next to take the first one. On a keyboard, press Space."] },
      { target: "sample-sentence", act: press, title: ["整句", "A whole sentence"], body: ["不用一个词一个词选，点“下一步”连着打完一句。", "No need to pick word by word: press Next to type a sentence in one go."] },
      { target: "candidate-0", act: press, title: ["整句候选", "The sentence candidate"], body: ["第一个候选就是整句。点“下一步”上屏。", "The first candidate is the whole sentence. Press Next to commit it."] },
      { target: "editor", title: ["完成", "Done"], body: ["两次上屏的字都在这里。现在可以自己打。", "Both commits are here. Now type something yourself."] },
    ],
  },
  {
    id: "voice-choice",
    page: "playground",
    catalog: "voice",
    level: "basic",
    icon: Scale,
    tag: ["语音", "Voice"],
    title: ["引擎听得不一样", "When engines disagree"],
    summary: ["对比两个结果，只看差别", "Compare two results by their differences"],
    steps: [
      { target: "sample-differ", act: press, title: ["说一句话", "Say a sentence"], body: ["点“下一步”，模拟按住右 Alt 说一句话。不会用你的麦克风。", "Press Next to simulate holding right Alt and speaking. Your microphone is not used."] },
      { target: "choice", title: ["两个结果", "Two results"], body: ["两个引擎听成了不同的字，差别已标出来，按数字键就能选。", "The two engines heard different characters. They are marked, and a number key picks."] },
      { target: "choice-0", act: press, title: ["选第一个", "Take the first"], body: ["“接口”是对的，点“下一步”选它。", "接口 (interface) is the right one. Press Next to take it."] },
      { target: "editor", title: ["上屏", "Committed"], body: ["选中的整句进了输入框。", "The chosen sentence is in the text box."] },
    ],
  },
  {
    id: "voice-majority",
    page: "playground",
    catalog: "voice",
    level: "basic",
    icon: Mic,
    tag: ["语音", "Voice"],
    title: ["多数一致，倒数上屏", "A majority, then a countdown"],
    summary: ["三个引擎里两个一致时会怎样", "What happens when two of three engines agree"],
    steps: [
      { target: "sample-majority", act: press, title: ["说一句话", "Say a sentence"], body: ["点“下一步”，让三个引擎同时听。", "Press Next and three engines listen at once."] },
      { target: "choice", title: ["倒数", "The countdown"], body: ["多数结果排在前面，倒数结束就上屏。导览期间倒数暂停。", "The majority result comes first and is committed when the countdown ends. It waits during this tour."] },
      { target: "choice-0", act: press, title: ["现在确认", "Confirm now"], body: ["不想等就直接选。", "No need to wait: pick it."] },
      { target: "editor", title: ["上屏", "Committed"], body: ["文字已经进了输入框。", "The text is in the box."] },
    ],
  },
  {
    id: "voice-translate",
    page: "playground",
    catalog: "voice",
    level: "advanced",
    icon: Languages,
    tag: ["翻译", "Translation"],
    title: ["说中文，上屏英文", "Speak Chinese, get English"],
    summary: ["打开工具栏上的“译”", "Turn on translation in the toolbar"],
    steps: [
      { target: "toolbar-translate", act: press, title: ["打开翻译", "Turn it on"], body: ["点“下一步”打开“译”。安装版会把要翻译的文字发给你配置的在线翻译服务。", "Press Next to turn it on. The installed app sends the text to the online translation service you configure."] },
      { target: "sample-agree", act: press, title: ["说一句话", "Say a sentence"], body: ["点“下一步”说一句中文。", "Press Next to say a sentence in Chinese."] },
      { target: "committed-voice", title: ["英文上屏", "English arrives"], body: ["输入框里是英文。演示里的译文是预先写好的。", "The box now has English. The demo’s translation is written in advance."] },
    ],
  },
  {
    id: "card-themes",
    page: "playground",
    catalog: "typing",
    level: "beginner",
    icon: Palette,
    tag: ["外观", "Appearance"],
    title: ["换候选窗配色", "Change the colors"],
    summary: ["内置配色，亮色和暗色各一套", "Built-in themes, each with light and dark"],
    steps: [
      { target: "sample-nihao", act: press, title: ["先打开候选窗", "Open the window"], body: ["点“下一步”打出 nihao。", "Press Next to type nihao."] },
      { target: "theme-amber", act: press, title: ["琥珀", "Amber"], body: ["点“下一步”换成琥珀色。", "Press Next to switch to amber."] },
      { target: "scheme-light", act: press, title: ["亮色", "Light"], body: ["每套配色都有亮色和暗色。", "Every theme has a light and a dark variant."] },
      { target: "card", title: ["马上生效", "Applied at once"], body: ["安装版里也可以放自己的配色文件，或从主题库安装。", "The installed app also takes your own theme files, or themes from the store."] },
    ],
  },
  {
    id: "records-overview",
    page: "records",
    catalog: "records",
    level: "beginner",
    icon: LayoutDashboard,
    tag: ["统计", "Statistics"],
    title: ["看记录中心", "The records center"],
    summary: ["今天打了多少、打得怎样", "How much you typed today, and how well"],
    steps: [
      { target: "panel-today", title: ["今天", "Today"], body: ["今天上屏的字数和最近的走势。这里的数字都是编的。", "Characters committed today and the recent trend. Every number here is made up."] },
      { target: "panel-quality", title: ["拼音质量", "Pinyin quality"], body: ["首选命中率和撤销：候选排得好不好。", "First-choice rate and undos: how well the candidates are ranked."] },
      { target: "panel-speech", title: ["语音引擎", "Speech engines"], body: ["几个引擎谁更常被选中。", "Which engine gets picked more often."] },
      { target: "panel-rhythm", title: ["一天里的节奏", "Through the day"], body: ["按小时看输入量。记录中心装在你自己的机器上，数据不离开它。", "Input by hour. The records center runs on your own machine and the data stays there."] },
    ],
  },
];

export const isRecordsTour = (id: string): boolean => FLOWS.some((flow) => flow.id === id && flow.page === "records");

export function demoTours(locale: Locale): DemoTour[] {
  const pick = (text: Text) => text[locale === "zh" ? 0 : 1];
  return FLOWS.map((flow) => ({
    id: flow.id,
    title: pick(flow.title),
    summary: pick(flow.summary),
    icon: flow.icon,
    catalog: flow.catalog,
    level: flow.level,
    tags: [pick(flow.tag)],
    keywords: flow.title.join(" "),
    steps: flow.steps.map((step) => ({ target: step.target, act: step.act, title: pick(step.title), body: pick(step.body) })),
  }));
}

export function demoCatalogs(locale: Locale): DemoTourCatalog[] {
  const zh = locale === "zh";
  return [
    { id: "typing", title: zh ? "打字" : "Typing", icon: Keyboard },
    { id: "voice", title: zh ? "语音" : "Voice", icon: Mic },
    { id: "records", title: zh ? "记录中心" : "Records", icon: LayoutDashboard },
  ];
}

export function tourLabels(locale: Locale): DemoTourLabels {
  return locale === "zh"
    ? { heading: "演示流程", next: "下一步", done: "完成", close: "关闭", stepCount: "共 {{total}} 步", search: "搜索场景、标签", clearSearch: "清除搜索", all: "全部", beginner: "入门", basic: "基础", advanced: "进阶", catalogs: "分类", level: "难度", tags: "标签", empty: "没有匹配的场景", clear: "清除筛选", tourCount: "共 {{total}} 个场景" }
    : { heading: "Guided tours", next: "Next", done: "Done", close: "Close", stepCount: "{{total}} steps" };
}
