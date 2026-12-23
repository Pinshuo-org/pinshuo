# Distribution packaging (`packaging/`)

Publishes the Pinshuo input method frontends to Linux package managers: the fcitx5 frontend, the IBus frontend and the UI helper process `pinshuo-ui`. Four channels, done the same way as [`pinshuo-mini`](https://github.com/Pinshuo-org/pinshuo-mini); the platform-independent steps of the release flow are done by the release tool [`pinshuo-release-kit`](https://github.com/Pinshuo-org/pinshuo-release-kit). The Gateway and the backends are containers, started by [`deploy/`](../deploy/README.md); the one exception is `pinshuo-services`, which packages the Gateway and the Wanxiang pinyin backend as systemd user services for the container-free host mode (decision 0076).

## Package split

| Source | Packages | Description |
| --- | --- | --- |
| RPM (COPR), DEB (APT repository, PPA) | `pinshuo-fcitx5-common`, `-pinyin`, `-voice` | fcitx5 frontend: core library, pinyin plugin, voice plugin. `pinyin` and `voice` each depend on the same version of `common` and not on each other, so you can install just one of them (decision 0004) |
| Same as above | `pinshuo-ibus-common`, `-pinyin`, `-voice` | IBus frontend, split the same way as above |
| Same as above | `pinshuo-ui` | UI helper process (candidate cards, voice panel, floating toolbar, settings panel), Rust + cxx-qt + Qt 6. Optional: the frontend packages only "recommend" it; without it the input method framework's own candidate window and pre-edit are used |
| RPM (COPR), DEB (APT repository, PPA) | `pinshuo-services` | The container-free host mode (decision 0076, plan `docs/plans/0076-host-services.md`): the Gateway, the Wanxiang backend, `pinshuo-init` and `pinshuo-healthcheck` in `/usr/libexec/pinshuo/`, and the user units `pinshuo-gateway.service`, `pinshuo-wanxiang.service` (source `packaging/systemd/`). Depends on librime and its Lua and octagram plugins (Debian: `librime-plugin-lua`, `librime-plugin-octagram`). The one package not made by CPack: the four programs are built with `cargo build --release` from the root workspace in the spec and in `debian/rules`. Nothing is enabled at install time, and the Wanxiang data is not included. Attached to the release by the `services` entry of the `linux` matrix in `release.yml` (which runs `rpm/build-rpm.sh` and `deb/build-deb.sh` and keeps only this package; listed in `.release/assets.expect`), so it also reaches the APT repository; COPR and the PPA build it from the same spec and `debian/`. Not in the AUR yet |
| Arch AUR | `pinshuo-fcitx5`, `pinshuo-ibus`, `pinshuo-ui` | **Not split further**: one AUR package holds the frontend's common, pinyin and voice components (the Arch convention). The only difference from RPM and DEB is here |

Files with the same name have identical contents across formats. The fcitx5 package owns `pinshuo.svg`; the IBus package installs the same icon as `ibus-pinshuo.svg` (renamed in `frontends/ibus/CMakeLists.txt`, with the paths in the component files following it), so the two frontends' packages can be installed together on RPM, DEB and Arch without path conflicts.

## Channels

| Channel | Users | Files | Triggered by |
| --- | --- | --- | --- |
| Fedora COPR | Fedora | [`rpm/pinshuo.spec`](rpm/pinshuo.spec), [`../.copr/Makefile`](../.copr/Makefile), [`rpm/copr-srpm.sh`](rpm/copr-srpm.sh), [`make-source.sh`](make-source.sh) | The `copr` job of `release.yml`, after the release |
| Arch AUR | Arch, Manjaro | [`arch/PKGBUILD`](arch/PKGBUILD), [`arch/PKGBUILD-ibus`](arch/PKGBUILD-ibus), [`arch/PKGBUILD-ui`](arch/PKGBUILD-ui) (release versions); the three with a `-git` suffix (follow main) | The `aur` job of `release.yml`, after the release (updates the release versions only) |
| APT repository | Debian 13+, Ubuntu | [`deb/debian/`](deb/debian), [`deb/build-deb.sh`](deb/build-deb.sh), the release tool's `apt-repo` | Debs are built at release time; the `apt-repo` job then rebuilds and signs the repository |
| Launchpad PPA | Ubuntu (series with a new enough Rust) | [`deb/debian/`](deb/debian), [`deb/build-ppa-source.sh`](deb/build-ppa-source.sh), the release tool's `upload-ppa` | The `ppa` job of `release.yml`, after the release: uploads the source package, which Launchpad builds |

The version number always comes from the release tag `vX.Y.Z`; the `0.1.0` in `Cargo.toml` and CMake is a placeholder, so do not change it for a release.

## How users install

```bash
# Fedora (COPR)
sudo dnf copr enable <COPR account>/<project name>
sudo dnf install pinshuo-fcitx5-pinyin pinshuo-fcitx5-voice   # fcitx5: install one or both; common comes along automatically
sudo dnf install pinshuo-ibus-pinyin pinshuo-ibus-voice       # or IBus
sudo dnf install pinshuo-ui                                   # optional: candidate cards, voice panel, toolbar

# Arch (AUR)
yay -S pinshuo-fcitx5          # or pinshuo-fcitx5-git
yay -S pinshuo-ibus            # or pinshuo-ibus-git
yay -S pinshuo-ui              # optional; or pinshuo-ui-git

# Ubuntu (Launchpad PPA)
sudo add-apt-repository ppa:<PPA account>/<PPA name>
sudo apt install pinshuo-fcitx5-pinyin pinshuo-fcitx5-voice   # or pinshuo-ibus-*; pinshuo-ui is optional

# Debian 13+ / Ubuntu (APT repository; the URL follows the actual Pages address, see index.html)
curl -fsSL https://pinshuo-org.github.io/pinshuo/pinshuo-archive-keyring.gpg | sudo tee /usr/share/keyrings/pinshuo-archive-keyring.gpg >/dev/null
echo "deb [signed-by=/usr/share/keyrings/pinshuo-archive-keyring.gpg] https://pinshuo-org.github.io/pinshuo stable main" | sudo tee /etc/apt/sources.list.d/pinshuo.list
sudo apt update && sudo apt install pinshuo-fcitx5-pinyin pinshuo-fcitx5-voice   # or pinshuo-ibus-*
```

After installing:

- fcitx5: restart fcitx5 (`fcitx5 -r`), then add Pinshuo (shown as 拼说 in Chinese locales) to the input method list in the fcitx5 configuration; the voice plugin does not require Pinshuo to be the current input method (see [`frontends/fcitx5/README.md`](../frontends/fcitx5/README.md)).
- IBus: run `ibus restart`, then add Pinshuo (pinyin) or the Pinshuo voice engine in the system input method settings (see [`frontends/ibus/README.md`](../frontends/ibus/README.md)).
- On this machine, fcitx5 under KDE Wayland must be restarted with `frontends/fcitx5/scripts/pinshuo-fcitx5.sh`; do not run `fcitx5 -d` or `fcitx5 -r` by hand (see `AGENTS.md` at the repository root).

Both require the Gateway to be running; see [`deploy/README.md`](../deploy/README.md).

## One-time setup (needs accounts and keys; a channel whose secrets are missing is skipped)

These steps are done outside the repository and the code cannot do them for you. The names of the secrets and variables are the same as in `pinshuo-mini`, and they are set in this repository's (`Pinshuo-org/pinshuo`) Settings.

### COPR

1. Sign in at <https://copr.fedorainfracloud.org> with a Fedora account and create a project (for example `pinshuo/pinshuo`). For chroots, select x86_64 for Fedora rawhide and the current and previous Fedora versions.
2. No "SRPM build dependencies" need to be set in the project (COPR has no such option): `.copr/Makefile` installs the tools it needs itself. The `make_srpm` step has network access and runs `cargo vendor` (for both the root workspace and `frontends/ui`); the later rpm build has no network access, and its dependencies come from the vendor package. Keep "Other options" at the defaults (in particular, do not fill in Delete after days, and do not enable Enable internet access during builds).
3. Get the API configuration at <https://copr.fedorainfracloud.org/api/>, store the entire file contents as the secret `COPR_CONFIG`, and store `owner/project` as the variable `COPR_PROJECT`.
4. The UI helper process needs Qt 6 and layer-shell-qt, which must be installable in the COPR chroot (Fedora provides them).

### Arch AUR

1. Register an account at <https://aur.archlinux.org> and add an SSH public key to it.
2. Create the three packages by hand the first time: `git clone ssh://aur@aur.archlinux.org/pinshuo-fcitx5.git`, put `arch/PKGBUILD` in it (the version and checksums are generated with the release tool's `publish-aur --dry-run`) together with `.SRCINFO`, then commit and push. Do the same for `pinshuo-ibus` (`arch/PKGBUILD-ibus`) and `pinshuo-ui` (`arch/PKGBUILD-ui`). The `-git` packages are done the same way (rename `PKGBUILD-git`, `PKGBUILD-ibus-git` and `PKGBUILD-ui-git` to `PKGBUILD`); they do not need updating for each release.
3. Store the private key as the secret `AUR_SSH_PRIVATE_KEY`. From then on, `release.yml` updates the three release-version packages on each release.

### APT repository

1. Generate a dedicated signing key (not a personal key); it is recommended to have no passphrase, or to put the passphrase in a secret:

   ```bash
   gpg --batch --passphrase '' --quick-generate-key 'Pinshuo APT <noreply@pinshuo.hagicode.com>' rsa4096 sign never
   gpg --armor --export-secret-keys <fingerprint>      # store as the secret APT_GPG_PRIVATE_KEY
   ```

   If there is a passphrase, store it separately as `APT_GPG_PASSPHRASE`. The public key is published by `apt-repo` along with the repository (`pinshuo-archive-keyring.gpg`). Changing the key makes every user re-import it, so the key must be kept safe for the long term.
2. In the repository settings, go to Pages → Source and select **GitHub Actions**.
3. The repository URL defaults to `https://pinshuo-org.github.io/pinshuo`. To use your own domain, change `--base-url` in `release.yml` (this only affects the install instructions on the front page) and set the custom domain in Pages.

### Launchpad PPA

The PPA takes **source packages**; Launchpad builds and signs the binary packages for each Ubuntu series on its own build machines. Users add the source with `add-apt-repository`.

1. Register an account at <https://launchpad.net> and create a PPA (account page → Create a new PPA). The fingerprint of the signing key must be entered on the account's OpenPGP keys page (Launchpad fetches the public key from the Ubuntu keyserver, then sends an encrypted email to confirm).
2. Generate and register a dedicated signing key (it does not have to be the same key as the APT repository's, but it must be kept safe for the long term):

   ```bash
   # Launchpad sends an encrypted email to confirm the key, so an encryption subkey is required (a signing-only key cannot be registered)
   gpg --batch --passphrase '' --quick-generate-key 'Pinshuo PPA <email registered with Launchpad>' rsa4096 cert never
   gpg --batch --passphrase '' --quick-add-key <fingerprint> rsa4096 sign never
   gpg --batch --passphrase '' --quick-add-key <fingerprint> rsa4096 encr never
   gpg --keyserver hkps://keyserver.ubuntu.com --send-keys <fingerprint>   # upload the public key to the Ubuntu keyserver first; Launchpad only takes the fingerprint and fetches the public key from there
   gpg --armor --export-secret-keys <fingerprint>      # store as the secret PPA_GPG_PRIVATE_KEY
   ```

   If there is a passphrase, store it separately as the secret `PPA_GPG_PASSPHRASE`.
3. Sign Launchpad's Code of Conduct, otherwise uploads are rejected.
4. Variables (Settings → Variables): `PPA_TARGET` (for example `ppa:your-account/pinshuo`) and `PPA_SERIES` (series codenames, space-separated). If any one of the three (two variables and a secret) is missing, the `ppa` job is skipped.
5. The PPA's Change details page only lets you choose the build architecture (default amd64); you do not choose the series, which is decided by the distribution name in the source package's changelog. The series must have a new enough Rust (tonic needs 1.88 or newer; for the exact minimum, see `deb/debian/control`) as well as Qt 6 and layer-shell-qt. A series that does not meet this fails to build because of dependencies, so do not select it.

The source package version is `X.Y.Z-1~<series>N` (N is the revision number, default 1). The orig archive `pinshuo_X.Y.Z.orig.tar.xz` contains `vendor/` (the result of `cargo vendor --locked`, since Launchpad's build has no network access). The orig for the same upstream version must be byte-identical, so the `ppa` job attaches it to the release the first time it is generated and downloads the same file on re-upload. To re-upload the same series and the same version, run `release.yml` manually, fill in `tag`, and increase `ppa_revision` by one.

## Verify locally (only needs podman; the build needs the network)

```bash
packaging/rpm/build-rpm.sh --version 0.1.0     # Fedora container; one spec produces eight packages; the rpm build step has no network; checks the file list, installs, removes
packaging/arch/test-in-container.sh release    # Arch container: makepkg, namcap, install, remove (git: PKGBUILD-git; ibus, ibus-git, ui, ui-git: the other four)
packaging/deb/build-deb.sh --version 0.1.0     # Debian 13 container: dpkg-buildpackage produces eight debs, checks, installs, removes
packaging/apt/test-in-container.sh             # builds a repository from the debs of the previous step and runs apt install in a clean container, as the instructions say; a repository with an unknown key must be rejected
packaging/deb/build-ppa-source.sh --version 0.1.0 --series <series>   # Ubuntu container: generates the PPA source package (orig with vendor/), unsigned
packaging/deb/test-ppa.sh                      # as Launchpad does: unpacks the source package from the previous step, installs build dependencies, builds with no network, installs, smoke tests, removes
# The two commands below use the release tool (repository Pinshuo-org/pinshuo-release-kit, cloned next to this repository; referred to as $KIT below)
$KIT/bin/release upload-ppa --ppa ppa:account/name --key <fingerprint> --dir packaging/dist/ppa --source pinshuo --dry-run   # signs and lets dput simulate the upload (the real upload needs --dry-run removed)
$KIT/bin/release publish-aur --version 0.1.0 --tarball packaging/dist/pinshuo-0.1.0.tar.gz --work packaging/dist/aur \
    --package pinshuo-fcitx5=packaging/arch/PKGBUILD --package pinshuo-ibus=packaging/arch/PKGBUILD-ibus \
    --package pinshuo-ui=packaging/arch/PKGBUILD-ui --dry-run   # only generates PKGBUILD and .SRCINFO; does not push
```

`make-source.sh --version X.Y.Z` generates the source package `pinshuo-X.Y.Z.tar.gz` and the vendor package; the release-mode Arch test and the COPR source RPM need them. All outputs are in `packaging/dist/` (ignored by `.gitignore`).

## Known limitations

Anything written below as "not verified" has not been run in a real environment.

- **Only the input method frontends and the UI helper process.** The Gateway and backends have no system packages, so installing only the frontend packages does not allow typing: you also need to start the containers from `deploy/`.
- **Not in the official distribution repositories.** The build relies on `cargo vendor` or on downloading dependencies over the network, and the protocol crate's `build.rs` uses the `protoc` binary bundled with `protoc-bin-vendored`. The official Fedora and Debian repositories require the distribution's own Rust crates and the system `protoc`. COPR, AUR and the self-hosted APT repository are not subject to these restrictions.
- **Verification of the Arch packages.** The `.SRCINFO` of the six PKGBUILDs was generated in an Arch container with `makepkg --printsrcinfo`, and the release tool's `publish-aur --dry-run` ran successfully for the three release-version packages. `pinshuo-fcitx5-git` and `pinshuo-ibus-git` were fully built in an Arch container with `arch/test-in-container.sh git` and `ibus-git`, with files and libraries checked, then installed and removed (passed). The release-version PKGBUILD differs from the build only in the `source` line (a tag archive instead of a git clone); `test-in-container.sh release` and `ibus` run the same `build()`/`package()` code, but it has not been run against a real tag archive (the tag does not exist yet). The build of `pinshuo-ui` is covered in the next item.
- **Arch package of `pinshuo-ui`.** It needs Qt 6 and cxx-qt. Its dependency names were converted from the Fedora and Debian package names used by CPack to Arch package names, and running it has not been verified in a real desktop session. The arm64 (`aarch64`) fcitx5 and IBus packages have not been built, so `pinshuo-ui` lists only `x86_64`.
- **Version number:** the package version of a release build comes from the tag; the `--version` output of `pinshuo-ui` prints the version in `Cargo.toml` (a placeholder), and the version check in CMake requires the two to match.
- The real release of COPR, PPA, the APT repository, the eight RPMs and the DEBs has not been run; each channel depends on real accounts and keys (see above).
- The packages carry no embedded signatures: the rpm and deb files themselves are unsigned (the APT repository metadata is signed, COPR signs with its own key, and AUR relies on checksums).
- These packages have not been installed and typed with in a real desktop session; the fcitx5 behaviour is verified with test programs in a container, see `frontends/fcitx5/README.md`.
