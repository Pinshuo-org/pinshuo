//! Tests the real routes (no port opened) against a real data directory: definitions, cache re-reads, parameter checks, and path safety of static files.

use std::fs;
use std::path::Path;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use pinshuo_records::{router, AppState};
use serde_json::Value;
use tower::ServiceExt;

// 2023-11-14 22:13:20 UTC; in UTC+8 it is 15 November 06:13.
const NOW: u64 = 1_700_000_000_000;

fn state(data: &Path, web: Option<&Path>) -> AppState {
    AppState::with_clock(
        data.to_path_buf(),
        web.map(Path::to_path_buf),
        Arc::new(|| NOW),
    )
}

async fn get(app: &axum::Router, uri: &str) -> (StatusCode, String, Option<String>) {
    let response = app
        .clone()
        .oneshot(Request::get(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let content_type = response
        .headers()
        .get("content-type")
        .map(|v| v.to_str().unwrap().to_string());
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        String::from_utf8_lossy(&bytes).into_owned(),
        content_type,
    )
}

async fn json(app: &axum::Router, uri: &str) -> Value {
    let (status, body, _) = get(app, uri).await;
    assert_eq!(status, StatusCode::OK, "{uri}: {body}");
    serde_json::from_str(&body).unwrap()
}

fn line(kind: &str, seq: u64, time: u64, extra: &str) -> String {
    format!(
        "{{\"type\":\"{kind}\",\"boot_id\":\"b\",\"seq\":{seq},\"time_unix_ms\":{time}{extra}}}\n"
    )
}

fn write_events(dir: &Path) {
    let mut text = String::new();
    // 14th 22:00 UTC (15th 06:00 in UTC+8)
    let t = NOW - 13 * 60_000;
    text += &line(
        "pinyin",
        1,
        t,
        ",\"text\":\"你好\",\"consumed\":5,\"rank\":0,\"sources\":[\"wanxiang\"]",
    );
    text += &line(
        "pinyin",
        2,
        t + 1000,
        ",\"text\":\"世界\",\"consumed\":6,\"rank\":3",
    );
    text += &line(
        "correction",
        3,
        t + 1500,
        ",\"target_seq\":2,\"kind\":\"undone_by_backspace\"",
    );
    text += &line("speech", 4, t + 2000, ",\"text\":\"今天天气不错\",\"selection\":\"human_confirm\",\"deliberation_ms\":1200,\"chosen_engines\":[\"azure\"]");
    text += &line(
        "pinyin",
        1,
        t,
        ",\"text\":\"你好\",\"consumed\":5,\"rank\":0",
    ); // a line repeated after a crash
       // the previous day
    text += &line(
        "pinyin",
        9,
        NOW - 30 * 3_600_000,
        ",\"text\":\"明天\",\"consumed\":6,\"rank\":0",
    );
    fs::write(dir.join("events-2023-11-14.jsonl"), text).unwrap();
}

#[tokio::test]
async fn daily_counts_input_and_output_net_of_undone_and_duplicates() {
    let dir = tempfile::tempdir().unwrap();
    write_events(dir.path());
    let app = router(state(dir.path(), None));

    let v = json(&app, "/api/stats/daily?days=2&tz_offset_minutes=0").await;
    let days = v["days"].as_array().unwrap();
    assert_eq!(days.len(), 2);
    assert_eq!(days[1]["date"], "2023-11-14");
    assert_eq!(days[1]["input_letters"], 5); // the 6 undone letters are not counted
    assert_eq!(days[1]["output_chars"], 2 + 6); // the sample texts 你好 and 今天天气不错
    assert_eq!(days[1]["speech_segments"], 1);
    assert_eq!(days[1]["pinyin"]["undone"], 1);
    assert_eq!(days[1]["speech"]["deliberation_ms_total"], 1200);
    assert_eq!(days[0]["date"], "2023-11-13");
    assert_eq!(days[0]["output_chars"], 2);
}

#[tokio::test]
async fn the_requested_offset_decides_which_day_an_event_belongs_to() {
    let dir = tempfile::tempdir().unwrap();
    write_events(dir.path());
    let app = router(state(dir.path(), None));
    let v = json(&app, "/api/stats/daily?days=1&tz_offset_minutes=480").await;
    assert_eq!(v["days"][0]["date"], "2023-11-15");
    assert_eq!(v["days"][0]["output_chars"], 8);
}

#[tokio::test]
async fn summary_and_status_report_totals_breakdowns_and_data_health() {
    let dir = tempfile::tempdir().unwrap();
    write_events(dir.path());
    fs::write(
        dir.path().join("events-2023-11-15.jsonl"),
        "{\"type\":\"gap\",\"time_unix_ms\":5,\"missed\":4}\nbroken\n",
    )
    .unwrap();
    let app = router(state(dir.path(), None));

    let s = json(&app, "/api/stats/summary?days=7").await;
    assert_eq!(s["totals"]["output_chars"], 10);
    assert_eq!(s["active_days"], 2);
    assert_eq!(s["pinyin_sources"]["wanxiang"], 2 - 1); // 你好; the duplicate line is no longer counted; the previous day's entry has no source
    assert_eq!(s["speech_engines"]["azure"], 1);
    assert_eq!(s["to"], "2023-11-14");

    let st = json(&app, "/api/status").await;
    assert_eq!(
        (st["files"].as_u64(), st["decisions"].as_u64()),
        (Some(2), Some(4))
    );
    assert_eq!(
        (
            st["gaps"].as_u64(),
            st["missed_events"].as_u64(),
            st["skipped_lines"].as_u64()
        ),
        (Some(1), Some(4), Some(1))
    );
}

#[tokio::test]
async fn an_empty_or_missing_data_directory_is_zeroes_not_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let app = router(state(&dir.path().join("nothing"), None));
    let v = json(&app, "/api/stats/daily?days=3").await;
    assert_eq!(v["days"].as_array().unwrap().len(), 3);
    assert_eq!(v["days"][2]["output_chars"], 0);
    assert_eq!(json(&app, "/api/status").await["decisions"], 0);
}

