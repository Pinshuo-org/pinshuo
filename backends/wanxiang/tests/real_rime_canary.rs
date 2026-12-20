//! The readiness check (`Canary`) on real librime: a scheme that selects but cannot produce its check word is not reported as ready.
//!
//! Uses `tests/data-double-broken/`: the double-pinyin test scheme without its dictionary. Librime selects it fine (select_schema succeeds), so before the
//! check the backend reported ready. A separate file: librime can only be started once per process. Requires librime-devel.
//! Run in a container: `backends/wanxiang/tests/run-in-container.sh test`.
#![cfg(pinshuo_rime)]

use std::path::Path;

use pinshuo_backend_wanxiang::rime::{Canary, RimeIme, RimeOptions, RimeStartError};

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("create dir");
    for entry in std::fs::read_dir(from).expect("read dir") {
        let entry = entry.expect("dir entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("file type").is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).expect("copy file");
        }
    }
}

#[test]
fn a_scheme_that_fails_its_check_is_not_ready() {
    let user = tempfile::tempdir().expect("temp dir");
    copy_dir(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data-double-broken"), user.path());
    let result = RimeIme::start(&RimeOptions {
        shared_data_dir: user.path().to_path_buf(),
        user_data_dir: user.path().to_path_buf(),
        schema: "mini_double".to_string(),
        max_candidates: 100,
        log_level: 2,
        full_check: true,
        canary: Some(Canary { keys: "nihc", text: "你好" }),
    });
    match result {
        Err(RimeStartError::Canary) => {}
        Err(other) => panic!("expected the scheme check to fail, got: {other}"),
        Ok(_) => panic!("a scheme with no dictionary must not start as ready"),
    }
}
