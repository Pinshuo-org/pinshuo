#!/bin/bash
# 给 COPR 生成源码 RPM(.copr/Makefile 调用),也可以在本机试:packaging/rpm/copr-srpm.sh --outdir DIR
#
# 版本和发布号取自 git:
#   正好在标签 vX.Y.Z 上   版本 X.Y.Z,发布号 1
#   标签之后又有提交       版本 X.Y.Z,发布号 1.<提交数>.git<短哈希>(比标签版本新,比下一个标签版本旧)
#   没有任何标签           版本 0.1.0,发布号 0.<日期>git<短哈希>(比任何正式版本旧)
# 发布号里不含 %{?dist},由 spec 追加。
set -euo pipefail

outdir=""
while [ $# -gt 0 ]; do
    case $1 in
        --outdir) outdir=${2:?}; shift 2 ;;
        *) echo "usage: $0 --outdir DIR" >&2; exit 2 ;;
    esac
done
[ -n "$outdir" ] || { echo "usage: $0 --outdir DIR" >&2; exit 2; }

root=$(cd "$(dirname "$0")/../.." && pwd)
mkdir -p "$outdir"
outdir=$(cd "$outdir" && pwd)
cd "$root"

# COPR 里克隆目录的所有者和运行 make 的用户可能不同,git 会因此拒绝读(dubious ownership),版本就悄悄退回占位值。
# 只对这个脚本的 git 调用放行,不改全局配置。
export GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=safe.directory GIT_CONFIG_VALUE_0="$root"

# COPR 克隆的仓库可能没有拉标签:尝试补一次,失败不致命。
git fetch --tags --quiet 2>/dev/null || true
short=$(git rev-parse --short=8 HEAD)
if desc=$(git describe --tags --match 'v[0-9]*.[0-9]*.[0-9]*' --long 2>/dev/null); then
    # v0.1.0-3-gabc12345
    tag=${desc%-*-g*}
    rest=${desc#"$tag"-}
    count=${rest%%-g*}
    version=${tag#v}
    if [ "$count" = 0 ]; then release=1; else release="1.$count.git$short"; fi
else
    version=0.1.0
    release="0.$(date -u +%Y%m%d)git$short"
fi
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "error: bad version '$version'" >&2; exit 1; }
echo "version=$version release=$release"

top=$(mktemp -d)
trap 'rm -rf "$top"' EXIT
mkdir -p "$top/SOURCES"
packaging/make-source.sh --version "$version" --outdir "$top/SOURCES" >/dev/null
# COPR 把源码 RPM 里的 spec 和源码导入后再重新构建,命令行上的 --define 到那时已经丢了:
# 版本和发布号要直接写进源码 RPM 里的 spec,不能只靠 --define。
spec=$top/pinshuo.spec
sed -E "s|^%\{!\?pkgversion:.*|%global pkgversion $version|; s|^%\{!\?pkgrelease:.*|%global pkgrelease $release|" \
    packaging/rpm/pinshuo.spec >"$spec"
# shellcheck disable=SC2015 # A && B || die 的写法是有意的
grep -q "^%global pkgversion $version\$" "$spec" && grep -q "^%global pkgrelease $release\$" "$spec" \
    || { echo "error: could not write the version into the spec" >&2; exit 1; }
rpmbuild -bs "$spec" --define "_topdir $top" --define "_sourcedir $top/SOURCES" --define "_srcrpmdir $outdir"
ls -l "$outdir"/*.src.rpm
