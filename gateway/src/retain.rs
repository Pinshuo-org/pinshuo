//! Audio retention (decision 0056): keeps the audio of each released speech utterance on this machine, in a small encoded file, so later features
//! (speech quality evaluation, spoken-language coaching) have something to work from.
//!
//! - Off by default. It runs only when `[gateway] speech_audio_retain_dir` is written, and only for audio the Gateway captured itself (engines that declare `audio-input`, decision 0045).
//! - The utterance gets an id when capture starts (`<yyyymmdd>T<hhmmss>Z-<8 hex>`). When the key is released the finished buffer is handed to [`submit`], which encodes it in the background
//!   with an external encoder (default `opusenc`, 8 kbit/s) and stores `<dir>/<yyyy-mm-dd>/<id>.opus`. The decision events of that utterance carry the same id.
//! - Like the export buffer, it never slows input down: [`submit`] only spawns a task, at most [`MAX_ENCODERS`] encoders run at once, and when they are all busy or anything fails the audio is
//!   dropped with a log line that has no audio and no text in it.
//! - Directories are 0700, files 0600. A file appears only complete (written as `.part`, then renamed). The store is pruned by age and by total size after each write.
//! - While an utterance is being recorded, an empty `<yyyy-mm-dd>/<id>.recording` stands in the store ([`Marker`], decision 0082), so a tool reading the store can react before the audio is written.

use std::collections::hash_map::RandomState;
use std::fs;
use std::hash::{BuildHasher, Hasher};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;

use crate::audio::BYTES_PER_SECOND;

/// Utterances shorter than this are not kept (a key tap by accident): 0.3 seconds.
const MIN_BYTES: usize = BYTES_PER_SECOND * 3 / 10;

/// How many encoders may run at the same time. One utterance is a few seconds of audio, so encoding is quick; this only bounds the worst case.
const MAX_ENCODERS: usize = 2;
static ENCODERS: Semaphore = Semaphore::const_new(MAX_ENCODERS);

/// Upper limit for one encoding. The encoder is killed after it.
const ENCODE_LIMIT: Duration = Duration::from_secs(30);

/// A `.part` or `.recording` file older than this was left by a crash and is deleted when pruning.
const STALE_PART: Duration = Duration::from_secs(3600);

/// Retention settings, from `[gateway] speech_audio_retain_*`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RetainConfig {
    pub dir: PathBuf,
    pub command: Vec<String>,
    pub max_age: Duration,
    pub max_bytes: u64,
    /// Age limit for the audio of utterances a person confirmed (decision 0091); `None` treats them like the rest.
    pub confirmed_max_age: Option<Duration>,
}

impl RetainConfig {
    /// `None` when retention is off: the directory is not written, empty, or `"off"`.
    pub(crate) fn from_gateway(section: &crate::config::GatewaySection) -> Option<Self> {
        let dir = section.speech_audio_retain_dir.as_deref()?.trim();
        if dir.is_empty() || dir.eq_ignore_ascii_case("off") {
            return None;
        }
        Some(Self {
            dir: PathBuf::from(dir),
            command: section.speech_audio_retain_command.clone(),
            max_age: Duration::from_secs(u64::from(section.speech_audio_retain_days) * 86_400),
            max_bytes: u64::from(section.speech_audio_retain_max_mb) * 1024 * 1024,
            confirmed_max_age: section.speech_audio_retain_confirmed_days.map(|days| Duration::from_secs(u64::from(days) * 86_400)),
        })
    }
}

/// The identity of one utterance's retained audio: made when capture starts, used for the file name and carried by the decision events.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Utterance {
    pub id: String,
    /// `yyyy-mm-dd` (UTC): the sub-directory.
    pub day: String,
}

impl Utterance {
    pub(crate) fn new(now: SystemTime) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let secs = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let (year, month, day) = civil_from_days((secs / 86_400) as i64);
        let rem = secs % 86_400;
        // Random per process (the hasher is seeded by the OS), mixed with a counter so two ids in one second still differ.
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
        hasher.write_u64(secs);
        let salt = hasher.finish() as u32;
        Self {
            id: format!(
                "{year:04}{month:02}{day:02}T{:02}{:02}{:02}Z-{salt:08x}",
                rem / 3600,
                rem % 3600 / 60,
                rem % 60
            ),
            day: format!("{year:04}-{month:02}-{day:02}"),
        }
    }
}

