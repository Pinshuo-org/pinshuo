---
name: pinshuo
description: "Manage the Pinshuo input method on this machine with the `pinshuo` command line: add, list and remove voice hotwords (words speech recognition should favour) and voice terms (misrecognition corrections), view and edit the personal pinyin lexicon (words the Gateway learned from the user's pinyin choices; edited through the running Gateway), and read or change settings (voice key, candidate window style, symbol width, punctuation, sound, theme (and installing more themes from the theme site), which speech or pinyin engines to prefer). It edits the same files the input method frontends and the Gateway read, so changes apply on the next keystroke or next utterance without a restart. Use when the user wants Pinshuo to recognise a word, stop mis-hearing a term, or change a Pinshuo setting. It can also list the engines and restart one engine process through the running Gateway (`pinshuo engine list|restart`), and set the daily scheduled restart (`engine-restart-times`); starting, stopping or recreating containers is not part of it. 拼说 / 输入法设置 / 热词 / 语音热词 / 语音术语 / 个人拼音词库 / 拼音选词记录 / 词库 / 误识别 / 纠错词表 / 候选窗 / 全角半角 / 中文标点 / 语音键 / 提示音 / 引擎偏好 / pinshuo / Pinshuo / input method settings / hotwords / voice hotwords / voice terms / misrecognition / correction table / personal pinyin lexicon / candidate window / full width / half width / Chinese punctuation / voice key / prompt sound / engine preference."
---

# Pinshuo command line

`pinshuo` manages the two vocabularies of the Pinshuo input method (voice hotwords and voice terms), the personal pinyin lexicon, and the settings. It reads and writes the same files that the frontends and the Gateway read, so it does not need the Gateway to be running: a change takes effect on the next keystroke or the next utterance, with no restart. It does not connect to the Gateway and does not start or stop containers. There are three exceptions: the personal pinyin lexicon is held in memory by the Gateway, so the command changes it through the Gateway's management interface first and edits the file only when that cannot be reached (see rule 11); the engine commands `engine list|restart` work only through the Gateway (see rule 12); `lexicon export` and `lexicon merge --dry-run` work on files only and never connect to the Gateway (see rule 14).

