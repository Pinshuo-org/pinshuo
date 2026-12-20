#!/usr/bin/env python3
"""Copy only the schema, dictionary, opencc and Lua files a Rime scheme needs into a fresh data directory.

Usage:
    prepare_data.py SRC_RIME_DIR DEST_DIR --schema double_pinyin_flypy [--schema rime_ice ...]

The set of files is derived from the schemas themselves, by following:
  - `dependencies:` of a schema (its `<name>.schema.yaml`),
  - `dictionary:` and `import_tables:` (`<name>.dict.yaml`, recursively),
  - `__include: <file>:/path` (`<file>.yaml`),
  - `lua_processor|segmentor|translator|filter@...<name>` (`lua/<name>.lua`) and `require(...)` inside those scripts,
  - `opencc_config:` and `"file"` entries of opencc JSON (`opencc/<name>`).

It never copies user state. Anything whose name contains `userdb`, `user.yaml`, `installation.yaml`, `sync`,
`build`, `*.custom.yaml`, `custom_phrase*` or `*.bin` is refused. `user_dict:` entries are not followed.
Missing optional files are reported as WARN and skipped. The destination must not exist or must be empty.

Only names and sizes are printed, never file contents.
"""

from __future__ import annotations

import argparse
import re
import shutil
import sys
from pathlib import Path

FORBIDDEN = re.compile(r"(userdb|user\.yaml|installation\.yaml|(^|/)sync(/|$)|(^|/)build(/|$)|\.custom\.yaml$|custom_phrase|\.bin$)")
LUA_REF = re.compile(r"lua_(?:processor|segmentor|translator|filter)@\*?([A-Za-z_][A-Za-z0-9_]*)")
LUA_REQUIRE = re.compile(r"""require\s*\(?\s*["']([A-Za-z_][A-Za-z0-9_]*)["']""")
INCLUDE = re.compile(r"^\s*__include:\s*([^\s#]+)")
DICTIONARY = re.compile(r"^\s*dictionary:\s*([^\s#]+)")
OPENCC = re.compile(r"^\s*opencc_config:\s*([^\s#]+)")
OPENCC_FILE = re.compile(r'"file"\s*:\s*"([^"]+)"')
LIST_ITEM = re.compile(r"^\s*-\s+([^\s#]+)")


def strip_quotes(value: str) -> str:
    return value.strip().strip('"').strip("'")


class Collector:
    def __init__(self, src: Path) -> None:
        self.src = src
        self.wanted: dict[str, str] = {}  # relpath -> reason
        self.missing: list[str] = []
        self.queue: list[str] = []

    def want(self, rel: str, reason: str) -> None:
        if rel in self.wanted:
            return
        if FORBIDDEN.search(rel):
            raise SystemExit(f"refusing forbidden name: {rel}")
        self.wanted[rel] = reason
        self.queue.append(rel)

    def want_optional(self, rel: str, reason: str) -> None:
        if (self.src / rel).is_file():
            self.want(rel, reason)
        else:
            self.missing.append(f"{rel} ({reason})")

    def walk(self) -> None:
        while self.queue:
            rel = self.queue.pop()
            path = self.src / rel
            if not path.is_file():
                self.missing.append(f"{rel} (referenced by a schema)")
                continue
            if rel.endswith(".schema.yaml"):
                self.scan_schema(path)
            elif rel.endswith(".dict.yaml"):
                self.scan_dict(path)
            elif rel.endswith(".yaml"):
                self.scan_include_target(path)
            elif rel.endswith(".lua"):
                self.scan_lua(path)
            elif rel.endswith(".json"):
                self.scan_opencc(path)

    def scan_schema(self, path: Path) -> None:
        lines = path.read_text(encoding="utf-8").splitlines()
        in_deps = False
        dep_indent = -1
        for line in lines:
            stripped = line.strip()
            indent = len(line) - len(line.lstrip())
            if re.match(r"^\s*dependencies:\s*$", line):
                in_deps, dep_indent = True, indent
                continue
            if in_deps:
                if stripped and indent <= dep_indent and not stripped.startswith("-"):
                    in_deps = False
                else:
                    item = LIST_ITEM.match(line)
                    if item:
                        self.want(f"{item.group(1)}.schema.yaml", f"dependency of {path.name}")
                    continue
            self.scan_common(line, path.name)

    def scan_dict(self, path: Path) -> None:
        in_imports = False
        for line in path.read_text(encoding="utf-8").splitlines():
            if re.match(r"^\s*import_tables:\s*$", line):
                in_imports = True
                continue
            if in_imports:
                item = LIST_ITEM.match(line)
                if item and not line.lstrip().startswith("#"):
                    self.want(f"{item.group(1)}.dict.yaml", f"import_tables of {path.name}")
                    continue
                if line.strip() and not line.lstrip().startswith("#"):
                    in_imports = False
            self.scan_common(line, path.name)

    def scan_include_target(self, path: Path) -> None:
        for line in path.read_text(encoding="utf-8").splitlines():
            self.scan_common(line, path.name)

    def scan_common(self, line: str, owner: str) -> None:
        if line.lstrip().startswith("#"):
            return
        m = INCLUDE.match(line)
        if m and ":" in m.group(1):
            name = m.group(1).split(":", 1)[0]
            self.want(f"{name}.yaml", f"__include in {owner}")
        m = DICTIONARY.match(line)
        if m:
            name = strip_quotes(m.group(1))
            if name:
                self.want(f"{name}.dict.yaml", f"dictionary in {owner}")
        m = OPENCC.match(line)
        if m:
            self.want_optional(f"opencc/{strip_quotes(m.group(1))}", f"opencc_config in {owner}")
        for m in LUA_REF.finditer(line):
            self.want_optional(f"lua/{m.group(1)}.lua", f"Lua reference in {owner}")

    def scan_lua(self, path: Path) -> None:
        for m in LUA_REQUIRE.finditer(path.read_text(encoding="utf-8")):
            self.want_optional(f"lua/{m.group(1)}.lua", f"require in {path.name}")
        # Lua modules that read a data file next to them (for example lunar.db) are copied with them.
        for sibling in path.parent.glob(path.stem + ".*"):
            if sibling.suffix in {".db"}:
                self.want(f"lua/{sibling.name}", f"data of {path.name}")

    def scan_opencc(self, path: Path) -> None:
        for m in OPENCC_FILE.finditer(path.read_text(encoding="utf-8")):
            self.want_optional(f"opencc/{m.group(1)}", f"file of {path.name}")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("src", type=Path, help="Rime data directory to read (only named files are read)")
    parser.add_argument("dest", type=Path, help="fresh destination directory")
    parser.add_argument("--schema", action="append", required=True, help="schema id, repeatable")
    args = parser.parse_args()

    src: Path = args.src
    dest: Path = args.dest
    if not src.is_dir():
        print(f"source is not a directory: {src}", file=sys.stderr)
        return 2
    if dest.exists() and any(dest.iterdir()):
        print(f"destination exists and is not empty: {dest}", file=sys.stderr)
        return 2

    collector = Collector(src)
    for schema in args.schema:
        collector.want(f"{schema}.schema.yaml", "requested schema")
    collector.want("default.yaml", "always: default configuration")
    collector.walk()

    dest.mkdir(parents=True, exist_ok=True)
    total = 0
    for rel in sorted(collector.wanted):
        target = dest / rel
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(src / rel, target)
        size = target.stat().st_size
        total += size
        print(f"copied {rel} ({size} bytes)")
    for note in sorted(set(collector.missing)):
        print(f"WARN missing, not copied: {note}")
    print(f"{len(collector.wanted)} files, {total} bytes, into {dest}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
