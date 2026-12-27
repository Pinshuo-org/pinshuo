/**
 * What two more pinyin engines would answer, for a few inputs only. The lists are written for the demo: it has one
 * dictionary, and the point is to show how Pinshuo marks who offered what.
 */
export const PINYIN_ENGINES = [
  { id: "wanxiang", name: "万象", color: "#fb6e94" },
  { id: "qingjian", name: "青简", color: "#8c9bff" },
  { id: "libime", name: "libime", color: "#7cc23a" },
] as const;

export const SCRIPTED_LANES: Record<string, { qingjian: string[]; libime: string[] }> = {
  nihao: { qingjian: ["你好", "拟好", "泥嚎"], libime: ["你好", "你号", "尼豪"] },
  shurufa: { qingjian: ["输入法", "输入", "输入阀"], libime: ["输入法", "舒入", "数如"] },
  yuyin: { qingjian: ["语音", "余音", "雨音"], libime: ["语音", "余荫", "育婴"] },
};

/** Which engines have the candidate, as indexes into `PINYIN_ENGINES`; `null` when the input has no script. */
export function sources(letters: string, text: string, wanxiang: string[]): number[] | null {
  const script = SCRIPTED_LANES[letters];
  if (!script) return null;
  return [wanxiang.slice(0, 5), script.qingjian, script.libime].flatMap((lane, index) => (lane.includes(text) ? [index] : []));
}