/// An empty `<dir>/<yyyy-mm-dd>/<id>.recording`, 0600: "something is being recorded now" (decision 0082). It holds nothing, and is removed when this is dropped.
#[derive(Debug)]
pub(crate) struct Marker(PathBuf);

impl Marker {
    /// `None` when it cannot be written: the recording goes on unmarked. It runs on the press path, so it only creates two directories and one empty file.
    pub(crate) fn create(config: &RetainConfig, utterance: &Utterance) -> Option<Self> {
        use std::os::unix::fs::OpenOptionsExt;
        let day_dir = config.dir.join(&utterance.day);
        let path = day_dir.join(format!("{}.recording", utterance.id));
        let made = private_dir(&config.dir)
            .and_then(|()| private_dir(&day_dir))
            .and_then(|()| fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path));
        match made {
            Ok(_) => Some(Self(path)),
            Err(e) => {
                eprintln!("pinshuo-gateway: a recording could not be marked: {}", e.kind());
                None
            }
        }
    }
}

impl Drop for Marker {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Marks a confirmed utterance with an empty `<dir>/<yyyy-mm-dd>/<id>.confirmed`, 0600 (decision 0091), so pruning keeps its audio for `confirmed_max_age`.
/// The audio may still be in the encoder; the marker does not wait for it. Does nothing without that setting, or for an id this Gateway did not make.
pub(crate) fn pin(config: &RetainConfig, id: &str) {
    use std::os::unix::fs::OpenOptionsExt;
    if config.confirmed_max_age.is_none() || !id.is_ascii() || id.len() < 8 || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return;
    }
    let day_dir = config.dir.join(format!("{}-{}-{}", &id[..4], &id[4..6], &id[6..8]));
    let made = private_dir(&config.dir)
        .and_then(|()| private_dir(&day_dir))
        .and_then(|()| fs::OpenOptions::new().write(true).create(true).mode(0o600).open(day_dir.join(format!("{id}.confirmed"))));
    if let Err(e) = made {
        eprintln!("pinshuo-gateway: a confirmed recording could not be marked: {}", e.kind());
    }
}

/// Days since 1970-01-01 to (year, month, day) in the proleptic Gregorian calendar (Howard Hinnant's algorithm).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// Hands one finished utterance to the background encoder. Returns at once; the handle is for tests only.
/// `pcm` is raw 16 kHz s16le mono. Too short, or all encoders busy: the audio is dropped.
pub(crate) fn submit(config: RetainConfig, utterance: Utterance, pcm: Vec<u8>) -> Option<JoinHandle<()>> {
    submit_limited(&ENCODERS, config, utterance, pcm)
}

fn submit_limited(
    encoders: &'static Semaphore,
    config: RetainConfig,
    utterance: Utterance,
    pcm: Vec<u8>,
) -> Option<JoinHandle<()>> {
    if pcm.len() < MIN_BYTES {
        return None;
    }
    let Ok(permit) = encoders.try_acquire() else {
        eprintln!("pinshuo-gateway: audio retention busy, one utterance's audio was not kept");
        return None;
    };
    permit.forget();
    Some(tokio::spawn(async move {
        let result = store(&config, &utterance, pcm).await;
        encoders.add_permits(1);
        match result {
            Ok(()) => {
                let dir = config.dir.clone();
                let (max_age, max_bytes, confirmed) = (config.max_age, config.max_bytes, config.confirmed_max_age);
                let _ = tokio::task::spawn_blocking(move || prune(&dir, max_age, confirmed, max_bytes, SystemTime::now())).await;
            }
            // Only the category: never the audio, never what was said.
            Err(reason) => eprintln!("pinshuo-gateway: audio retention failed: {reason}"),
        }
    }))
}

