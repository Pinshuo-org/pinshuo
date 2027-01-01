# 0073 Colour themes are data: five built-in theme files and a folder of custom ones, scanned while running

Status: Accepted (2026-12-22), implemented. From the owner's request that themes become configuration: load them by scanning, keep the scan dynamic, turn the existing themes into built-in ones, and load extra themes from a custom folder. It changes how the theme list of the candidate card, the floating toolbar and the settings panel is made; how a theme is turned into colours (three colours per variant, the rest derived with contrast rules in `frontends/ui/src/theme.rs`) does not change.

## Context

Until now the five themes (黛青 `dai`, 靛蓝 `indigo`, 琥珀 `amber`, 胭脂 `rouge`, 苔绿 `moss`) were a constant `CARD_THEMES` in `frontends/ui/src/theme.rs`, and `candidate-theme` in `crates/pinshuo-config/src/settings.rs` was a fixed choice list that had to be kept in step with it by hand. Adding a theme meant changing two crates and rebuilding the helper; a user could not add one.

## Decision

1. **A theme is a JSON file.** The file name (without `.json`) is the id; the content is

   ```json
   {
     "name": "黛青",
     "dark":  { "surface": "#1b2628", "text": "#e4efee", "accent": "#43bfb0" },
     "light": { "surface": "#f0f6f5", "text": "#1a2b2d", "accent": "#0e7d73" }
   }
   ```

   Both variants and all three colours are required (`#rrggbb`, the `#` optional). `name` is optional (the id is used) and at most 24 characters. Ids are lowercase letters, digits, `-` and `_`, start with a letter or digit, at most 32 characters, and are never `system`.

2. **Built-in themes are the same files, compiled in.** They live in `crates/pinshuo-config/themes/` and are embedded with `include_str!`, in the fixed order dai, indigo, amber, rouge, moss. Their colours are exactly the old constants, so nothing a user sees changes. A test checks that they parse.

3. **Custom themes live in `<config>/themes/`** (the config directory of the other settings files, so `~/.config/pinshuo/themes/` by default and `--config-dir` in tests). Rules:
   - only regular, non-hidden `*.json` files; at most 200 files of at most 64 KiB each;
   - a file whose id is a built-in id or `system` is skipped: a custom file never replaces a built-in theme (copy it under a new name instead);
   - a file that does not parse is skipped, never half-read; every skipped file is reported with the reason (`pinshuo theme list`);
   - custom themes are listed after the built-in ones, sorted by file name.

4. **The scan is dynamic.** `pinshuo_config::themes::Catalog` keeps a stamp of the folder (file names, sizes, modification times) and rescans only when it changed:
   - the candidate card and the toolbar (`theme::Loader::current`) check the folder each time a card appears, like the settings files, so a new or edited theme applies at the next keypress;
   - the settings panel checks it each time the panel opens (`Model::refresh_themes`) and sends the pages again when it changed, so a new theme shows up as a swatch (with a small 自定义 badge) without restarting the helper;
   - `pinshuo config set candidate-theme <id>` accepts an id as soon as its file exists.

5. **One catalog, one rule.** `candidate-theme` becomes its own setting kind, `Kind::Theme`: writing accepts `system` or an id in the catalog of the store's config directory; reading accepts the same and falls back to `system` (reported as an invalid file) when the theme's file has gone. The panel no longer keeps its own theme list; the consistency test `panel_choices_and_defaults_agree_with_the_shared_settings_table` compares the panel's choices with the catalog.

6. **Command line.** `pinshuo theme list [--json]` lists the themes (id, name, built-in or custom, file, colours) and the skipped files; `pinshuo paths` shows the themes folder.

## Consequences

- Changing a built-in theme's colours is a JSON edit; adding a built-in theme is a new file plus its id in `BUILTIN_IDS`.
- When a selected custom theme is deleted, the card falls back to the system colours; the `candidate-theme` file keeps the id, so restoring the file restores the theme.
- Snapshot tests and the shipped look are unchanged: they only use built-in themes.
- Not done: themes that set more than three colours per variant, or fonts; importing Rime or other skins.
- Added 2026-12-31: the voice panel follows the same theme. It takes the surface, text, muted and accent colours; on a light variant it darkens the status and engine colours until they read on the surface (`legible` in `frontends/ui/qml/main.qml`).

## Tests

- `pinshuo-config`: `themes::tests` (built-in order and colours, strict ids and colours, required variants, catalog listing and skipped files, refresh after add/edit/remove, oversized files), `the_theme_setting_takes_builtin_and_custom_ids_that_exist`.
- `pinshuo-cli`: `custom_theme_files_are_listed_and_accepted_by_config_set`, `paths_reports_the_given_directories`.
- UI (in the container): `a_custom_theme_file_is_picked_up_without_a_restart_and_falls_back_to_the_system_when_removed` (`theme.rs`), `a_custom_theme_file_shows_up_when_the_panel_opens_again_and_goes_away_with_its_file` (`settings_panel.rs`), plus the existing theme and panel tests.