| Item | Description |
| --- | --- |
| Command | `pinshuo` (source in the Pinshuo repository's `tools/pinshuo-cli`, library in `crates/pinshuo-config`) |
| Config directory | `$XDG_CONFIG_HOME/pinshuo`, or `~/.config/pinshuo` if unset; on Windows, `%APPDATA%\pinshuo` |
| Vocabulary directory | environment variable `PINSHUO_VOCABULARY_DIR`, otherwise `$XDG_DATA_HOME/pinshuo/vocabulary` (the Gateway's default location) |
| The two vocabularies | voice hotwords `hotwords/` and voice terms `voice-terms/`, both under the vocabulary directory, independent of each other |
| Personal pinyin lexicon | `$XDG_DATA_HOME/pinshuo/lexicon.jsonl`, or `~/.local/share/pinshuo/lexicon.jsonl` if unset; learned by the Gateway, not a vocabulary |
| Decision record | Pinshuo repository `docs/decisions/0038-cli-file-channel.md` |

Use `pinshuo paths` to see the directories and lexicon file actually in use.

## Using this skill

This folder is the skill. Other projects reference it rather than copy it:

```bash
ln -s <Pinshuo repository>/skills/pinshuo .claude/skills/pinshuo
```

Make changes only in the Pinshuo repository. When the command line changes, update the command list here and `references/settings.md` as well.

## Before you start

```bash
bash skills/pinshuo/scripts/preflight.sh     # read-only: is the command installed, and where are the directories
```

If the command is not installed: in the Pinshuo repository run `cargo build --release -p pinshuo-cli`; the output is `target/release/pinshuo`; put it on `PATH` (or use `cargo install --path tools/pinshuo-cli`). The command line is not yet shipped in the installation packages.

## Rules

1. **Change things only when the user asks.** Settings and vocabularies are the user's personal data, and a change takes effect at once in the input method they are using. Do not change real settings or vocabularies just to try something; to experiment, point `--config-dir` and `--vocabulary-dir` at a temporary directory.
2. **Change things with the command, not by hand-editing files.** The command always writes the canonical form and rejects invalid values. A value written by hand that the frontend does not recognise is silently treated as the default, which looks like "it did not take effect".
3. **Look before you change.** Run `pinshuo config get <item>` before changing a setting, and `list` before changing a vocabulary; tell the user what you changed and what it was before. To go back to the default, use `pinshuo config unset <item>`.
4. **Use `--json` in scripts.** Standard output is a single JSON value. On failure the exit code is 1 and standard error is `{"error": "..."}`. A usage error exits with 2.
5. **Keep the two vocabularies apart.**
   - Voice hotword: makes **speech recognition** favour this word. A word only, with no whitespace and no `#`.
   - Voice term: "correct spelling ← misrecognised spelling"; a misrecognised spelling in a recognition result is replaced.
   The two are independent: deleting one does not touch the other. Pinshuo has **no pinyin hotwords**. When typing, for "make a word rank first or be typeable", do not stand in voice hotwords; use the personal pinyin lexicon (`pinshuo lexicon add <pinyin> <word>`), which is what pinyin candidate ranking and word supplementing read (decision 0037). It is on by default (decision 0042), but it only takes effect on the merged path of two or more pinyin backends. If the Gateway config sets `lexicon = false`, or there is only one pinyin backend, adding words does nothing, so tell the user.
6. **The Gateway reads both vocabularies**, so a change takes effect on the next utterance. If one misrecognised spelling of a term also maps to another correct spelling, the command writes it but reports the ambiguity, and the Gateway does not replace ambiguous spellings. Tell the user and let them decide which entry to delete. Neither side of a term may contain `|`. A word that is already present is not added again; the command returns `changed: false`.
7. **Deletion removes only the matching lines.** Deleting from a vocabulary may change several files; other lines (including comments) are kept as they are. The command lists which files it changed.
8. **The vocabulary directory may belong to Taijie.** If Pinshuo's own vocabulary directory does not exist and Taijie's does, the default points to Taijie's, and changing it affects Taijie too. Before any write, confirm with `pinshuo paths`; if it is wrong, use `--vocabulary-dir`.
9. **Do not put secrets into vocabularies or settings.** These files are plain text and may be seen anywhere outside the recognition log. Engine secrets (such as azure's `credentials.env`) are not managed by this command.
10. **The personal pinyin lexicon is the user's input record; treat it as private.** Run `lexicon list` only when the user asks to see it; do not paste its contents elsewhere, or into documents or logs. `add` only words the user explicitly asks for. Before `remove` or `clear`, say what will be deleted (`clear` cannot be undone; it needs `--yes`, so get the user's confirmation first).
11. **Lexicon commands go through the Gateway first, except `export` and `merge` (rule 14).** The Gateway holds the lexicon in memory and writes it back to the file on a schedule, so the `lexicon` command first connects to its management interface (`--gateway`, or `PINSHUO_GATEWAY_ADDR`, or `gateway-addr` in the config directory, or the default socket of `deploy/pinshuo.sh`). The change takes effect at once, with no need to stop the Gateway. If `via` in the result is `gateway`, the change was made in the running Gateway. The file is changed only when the Gateway cannot be reached or has the lexicon turned off (`via` is `file`, with a `note`); in that case, if the Gateway holds the file lock, the command is rejected (exit code 1). Do not delete `.lock` or hand-edit `lexicon.jsonl` yourself; that gets overwritten or corrupted. `--offline` forces a file change; do not use it while the Gateway is running. If the Gateway's `gateway.toml` sets `lexicon_path` and you need to change the file, point to it with `--lexicon-file`; if it is set to `"off"`, there is no file.
12. **The engine can only restart processes, not start or stop containers.** `pinshuo engine list` shows whether an engine is healthy, whether it is attached to a supervisor, and how many times it has restarted. `pinshuo engine restart <id>` restarts that engine's process immediately (the container is not recreated; Wine-based engines take tens of seconds to become ready, and the engine is unavailable meanwhile). **Explain the impact and get the user's agreement before restarting**; do not restart while the user is typing or speaking. Both commands work only through the running Gateway; if it cannot be reached they report an error, with no fallback to editing files. If the report says "not attached to a supervisor", the image is old and must be rebuilt; do not run `podman restart`. For an automatic restart at a fixed time each day, use the settings `engine-restart-times` (for example `pinshuo config set engine-restart-times 04:00`) and `engine-restart-engines`. `speech-engines` and `pinyin-engines` only express "which engines to prefer" and never start or stop any container. Starting and stopping containers is the job of `deploy/pinshuo.sh` in the Pinshuo repository, and is done only with the user's explicit agreement.
13. **Retained speech audio is the user's own voice; treat it as private.** When the user turned on `speech_audio_retain_dir` in `gateway.toml` (off by default; decision 0056), the Gateway keeps each released utterance as a small Opus file. `pinshuo voice-audio list` shows ids, lengths and sizes and never plays or prints audio; `voice-audio export <dir>` only copies files out, for the user's own analysis tools. **Never send, upload or attach these files anywhere**, and do not export unless the user asked. `voice-audio clear` cannot be undone and needs a target (`--before <day>`, `--day`, `--id`, or `--all`) and `--yes`; show the user what it would delete first (running it without `--yes` says so) and get their agreement. The commands read files and need no running Gateway; the directory is `pinshuo voice-audio path` (`--audio-dir` or `PINSHUO_AUDIO_DIR` to change it).
14. **Lexicon export and dry-run merge work on files only, and never change the lexicon file.** They are the first step of syncing the personal lexicon between devices (decision 0061, phase 2); no sync is applied yet. `pinshuo lexicon export [FILE] [--force]` writes this machine's export document (each row's counts and deletions, and this device's random id) to a file, or to standard output when there is no file or the file is `-`. It also creates or updates `lexicon.sync.json` beside the lexicon file, which holds the device id and this machine's deletions; the Gateway does not read it. It refuses to write over the lexicon file or the sync file, and refuses an existing file unless `--force` is given. `pinshuo lexicon merge --dry-run FILE...` reads other devices' exports and prints counts only (rows added, added back, raised, rejected, evicted); it writes nothing. "Added back" means a word this machine deleted that a peer still holds; the peer's copy brings it back (a deletion sticks only when every device that holds the word makes it). `merge` without `--dry-run` exits with code 1. **Treat export files as the user's input record**: do not send, paste or attach them, and do not keep them longer than needed. An export can lag a Gateway change by about two seconds, because the Gateway writes its file on a short delay. If the sync file cannot be read, the command keeps it as `lexicon.sync.json.bak`, rebuilds this device with a new id and says so; deletions recorded only in that file are lost, so tell the user. If the message says the sync file is in use, another process is writing it; try again later.

## Commands

```bash
# Settings
pinshuo config list                           # all settings and their current values (marks which are defaults)
pinshuo config get symbol-width
pinshuo config set symbol-width full          # full width
pinshuo config set punctuation chinese        # Chinese punctuation
pinshuo config set candidate-ui system        # use only the input method framework's own candidate window
echo "$KEY" | pinshuo config set voice-translate-azure-key -   # a secret: `-` reads it from standard input, and `set` does not echo it. Never put a key on the command line or print it back (`config get` and `config list` show it)
pinshuo config set voice-suffix-text "这段信息来自于语音识别"  # appended in Chinese brackets when the voice text is committed
pinshuo config set voice-suffix-enabled on    # set to off to disable it and keep the text
pinshuo config set voice-suffix-blacklist qq,telegram   # no suffix in these programs (only fcitx5 can get the program identifier)
pinshuo config set speech-engines doubao sensevoice   # preferred speech engines (the list can be written as separate values)
pinshuo config unset speech-engines           # back to the default: all engines in the Gateway config
pinshuo config set speech-engines-continuous sensevoice   # only for continuous (tap to record) dictation
pinshuo config unset speech-engines-continuous            # continuous follows speech-engines again

# Voice hotwords (words speech recognition favours)
pinshuo voice-hotword list
pinshuo voice-hotword add 拼说
pinshuo voice-hotword remove 拼说

# Voice terms (correct spelling ← misrecognised spelling)
pinshuo voice-term list
pinshuo voice-term add HagiCode 哈基扣 哈吉code
pinshuo voice-term remove HagiCode 哈基扣     # remove one misrecognised spelling only
pinshuo voice-term remove HagiCode            # delete all its lines

# Personal pinyin lexicon (changed through the Gateway's management interface while it runs; no need to stop it)
pinshuo lexicon list                          # pinyin / word / count / days since last use
pinshuo lexicon add pinshuo 拼说              # count defaults to 5; if the entry exists, adjust its count
pinshuo lexicon add pin'shuo 拼说 --count 9   # set the count (case, apostrophes and spaces in the pinyin do not matter)
pinshuo lexicon import words.txt              # bulk import, one "word pinyin" per line; lines starting with # and blank lines are skipped; - reads standard input
pinshuo lexicon import words.txt --dry-run    # only report how many entries would be added, raised, left unchanged or left out as deleted here; write nothing
pinshuo lexicon import words.txt --count 4    # import count, default 3, maximum 4 (does not cross the first-place threshold)
pinshuo lexicon remove 拼说                   # delete all entries for this word
pinshuo lexicon remove 拼说 --letters pinsuo  # delete this one entry only
pinshuo lexicon clear --yes                   # clear everything; cannot be undone
pinshuo lexicon path                          # location of the lexicon file (used when falling back to the file)
pinshuo lexicon export lexicon-a.json         # this machine's export (counts and deletions, JSON) to a file; file only; --force replaces an existing file
pinshuo lexicon export > lexicon-a.json       # the same, to standard output
pinshuo lexicon merge --dry-run lexicon-b.json          # what merging another device's export would change: counts only; writes nothing
pinshuo lexicon merge --dry-run lexicon-b.json --capacity 4000   # the same, with a capacity other than the default 5000 (1 to 100000)
pinshuo --gateway unix:/run/user/1000/pinshuo/gateway.sock lexicon list   # specify the Gateway address

pinshuo engine list                           # engines: registered / healthy / supervised / restart count / uptime (needs the Gateway running)
pinshuo engine restart wanxiang               # restart this engine's process now (container not recreated; get the user's agreement first)

pinshuo voice-audio list [--since 2026-12-01] [--limit 20]   # retained speech audio (if the user turned it on): id, length, size, and a total
pinshuo voice-audio export ./audio --since 2026-12-01         # copy files out to a directory (only when the user asked)
pinshuo voice-audio clear --before 2026-12-01 --yes           # delete older audio; cannot be undone (without --yes it only says what it would delete)
pinshuo voice-audio path                                      # where the audio store is

pinshuo image list [--keyword 晚安]           # the picture gallery (decision 0067), by number: id, title, size, keywords
pinshuo image add ./a.png ./b.gif             # add pictures (PNG, JPEG, still WebP, GIF; at most 8 MiB); each gets the smallest free number
pinshuo image add ./a.png --title 晚安猫 --keyword 晚安 --keyword '猫=maomi'   # one file with a title and keywords (`word=spelling` adds a hand-written pinyin)
pinshuo image edit 3 --add-keyword 好梦        # by number (or id); --keyword replaces the whole list, --remove-keyword removes one, --title, --number
pinshuo image swap 3 5                        # exchange two numbers; `edit --number` to a number in use is refused
pinshuo image rm 3                            # delete a picture and its files (cannot be undone)

pinshuo theme list                            # colour themes `candidate-theme` accepts: the five built-in ones, then custom files <config>/themes/<id>.json, and files skipped with the reason (decision 0073)
pinshuo theme search 绿                        # themes of the theme site (rime-themes.hagicode.com, decision 0075): words match id, name, English name or colour family; shows installed / differs / available. Downloads the index, so only when the user asks
pinshuo theme install wechat --use            # write <config>/themes/wechat.json from the site and use it (--use takes one id; several ids install together)
pinshuo theme remove wechat                   # delete a custom theme file; the theme in use falls back to following the system (built-in themes cannot be removed)

pinshuo paths                                 # config directory, custom themes folder, vocabulary directory, lexicon file, audio directory and picture gallery actually in use
```

For all settings, valid values and when they take effect, see [references/settings.md](references/settings.md).

## Common situations

| User says | Do this |
| --- | --- |
| "让拼说认识 XXX" (make Pinshuo recognise XXX) | `voice-hotword add`; if it is often heard as something else, also `voice-term add XXX <misheard form>` |
| "一批词都要让打字认识" (make typing recognise a batch of words) | Write a file with one `word pinyin` per line. Run `lexicon import <file> --dry-run` and show the user, then drop `--dry-run` once they confirm. If one line is invalid, the whole file is not imported. Entries that already exist with a count not lower than the import count are left alone. Words this machine deleted are left out (the output says how many, as `deleted_here`) until `lexicon add` brings them back |
| "打字时让 XXX 好打 / 排前面" (make XXX easier to type / rank it first) | There are no pinyin hotwords. Use `lexicon add <pinyin> XXX` (a higher count ranks it higher), and confirm that the Gateway does not set `lexicon = false` and has two or more pinyin backends (when it is off, the command changes the file and says so; it only takes effect when on) |
| "它老是把我不想要的词排前面" (it keeps ranking words I don't want first) | Find the entry with `lexicon list`, then `lexicon remove <word>`, or lower it with `add --count` |
| "看看/清掉拼说记住了我什么" (see or clear what Pinshuo has remembered about me) | `lexicon list` / `lexicon clear --yes` (confirm first) |
| "它老是把 A 听成 B" (it keeps hearing A as B) | `voice-term add A B`; run `voice-term list` first to check for conflicts |
| "改成全角" / "用中文标点" (switch to full width / use Chinese punctuation) | `config set symbol-width full` / `config set punctuation chinese` |
| "别用你们的候选卡片" (don't use your candidate cards) | `config set candidate-ui system` |
| "关掉分歧点的滑动音" (silence the fork ticks) | `config set voice-sound-fork off`; other values are timbres |
| "点一个她，别的他/她也一起选上 / 同音字连选" (fork view) | `config set voice-fork-homophone on`; `off` (default) picks place by place |
| "分歧点别自动连好 / 不要预连线" (do not chain forks in advance) | `config set voice-fork-prechain off`; `on` (default) |
| "分歧点的甬道框别闪 / 不要框 / 换成绿色" (the frame around the fork column) | `config set voice-fork-frame steady` or `off`; `config set voice-fork-frame-color green` |
| "换个提示音" (change the prompt sound) | `config set voice-sound-style <name>`; the names are in `references/settings.md` |
| "只用某个语音引擎" (use only one speech engine) | `config set speech-engines <id>`; if the user does not say which id, ask first and do not guess |
| "重启某个引擎 / 引擎卡住了" (restart an engine / an engine is stuck) | `engine list` to see whether it is attached to a supervisor, then `engine restart <id>` (get agreement first) |
| "每天夜里自动重启引擎" (restart engines automatically every night) | `config set engine-restart-times 04:00` (up to 4 times); to restart only some engines, also set `engine-restart-engines` |
| "我的语音存了多少 / 清掉语音记录" (how much of my voice is kept / delete my voice history) | `voice-audio list` for the total; `voice-audio clear --before <day>` or `--all` (confirm first, then `--yes`). If nothing is listed, retention is probably off (it is off by default) |
| "加一张图 / 给图片加关键词 / 图库" (add a picture / give a picture keywords / the gallery) | `image add <file>`, then `image edit <number> --add-keyword <word>`. The number never changes by itself, so `#3` stays the same picture. Keywords match by characters and by pinyin; they are the person's private words, so do not paste them into logs or reports. The feature is off until `config set images on` |
| "把引擎关掉 / 重启 Gateway" (turn an engine off / restart the Gateway) | Outside this skill's scope. The command line can only restart engine processes and does not manage starting or stopping containers |
