# License check for the open-source pinyin input samples

Sample backends introduced by decision 0031 / ADR 0031. The data and code are **not shipped in the image or the repository** (unless stated otherwise). This file only records what to check before release.
License information checked on 2026-12-11 against each project's current repository; re-check before release.

| Sample | Engine / data | License | Where it sits in Pinshuo | Notes |
| --- | --- | --- | --- | --- |
| `rime-ice` | Data (Rime schemas and dictionaries) | GPL-3.0 | The user obtains it; mounted at runtime, not in the image | Qingjian states explicitly that it is incompatible with Qingjian's GPL-3.0-or-later (rime-ice is GPL-3.0 only), so do not put the rime-ice dictionary into the Qingjian backend image |
| `rime-frost` | Data | GPL-3.0 | Same as above | Same as above |
| `rime-wanxiang` | Data | CC-BY-4.0 (as shown on GitHub) | Same as above | Its license differs from rime-ice and rime-frost; when the three coexist, attribute and explain each one separately |
| `librime` | Engine | BSD-3-Clause | Distribution package installed in the Wanxiang backend image | |
| `qingjian` | Engine (Rust) | GPL-3.0-or-later | `backends/qingjian`, separate workspace; the image is distributed under GPL-3.0-or-later | Include the license text and provide the corresponding source (`QINGJIAN_REF` plus the adapter code). The project name and logo are not covered by the code license; do not use its logo in the image or the UI |
| `libime` | Engine (C++), plus Fedora's `libime-data` (system dictionary `sc.dict`, language model `zh_CN.lm`) | LGPL-2.1-or-later (`libime-data`: see the license statement in the distribution package) | `backends/libime`, separate workspace; the image installs the distribution's `libime` and `libime-data` packages, dynamically linked, not modified, not statically linked, no bundled data | Dynamic linking does not propagate; the adapter code remains Apache-2.0. The image ships the libime license text (the distribution packages include `/usr/share/licenses/libime*`). If it changes to static linking, or libime is modified, provide a way to relink and the corresponding source. Re-check the `libime-data` dictionary license against its package metadata before release |

The sample Qingjian dictionary bundled in the image comes from the Qingjian repository's `assets/sample/`. It is under that repository's GPL-3.0-or-later and is only for demonstration and testing.
