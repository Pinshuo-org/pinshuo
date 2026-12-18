# COPR's "make srpm" build method: after cloning the repository, COPR runs this from the repository root
#   make -f .copr/Makefile srpm outdir=<output directory> spec=<spec path set in the COPR project>
# This step has network access (cargo vendor needs it); the rpm build after it does not.
# COPR's project and package settings have no "SRPM build dependencies" option, so the needed tools are installed here (only the missing ones).
.PHONY: srpm
srpm:
	command -v git >/dev/null && command -v cargo >/dev/null && command -v tar >/dev/null && command -v xz >/dev/null && command -v rpmbuild >/dev/null \
		|| dnf -y install git cargo rust tar xz rpm-build
	packaging/rpm/copr-srpm.sh --outdir "$(outdir)"
