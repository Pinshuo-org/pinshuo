# Offline double-pinyin evaluation

Measures a librime backend that types double pinyin (Wanxiang with `double_pinyin_flypy`, 小鹤) against
a full-pinyin backend on the same synthetic sentences. It is the P0 step of ADR 0063. Results and
their limits are in `docs/research/double-pinyin-eval.md`.

Everything here runs offline against throwaway containers. It never reads a user's Rime or Pinshuo data.

## Files

| File | Role |
| --- | --- |
| `prepare_data.py` | Copies only the Rime files that named schemas need, from a data directory into a fresh one. Refuses user data (`*.userdb`, `user.yaml`, `installation.yaml`, sync directories, `build/`, `*.custom.yaml`, `custom_phrase*`, `*.bin`). Stdlib only. |
| `run-backend.sh` | Starts or stops one backend container (`flypy` or `full`) on a copy of the data, with `--network=none`, a fresh user directory, and a synthetic `default.custom.yaml` that lists only the scheme under test. |
| `engine_client.py` | Minimal gRPC client for `pinshuo.engine.v1.EngineService` over a unix socket. Generates the stubs into a temp directory at runtime (needs `grpcio-tools`). |
| `rime_schema.py` | Reads a schema's `speller/algebra` and `translator/preedit_format` rules. Maps a syllable to the keys that type it and a key sequence to the preedit that the schema displays. Used to build the keystroke table and to cross-check the engine. |
| `run_eval.py` | The evaluation. Writes `summary.json`, `key_table.tsv` and `details.jsonl` to `--out`. |
| `corpus.tsv` | 45 synthetic sentences (`sentence`) and 78 words (`word`), written for this test. No personal text. |
| `test_rime_schema.py` | `unittest` tests for `rime_schema.py`. |
| `gen_scheme_fixture.py` | Generates the scheme table of `crates/pinshuo-scheme` (Rust) and its fixture (`testdata/flypy.tsv`) from a schema and its dictionaries, using `rime_schema.py`. Stdlib only. The regeneration command is in its header. |

## Procedure

Paths below use `$S` for a scratch directory outside the repository, and `$DATA` for an upstream
rime-ice checkout (for example from `backends/wanxiang/scripts/prepare-rime-data.sh`). Do not use the
owner's Rime directory as `$DATA`.

```bash
# 1. Copy only the files the two schemas need (about 50 MB).
python3 tools/double-pinyin-eval/prepare_data.py "$DATA" "$S/src" \
  --schema double_pinyin_flypy --schema rime_ice

# 2. Start one backend per scheme. Keep the work dirs short: a unix socket path is limited to 107 bytes.
bash tools/double-pinyin-eval/run-backend.sh start flypy "$S/src" ~/.cache/pdy-eval/flypy
bash tools/double-pinyin-eval/run-backend.sh start full  "$S/src" ~/.cache/pdy-eval/full

# 3. Run the evaluation (about 2 minutes).
uv run --with grpcio --with grpcio-tools --with pypinyin python3 tools/double-pinyin-eval/run_eval.py \
  --double-socket ~/.cache/pdy-eval/flypy/run/wanxiang.sock \
  --full-socket   ~/.cache/pdy-eval/full/run/wanxiang.sock \
  --schema-dir "$S/src" --out "$S/results"

# 4. Stop and remove both containers (removes only these two).
bash tools/double-pinyin-eval/run-backend.sh stop flypy
bash tools/double-pinyin-eval/run-backend.sh stop full
rm -rf ~/.cache/pdy-eval
```

`run_eval.py` prints counts only. `details.jsonl` contains the synthetic sentences and what the
backend returned for them. Keep `--out` outside the repository and do not commit it.

## Scheme table (`crates/pinshuo-scheme`)

The crate's flypy table is generated, not typed. The inputs are the rime-ice files the eval measured (commit
`a324536f15d62f0f46315c4ee93f58d01d294342`, from `https://raw.githubusercontent.com/iDvel/rime-ice/<commit>/`):
`double_pinyin_flypy.schema.yaml` (sha256 `73c4f664…88e32`) and `cn_dicts/{8105,base,ext,others}.dict.yaml`.
They are not in the repository; fetch them into a scratch directory, then run the command in the header of
`gen_scheme_fixture.py`. The script prints counts only. Running it again must not change the two checked-in files
(`crates/pinshuo-scheme/testdata/flypy.tsv` and `src/flypy.rs`); `cargo test -p pinshuo-scheme` checks them.

The Wanxiang copy of the schema on the owner's machine was not read (its data directory is private to the backend).
The upstream file at the same commit is the one the eval measured.

## Unit tests

```bash
# Mini schema only (3 tests skip without the schema directory):
python3 -m unittest tools/double-pinyin-eval/test_rime_schema.py
# Also check the real flypy schema (needs step 1 above):
PINSHUO_RIME_SCHEMA_DIR="$S/src" python3 -m unittest -v tools/double-pinyin-eval/test_rime_schema.py
```

Last run: 9 tests, all OK with `PINSHUO_RIME_SCHEMA_DIR` set; without it, 6 run and 3 skip (OK).

## Limits

- Synthetic text only. Sentences are hand-written, so accuracy here is not accuracy on real typing.
- One scheme (`double_pinyin_flypy`) against one full-pinyin backend (`rime_ice` in the same librime build).
- Data is upstream rime-ice at commit `a324536f`, not the owner's Wanxiang directory. The owner's `default.yaml` lacks the `punctuator` dependency that the flypy schema needs, so it cannot compile the scheme.
- `run-backend.sh` decides "ready" by looking for the log line "engine ready". Before the scheme check was added, that line was printed even when a schema failed to build, so a backend could be reported ready with no usable schema. The current backend checks `double_pinyin_flypy` with a canary (`nihc` must yield 你好) before it logs ready, and it logs "not verified" for schemas without a check. Older images may not have the check, so check the logs if counts look empty.
- `s2t.json` (an OpenCC config) is not in the copy; `prepare_data.py` warns about it. It does not affect the simplified-Chinese results measured here.
- `melt_eng` and `radical_pinyin` use the full-pinyin algebra. English and radical lookup are not adapted to flypy keys.
- Two dictionary syllables have a non-standard spelling (`hng`, `hm`); see the key table in the note.
- Two more dictionary syllables (`ng`, `lo`) are shown as other syllables (`neng`, `luo`) by their own keys, so no keys type them as themselves (`crates/pinshuo-scheme/tests/fixture.rs`).
- Latency numbers are per key on this machine, with one run-to-run spread. They are reported only, not tuned.
- Real typing, the frontend adapters and the Pinshuo Gateway were not exercised.

## Privacy

- The scripts read only the data files named by the schemas, from a copy. They never open `~/.local/share/pinshuo`, `~/.local/state/pinshuo-*`, or any Rime `*.userdb`, `user.yaml`, `installation.yaml`, or sync directory.
- Containers run with `--network=none` and are named `${PINSHUO_EVAL_NAME:-pinshuo-wt-doublepy}-<flypy|full>` (set `PINSHUO_EVAL_NAME` to pick a prefix). They are removed with `run-backend.sh stop`.
