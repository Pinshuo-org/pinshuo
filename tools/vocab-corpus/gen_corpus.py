#!/usr/bin/env python3
"""Generates the synthetic corpus `corpus.jsonl` from terms.tsv (deterministic: the same input gives the same output).

Each entry: {"id","kind":"pos|neg","category","expect":[hotwords...],"text": written sentence,"say":[spoken sentences...]}
- Positive examples: one hotword placed in a carrier sentence (one set in Chinese, one in English), with pronunciation variants (camel-case words also have a split-pronunciation form); plus a batch of sentences with two hotwords.
- Negative examples: sentences with no hotword. One batch is "sound-alike" traps whose pronunciation collides with a hotword (e.g. `压缩文件` against the hotword `锁文件`), used to measure false corrections.

Usage: python3 gen_corpus.py > corpus.jsonl
"""
import json
import sys
from pathlib import Path

HERE = Path(__file__).parent

ZH = [
    "请帮我看一下{w}的实现",
    "我今天在{w}里提交了一个改动",
    "这个{w}还没有上线,先别用",
    "刚才{w}报错了,你能看一下吗",
    "把{w}加到配置文件里",
    "我们下周讨论一下{w}怎么设计",
    "能不能给{w}补一份说明文档",
    "我觉得{w}这个名字不太好懂",
    "{w}的测试已经跑通了",
    "先检查{w},再决定要不要发布",
    "关于{w},我想听听你的看法",
    "昨天同事问我{w}是什么意思",
]
EN = [
    "Let's check {w} before we ship it",
    "I think {w} is the problem here",
    "Please open an issue about {w}",
    "The {w} looks fine to me",
]
PAIR = [
    "把{a}和{b}都更新一下",
    "先看{a},然后再处理{b}",
    "{a}和{b}的关系需要写进文档",
]

NEG = [
    "今天天气不错,我们下午去公园走走",
    "请把这份报告发给我,谢谢",
    "明天早上九点开会,不要迟到",
    "我想订一张去上海的火车票",
    "这个周末有空的话一起吃饭吧",
    "孩子们正在教室里认真地写作业",
    "他昨天晚上看了一部很有意思的电影",
    "麻烦你把窗户关一下,外面有点冷",
    "这家餐厅的菜味道很好,价格也合理",
    "我打算下个月开始学习游泳",
    # Traps: ordinary phrases whose pronunciation is close to a hotword
    "这个压缩文件太大了,先拆开再上传",  # 锁文件 (lock file)
    "更新作用于全部用户,不用单独设置",  # 作用域 (scope)
    "请把压缩文件解压到桌面上",
    "他们把这个房间命名了一个新名字",  # 命名空间 (namespace)
    "我们把这批货物锁在仓库里了",
    "这条规则只作用于新建的项目",
    "新的子系统已经部署到服务器上了",  # 子仓库 (sub-repo)
    "他把旧的根据地改成了新的指挥部",  # 根仓库 (root repo)
    "请保持原来的样子,不要改动太多",  # 保持原样 (keep as is)
    "这个地图上标记了变更的位置",  # 变更地图 (change map)
    "无人值班的时候也要保证安全",  # 无人值守 (unattended)
    "默认的分支机构设在北京",  # 默认分支 (default branch)
    "他在本地克隆了一只小狗的故事",  # 本地克隆 (local clone)
    "我们需要重新申领一张新的证件",  # 重新认领 (reclaim)
    "请检查一下运行的路线是否通畅",  # 运行锁 (run lock)
    "台阶上有积水,走路小心一点",  # 台阶输入法 (Taijie IME)
    "这个插件有点慢,换一个吧",
    "他是个很有想法的青年人",
    "大雾天气里高速公路封闭了",
    "我喜欢吃白霜一样的糖粉",
    "这个提案还需要再讨论一轮",
    "每个人都要掌握一门新技能",
    "万象更新,一切都有了新气象",
    "请你拼写一下这个单词",
    "The weather is nice today, so let's go outside",
    "Please send me the report by tomorrow morning",
    "I would like to order a cup of coffee",
    "She walked to the station and took the train",
]


def load_terms():
    rows = []
    for line in (HERE / "terms.tsv").read_text(encoding="utf-8").splitlines():
        if not line.strip() or line.startswith("#"):
            continue
        cols = line.split("\t")
        category, term = cols[0], cols[1]
        say = cols[2].split("|") if len(cols) > 2 and cols[2] else [term]
        rows.append((category, term, say))
    return rows


def main():
    terms = load_terms()
    out = []

    def add(kind, category, expect, text, say):
        out.append({"id": f"{len(out):04d}", "kind": kind, "category": category,
                    "expect": expect, "text": text, "say": say})

    for i, (category, term, say) in enumerate(terms):
        english = term.isascii()
        carriers = [ZH[(i * 3 + k) % len(ZH)] for k in range(3)]
        if english:
            carriers.append(EN[i % len(EN)])
        for carrier in carriers:
            add("pos", category, [term], carrier.format(w=term),
                [carrier.format(w=s) for s in say])
    # Sentences with two hotwords: pairs from different categories
    by = {}
    for category, term, say in terms:
        by.setdefault(category, []).append((term, say))
    pairs = [("en-special", "zh-coined"), ("en-common", "zh-coined"), ("en-special", "en-common"),
             ("zh-coined", "zh-coined")]
    for n, (ca, cb) in enumerate(pairs):
        for k in range(8):
            a = by[ca][(k * 3 + n) % len(by[ca])]
            b = by[cb][(k * 5 + n + 1) % len(by[cb])]
            if a[0] == b[0]:
                continue
            tpl = PAIR[(k + n) % len(PAIR)]
            add("pos", f"{ca}+{cb}", [a[0], b[0]], tpl.format(a=a[0], b=b[0]),
                [tpl.format(a=a[1][0], b=b[1][0]), tpl.format(a=a[1][-1], b=b[1][-1])])
    for text in NEG:
        add("neg", "neg", [], text, [text])
    for row in out:
        print(json.dumps(row, ensure_ascii=False))


if __name__ == "__main__":
    sys.exit(main())
