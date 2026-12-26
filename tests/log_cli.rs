use clap::CommandFactory;
use mailbench::cli::Cli;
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

const UNLOGGED: [&str; 5] = [
    "bench-select",
    "log path",
    "log tail",
    "log since-crash",
    "log export",
];

fn leaves(command: &clap::Command, prefix: &str, out: &mut Vec<String>) {
    let subs: Vec<_> = command
        .get_subcommands()
        .filter(|c| c.get_name() != "help")
        .collect();
    if subs.is_empty() {
        out.push(prefix.to_string());
    }
    for sub in subs {
        let name = format!("{prefix} {}", sub.get_name());
        leaves(sub, name.trim(), out);
    }
}

fn sample_args(name: &str) -> &'static [&'static str] {
    match name {
        "accounts" | "folders" | "list" | "sync" | "drafts" | "mark-all-read" => &[],
        "keys list" | "mcp token" | "mcp status" | "mcp audit" => &[],
        "rules list" | "config get" => &[],
        "read" | "archive" | "delete" | "flag" | "mark-read" | "unread" => &["1"],
        "save-attachments" | "junk" | "not-junk" => &["1"],
        "search" => &["zebraquery"],
        "send" => &[
            "--to",
            "zebra@canary.invalid",
            "--subject",
            "zebrasubject",
            "--dry-run",
        ],
        "move" => &["1", "--to", "zebrafolder"],
        "snooze" => &["1", "--hours", "1"],
        "keys import-pgp" | "keys import-p12" => &["zebra-missing.key"],
        "keys remove" => &["zebrakind", "zebraid"],
        "decrypt" | "verify-smime" => &["zebra-missing.eml"],
        "mcp serve" => &["--bind", "192.0.2.1"],
        "mcp allow" => &["zebra@canary.invalid"],
        "log level" => &["info"],
        "config set" => &["log.keep", "3"],
        "config export" => &["zebra-missing/out.json"],
        "config import" => &["zebra-missing.json"],
        "contacts import" => &["zebra-profile"],
        "share peers" | "share open" => &[],
        "share receive" => &["--listen", "192.0.2.1:1"],
        "share pair" | "share send" => &["zebrapeer"],
        "rules add" => &["--subject", "zebrasubject", "--flag"],
        "rules remove" => &["9"],
        other => panic!("{other} has no sample arguments here"),
    }
}

fn tail(dir: &Path) -> String {
    ok(dir, &["log", "tail", "--lines", "1000"])
}

#[test]
fn every_command_leaves_its_start_and_result_in_the_log() {
    let mut names = Vec::new();
    leaves(&Cli::command(), "", &mut names);
    for name in names.iter().filter(|n| !UNLOGGED.contains(&n.as_str())) {
        let dir = sandbox();
        let mut args: Vec<&str> = name.split(' ').collect();
        args.extend(sample_args(name));
        let out = mailbench(dir.path(), &args);
        let read = mailbench(dir.path(), &["log", "tail", "--lines", "1000"]);
        let log = String::from_utf8_lossy(&read.stdout).into_owned();
        assert!(
            read.status.success(),
            "{name}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            log.contains(&format!("command {name} started")),
            "{name}: {log}"
        );
        let end = if out.status.success() {
            format!("command {name} done in ")
        } else {
            format!("command {name} failed after ")
        };
        assert!(log.contains(&end), "{name}: {log}");
        assert!(!log.contains("zebra"), "{name}: {log}");
    }
}

#[test]
fn a_failed_command_logs_its_cause_without_what_was_typed() {
    let dir = sandbox();
    let out = mailbench(
        dir.path(),
        &["keys", "remove", "zebra@canary.invalid", "zebraid"],
    );
    assert!(!out.status.success());
    let log = tail(dir.path());
    assert!(log.contains("unknown key kind <arg>"), "{log}");
    assert!(!log.contains("zebra"), "{log}");
}

#[test]
fn log_path_names_the_file_in_the_data_dir() {
    let dir = sandbox();
    let printed = ok(dir.path(), &["log", "path"]);
    assert!(Path::new(printed.trim()).starts_with(dir.path()));
}
