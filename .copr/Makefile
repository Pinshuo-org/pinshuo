# COPR 的 "make srpm" 构建方式:COPR 克隆仓库后在仓库根执行
#   make -f .copr/Makefile srpm outdir=<输出目录> spec=<COPR 项目里填的 spec 路径>
# 这一步有网络(要 cargo vendor),之后的 rpm 构建没有网络。
# COPR 的项目和包设置里没有"SRPM 构建依赖"这一项:需要的工具由这里自己装(缺哪个才装)。
.PHONY: srpm
srpm:
	command -v git >/dev/null && command -v cargo >/dev/null && command -v tar >/dev/null && command -v xz >/dev/null && command -v rpmbuild >/dev/null \
		|| dnf -y install git cargo rust tar xz rpm-build
	packaging/rpm/copr-srpm.sh --outdir "$(outdir)"
