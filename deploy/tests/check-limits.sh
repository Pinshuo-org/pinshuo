#!/usr/bin/env bash
#
# Checks that the memory limits agree in three places: limits.env (the single source), the default in each service of the compose files, and the values pinshuo.sh actually resolves.
# Usage: bash deploy/tests/check-limits.sh [compose file ...]
#   With no arguments it checks deploy/compose.yaml, and also pinshuo-ime-adapters/deploy/compose.override.yaml from the adjacent checkout if it exists.
# Exit code: 0 consistent; 1 inconsistencies (listed one by one). Does not need podman.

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
        errors.append(f"limits.env: {role}={value} is not a podman memory format")

def role_of(var):
    # PINSHUO_MEM_RIME_ICE -> rime-ice; - in a role name is _ in the variable name, so look it up in the table in reverse.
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
                    errors.append(f"{path}:{lineno}: {service}.{key} must be written as ${{PINSHUO_MEM_<role>:-<default>}}, got {raw}")
                    continue
                var, default = v.groups()
                role = role_of(var)
                if role is None:
                    errors.append(f"{path}:{lineno}: {service}: variable {var} has no matching role in limits.env")
                    continue
                used.add(role)
                if default != limits[role]:
                    errors.append(f"{path}:{lineno}: {service}.{key} default is {default}, but limits.env has {role}={limits[role]}")
                if key == "mem_limit":
                    pending = (var, default)
                elif pending != (var, default):
                    errors.append(f"{path}:{lineno}: {service}.memswap_limit must be identical to mem_limit (no swap fallback)")
                    pending = None
                else:
                    pending = None

unused = sorted(set(limits) - used - {"default"})
# Report unused roles only when the matching compose file was checked: commercial roles live in the compose file of the private repo.
checked_adapters = any(os.path.abspath(f).startswith(os.path.abspath(adapters)) for f in files)
checked_public = any(os.path.abspath(f).startswith(os.path.abspath(deploy)) for f in files)
own = set(read_limits(os.path.join(deploy, "limits.env")))
priv = set(read_limits(os.path.join(adapters, "limits.env")))
for role in unused:
    if (role in own and checked_public) or (role in priv and checked_adapters):
        errors.append(f"limits.env: role {role} is not referenced by any compose service")

# What pinshuo.sh actually resolves: extract the functions and run them; no container is started.
sh = open(os.path.join(deploy, "pinshuo.sh"), encoding="utf-8").read()
def grab(name):
    m = re.search(r"^%s\(\) \{\n.*?^\}\n" % re.escape(name), sh, re.S | re.M)
    if not m:
        errors.append(f"function {name} not found in pinshuo.sh")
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
    errors.append(f"mem_limit_for in pinshuo.sh failed: {out.stderr.strip()}")
else:
    got = dict(l.split("=", 1) for l in out.stdout.splitlines())
    for role in roles:
        want = limits.get(role, limits.get("default", "1g"))
        if got.get(role) != want:
            errors.append(f"pinshuo.sh resolves {role} to {got.get(role)}, but limits.env has {want}")

if errors:
    print("memory limits are inconsistent:")
    for e in errors:
        print("  - " + e)
    sys.exit(1)
print(f"memory limits are consistent: {len(limits) - 1} roles, checked {len(files)} compose file(s) and pinshuo.sh")
PY