async fn store(config: &RetainConfig, utterance: &Utterance, pcm: Vec<u8>) -> Result<(), String> {
    let day_dir = config.dir.join(&utterance.day);
    let target = day_dir.join(format!("{}.opus", utterance.id));
    let part = day_dir.join(format!("{}.opus.part", utterance.id));
    {
        let day_dir = day_dir.clone();
        let dir = config.dir.clone();
        tokio::task::spawn_blocking(move || {
            private_dir(&dir)?;
            private_dir(&day_dir)
        })
        .await
        .map_err(|_| "directory task failed".to_string())?
        .map_err(|e| format!("cannot create the store directory: {}", e.kind()))?;
    }
    let (program, args) = config.command.split_first().ok_or_else(|| "no encoder command".to_string())?;
    let part_text = part.to_string_lossy().into_owned();
    let mut child = Command::new(program)
        .args(args.iter().map(|arg| arg.replace("{output}", &part_text)))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("encoder failed to start: {}", e.kind()))?;
    let mut stdin = child.stdin.take().ok_or_else(|| "encoder has no standard input".to_string())?;
    let outcome = tokio::time::timeout(ENCODE_LIMIT, async {
        // An encoder that exits early closes the pipe: that shows as a write error and is judged by its exit status below.
        let _ = stdin.write_all(&pcm).await;
        drop(stdin);
        child.wait().await
    })
    .await;
    let status = match outcome {
        Ok(Ok(status)) => status,
        Ok(Err(e)) => return discard(&part, format!("encoder wait failed: {}", e.kind())),
        Err(_) => return discard(&part, "encoder timed out".to_string()),
    };
    if !status.success() {
        return discard(&part, format!("encoder exited with {status}"));
    }
    match fs::metadata(&part) {
        Ok(meta) if meta.len() > 0 => {}
        _ => return discard(&part, "encoder wrote no file".to_string()),
    }
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&part, fs::Permissions::from_mode(0o600)).map_err(|e| format!("chmod failed: {}", e.kind()))?;
    fs::rename(&part, &target).map_err(|e| format!("rename failed: {}", e.kind()))
}

fn discard(part: &Path, reason: String) -> Result<(), String> {
    let _ = fs::remove_file(part);
    Err(reason)
}

/// Creates a directory (and a missing parent) with mode 0700.
fn private_dir(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().recursive(true).mode(0o700).create(path)
}

/// Whether a directory name is a store day (`yyyy-mm-dd`). Pruning touches nothing else.
fn is_day_dir(name: &str) -> bool {
    let b = name.as_bytes();
    b.len() == 10 && b.iter().enumerate().all(|(i, c)| if i == 4 || i == 7 { *c == b'-' } else { c.is_ascii_digit() })
}

