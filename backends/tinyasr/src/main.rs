// SPDX-License-Identifier: GPL-3.0-or-later
//! Speech decoder process: tinyasr behind a pipe, so that the GPL library stays in its own program.
//!
//! - stdin: `words <n>` and then n lines, one hotword each; or `pcm <bytes>` and then that much 16 kHz mono s16le.
//! - stdout: `ready` once the model is loaded, then `ok <text>` for each `pcm` and `ok` for each `words`.
//!
//! A request it cannot read ends the process. Nothing of the audio, the words or the text is logged.

use std::io::{self, BufRead, Read, Write};

use tinyasr::{DEFAULT_BEAM, DEFAULT_CONTEXT_SCORE, Models, Transcription, Word};

const LANG: &str = "zh-Hans";
/// The recognition service keeps at most 120 s of one recording.
const MAX_PCM_BYTES: usize = 16_000 * 2 * 120;
const MAX_WORDS: usize = 1000;

fn main() {
    if let Err(error) = run() {
        eprintln!("pinshuo-tinyasr-decode: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().collect();
    let [_, model, vad, threads] = &args[..] else {
        return Err("usage: pinshuo-tinyasr-decode <model.tzf> <silero_vad.onnx> <threads>".into());
    };
    let mut models = Models::load_file(model, vad)?;
    models.set_threads(threads.parse().map_err(|_| "threads: not a number")?);

    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut hotwords = None;
    reply(&mut output, "ready")?;
    while let Some(line) = read_line(&mut input)? {
        match line.split_once(' ') {
            Some(("words", count)) => {
                let count = length(count, MAX_WORDS)?;
                let mut words = Vec::with_capacity(count);
                for _ in 0..count {
                    words.push(read_line(&mut input)?.ok_or("input ended inside the words")?);
                }
                let words: Vec<&str> = words.iter().map(String::as_str).collect();
                // Above the library's default score, words appear that nobody said (decision 0084).
                hotwords = models.build_hotwords(LANG, &words, DEFAULT_CONTEXT_SCORE);
                reply(&mut output, "ok")?;
            }
            Some(("pcm", bytes)) => {
                let mut pcm = vec![0; length(bytes, MAX_PCM_BYTES)?];
                input.read_exact(&mut pcm).map_err(|e| e.to_string())?;
                let samples: Vec<f32> = pcm.chunks_exact(2).map(|s| f32::from(i16::from_le_bytes([s[0], s[1]])) / 32768.0).collect();
                let mut transcription = Transcription::new(&models, LANG, DEFAULT_BEAM)?;
                transcription.set_context_graph(hotwords.clone());
                transcription.push(&samples);
                transcription.finish();
                let words: Vec<Word> = transcription.flatten().collect();
                reply(&mut output, &format!("ok {}", join(&words)))?;
            }
            _ => return Err("unknown request".into()),
        }
    }
    Ok(())
}

fn read_line(input: &mut impl BufRead) -> Result<Option<String>, String> {
    let mut line = String::new();
    let read = input.read_line(&mut line).map_err(|e| e.to_string())?;
    Ok((read > 0).then(|| line.trim_end_matches('\n').to_owned()))
}

fn length(text: &str, max: usize) -> Result<usize, String> {
    text.parse().ok().filter(|&n| n <= max).ok_or_else(|| "bad length".into())
}

fn join(words: &[Word]) -> String {
    let mut text = String::new();
    for word in words {
        if !text.is_empty() && !word.join {
            text.push(' ');
        }
        text.push_str(&word.text);
    }
    text.replace(['\r', '\n'], " ")
}

fn reply(output: &mut impl Write, line: &str) -> Result<(), String> {
    writeln!(output, "{line}").and_then(|()| output.flush()).map_err(|e| e.to_string())
}
