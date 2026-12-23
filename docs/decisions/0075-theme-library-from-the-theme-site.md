# 0075 A theme library: the theme site publishes an index of Pinshuo themes, the client searches and installs from it

Status: Accepted (2026-12-22), implemented; the site's endpoint goes live with the next deploy of `pinshuo-rime-themes`. From the owner's request that the theme site output Pinshuo theme JSON, so the client's settings can search the site's themes and download and install them directly. It builds on decision 0073 (a theme is a JSON file, custom themes live in `<config>/themes/`); how a theme becomes colours does not change.

## Context

The theme site (`pinshuo-rime-themes`, <https://rime-themes.hagicode.com>) keeps about a hundred themes and already generates a Pinshuo theme file for each (`pinshuo/<id>.json` in that repository, in the format of decision 0073). Until now a user had to find the file in the repository and copy it into `~/.config/pinshuo/themes/` by hand. The site is fully static (Astro, served by a Cloudflare Worker), so whatever the client reads must be a file produced at build time.

## Decision

1. **The site publishes one index.** `https://rime-themes.hagicode.com/pinshuo/themes.json`, built from the same catalogue as the site's pages:

   ```json
   {
     "format": "pinshuo-theme-index",
     "version": 1,
     "site": "https://rime-themes.hagicode.com",
     "themes": [
       {
         "id": "wechat", "name": "微信", "nameEn": "WeChat", "author": "…", "license": "…", "hue": "green",
         "file": "https://rime-themes.hagicode.com/pinshuo/themes/wechat.json",
         "theme": { "name": "微信", "dark": { "surface": "#…", "text": "#…", "accent": "#…" }, "light": { … } }
       }
     ]
   }
   ```

   Each entry carries its theme inline, so searching and installing need this one download; `file` is the same theme as a separate file (`/pinshuo/themes/<id>.json`, byte for byte the repository's `pinshuo/<id>.json`) for people and other tools. `hue` is one of the site's colour families (`red`, `orange`, `yellow`, `green`, `teal`, `blue`, `purple`, `pink`, `neutral`). The site's build check `site/scripts/built-checks/pinshuo-index.test.mjs` holds the contract: same ids and order as the catalogue, valid ids that are not built-in or `system`, names of at most 24 characters, hex colours, and every built file equal to the repository file.

2. **Versioning.** `version` goes up only for a change an older client cannot read. The client reads versions 1 to the one it knows and asks for an update of Pinshuo for a newer one; new fields in an entry are ignored. Entries are checked one by one: an entry with a built-in id, a duplicate id or an invalid theme is skipped with the reason, the rest still load.

3. **The client.** `pinshuo_config::theme_index` parses and searches the index (pure, no I/O); `pinshuo_config::theme_fetch` downloads it (`ureq` with rustls, 20 s timeout, at most 4 MiB, `file://` and local paths also accepted) behind the cargo feature `theme-fetch`, which only the command line and the UI helper turn on: the Gateway and the input-method frontends carry no HTTP client. `PINSHUO_THEME_INDEX_URL` points at another index (a local file in tests and snapshots).
   - Search: every word of the query must occur, ignoring case, in the id, the name, the English name, the colour family or its Chinese name (`绿`, `蓝`, …).
   - Install: `themes::install` writes `<config>/themes/<id>.json` atomically (a temporary file, then a rename) with exactly the site's text (`themes::render_file`), refusing built-in ids and anything `themes::parse` rejects. An existing custom theme of that id is replaced (this is how an update arrives). Remove (`themes::remove`) deletes only custom files.
   - Nothing is downloaded unless the user asks: not at start-up, not when the settings panel opens.

4. **Command line.** `pinshuo theme search [words…] [--index URL] [--json]` lists the matching themes with their state (`installed`, `differs` (a custom theme of that id with other colours or name), `available`); `pinshuo theme install <id>… [--use] [--index URL]` installs (all ids are checked before anything is written; `--use` takes one id and sets `candidate-theme`); `pinshuo theme remove <id>` deletes a custom theme, and says so when the theme in use falls back to the system colours.

5. **Settings panel.** The general page has a group 主题库 under 配色 (`Control::ThemeStore`, logic in `frontends/ui/src/theme_store_panel.rs`). A button 浏览主题库 downloads the index on a thread of its own and hands the result back to the Qt thread; then a search box and up to 60 tiles appear, each with the theme's dark and light card (the same swatches as the theme row), its name and colour family, and actions: 安装 and 使用 (install and use) for a new theme, 使用 and 删除 when installed, 更新 when a custom theme of that id differs, 使用中 for the one in use. Installing rescans the catalog, so the theme appears at once among the swatches of 配色主题.

## Consequences

- The site is now the source of more themes for Pinshuo; its ids are chosen not to collide with the built-in ones, and a collision is skipped, never installed.
- The file the client writes is byte-identical to the site's, so `differs` means a user changed the theme or the site updated it.
- A download needs the network; offline the panel says the site cannot be reached and keeps everything else working.
- Not done: background update checks, screenshots or previews from the site, ratings, themes from sites other than the configured index.

## Tests

- `pinshuo-config`: `theme_index::tests` (format and version checks, lenient entries, search by family in Chinese and English, the file text), `theme_fetch::tests` (over a local HTTP server and from a file; HTTP errors and unreachable hosts), `themes::tests::install_writes_a_custom_file_the_catalog_picks_up_and_remove_deletes_it`, `render_file_matches_the_theme_site_layout`.
- `pinshuo-cli`: `themes_from_the_theme_index_are_searched_installed_used_and_removed`.
- UI (in the container): `theme_store_panel::tests`, `settings_panel::tests::the_theme_library_installs_uses_and_removes_a_theme_of_the_site`.
- Site (`pinshuo-rime-themes`): `pinshuo-index.test.mjs` in `pnpm run verify`.