/// Deletes retained audio older than `max_age`, then the oldest files until the total is at most `max_bytes`. Leftover `.part` and `.recording` files and empty day directories go too.
/// It only looks at `<dir>/<yyyy-mm-dd>/*.opus[.part]` and `*.recording`, so a mistaken directory setting cannot make it delete other files.
pub(crate) fn prune(dir: &Path, max_age: Duration, confirmed_max_age: Option<Duration>, max_bytes: u64, now: SystemTime) {
    let Ok(days) = fs::read_dir(dir) else { return };
    // Confirmed last, so the size limit takes the others first.
    let mut files: Vec<(bool, SystemTime, u64, PathBuf)> = Vec::new();
    let mut day_dirs = Vec::new();
    let mut markers = Vec::new();
    for day in days.flatten() {
        let path = day.path();
        if !is_day_dir(&day.file_name().to_string_lossy()) || !path.is_dir() {
            continue;
        }
        day_dirs.push(path.clone());
        let Ok(entries) = fs::read_dir(&path) else { continue };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            // Unfinished: an encoder's output, or a recording marker. Never counted, removed only when a crash left it behind.
            let unfinished = name.ends_with(".opus.part") || name.ends_with(".recording");
            if name.ends_with(".confirmed") {
                markers.push(entry.path());
                continue;
            }
            if !unfinished && !name.ends_with(".opus") {
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            if !meta.is_file() {
                continue;
            }
            let modified = meta.modified().unwrap_or(UNIX_EPOCH);
            let age = now.duration_since(modified).unwrap_or_default();
            let confirmed = confirmed_max_age.filter(|_| name.strip_suffix(".opus").is_some_and(|id| path.join(format!("{id}.confirmed")).exists()));
            if (unfinished && age > STALE_PART) || (!unfinished && age > confirmed.unwrap_or(max_age)) {
                let _ = fs::remove_file(entry.path());
            } else if !unfinished {
                files.push((confirmed.is_some(), modified, meta.len(), entry.path()));
            }
        }
    }
    let mut total: u64 = files.iter().map(|(_, _, len, _)| len).sum();
    files.sort();
    for (_, _, len, path) in files {
        if total <= max_bytes {
            break;
        }
        if fs::remove_file(&path).is_ok() {
            total -= len;
        }
    }
    // A marker goes once its audio is gone (after a grace time: the audio may still be in the encoder).
    for marker in markers {
        let age = fs::metadata(&marker).ok().and_then(|m| m.modified().ok()).and_then(|t| now.duration_since(t).ok()).unwrap_or_default();
        if age > STALE_PART && !marker.with_extension("opus").exists() {
            let _ = fs::remove_file(marker);
        }
    }
    for day in day_dirs {
        // Fails (and does nothing) when the directory still has files.
        let _ = fs::remove_dir(day);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn config(dir: &Path, command: &[&str]) -> RetainConfig {
        RetainConfig {
            dir: dir.to_path_buf(),
            command: command.iter().map(|s| s.to_string()).collect(),
            max_age: Duration::from_secs(30 * 86_400),
            max_bytes: 1 << 20,
            confirmed_max_age: None,
        }
    }

    /// Every test gets its own encoder limit, so tests running in parallel cannot make each other's utterances drop as "busy".
    fn submit(config: RetainConfig, utterance: Utterance, pcm: Vec<u8>) -> Option<JoinHandle<()>> {
        submit_limited(Box::leak(Box::new(Semaphore::new(MAX_ENCODERS))), config, utterance, pcm)
    }

    /// A stand-in encoder: copies standard input to the output file.
    const CAT: &[&str] = &["sh", "-c", "cat > \"$0\"", "{output}"];

    fn utterance() -> Utterance {
        Utterance { id: "20261219T114900Z-0a1b2c3d".into(), day: "2026-12-19".into() }
    }

    #[test]
    fn dates_come_out_right() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(11_016), (2000, 2, 29));
        // 2026-12-19 00:00:00 UTC
        assert_eq!(civil_from_days(1_797_638_400 / 86_400), (2026, 12, 19));
    }

    #[test]
    fn utterance_ids_are_well_formed_and_distinct() {
        let now = UNIX_EPOCH + Duration::from_secs(1_797_638_400 + 3 * 3600 + 4 * 60 + 5);
        let a = Utterance::new(now);
        let b = Utterance::new(now);
        assert!(a.id.starts_with("20261219T030405Z-"), "{}", a.id);
        assert_eq!(a.id.len(), "20261219T030405Z-".len() + 8);
        assert_eq!(a.day, "2026-12-19");
        assert_ne!(a.id, b.id);
    }

    #[test]
    fn retention_is_off_unless_a_directory_is_written() {
        let section = |dir: Option<&str>| {
            let mut gateway: crate::config::GatewaySection = toml::from_str("listen = \"unix:/tmp/x.sock\"").unwrap();
            gateway.speech_audio_retain_dir = dir.map(str::to_string);
            gateway
        };
        assert_eq!(RetainConfig::from_gateway(&section(None)), None);
        assert_eq!(RetainConfig::from_gateway(&section(Some(""))), None);
        assert_eq!(RetainConfig::from_gateway(&section(Some("off"))), None);
        let on = RetainConfig::from_gateway(&section(Some("/var/lib/pinshuo/audio"))).unwrap();
        assert_eq!(on.dir, PathBuf::from("/var/lib/pinshuo/audio"));
        assert_eq!(on.max_age, Duration::from_secs(30 * 86_400));
        assert_eq!(on.max_bytes, 256 * 1024 * 1024);
        assert_eq!(on.command[0], "opusenc");
        assert!(on.command.iter().any(|arg| arg == "{output}"));
    }

    #[tokio::test]
    async fn an_utterance_is_stored_complete_and_private() {
        let dir = tempfile::tempdir().unwrap();
        let pcm: Vec<u8> = (0..MIN_BYTES * 2).map(|i| (i % 251) as u8).collect();
        submit(config(dir.path(), CAT), utterance(), pcm.clone()).unwrap().await.unwrap();
        let file = dir.path().join("2026-12-19/20261219T114900Z-0a1b2c3d.opus");
        assert_eq!(fs::read(&file).unwrap(), pcm);
        assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::metadata(dir.path().join("2026-12-19")).unwrap().permissions().mode() & 0o777, 0o700);
        assert!(!dir.path().join("2026-12-19/20261219T114900Z-0a1b2c3d.opus.part").exists());
    }

    /// The default encoder really is small: Opus at 8 kbit/s is about 1 KB per second of speech-like sound, against 32 KB for the raw audio. Skipped where `opusenc` is not installed.
    #[tokio::test]
    async fn the_default_encoder_makes_a_small_ogg_opus_file() {
        if std::process::Command::new("opusenc").arg("--version").output().is_err() {
            eprintln!("opusenc is not installed, skipping");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let mut config = config(dir.path(), &[]);
        config.command = crate::config::DEFAULT_SPEECH_AUDIO_RETAIN_COMMAND.iter().map(|s| s.to_string()).collect();
        // Five seconds of a wobbling tone.
        let pcm: Vec<u8> = (0..5 * 16_000)
            .flat_map(|i| {
                let t = i as f32 / 16_000.0;
                let v = 8000.0 * (2.0 * std::f32::consts::PI * 180.0 * t).sin() * (0.6 + 0.4 * (2.0 * std::f32::consts::PI * 3.0 * t).sin());
                (v as i16).to_le_bytes()
            })
            .collect();
        submit(config, utterance(), pcm.clone()).unwrap().await.unwrap();
        let bytes = fs::read(dir.path().join("2026-12-19/20261219T114900Z-0a1b2c3d.opus")).unwrap();
        assert_eq!(&bytes[..4], b"OggS");
        assert!(bytes.len() * 10 < pcm.len(), "{} bytes for {} raw", bytes.len(), pcm.len());
    }

    #[tokio::test]
    async fn when_all_encoders_are_busy_the_audio_is_dropped_not_queued() {
        let dir = tempfile::tempdir().unwrap();
        let busy: &'static Semaphore = Box::leak(Box::new(Semaphore::new(0)));
        assert!(submit_limited(busy, config(dir.path(), CAT), utterance(), vec![0; MIN_BYTES]).is_none());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn a_tap_shorter_than_a_third_of_a_second_is_not_kept() {
        let dir = tempfile::tempdir().unwrap();
        assert!(submit(config(dir.path(), CAT), utterance(), vec![0; MIN_BYTES - 2]).is_none());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    /// What the Gateway writes is what the command line (`pinshuo voice-audio`) reads: the same day directory, file name and id; and pruning and clearing agree on what belongs to the store.
    #[tokio::test]
    async fn store_layout_agrees_with_the_cli_library() {
        use pinshuo_config::audio_store::{AudioStore, Filter};
        let dir = tempfile::tempdir().unwrap();
        let utterance = Utterance::new(SystemTime::now());
        submit(config(dir.path(), CAT), utterance.clone(), vec![7u8; MIN_BYTES]).unwrap().await.unwrap();
        let entries = AudioStore::new(dir.path()).list(&Filter::default()).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!((entries[0].id.as_str(), entries[0].day.as_str()), (utterance.id.as_str(), utterance.day.as_str()));
        assert_eq!(entries[0].bytes, MIN_BYTES as u64);
        assert!(pinshuo_config::audio_store::valid_day(&utterance.day) && is_day_dir(&utterance.day));
        // A day the CLI library accepts is a day pruning accepts, and the other way round.
        for name in ["2026-12-19", "2026-12-1", "2026/12/19", "notes", ""] {
            assert_eq!(pinshuo_config::audio_store::valid_day(name), is_day_dir(name), "{name}");
        }
        // Clearing by the CLI library leaves nothing for the Gateway's pruning to find.
        AudioStore::new(dir.path()).clear(&Filter::default()).unwrap();
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn a_failing_or_missing_encoder_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        let pcm = vec![1u8; MIN_BYTES];
        // Exits with an error after writing part of a file.
        let failing = &["sh", "-c", "echo partial > \"$0\"; exit 3", "{output}"];
        submit(config(dir.path(), failing), utterance(), pcm.clone()).unwrap().await.unwrap();
        // Exits cleanly but wrote nothing.
        let silent = &["sh", "-c", "exit 0", "{output}"];
        submit(config(dir.path(), silent), utterance(), pcm.clone()).unwrap().await.unwrap();
        // Cannot start.
        submit(config(dir.path(), &["/nonexistent/pinshuo-encoder", "{output}"]), utterance(), pcm).unwrap().await.unwrap();
        let left: Vec<_> = fs::read_dir(dir.path().join("2026-12-19")).unwrap().flatten().collect();
        assert!(left.is_empty(), "{left:?}");
    }

    fn touch(path: &Path, len: usize, age: Duration, now: SystemTime) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, vec![0u8; len]).unwrap();
        fs::File::options().write(true).open(path).unwrap().set_modified(now - age).unwrap();
    }

    #[test]
    fn pruning_removes_old_files_then_the_oldest_over_the_size_limit() {
        let dir = tempfile::tempdir().unwrap();
        let now = SystemTime::now();
        let day = |n: u64| Duration::from_secs(n * 86_400);
        touch(&dir.path().join("2026-10-01/old.opus"), 100, day(60), now);
        touch(&dir.path().join("2026-12-10/a.opus"), 100, day(9), now);
        touch(&dir.path().join("2026-12-15/b.opus"), 100, day(4), now);
        touch(&dir.path().join("2026-12-18/c.opus"), 100, day(1), now);
        prune(dir.path(), day(30), None, 250, now);
        // The 60-day-old file goes by age; of the remaining 300 bytes the oldest goes to get under 250.
        assert!(!dir.path().join("2026-10-01").exists(), "an emptied day directory is removed");
        assert!(!dir.path().join("2026-12-10/a.opus").exists());
        assert!(dir.path().join("2026-12-15/b.opus").exists());
        assert!(dir.path().join("2026-12-18/c.opus").exists());
    }

    #[test]
    fn pruning_touches_only_the_store_layout_and_clears_stale_part_files() {
        let dir = tempfile::tempdir().unwrap();
        let now = SystemTime::now();
        let long_ago = Duration::from_secs(400 * 86_400);
        touch(&dir.path().join("notes/readme.opus"), 10, long_ago, now);
        touch(&dir.path().join("2026-12-18/readme.txt"), 10, long_ago, now);
        touch(&dir.path().join("2026-12-18/crashed.opus.part"), 10, Duration::from_secs(7200), now);
        touch(&dir.path().join("2026-12-18/writing.opus.part"), 10, Duration::from_secs(5), now);
        touch(&dir.path().join("2026-12-18/crashed.recording"), 0, Duration::from_secs(7200), now);
        touch(&dir.path().join("2026-12-18/speaking.recording"), 0, Duration::from_secs(5), now);
        prune(dir.path(), Duration::from_secs(86_400), None, 0, now);
        assert!(dir.path().join("notes/readme.opus").exists(), "not a day directory");
        assert!(dir.path().join("2026-12-18/readme.txt").exists(), "not an audio file");
        assert!(!dir.path().join("2026-12-18/crashed.opus.part").exists());
        assert!(dir.path().join("2026-12-18/writing.opus.part").exists(), "a write in progress stays");
        assert!(!dir.path().join("2026-12-18/crashed.recording").exists());
        assert!(dir.path().join("2026-12-18/speaking.recording").exists(), "a recording in progress stays");
    }

    #[test]
    fn a_marker_is_empty_and_private_and_goes_when_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("2026-12-19/20261219T114900Z-0a1b2c3d.recording");
        let marker = Marker::create(&config(dir.path(), CAT), &utterance()).unwrap();
        let meta = fs::metadata(&file).unwrap();
        assert_eq!((meta.len(), meta.permissions().mode() & 0o777), (0, 0o600));
        drop(marker);
        assert!(!file.exists());
        // A store that cannot be written just goes unmarked.
        assert!(Marker::create(&config(Path::new("/proc/pinshuo-nowhere"), CAT), &utterance()).is_none());
    }

    #[test]
    fn pruning_a_missing_directory_is_a_no_op() {
        prune(Path::new("/nonexistent/pinshuo-audio"), Duration::from_secs(1), None, 0, SystemTime::now());
    }

    #[test]
    fn a_confirmed_utterance_is_kept_longer_and_goes_last() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = config(dir.path(), CAT);
        config.confirmed_max_age = Some(Duration::from_secs(365 * 86_400));
        let day = dir.path().join("2026-12-19");
        fs::create_dir_all(&day).unwrap();
        let confirmed = day.join("20261219T114900Z-0a1b2c3d.opus");
        let other = day.join("20261219T115000Z-0a1b2c3e.opus");
        fs::write(&confirmed, [0u8; 100]).unwrap();
        fs::write(&other, [0u8; 100]).unwrap();
        pin(&config, "20261219T114900Z-0a1b2c3d");
        assert_eq!(fs::metadata(day.join("20261219T114900Z-0a1b2c3d.confirmed")).unwrap().permissions().mode() & 0o777, 0o600);

        // Over the size limit: the unconfirmed one goes although it is newer.
        prune(dir.path(), config.max_age, config.confirmed_max_age, 150, SystemTime::now());
        assert!(confirmed.exists() && !other.exists());
        // Past the common age, within its own.
        let later = SystemTime::now() + Duration::from_secs(60 * 86_400);
        prune(dir.path(), config.max_age, config.confirmed_max_age, 1 << 20, later);
        assert!(confirmed.exists());
        // Past its own too; the marker follows.
        prune(dir.path(), config.max_age, config.confirmed_max_age, 1 << 20, SystemTime::now() + Duration::from_secs(400 * 86_400));
        assert!(!day.exists());
    }
}
