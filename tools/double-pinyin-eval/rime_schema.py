"""Reads the speller algebra and preedit_format of one Rime schema, and applies them.

Nothing here is a memorised key table. For a full-pinyin syllable, `spellings` applies the schema's
`speller/algebra` rules in order (librime semantics: `derive` keeps the original spelling and adds the derived one,
`xform` and `xlit` rewrite in place, `erase` drops a spelling). The typed code of a syllable is the last spelling
the rules produce. `display` applies `translator/preedit_format` to typed keys, which is what the engine shows as
preedit. The eval checks both against the engine, so a wrong reading of the schema shows up as a mismatch.

Limits: only derive, xform, xlit and erase are implemented (the flypy and rime-ice schemas use nothing else);
`abbrev` and `__include` inside algebra are reported as unsupported.
"""

from __future__ import annotations

import re
from dataclasses import dataclass, field
from pathlib import Path

RULE_LINE = re.compile(r"^\s*-\s+(.*)$")
COMMENT = re.compile(r"\s+#.*$")


class SchemaError(ValueError):
    pass


def _block_lines(lines: list[str], key: str, indent: int) -> list[str]:
    """Lines inside `key:` at the given indentation (a block of `- item` lines)."""
    out: list[str] = []
    inside = False
    for line in lines:
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        cur = len(line) - len(line.lstrip())
        if not inside:
            if re.match(rf"^\s{{{indent}}}{re.escape(key)}:\s*(#.*)?$", line):
                inside = True
            continue
        if cur <= indent:
            break
        out.append(line)
    return out


def _unquote(item: str) -> str:
    item = COMMENT.sub("", item).strip()
    if len(item) >= 2 and item[0] == item[-1] and item[0] in "\"'":
        item = item[1:-1]
    return item


@dataclass
class Rule:
    op: str
    pattern: str
    replacement: str
    raw: str


@dataclass
class Schema:
    path: Path
    algebra: list[Rule] = field(default_factory=list)
    preedit: list[Rule] = field(default_factory=list)

    @classmethod
    def load(cls, path: Path) -> "Schema":
        lines = path.read_text(encoding="utf-8").splitlines()
        # speller: is at column 0, so its algebra: child is at column 2; translator: is at column 0 and preedit_format: at column 2.
        algebra_lines = _block_lines(lines, "algebra", 2)
        preedit_lines = _block_lines(lines, "preedit_format", 2)
        schema = cls(path=path)
        schema.algebra = [_parse(item, path) for item in _items(algebra_lines)]
        schema.preedit = [_parse(item, path) for item in _items(preedit_lines)]
        if not schema.algebra:
            raise SchemaError(f"no speller algebra found in {path.name}")
        if not schema.preedit:
            raise SchemaError(f"no preedit_format found in {path.name}")
        return schema

    def spellings(self, syllable: str) -> list[str]:
        """All spellings the algebra produces for one full-pinyin syllable, in rule order; index 0 is the original."""
        current = [syllable]
        for rule in self.algebra:
            nxt: list[str] = []
            for s in current:
                if rule.op == "derive":
                    nxt.append(s)
                    if _matches(rule, s):
                        new = _apply(rule, s)
                        if new not in nxt:
                            nxt.append(new)
                elif rule.op == "erase":
                    if not _matches(rule, s):
                        nxt.append(s)
                else:  # xform, xlit
                    new = _apply(rule, s) if _matches(rule, s) else s
                    if new not in nxt:
                        nxt.append(new)
            current = nxt
        return current

    def code(self, syllable: str) -> str:
        """The typed code of a syllable: the last spelling the algebra produces (derived spellings come after the original)."""
        spellings = self.spellings(syllable)
        return spellings[-1]

    def display(self, typed: str) -> str:
        """What the engine should show as preedit for one typed syllable (preedit_format applied in order)."""
        s = typed
        for rule in self.preedit:
            if _matches(rule, s):
                s = _apply(rule, s)
        return s


def _items(lines: list[str]) -> list[str]:
    out = []
    for line in lines:
        m = RULE_LINE.match(line)
        if m:
            out.append(m.group(1))
    return out


def _parse(item: str, path: Path) -> Rule:
    body = _unquote(item)
    op, _, rest = body.partition("/")
    if op not in {"derive", "xform", "xlit", "erase"}:
        raise SchemaError(f"unsupported rule in {path.name}: {body[:40]!r}")
    if op == "erase":
        pattern = rest.rstrip("/")
        return Rule(op, pattern, "", body)
    parts = rest.split("/")
    if op == "xlit":
        # xlit/from/to/  (the separator is the slash; there is no regex)
        if len(parts) < 2:
            raise SchemaError(f"bad xlit in {path.name}: {body[:40]!r}")
        return Rule(op, parts[0], parts[1], body)
    if len(parts) < 2:
        raise SchemaError(f"bad {op} in {path.name}: {body[:40]!r}")
    return Rule(op, parts[0], parts[1], body)


def _matches(rule: Rule, s: str) -> bool:
    if rule.op == "xlit":
        return any(ch in s for ch in rule.pattern)
    return re.search(rule.pattern, s) is not None


def _apply(rule: Rule, s: str) -> str:
    if rule.op == "xlit":
        table = dict(zip(rule.pattern, rule.replacement))
        return "".join(table.get(ch, ch) for ch in s)
    if rule.op == "erase":
        return s
    repl = re.sub(r"\$(\d)", r"\\g<\1>", rule.replacement)
    return re.sub(rule.pattern, repl, s)


def inventory_from_dictionary(paths: list[Path]) -> list[str]:
    """Distinct full-pinyin syllables used in dictionary files (second column, space separated), sorted by first use."""
    seen: dict[str, None] = {}
    for path in paths:
        in_body = False
        for line in path.read_text(encoding="utf-8").splitlines():
            if line.strip() == "...":
                in_body = True
                continue
            if not in_body or "\t" not in line:
                continue
            code = line.split("\t", 2)[1] if line.count("\t") >= 2 else ""
            for syl in code.split():
                if re.fullmatch(r"[a-zü]+", syl):
                    seen.setdefault(syl.replace("ü", "v"), None)
    return list(seen)