#[tokio::test]
async fn new_data_shows_up_after_the_recheck_interval_is_bypassed_by_a_fresh_state() {
    // The cache re-reads by file fingerprint; here two AppStates simulate "the files changed after the check interval passed".
    let dir = tempfile::tempdir().unwrap();
    write_events(dir.path());
    let before = json(&router(state(dir.path(), None)), "/api/status").await["decisions"]
        .as_u64()
        .unwrap();
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(dir.path().join("events-2023-11-14.jsonl"))
        .unwrap();
    std::io::Write::write_all(
        &mut file,
        line("pinyin", 20, NOW, ",\"text\":\"新\",\"consumed\":2").as_bytes(),
    )
    .unwrap();
    let after = json(&router(state(dir.path(), None)), "/api/status").await["decisions"]
        .as_u64()
        .unwrap();
    assert_eq!(after, before + 1);
}

#[tokio::test]
async fn bad_parameters_are_400_and_responses_carry_no_text() {
    let dir = tempfile::tempdir().unwrap();
    write_events(dir.path());
    let app = router(state(dir.path(), None));
    for uri in [
        "/api/stats/daily?days=0",
        "/api/stats/daily?days=367",
        "/api/stats/daily?tz_offset_minutes=900",
        "/api/stats/daily?days=abc",
    ] {
        assert_eq!(get(&app, uri).await.0, StatusCode::BAD_REQUEST, "{uri}");
    }
    let (_, body, _) = get(&app, "/api/stats/summary?days=30").await;
    for word in ["你好", "世界", "今天"] {
        assert!(!body.contains(word), "the response must not contain user-typed text");
    }
}

