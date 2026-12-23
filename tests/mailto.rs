#![cfg(target_os = "linux")]

use std::path::Path;
use std::process::{Command, Output};

fn launch(data: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_mailbench"))
        .args(args)
        .env("MAILBENCH_DATA", data)
        .env("HOME", data)
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .output()
        .unwrap()
}

#[test]
fn the_desktop_entry_passes_the_link_on() {
    let entry = include_str!("../packaging/linux/mailbench.desktop");
    assert!(entry.contains("x-scheme-handler/mailto"));
    assert!(entry.lines().any(|l| l == "Exec=mailbench %u"), "{entry}");
}

#[test]
fn a_word_that_is_not_a_link_is_still_refused() {
    let data = tempfile::tempdir().unwrap();
    let out = launch(data.path(), &["lsit"]);
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn a_mailto_link_is_handed_to_the_running_instance() {
    let data = tempfile::tempdir().unwrap();
    mailbench::background::serve(data.path()).unwrap();
    let out = launch(data.path(), &["mailto:x@y.test?subject=Hi"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}
