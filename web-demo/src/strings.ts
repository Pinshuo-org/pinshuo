/** The demo's own texts, in the two languages the Pinshuo site and records center use. */
export type Locale = "zh" | "en";

/** The records center's key (records/web/src/i18n): one choice for both pages. */
export const LOCALE_KEY = "pinshuo-records.locale";

export function readLocale(): Locale {
  try {
    const stored = localStorage.getItem(LOCALE_KEY);
    if (stored === "zh" || stored === "en") return stored;
  } catch {
    // Storage is blocked: follow the browser.
  }
  return navigator.languages.some((tag) => tag.toLowerCase().startsWith("zh")) ? "zh" : "en";
}

export function storeLocale(locale: Locale): void {
  try {
    localStorage.setItem(LOCALE_KEY, locale);
  } catch {
    // The choice lasts for this visit.
  }
}

const zh = {
  barTitle: "在线演示",
  barNotice: "浏览器里复刻的界面，语音和数据都是编好的，不会录音，也不上传你打的字。",
  download: "下载拼说",
  tours: "演示流程",
  docs: "文档",
  reset: "重置",
  collapse: "收起",
  expand: "展开",
  toPlayground: "输入演示",
  toRecords: "记录中心",
  heading: "拼音打字和按住说话，在同一个输入框里",
  lead: "拼说是一个中文输入法。下面的框可以直接打拼音；按住“按住说话”（或右 Alt）模拟一次语音输入。",
  switchLocale: "English",
  editorLabel: "试一试输入框",
  placeholder: "先把系统输入法切到英文，然后在这里打 nihao",
  hostIme: "检测到系统自己的输入法正在工作。请切到英文键盘，再用拼说打字。",
  loading: "词库载入中…",
  loadFailed: "词库载入失败，刷新页面再试。",
  hold: "按住说话",
  holdHint: "右 Alt 也可以，Esc 取消",
  tryTyping: "打字",
  tryVoice: "语音",
  sampleNihao: "打 nihao",
  sampleSentence: "打一整句",
  sampleAgree: "几个引擎听成一样",
  sampleMajority: "多数一致",
  sampleDiffer: "听得不一样，自己选",
  theme: "候选窗配色",
  themeSystem: "默认",
  light: "亮色",
  dark: "暗色",
  keys: "按键",
  keyRows: [
    ["空格", "上屏高亮的候选"],
    ["1–5", "选本页第几个"],
    ["- =", "翻页"],
    ["回车", "上屏原始字母"],
    ["右 Alt", "按住说话"],
  ],
  multi: "三个拼音引擎（只对 nihao、shurufa、yuyin 有数据）",
  preferred: "优选 · 多数一致",
  space: "空格",
  listening: "正在听…",
  recognizing: "识别中…",
  waiting: "识别中",
  done: "完成",
  allAgree: "几个引擎一致，已上屏",
  majority: "多数一致",
  countdown: "{{n}} 秒后上屏",
  choose: "选择更合适的结果",
  confirm: "确认",
  select: "选择",
  move: "切换",
  none: "都不使用",
  translated: "已翻译成英文（演示里的译文是预先写好的）",
  chineseMode: "中",
  englishMode: "英",
  punctuation: "中英文标点",
  translate: "译",
  translateTitle: "语音翻译成英文",
  settings: "配色",
  product: "拼说 Pinshuo",
  credit: "演示词库抽取自万象拼音（rime_wanxiang，CC BY 4.0），比安装版小得多，也没有语法模型。",
};

export type Strings = typeof zh;

const en: Strings = {
  barTitle: "Online demo",
  barNotice: "A browser recreation. Voice and data are scripted: nothing is recorded, and what you type stays on this page.",
  download: "Download Pinshuo",
  tours: "Guided tours",
  docs: "Docs",
  reset: "Reset",
  collapse: "Collapse",
  expand: "Expand",
  toPlayground: "Typing demo",
  toRecords: "Records center",
  heading: "Type pinyin or hold to talk, in the same text box",
  lead: "Pinshuo is a Chinese input method. Type pinyin in the box below, or hold “Hold to talk” (or right Alt) to simulate dictation.",
  switchLocale: "中文",
  editorLabel: "Text box to try",
  placeholder: "Switch your system keyboard to English, then type nihao here",
  hostIme: "Your system’s own input method is active. Switch to an English keyboard to type with Pinshuo.",
  loading: "Loading the dictionary…",
  loadFailed: "The dictionary did not load. Reload the page to try again.",
  hold: "Hold to talk",
  holdHint: "or right Alt; Esc cancels",
  tryTyping: "Typing",
  tryVoice: "Voice",
  sampleNihao: "Type nihao",
  sampleSentence: "Type a whole sentence",
  sampleAgree: "Engines agree",
  sampleMajority: "A majority agrees",
  sampleDiffer: "Engines differ: you pick",
  theme: "Candidate window colors",
  themeSystem: "Default",
  light: "Light",
  dark: "Dark",
  keys: "Keys",
  keyRows: [
    ["Space", "commit the highlighted candidate"],
    ["1–5", "pick from this page"],
    ["- =", "previous / next page"],
    ["Enter", "commit the letters as typed"],
    ["Right Alt", "hold to talk"],
  ],
  multi: "Three pinyin engines (data for nihao, shurufa and yuyin only)",
  preferred: "Preferred · majority",
  space: "Space",
  listening: "Listening…",
  recognizing: "Recognizing…",
  waiting: "working",
  done: "done",
  allAgree: "The engines agree: committed",
  majority: "Most engines agree",
  countdown: "committing in {{n}} s",
  choose: "Pick the better result",
  confirm: "confirm",
  select: "pick",
  move: "move",
  none: "Use neither",
  translated: "Translated into English (the demo’s translation is written in advance)",
  chineseMode: "中",
  englishMode: "En",
  punctuation: "Chinese or ASCII punctuation",
  translate: "译",
  translateTitle: "Translate speech into English",
  settings: "Colors",
  product: "拼说 Pinshuo",
  credit: "The demo dictionary is a subset of Wanxiang Pinyin (rime_wanxiang, CC BY 4.0): much smaller than the installed one, with no grammar model.",
};

export const STRINGS: Record<Locale, Strings> = { zh, en };

export const LINKS = {
  download: "https://github.com/Pinshuo-org/pinshuo/releases/latest",
  docs: (locale: Locale) => `https://pinshuo.hagicode.com/${locale === "en" ? "en-US/" : ""}`,
};