#[tokio::test]
async fn static_files_serve_the_spa_and_refuse_traversal() {
    let data = tempfile::tempdir().unwrap();
    let web = tempfile::tempdir().unwrap();
    fs::write(web.path().join("index.html"), "<html>home</html>").unwrap();
    fs::create_dir(web.path().join("assets")).unwrap();
    fs::write(web.path().join("assets/app.js"), "console.log(1)").unwrap();
    fs::write(data.path().join("secret.txt"), "secret").unwrap();
    let app = router(state(data.path(), Some(web.path())));

    let (status, body, ct) = get(&app, "/").await;
    assert_eq!(
        (status, body.as_str(), ct.as_deref()),
        (
            StatusCode::OK,
            "<html>home</html>",
            Some("text/html; charset=utf-8")
        )
    );
    assert_eq!(get(&app, "/trend").await.1, "<html>home</html>"); // a route inside the page
    let (status, _, ct) = get(&app, "/assets/app.js").await;
    assert_eq!(
        (status, ct.as_deref()),
        (StatusCode::OK, Some("text/javascript; charset=utf-8"))
    );
    assert_eq!(
        get(&app, "/assets/missing.js").await.0,
        StatusCode::NOT_FOUND
    );
    // PWA: the manifest has its own type; the service worker is not under /assets and must not be cached by the browser for long, or updates would never reach it.
    fs::write(web.path().join("manifest.webmanifest"), "{}").unwrap();
    fs::write(web.path().join("sw.js"), "//").unwrap();
    assert_eq!(
        get(&app, "/manifest.webmanifest").await.2.as_deref(),
        Some("application/manifest+json")
    );
    let sw = app
        .clone()
        .oneshot(Request::get("/sw.js").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(sw.headers()["cache-control"], "no-cache");
    let asset = app
        .clone()
        .oneshot(Request::get("/assets/app.js").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert!(asset.headers()["cache-control"]
        .to_str()
        .unwrap()
        .contains("immutable"));
    assert_eq!(get(&app, "/api/nope").await.0, StatusCode::NOT_FOUND);
    assert_eq!(get(&app, "/../secret.txt").await.0, StatusCode::BAD_REQUEST);
    assert_eq!(
        get(&app, "/%2e%2e/secret.txt").await.0,
        StatusCode::BAD_REQUEST
    );
    let post = app
        .clone()
        .oneshot(Request::post("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(post.status(), StatusCode::METHOD_NOT_ALLOWED);
}

#[tokio::test]
async fn without_a_web_dir_only_the_api_answers() {
    let dir = tempfile::tempdir().unwrap();
    let app = router(state(dir.path(), None));
    assert_eq!(get(&app, "/").await.0, StatusCode::NOT_FOUND);
    assert_eq!(get(&app, "/api/health").await.0, StatusCode::OK);
}

#[tokio::test]
async fn vocabulary_aggregates_all_time_bilingual_words_with_search_and_paging() {
    let dir = tempfile::tempdir().unwrap();
    write_events(dir.path());
    // Write a record from a very old date (over 366 days ago) to check that vocabulary counts ignore the time window
    let ancient = NOW - 500 * 86_400_000;
    let mut old_text = String::new();
    old_text += &line(
        "pinyin",
        10,
        ancient,
        ",\"text\":\"你好\",\"consumed\":5,\"rank\":0",
    );
    old_text += &line(
        "pinyin",
        11,
        ancient + 1000,
        ",\"text\":\"Rust\",\"consumed\":4,\"rank\":0",
    );
    old_text += &line(
        "pinyin",
        12,
        ancient + 2000,
        ",\"text\":\"的\",\"consumed\":2,\"rank\":0", // single character, not counted
    );
    fs::write(dir.path().join("events-2022-01-01.jsonl"), old_text).unwrap();

    let app = router(state(dir.path(), None));
    let v = json(&app, "/api/stats/vocabulary?limit=2&offset=0").await;
    assert_eq!(v["limit"], 2);
    assert_eq!(v["offset"], 0);
    assert!(v["total_words"].as_u64().unwrap() >= 3);
    // "你好" appears once on 2023-11-14 and once on 2022-01-01: 2 in total (the line repeated after a crash is de-duplicated)
    let items = v["items"].as_array().unwrap();
    assert_eq!(items[0]["word"], "你好");
    assert_eq!(items[0]["count"], 2);
    assert_eq!(items[0]["pinyin"], 2);

    // search + language filter + paging
    let en = json(&app, "/api/stats/vocabulary?lang=en&q=ru").await;
    assert_eq!(en["matched_words"], 1);
    assert_eq!(en["items"][0]["word"], "rust");

    // the undone "世界" and the single character "的" must not appear
    let undone = json(&app, "/api/stats/vocabulary?q=世界").await;
    assert_eq!(undone["matched_words"], 0);
    let single = json(&app, "/api/stats/vocabulary?q=的").await;
    assert_eq!(single["matched_words"], 0);

    // parameter checks
    assert_eq!(
        get(&app, "/api/stats/vocabulary?limit=0").await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        get(&app, "/api/stats/vocabulary?lang=jp").await.0,
        StatusCode::BAD_REQUEST
    );
}

// Decision 0064 step 9: a voice text undone by Backspace arrives as an `undone_by_backspace` correction on a speech decision.
#[tokio::test]
async fn an_undone_voice_text_is_an_undo_in_the_speech_report_and_the_totals() {
    let dir = tempfile::tempdir().unwrap();
    let t = NOW - 13 * 60_000;
    let decision = |seq: u64, at: u64, text: &str| {
        line(
            "speech",
            seq,
            at,
            &format!(",\"text\":\"{text}\",\"selection\":\"single_engine\",\"chosen_engines\":[\"azure\"],\"lanes\":[{{\"engine_id\":\"azure\",\"text\":\"{text}\"}}]"),
        )
    };
    let mut text = String::new();
    text += &decision(1, t, "第一句话");
    text += &decision(2, t + 1, "第二句话");
    text += &decision(3, t + 2, "第三句话");
    text += &line("correction", 4, t + 3, ",\"target_seq\":2,\"kind\":\"undone_by_backspace\"");
    fs::write(dir.path().join("events-2023-11-14.jsonl"), text).unwrap();
    let app = router(state(dir.path(), None));

    let s = json(&app, "/api/stats/speech?days=1&tz_offset_minutes=480").await;
    assert_eq!((s["decisions"].as_u64(), s["undone"].as_u64()), (Some(2), Some(1)));
    assert_eq!((s["engines"]["azure"]["chosen"].as_u64(), s["engines"]["azure"]["undone"].as_u64()), (Some(2), Some(1)));
    let totals = json(&app, "/api/stats/summary?days=1&tz_offset_minutes=480").await;
    assert_eq!((totals["totals"]["speech"]["decisions"].as_u64(), totals["totals"]["speech"]["undone"].as_u64()), (Some(2), Some(1)));
    assert!(!s.to_string().contains("第二句话"), "counts only");
}

#[tokio::test]
async fn quality_speech_and_hourly_reports_use_counts_only_and_honour_the_offset() {
    let dir = tempfile::tempdir().unwrap();
    // 14th 22:00 UTC, which is 06:00 on the 15th in UTC+8.
    let t = NOW - 13 * 60_000;
    let mut text = String::new();
    text += &line("pinyin", 1, t, ",\"text\":\"机密词汇\",\"consumed\":5,\"rank\":0,\"sources\":[\"wanxiang\"],\"backends_total\":2");
    text += &line("pinyin", 2, t + 1, ",\"text\":\"绝密短语\",\"consumed\":6,\"rank\":4,\"sources\":[\"libime\"],\"from_personal_lexicon\":true,\"backends_total\":2");
    text += &line("correction", 3, t + 2, ",\"target_seq\":2,\"kind\":\"undone_by_backspace\"");
    text += &line(
        "speech",
        4,
        t + 3,
        ",\"text\":\"保密语音\",\"selection\":\"human_confirm\",\"chosen_engines\":[\"azure\"],\"hold_ms\":2000,\"wait_ms\":1500,\"lanes\":[{\"engine_id\":\"azure\",\"text\":\"保密语音\",\"answered_ms\":800},{\"engine_id\":\"funasr\",\"text\":\"报密语音\",\"answered_ms\":1500},{\"engine_id\":\"qwen\",\"text\":\"保密语音\",\"answered_ms\":900}]",
    );
    text += &line(
        "speech_miss",
        5,
        t + 4,
        ",\"kind\":\"partial\",\"engines\":[{\"engine_id\":\"funasr\",\"reason\":\"failed\"}]",
    );
    text += &line("speech_miss", 6, t + 5, ",\"kind\":\"cancelled\",\"engines\":[{\"engine_id\":\"qwen\",\"reason\":\"pending\"}]");
    // Decision 0054: a segment reported by the frontend, and an engine that timed out.
    text += &line("pinyin", 7, t + 6, ",\"text\":\"绝对机密\",\"consumed\":8,\"rank\":2,\"from_segments\":true");
    text += &line("speech_miss", 8, t + 7, ",\"kind\":\"partial\",\"hold_ms\":900,\"wait_ms\":3000,\"engines\":[{\"engine_id\":\"qwen\",\"reason\":\"timeout\"}]");
    fs::write(dir.path().join("events-2023-11-14.jsonl"), text).unwrap();
    let app = router(state(dir.path(), None));

    let q = json(&app, "/api/stats/quality?days=1&tz_offset_minutes=480").await;
    // The reported segment (rank 2) is counted on its own: it is a biased sample, so the rates and rank buckets only cover the candidate list.
    assert_eq!((q["decisions"].as_u64(), q["first_choice"].as_u64(), q["undone"].as_u64()), (Some(1), Some(1), Some(1)));
    assert_eq!(q["ranks"]["r0"], 1);
    assert_eq!(q["ranks"]["r1_2"], 0);
    assert_eq!((q["by_input"]["candidate_list"]["decisions"].as_u64(), q["by_input"]["segments"]["decisions"].as_u64()), (Some(1), Some(1)));
    assert_eq!(q["by_backends"]["0"], serde_json::Value::Null, "a reported segment is in no backend group");
    assert_eq!(q["lexicon"]["undone"], 1);
    assert_eq!(q["by_source"]["wanxiang"]["sole"], 1);
    assert_eq!(q["by_backends"]["2"]["decisions"], 1);
    assert_eq!(q["by_length"].as_array().unwrap().len(), 5);

    let s = json(&app, "/api/stats/speech?days=1&tz_offset_minutes=480").await;
    assert_eq!((s["comparable"].as_u64(), s["contested"].as_u64(), s["overrode_majority"].as_u64()), (Some(1), Some(1), Some(0)));
    assert_eq!(s["engines"]["azure"]["human_won"], 1);
    assert_eq!(s["engines"]["funasr"]["human_cards"], 1);
    assert_eq!(s["engines"]["funasr"]["majority_agree"], 0);
    assert_eq!((s["cancelled"].as_u64(), s["no_speech"].as_u64()), (Some(1), Some(0)));
    assert_eq!((s["engines"]["funasr"]["failed"].as_u64(), s["engines"]["qwen"]["pending"].as_u64()), (Some(1), Some(1)));
    assert_eq!((s["engines"]["qwen"]["timeout"].as_u64(), s["engines"]["qwen"]["failed"].as_u64()), (Some(1), Some(0)));
    assert_eq!(s["partial"], 2);
    // Timing: one decision (hold 2000, wait 1500) and the timed-out miss (hold 900, wait 3000); the other miss does not say.
    assert_eq!((s["hold"]["count"].as_u64(), s["wait"]["count"].as_u64()), (Some(2), Some(2)));
    assert_eq!(s["engines"]["azure"]["answered"]["p50_ms"], 800);

    let h = json(&app, "/api/stats/hourly?days=1&tz_offset_minutes=480").await;
    assert_eq!(h["hours"].as_array().unwrap().len(), 24);
    assert_eq!(h["hours"][6]["pinyin_decisions"], 2, "the reported segment counts as a decision too");
    assert_eq!(h["hours"][6]["speech_decisions"], 1);
    // Without the offset the same events are at 22:00 on the 14th.
    assert_eq!(json(&app, "/api/stats/hourly?days=1").await["hours"][22]["speech_decisions"], 1);

    for uri in [
        "/api/stats/quality?days=0",
        "/api/stats/speech?tz_offset_minutes=900",
        "/api/stats/hourly?days=367",
    ] {
        assert_eq!(get(&app, uri).await.0, StatusCode::BAD_REQUEST, "{uri}");
    }
    for uri in ["/api/stats/quality", "/api/stats/speech", "/api/stats/hourly"] {
        let (_, body, _) = get(&app, uri).await;
        for word in ["机密", "绝密", "保密", "报密", "绝对"] {
            assert!(!body.contains(word), "{uri} must not carry user-typed text");
        }
    }
}

// Utterances (decision 0058): the routes that return text and sound; they exist only with an audio directory.
mod utterances {
    use super::*;

    const ID: &str = "20261219T203136Z-a48fc178";
    const GONE: &str = "20261219T203144Z-5c415da8";

    async fn request(app: &axum::Router, uri: &str, range: Option<&str>) -> (StatusCode, Vec<u8>, axum::http::HeaderMap) {
        let mut builder = Request::get(uri);
        if let Some(range) = range {
            builder = builder.header("range", range);
        }
        let response = app.clone().oneshot(builder.body(Body::empty()).unwrap()).await.unwrap();
        let (status, headers) = (response.status(), response.headers().clone());
        (status, response.into_body().collect().await.unwrap().to_bytes().to_vec(), headers)
    }

    fn setup(with_audio: bool) -> (tempfile::TempDir, tempfile::TempDir, axum::Router) {
        let data = tempfile::tempdir().unwrap();
        let audio = tempfile::tempdir().unwrap();
        let events = [
            format!(r#"{{"type":"speech","boot_id":"b","seq":1,"time_unix_ms":2000,"utterance_id":"{ID}","text":"今天天气很好","selection":"human_confirm","chosen_engines":["doubao"],"hold_ms":4800,"wait_ms":900,"lanes":[{{"engine_id":"doubao","text":"今天天气很好","answered_ms":500}},{{"engine_id":"sogou","text":"今天天气很号","answered_ms":700}}]}}"#),
            format!(r#"{{"type":"speech_miss","boot_id":"b","seq":2,"time_unix_ms":3000,"kind":"no_speech","utterance_id":"{GONE}","engines":[{{"engine_id":"sogou","reason":"no_speech"}}]}}"#),
        ];
        fs::write(data.path().join("events-2026-12-19.jsonl"), events.join("\n") + "\n").unwrap();
        fs::create_dir(audio.path().join("2026-12-19")).unwrap();
        fs::write(audio.path().join("2026-12-19").join(format!("{ID}.opus")), b"0123456789").unwrap();
        let state = state(data.path(), None).with_audio_dir(with_audio.then(|| audio.path().to_path_buf()));
        (data, audio, router(state))
    }

    #[tokio::test]
    async fn lists_text_and_audio_from_any_host() {
        let (_d, _a, app) = setup(true);
        let (status, body, headers) = request(&app, "/api/utterances", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers["cache-control"], "no-store");
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!((v["enabled"].as_bool(), v["total"].as_u64(), v["with_audio"].as_u64(), v["audio_bytes"].as_u64()), (Some(true), Some(2), Some(1), Some(10)));
        assert_eq!(v["items"][0]["id"], GONE);
        assert_eq!(v["items"][0]["kind"], "miss");
        assert!(v["items"][0]["audio"].is_null());
        assert_eq!(v["items"][1]["text"], "今天天气很好");
        assert_eq!(v["items"][1]["lanes"][1]["text"], "今天天气很号");
        assert_eq!(v["items"][1]["audio"]["bytes"], 10);

        // Any host name works: this is the user's own server, reached through the LAN proxy as well
        // (the new name, and the old one during the transition to n.hagicode.com).
        for host in ["pinshuo.n.hagicode.com", "pinshuo.n.pro"] {
            let via_proxy = app.clone().oneshot(Request::get("/api/utterances").header("host", host).body(Body::empty()).unwrap()).await.unwrap();
            assert_eq!(via_proxy.status(), StatusCode::OK, "{host}");
        }
        assert_eq!(request(&app, "/api/utterances?limit=0", None).await.0, StatusCode::BAD_REQUEST);
        assert_eq!(request(&app, "/api/utterances?limit=201", None).await.0, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn plays_the_audio_with_ranges() {
        let (_d, _a, app) = setup(true);
        let uri = format!("/api/utterances/{ID}/audio");
        let (status, body, headers) = request(&app, &uri, None).await;
        assert_eq!((status, body.as_slice()), (StatusCode::OK, &b"0123456789"[..]));
        assert_eq!((headers["content-type"].to_str().unwrap(), headers["accept-ranges"].to_str().unwrap(), headers["cache-control"].to_str().unwrap()), ("audio/ogg", "bytes", "no-store"));
        let (status, body, headers) = request(&app, &uri, Some("bytes=2-4")).await;
        assert_eq!((status, body.as_slice(), headers["content-range"].to_str().unwrap()), (StatusCode::PARTIAL_CONTENT, &b"234"[..], "bytes 2-4/10"));
        assert_eq!(request(&app, &uri, Some("bytes=10-")).await.0, StatusCode::RANGE_NOT_SATISFIABLE);
        // not stored, malformed, or traversal
        for bad in [GONE, "x", "..%2F..%2Fetc%2Fpasswd", "20261219T203136Z-A48FC178"] {
            assert_eq!(request(&app, &format!("/api/utterances/{bad}/audio"), None).await.0, StatusCode::NOT_FOUND, "{bad}");
        }
    }

    #[tokio::test]
    async fn off_without_an_audio_directory() {
        let (_d, _a, app) = setup(false);
        let (status, body, _) = request(&app, "/api/utterances", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(serde_json::from_slice::<Value>(&body).unwrap(), serde_json::json!({"enabled": false}));
        assert_eq!(request(&app, &format!("/api/utterances/{ID}/audio"), None).await.0, StatusCode::NOT_FOUND);
    }
}
