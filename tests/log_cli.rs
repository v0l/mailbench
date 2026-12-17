use mailbench::store::{KdfParams, Store};
use std::path::Path;
use std::process::{Command, Output};

fn mailbench(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_mailbench"))
        .args(args)
        .env("MAILBENCH_DATA", dir)
        .env("MAILBENCH_PASSWORD", "pw")
        .env_remove("MAILBENCH_LOG_KEEP")
        .env_remove("MAILBENCH_LOG_MAX_BYTES")
        .output()
        .unwrap()
}

fn ok(dir: &Path, args: &[&str]) -> String {
    let out = mailbench(dir, args);
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn sandbox() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    Store::create(
        &dir.path().join("mail.db"),
        None,
        Some(("pw", KdfParams::fast())),
    )
    .unwrap();
    dir
}

#[test]
fn the_log_level_and_kept_count_are_settings_in_the_store() {
    let dir = sandbox();
    let before: serde_json::Value =
        serde_json::from_str(&ok(dir.path(), &["config", "get", "log", "--json"])).unwrap();
    let default_keep = before["keep"].as_u64().unwrap();
    assert!(default_keep >= 1);

    ok(dir.path(), &["config", "set", "log.keep", "11"]);
    ok(dir.path(), &["log", "level", "debug"]);
    let after: serde_json::Value =
        serde_json::from_str(&ok(dir.path(), &["config", "get", "log", "--json"])).unwrap();
    assert_eq!(after["keep"], 11);
    assert_eq!(after["level"], "debug");

    let bad = mailbench(dir.path(), &["config", "set", "log.keep", "0"]);
    assert!(!bad.status.success());
}

#[test]
fn exported_settings_import_into_a_fresh_store() {
    let first = sandbox();
    ok(first.path(), &["config", "set", "log.keep", "7"]);
    ok(first.path(), &["log", "level", "trace"]);
    let file = first.path().join("export.json");
    ok(first.path(), &["config", "export", file.to_str().unwrap()]);

    let second = sandbox();
    ok(second.path(), &["config", "import", file.to_str().unwrap()]);
    let got: serde_json::Value =
        serde_json::from_str(&ok(second.path(), &["config", "get", "log", "--json"])).unwrap();
    assert_eq!(got["keep"], 7);
    assert_eq!(got["level"], "trace");
}

#[test]
fn log_path_names_the_file_in_the_data_dir() {
    let dir = sandbox();
    let printed = ok(dir.path(), &["log", "path"]);
    assert!(Path::new(printed.trim()).starts_with(dir.path()));
}
