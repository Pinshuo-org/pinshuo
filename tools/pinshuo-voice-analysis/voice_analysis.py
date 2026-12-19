#!/usr/bin/env python3
"""Speech quality and spoken-language analysis over retained audio (decision 0057).

Reads two things the Gateway side already produces, joins them by `utterance_id`, and writes a report:
  * the audio store (decision 0056): `<audio-dir>/<yyyy-mm-dd>/<utterance_id>.opus`
  * the collector's event files (decision 0049): `<events-dir>/events-YYYY-MM-DD.jsonl`

For each utterance it measures how the voice sounds (level, clipping, signal to noise, pauses, speaking rate) and how the engines and the person treated it
(how far the engines agreed, whether the person picked a different text, whether they undid or re-chose it). Across a period it finds the words that are
repeatedly heard as something else. These are signals for the speaker to review, not a score of the speaker: an engine can be wrong on a clear voice.

Local only. Nothing is uploaded. The output holds the recognised text and is written with mode 0600 in a 0700 directory.
Standard library only; decoding Opus needs `ffmpeg` or `opusdec` (without either, run with --no-audio for the text-only analysis).

    python3 voice_analysis.py --since 2026-12-01 --out ./report
"""

import argparse
import array
import collections
import datetime
import difflib
import json
import math
import os
import re
import shutil
import statistics
import subprocess
import sys
from pathlib import Path

RATE = 16000
FRAME_MS = 20
FRAME = RATE * FRAME_MS // 1000

# Thresholds. They are plain numbers on purpose: change them here, the tests pin the behaviour around them.
MIN_VOICED_DB = -60.0  # frames quieter than this are never speech
SPEECH_ABOVE_NOISE_DB = 12.0  # a frame is speech when this far above the noise floor
MIN_DYNAMIC_DB = 10.0  # less spread than this between loud and quiet frames: no silence to measure noise from
BRIDGE_FRAMES = 5  # silence shorter than 100 ms inside speech (a stop consonant) is not a pause
PAUSE_FRAMES = 13  # a pause is 260 ms or more of silence between two stretches of speech
LONG_PAUSE_S = 1.5
CLIP_LEVEL = 32700
LOW_LEVEL_DBFS = -40.0  # mean level of the speech frames
CLIPPING_RATIO = 0.005
LOW_SNR_DB = 15.0
DISAGREE_BELOW = 0.7  # mean pairwise similarity of the engines' texts
ZH_RATE = (2.5, 6.5)  # characters per second, slow and fast
EN_RATE = (100.0, 190.0)  # words per minute
MIN_ACTIVE_S = 2.0  # rate flags only for stretches at least this long and with at least MIN_UNITS
MIN_UNITS = 4
MAX_SPAN = 6  # a confusion is a replaced stretch of at most this many characters

CJK = re.compile(r"[\u3400-\u4dbf\u4e00-\u9fff]")
WORD = re.compile(r"[A-Za-z0-9']+")
PUNCT = re.compile(r"[\s，。！？、；：,.!?;:\"'“”‘’（）()\[\]【】《》…—-]+")


# ---------------------------------------------------------------------------
# Audio
# ---------------------------------------------------------------------------

def decode_opus(path):
    """Decodes a file to raw 16 kHz s16le mono bytes with ffmpeg, or opusdec when there is no ffmpeg."""
    if shutil.which("ffmpeg"):
        cmd = ["ffmpeg", "-loglevel", "error", "-i", str(path), "-f", "s16le", "-ac", "1", "-ar", str(RATE), "-"]
    elif shutil.which("opusdec"):
        cmd = ["opusdec", "--quiet", "--rate", str(RATE), "--force-wav", str(path), "-"]
    else:
        raise RuntimeError("neither ffmpeg nor opusdec is installed (use --no-audio for the text-only analysis)")
    done = subprocess.run(cmd, capture_output=True, check=False)
    if done.returncode != 0 or not done.stdout:
        raise RuntimeError("could not decode %s" % path)
    data = done.stdout
    if cmd[0] == "opusdec":
        data = data[44:]  # the WAV header
    return data


