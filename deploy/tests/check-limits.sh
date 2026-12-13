#!/usr/bin/env bash
#
# 检查内存上限在三处一致:limits.env(唯一来源)、compose 文件里每个服务的默认值、pinshuo.sh 实际解析出的值。
# 用法:bash deploy/tests/check-limits.sh [compose 文件 ...]
#   不给参数时检查 deploy/compose.yaml,以及相邻检出的 pinshuo-ime-adapters/deploy/compose.override.yaml(有就检查)。
# 退出码:0 一致;1 有不一致(逐条列出)。不需要 podman。

set -euo pipefail
DEPLOY_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
ADAPTERS_DEPLOY=${PINSHUO_ADAPTERS_DIR:-$DEPLOY_DIR/../../pinshuo-ime-adapters}/deploy

files=("$@")
if [ "${#files[@]}" -eq 0 ]; then
  files=("$DEPLOY_DIR/compose.yaml")
  [ -f "$ADAPTERS_DEPLOY/compose.override.yaml" ] && files+=("$ADAPTERS_DEPLOY/compose.override.yaml")
fi

exec python3 -I - "$DEPLOY_DIR" "$ADAPTERS_DEPLOY" "${files[@]}" <<'PY'
import os, re, subprocess, sys

deploy, adapters, *files = sys.argv[1:]
errors = []

def read_limits(path):
    table = {}
    if not os.path.isfile(path):
        return table
    for line in open(path, encoding="utf-8"):
        line = line.split("#", 1)[0].strip()
        if "=" in line:
            key, value = line.split("=", 1)
            table[key.strip()] = value.strip()
    return table

limits = {}
limits.update(read_limits(os.path.join(adapters, "limits.env")))
limits.update(read_limits(os.path.join(deploy, "limits.env")))
unit = re.compile(r"^[0-9]+[kKmMgG]$")
for role, value in limits.items():
    if not unit.match(value) and role != "default":
        errors.append(f"limits.env: {role}={value} 不是 podman 的内存写法")

def role_of(var):
    # PINSHUO_MEM_RIME_ICE -> rime-ice;角色名里的 - 在变量名里是 _,反查时在表里找。
    wanted = var[len("PINSHUO_MEM_"):]
    for role in limits:
        if role.upper().replace("-", "_") == wanted:
            return role
    return None

used = set()
for path in files:
    text = open(path, encoding="utf-8").read()
    service = None
    in_services = False
    pending = None
    for lineno, line in enumerate(text.splitlines(), 1):
        if line.startswith("services:"):
            in_services = True
            continue
        if in_services:
            m = re.match(r"^  ([a-z][a-z0-9-]*):\s*$", line)
            if m:
                service, pending = m.group(1), None
                continue
            m = re.match(r"^    (mem_limit|memswap_limit):\s*(.*?)\s*$", line)
            if m and service:
                key, raw = m.groups()
                v = re.fullmatch(r"\$\{(PINSHUO_MEM_[A-Z0-9_]+):-([^}]+)\}", raw)
                if not v:
                    errors.append(f"{path}:{lineno}: {service}.{key} 要写成 ${{PINSHUO_MEM_<角色>:-<默认值>}},现在是 {raw}")
                    continue
                var, default = v.groups()
                role = role_of(var)
                if role is None:
                    errors.append(f"{path}:{lineno}: {service}: 变量 {var} 在 limits.env 里没有对应角色")
                    continue
                used.add(role)
                if default != limits[role]:
                    errors.append(f"{path}:{lineno}: {service}.{key} 默认 {default},limits.env 的 {role}={limits[role]}")
                if key == "mem_limit":
                    pending = (var, default)
                elif pending != (var, default):
                    errors.append(f"{path}:{lineno}: {service}.memswap_limit 要和 mem_limit 完全相同(不拿交换空间兜底)")
                    pending = None
                else:
                    pending = None

unused = sorted(set(limits) - used - {"default"})
# 只在检查了对应 compose 文件时才报没用到的角色:商业角色在私有仓库的 compose 里。
checked_adapters = any(os.path.abspath(f).startswith(os.path.abspath(adapters)) for f in files)
checked_public = any(os.path.abspath(f).startswith(os.path.abspath(deploy)) for f in files)
own = set(read_limits(os.path.join(deploy, "limits.env")))
priv = set(read_limits(os.path.join(adapters, "limits.env")))
for role in unused:
    if (role in own and checked_public) or (role in priv and checked_adapters):
        errors.append(f"limits.env: 角色 {role} 没有任何 compose 服务引用它")

# pinshuo.sh 实际解析:把函数摘出来跑,不起任何容器。
sh = open(os.path.join(deploy, "pinshuo.sh"), encoding="utf-8").read()
def grab(name):
    m = re.search(r"^%s\(\) \{\n.*?^\}\n" % re.escape(name), sh, re.S | re.M)
    if not m:
        errors.append(f"pinshuo.sh 里找不到函数 {name}")
        return ""
    return m.group(0)
script = "\n".join([
    "set -euo pipefail",
    f'DEPLOY_DIR="{deploy}"',
    f'ADAPTERS_ROOT="{os.path.dirname(adapters)}"',
    'LIMITS_FILES=("$DEPLOY_DIR/limits.env" "$ADAPTERS_ROOT/deploy/limits.env")',
    "die_usage() { echo \"$*\" >&2; exit 2; }",
    grab("limits_lookup"), grab("mem_limit_for"),
    'for r in "$@"; do printf "%s=%s\\n" "$r" "$(mem_limit_for "$r")"; done',
])
env = {k: v for k, v in os.environ.items() if not k.startswith("PINSHUO_MEM_")}
roles = [r for r in limits if r != "default"] + ["no-such-role"]
out = subprocess.run(["bash", "-c", script, "bash", *roles], capture_output=True, text=True, env=env)
if out.returncode != 0:
    errors.append(f"pinshuo.sh 的 mem_limit_for 执行失败: {out.stderr.strip()}")
else:
    got = dict(l.split("=", 1) for l in out.stdout.splitlines())
    for role in roles:
        want = limits.get(role, limits.get("default", "1g"))
        if got.get(role) != want:
            errors.append(f"pinshuo.sh 解析 {role} 得到 {got.get(role)},limits.env 是 {want}")

if errors:
    print("内存上限不一致:")
    for e in errors:
        print("  - " + e)
    sys.exit(1)
print(f"内存上限一致:{len(limits) - 1} 个角色,检查了 {len(files)} 个 compose 文件和 pinshuo.sh")
PY
