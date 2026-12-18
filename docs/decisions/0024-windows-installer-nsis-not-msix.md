# 0024 Windows Release Uses an NSIS Installer, Not MSIX

Status: Accepted (2026-12-09).

## Context

The Windows frontend (ADRs 0015 and 0016) is a TSF DLL plus a proxy process. Earlier release packages were zip files; installation relied on an administrator running `register.ps1` by hand, and DLL registration was in-place, so the directory could not be moved afterwards. To ship an installer to users, a form is needed that can install silently, upgrade, uninstall, and be signed. MSIX was the preferred candidate, so it was verified first.

## Verification: the TSF DLL cannot live inside MSIX

On 2026-12-09, on win01 (Windows 11 build 26200, developer mode), a minimal self-signed MSIX was tested (the package contains `pinshuo_tsf.dll` and `pinshuo-proxy.exe`, with `runFullTrust`):

1. **Processes outside the package cannot load a DLL inside it.** The same DLL placed outside the package loads successfully with `LoadLibrary`; placed in `C:\Program Files\WindowsApps\<package>\`, a process outside the package (ordinary user and administrator alike) gets `ERROR_ACCESS_DENIED` (5). TSF loads its DLL into applications outside the package, such as Notepad and browsers, so this point alone rules it out.
2. **Registration done inside the package does not reach the real `HKLM`.** Running `regsvr32` in a process inside the package returns exit code 0, but the real `HKLM\SOFTWARE\Microsoft\CTF\TIP\{CLSID}` and `HKLM\SOFTWARE\Classes\CLSID\{CLSID}` do not appear (the same operation run by `regsvr32` outside the package either writes them or reports an error). From the symptoms, the inference is that writes are redirected into the package's private registry; this was not confirmed by reading it back from inside the package.
3. **The compromise does not work.** Registering the DLL inside the package with `regsvr32` from outside it: exit code 3 (`LoadLibrary` fails), and COM activation reports `REGDB_E_CLASSNOTREG`.
4. The only thing that works is a process outside the package launching the proxy exe inside it, but that does not solve the DLL problem.

The test package, certificate, directories, and processes were all removed from win01. Not all ways of declaring MSIX were exhausted (services, the various forms of `windows.comServer`, behavior inside AppContainer); no documentation or symptom pointed to a workable direction.

## Decision

1. **The release uses an NSIS installer** (`frontends/tsf/installer/pinshuo.nsi`, built by `scripts/build-installer.sh`; the CI `windows` job produces it together and attaches it to the Release). No MSIX.
2. **Shape**: installed to `Program Files\Pinshuo`; registration goes through `regsvr32` (as `register.ps1` does: register only, do not enable), and it is recorded in "Apps & features"; `/S` gives silent install and uninstall with no dialogs and no reboot required; upgrades reuse the previous directory.
3. **When the DLL is in use during an upgrade**: the old DLL is renamed to `.oldN` and the new DLL is written; the old file is registered for deletion at reboot; no reboot is forced, and users do not need to close applications first. Applications that are already open use the new version only when they are reopened.
4. **Currently unsigned, but a hook for signing is left in place** (decided 2026-12-09: ship an unsigned version first): `scripts/sign.sh` is a hook; the command is given by the environment variable `PINSHUO_SIGN_CMD`, and it signs the PE files in the payload, the uninstaller, and the installer; `PINSHUO_REQUIRE_SIGN=1` makes the build fail if it is not signed. Certificates do not go into the repository. When `PINSHUO_SIGN_CMD` is not configured, it only prints a notice, does not sign, and still produces the package; CI needs no keys at all.
5. **Only x86_64 is shipped**, consistent with the current zip. The script supports i686 and ARM64, but they have not been verified and are not in the CI matrix.
6. **The zip is kept**, for development and testing where directories are placed by hand and `register.ps1` is used.

## Consequences

- **The installer released is unsigned.** When users run it they see the SmartScreen "unknown publisher" warning. Microsoft's documentation requires third-party input methods to be signed. On win01 (Windows 11 25H2, Smart App Control off), an unsigned DLL was verified to register, load, and pass the end-to-end tests, but machines with Smart App Control or an enterprise code-integrity policy may block it; this has not been tested. To remove the warning or to list in a store, obtain a code signing certificate from a trusted root (or Azure Trusted Signing), configure `PINSHUO_SIGN_CMD` in CI; the installer does not need to change.
- **Future listing in the Microsoft Store** would go through the store's "EXE or MSI installer" submission path (the store has accepted non-packaged Win32 apps since 2021): we host the versioned installer URL ourselves, and it must install silently and be signed. This installer already satisfies silent install; signing is the prerequisite for listing and will be configured then. No basis has been found for whether the store accepts a system-level component such as an input method; this will be known only at submission time. The store does not push updates through this path; updates are handled by the installer itself.
- `uninstall.exe /S` copies itself into a temporary directory and runs from there, so the exit code the caller sees is that of the copying step. Testing shows PowerShell's `Start-Process -Wait` does wait for everything to finish, but other callers may not.
- The Chinese-language installer UI, and i686 and ARM64, have not been tested; uninstall while a DLL is in use (`RMDir /REBOOTOK`) has not been tested either.
- End-to-end desktop tests: the DLL installed to `Program Files` by the installer passed 9/9 on win01 (twice). On the same day, after a system update and restart, the first few runs of the test failed; this was unrelated to the installer, and the cause was not found; the most likely cause is a transient state of the system. See the "Installer verification record" section of `frontends/tsf/README.md`.