def _db(rms):
    return 20.0 * math.log10(max(rms, 1e-9) / 32768.0)


def _percentile(values, q):
    ordered = sorted(values)
    return ordered[min(len(ordered) - 1, int(q * len(ordered)))]


def acoustics(pcm):
    """Measures one utterance from raw 16 kHz s16le mono audio. Returns a dict of plain numbers (None where it cannot be measured)."""
    samples = array.array("h")
    samples.frombytes(pcm[: len(pcm) // 2 * 2])
    if sys.byteorder == "big":
        samples.byteswap()
    frames_db = []
    for start in range(0, len(samples) - FRAME + 1, FRAME):
        chunk = samples[start : start + FRAME]
        frames_db.append(_db(math.sqrt(sum(s * s for s in chunk) / FRAME)))
    duration = len(samples) / RATE
    out = {"duration_s": round(duration, 3), "voiced_s": 0.0, "active_s": 0.0, "speech_ratio": 0.0, "level_dbfs": None,
           "peak_dbfs": None, "clipping_ratio": 0.0, "snr_db": None, "pauses": 0, "longest_pause_s": 0.0, "pause_s": 0.0}
    if not frames_db:
        return out
    peak = max(abs(s) for s in samples)
    out["peak_dbfs"] = round(_db(peak), 1)
    out["clipping_ratio"] = round(sum(1 for s in samples if abs(s) >= CLIP_LEVEL) / len(samples), 5)

    floor = _percentile(frames_db, 0.10)
    dynamic = _percentile(frames_db, 0.95) - floor
    threshold = max(MIN_VOICED_DB, floor + SPEECH_ABOVE_NOISE_DB) if dynamic >= MIN_DYNAMIC_DB else MIN_VOICED_DB
    voiced = [db > threshold for db in frames_db]
    # Bridge short silences inside speech.
    run_start = None
    for i, v in enumerate(voiced + [True]):
        if not v and run_start is None:
            run_start = i
        elif v and run_start is not None:
            if run_start > 0 and i < len(voiced) and i - run_start < BRIDGE_FRAMES:
                for j in range(run_start, i):
                    voiced[j] = True
            run_start = None
    idx = [i for i, v in enumerate(voiced) if v]
    if not idx:
        return out
    first, last = idx[0], idx[-1]
    out["voiced_s"] = round(len(idx) * FRAME_MS / 1000, 3)
    out["active_s"] = round((last - first + 1) * FRAME_MS / 1000, 3)
    out["speech_ratio"] = round(len(idx) / len(frames_db), 3)
    out["level_dbfs"] = round(statistics.fmean(frames_db[i] for i in idx), 1)
    quiet = [db for db, v in zip(frames_db, voiced) if not v]
    if dynamic >= MIN_DYNAMIC_DB and len(quiet) >= 5:
        out["snr_db"] = round(out["level_dbfs"] - statistics.median(quiet), 1)
    # Pauses: silence between the first and the last speech frame, long enough to count.
    run = 0
    pauses = []
    for v in voiced[first : last + 1]:
        if v:
            if run >= PAUSE_FRAMES:
                pauses.append(run)
            run = 0
        else:
            run += 1
    out["pauses"] = len(pauses)
    out["pause_s"] = round(sum(pauses) * FRAME_MS / 1000, 3)
    out["longest_pause_s"] = round(max(pauses, default=0) * FRAME_MS / 1000, 3)
    return out


# ---------------------------------------------------------------------------
# Text
# ---------------------------------------------------------------------------

def text_units(text):
    """(Chinese characters, Latin words) in a text."""
    return len(CJK.findall(text)), len(WORD.findall(CJK.sub(" ", text)))


def speaking_rate(text, active_s):
    """Characters per second for Chinese-heavy text, words per minute for English-heavy text; (value, unit) or None when it is too short to mean anything."""
    zh, en = text_units(text)
    if active_s < MIN_ACTIVE_S or zh + en < MIN_UNITS:
        return None
    if zh >= en:
        return round(zh / active_s, 2), "zh_chars_per_s"
    return round(en / active_s * 60, 1), "en_words_per_min"


def _plain(text):
    return PUNCT.sub("", text).lower()


def agreement(texts):
    """Mean pairwise similarity (0 to 1) of the engines' texts; None with fewer than two."""
    plain = [_plain(t) for t in texts if _plain(t)]
    if len(plain) < 2:
        return None
    pairs = [difflib.SequenceMatcher(None, a, b).ratio() for i, a in enumerate(plain) for b in plain[i + 1 :]]
    return round(statistics.fmean(pairs), 3)


def confusions(final, heard):
    """The stretches where `heard` differs from `final`, as (chosen, heard) pairs, only short replacements (not whole rewrites)."""
    a, b = _plain(final), _plain(heard)
    found = []
    for op, i1, i2, j1, j2 in difflib.SequenceMatcher(None, a, b).get_opcodes():
        if op == "replace" and 0 < i2 - i1 <= MAX_SPAN and 0 < j2 - j1 <= MAX_SPAN:
            found.append((a[i1:i2], b[j1:j2]))
    return found


# ---------------------------------------------------------------------------
# Events
# ---------------------------------------------------------------------------

def load_events(events_dir, since=None):
    """Reads `events-*.jsonl` and returns the speech and speech_miss events that name retained audio, each with its corrections attached.
    Duplicates (at-least-once delivery) are dropped by (boot_id, seq); marker lines and other event types are skipped."""
    seen, speech, corrections = set(), [], collections.defaultdict(list)
    for path in sorted(Path(events_dir).glob("events-*.jsonl")):
        with open(path, encoding="utf-8") as lines:
            for line in lines:
                try:
                    event = json.loads(line)
                except ValueError:
                    continue
                key = (event.get("boot_id"), event.get("seq"))
                if event.get("type") not in ("speech", "speech_miss", "correction") or key in seen:
                    continue
                seen.add(key)
                if event["type"] == "correction":
                    corrections[(event.get("boot_id"), event.get("target_seq"))].append(event)
                elif event.get("utterance_id"):
                    speech.append(event)
    for event in speech:
        event["corrections"] = corrections.get((event.get("boot_id"), event.get("seq")), [])
    speech = [e for e in speech if since is None or e["utterance_id"][:4] + "-" + e["utterance_id"][4:6] + "-" + e["utterance_id"][6:8] >= since]
    return sorted(speech, key=lambda e: e["utterance_id"])


def audio_path(audio_dir, utterance_id):
    day = "%s-%s-%s" % (utterance_id[:4], utterance_id[4:6], utterance_id[6:8])
    return Path(audio_dir) / day / (utterance_id + ".opus")


# ---------------------------------------------------------------------------
# One utterance
# ---------------------------------------------------------------------------

def analyse(event, audio_dir=None, decode=decode_opus):
    """One row for an event: what was said, how it sounded, and the flags worth a second look. `audio_dir` None means text only."""
    uid = event["utterance_id"]
    row = {"utterance_id": uid, "day": "%s-%s-%s" % (uid[:4], uid[4:6], uid[6:8]), "type": event["type"], "audio": None, "flags": []}
    flags = row["flags"]
    if event["type"] == "speech_miss":
        row["kind"] = event.get("kind")
        flags.append("miss_" + str(event.get("kind")))
    else:
        row["selection"] = event.get("selection")
        final = event.get("text", "")
        for c in event["corrections"]:
            if c.get("kind") == "rechosen" and c.get("text"):
                final = c["text"]
        row["text"] = final
        row["lanes"] = [{"engine_id": l.get("engine_id"), "text": l.get("text", "")} for l in event.get("lanes", [])]
        row["corrections"] = [c.get("kind") for c in event["corrections"]]
        row["agreement"] = agreement([l["text"] for l in row["lanes"]])
        if row["agreement"] is not None and row["agreement"] < DISAGREE_BELOW:
            flags.append("engines_disagree")
        if row["corrections"]:
            flags.append("corrected")
        if event.get("selection") == "human_confirm" and len({_plain(l["text"]) for l in row["lanes"] if l["text"]}) > 1:
            flags.append("person_chose_between_engines")
    row["hold_ms"] = event.get("hold_ms")
    if audio_dir is not None:
        path = audio_path(audio_dir, uid)
        if path.is_file():
            row["audio"] = str(path)
            try:
                row["acoustics"] = acoustics(decode(path))
            except RuntimeError as problem:
                row["audio_error"] = str(problem)
            else:
                a = row["acoustics"]
                if a["level_dbfs"] is not None and a["level_dbfs"] < LOW_LEVEL_DBFS:
                    flags.append("low_level")
                if a["clipping_ratio"] > CLIPPING_RATIO:
                    flags.append("clipping")
                if a["snr_db"] is not None and a["snr_db"] < LOW_SNR_DB:
                    flags.append("noisy")
                if a["longest_pause_s"] > LONG_PAUSE_S:
                    flags.append("long_pause")
                if event["type"] == "speech":
                    rate = speaking_rate(row["text"], a["active_s"])
                    if rate:
                        row["rate"] = {"value": rate[0], "unit": rate[1]}
                        low, high = ZH_RATE if rate[1] == "zh_chars_per_s" else EN_RATE
                        if rate[0] < low:
                            flags.append("slow")
                        elif rate[0] > high:
                            flags.append("fast")
        else:
            row["audio_missing"] = True
    return row


# ---------------------------------------------------------------------------
# A period
# ---------------------------------------------------------------------------

def summarise(rows):
    """Per-day figures, the overall figures, flag counts and the words that were repeatedly heard as something else."""
    speech = [r for r in rows if r["type"] == "speech"]
    pairs = collections.Counter()
    for r in speech:
        seen = set()
        for lane in r["lanes"]:
            for chosen, heard in confusions(r["text"], lane["text"]):
                if (chosen, heard) not in seen:
                    seen.add((chosen, heard))
                    pairs[(chosen, heard)] += 1

    def figures(group):
        ac = [r["acoustics"] for r in group if "acoustics" in r]
        rates = collections.defaultdict(list)
        for r in group:
            if "rate" in r:
                rates[r["rate"]["unit"]].append(r["rate"]["value"])
        agree = [r["agreement"] for r in group if r.get("agreement") is not None]
        speech_group = [r for r in group if r["type"] == "speech"]
        mean = lambda values: round(statistics.fmean(values), 2) if values else None
        return {
            "utterances": len(group),
            "speech_s": round(sum(a["voiced_s"] for a in ac), 1),
            "mean_level_dbfs": mean([a["level_dbfs"] for a in ac if a["level_dbfs"] is not None]),
            "mean_snr_db": mean([a["snr_db"] for a in ac if a["snr_db"] is not None]),
            "mean_speech_ratio": mean([a["speech_ratio"] for a in ac]),
            "mean_rate": {unit: mean(values) for unit, values in rates.items()},
            "mean_engine_agreement": mean(agree),
            "corrected_rate": round(sum(1 for r in speech_group if r["corrections"]) / len(speech_group), 3) if speech_group else None,
        }

    days = collections.defaultdict(list)
    for r in rows:
        days[r["day"]].append(r)
    flag_counts = collections.Counter(f for r in rows for f in r["flags"])
    return {
        "overall": figures(rows),
        "by_day": {day: figures(group) for day, group in sorted(days.items())},
        "flags": dict(flag_counts.most_common()),
        "recurring_confusions": [
            {"chosen": c, "heard": h, "times": n} for (c, h), n in pairs.most_common(30) if n >= 2
        ],
    }


def report_markdown(rows, summary):
    o = summary["overall"]
    lines = ["# Spoken-language review", "",
             "%d utterances, %.0f s of speech. These are signals to review, not a score: an engine can be wrong on a clear voice." % (o["utterances"], o["speech_s"]), ""]
    lines += ["| day | utterances | speech s | level dBFS | SNR dB | engine agreement | corrected |", "|---|---|---|---|---|---|---|"]
    for day, f in summary["by_day"].items():
        lines.append("| %s | %d | %.0f | %s | %s | %s | %s |" % (
            day, f["utterances"], f["speech_s"], f["mean_level_dbfs"], f["mean_snr_db"], f["mean_engine_agreement"],
            "%.0f%%" % (f["corrected_rate"] * 100) if f["corrected_rate"] is not None else "-"))
    if o["mean_rate"]:
        lines += ["", "Speaking rate: " + ", ".join("%s %s" % (v, u) for u, v in o["mean_rate"].items())]
    if summary["flags"]:
        lines += ["", "## Flags", ""] + ["- %s: %d" % (flag, n) for flag, n in summary["flags"].items()]
    if summary["recurring_confusions"]:
        lines += ["", "## Words heard as something else, again and again", "",
                  "Same stretch, same wrong hearing, at least twice. It may be your pronunciation or the engine's habit; listen to the ones below to tell. "
                  "If the engine is at fault, a voice term fixes it for good.", ""]
        for c in summary["recurring_confusions"]:
            lines.append("- 「%s」 heard as 「%s」 x%d &nbsp; `pinshuo voice-term add %s %s`" % (c["chosen"], c["heard"], c["times"], c["chosen"], c["heard"]))
    worth = [r for r in rows if r["flags"] and r.get("audio")]
    if worth:
        lines += ["", "## Worth listening to again", ""]
        for r in worth[-30:]:
            lines.append("- `%s` %s — %s" % (r["utterance_id"], ", ".join(r["flags"]), r["audio"]))
    return "\n".join(lines) + "\n"


# ---------------------------------------------------------------------------
# Command line
# ---------------------------------------------------------------------------

def _data_home():
    return Path(os.environ.get("XDG_DATA_HOME") or Path.home() / ".local/share")


def _write_private(path, text):
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w", encoding="utf-8") as f:
        f.write(text)


def main(argv=None):
    p = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    p.add_argument("--audio-dir", default=os.environ.get("PINSHUO_AUDIO_DIR") or str(_data_home() / "pinshuo/history/audio"),
                   help="the retained audio store (default: PINSHUO_AUDIO_DIR, or the history directory's audio)")
    p.add_argument("--events-dir", default=str(_data_home() / "pinshuo/collector"), help="the collector's event files (default: the collector's data directory)")
    p.add_argument("--since", help="only utterances from this day (yyyy-mm-dd) on")
    p.add_argument("--no-audio", action="store_true", help="text-only analysis: do not decode audio (works without ffmpeg)")
    p.add_argument("--out", default=str(Path(os.environ.get("XDG_STATE_HOME") or Path.home() / ".local/state") / "pinshuo/voice-analysis"),
                   help="where to write utterances.jsonl, summary.json and report.md")
    args = p.parse_args(argv)
    if args.since and not re.fullmatch(r"\d{4}-\d{2}-\d{2}", args.since):
        p.error("--since must be a day like 2026-12-19")
    events = load_events(args.events_dir, args.since)
    if not events:
        print("no utterances with retained audio found in %s (is speech_audio_retain_dir on, and the collector running?)" % args.events_dir, file=sys.stderr)
        return 1
    rows = [analyse(e, None if args.no_audio else args.audio_dir) for e in events]
    summary = summarise(rows)
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True, mode=0o700)
    os.chmod(out, 0o700)
    _write_private(out / "utterances.jsonl", "".join(json.dumps(r, ensure_ascii=False) + "\n" for r in rows))
    _write_private(out / "summary.json", json.dumps(summary, ensure_ascii=False, indent=2) + "\n")
    _write_private(out / "report.md", report_markdown(rows, summary))
    print("%d utterances -> %s" % (len(rows), out))
    return 0


if __name__ == "__main__":
    sys.exit(main())
