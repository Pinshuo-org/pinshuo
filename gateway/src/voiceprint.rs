//! Client of the voiceprint service (decision 0092, `backends/voiceprint`): one request per connection on a Unix socket, a JSON line (for `encode`
//! followed by the audio) and a JSON line back. It only ever adds an opinion to the choice card, so every failure just means no opinion.
//!
//! Nothing here logs text or audio.

use std::path::Path;

use pinshuo_proto::ingest::{VoiceFork, VoiceReading};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

/// A reply is a handful of small objects.
const MAX_REPLY: u64 = 64 * 1024;

/// One stretch the sound votes for: the engine whose text it is in, and where, counted in letters and digits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Vote {
    pub engine: String,
    pub start: u32,
    pub len: u32,
}

async fn call(socket: &Path, request: Value, audio: &[u8]) -> Option<Value> {
    let mut stream = UnixStream::connect(socket).await.ok()?;
    let mut line = request.to_string().into_bytes();
    line.push(b'\n');
    stream.write_all(&line).await.ok()?;
    stream.write_all(audio).await.ok()?;
    let mut reply = String::new();
    let mut reader = BufReader::new(tokio::io::AsyncReadExt::take(stream, MAX_REPLY));
    reader.read_line(&mut reply).await.ok()?;
    let reply: Value = serde_json::from_str(&reply).ok()?;
    reply["ok"].as_bool().filter(|ok| *ok)?;
    Some(reply)
}

/// Hands over the audio of an utterance; `vote` and `learn` name it by `key`. `pcm` is 16 kHz s16le mono.
pub(crate) async fn encode(socket: &Path, key: &str, pcm: &[u8]) -> bool {
    !pcm.is_empty() && call(socket, json!({"op": "encode", "key": key, "bytes": pcm.len()}), pcm).await.is_some()
}

/// What the service answers to `vote`.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Answer {
    pub votes: Vec<Vote>,
    /// What was measured at each fork, for the decision record.
    pub forks: Vec<VoiceFork>,
}

fn reading(value: &Value) -> Option<VoiceReading> {
    Some(VoiceReading {
        engine_id: value["engine"].as_str()?.to_string(),
        start: value["start"].as_u64()?.try_into().ok()?,
        len: value["len"].as_u64()?.try_into().ok()?,
        remembered: value["remembered"].as_u64()?.try_into().ok()?,
        similarity_e6: (value["similarity"].as_f64().unwrap_or(0.0) * 1e6).round() as i32,
    })
}

/// What the sound says about the forks of `lanes` (engine id, text). None when the service could not answer.
pub(crate) async fn vote(socket: &Path, key: &str, lanes: &[(String, String)]) -> Option<Answer> {
    let reply = call(socket, json!({"op": "vote", "key": key, "lanes": lanes}), &[]).await?;
    let votes = reply["votes"].as_array()?;
    let forks = reply["detail"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|fork| VoiceFork { readings: fork.as_array().into_iter().flatten().filter_map(reading).collect() })
        .collect();
    Some(Answer {
        forks,
        votes: votes
            .iter()
            .filter_map(|v| {
                Some(Vote {
                    engine: v["engine"].as_str()?.to_string(),
                    start: v["start"].as_u64()?.try_into().ok()?,
                    len: v["len"].as_u64()?.try_into().ok()?,
                })
            })
            .collect(),
    })
}

/// The person confirmed `text`: the service remembers how each chosen reading sounded.
pub(crate) async fn learn(socket: &Path, key: &str, lanes: &[(String, String)], text: &str) {
    call(socket, json!({"op": "learn", "key": key, "lanes": lanes, "text": text}), &[]).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;
    use tokio::net::UnixListener;

    #[tokio::test]
    async fn sends_one_line_and_the_audio_and_reads_the_votes() {
        let dir = std::env::temp_dir().join(format!("pvp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("v.sock");
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        let server = tokio::spawn(async move {
            let mut seen = Vec::new();
            for reply in [r#"{"ok":true}"#, r#"{"ok":true,"votes":[{"engine":"a","start":3,"len":1}],"detail":[[{"engine":"a","start":3,"len":1,"remembered":2,"similarity":0.25}]]}"#, r#"{"ok":false}"#] {
                let (stream, _) = listener.accept().await.unwrap();
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                reader.read_line(&mut line).await.unwrap();
                let request: Value = serde_json::from_str(&line).unwrap();
                let mut audio = vec![0; request["bytes"].as_u64().unwrap_or(0) as usize];
                reader.read_exact(&mut audio).await.unwrap();
                reader.get_mut().write_all(format!("{reply}\n").as_bytes()).await.unwrap();
                seen.push((request["op"].as_str().unwrap().to_string(), audio));
            }
            seen
        });
        let lanes = [("a".to_string(), "他".to_string())];
        assert!(encode(&path, "1", b"abcd").await);
        let answer = vote(&path, "1", &lanes).await.expect("an answer");
        assert_eq!(answer.votes, vec![Vote { engine: "a".into(), start: 3, len: 1 }]);
        assert_eq!(answer.forks[0].readings[0].similarity_e6, 250_000);
        assert_eq!(answer.forks[0].readings[0].remembered, 2);
        assert_eq!(vote(&path, "1", &lanes).await, None);
        let seen = server.await.unwrap();
        assert_eq!(seen[0], ("encode".to_string(), b"abcd".to_vec()));
        assert_eq!(seen[1].0, "vote");
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(!encode(&path, "1", b"abcd").await, "no service, no vote");
    }
}
