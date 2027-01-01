use mailbench::store::{KdfParams, Store};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn run(dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_mailbench"))
        .args(args)
        .env("MAILBENCH_DATA", dir)
        .env("MAILBENCH_PASSWORD", "pw")
        .output()
        .unwrap()
}

#[test]
fn log_commands_report_and_skip_a_file_sealed_with_another_key() {
    let dir = tempfile::tempdir().unwrap();
    drop(
        mailbench::store::Store::create(
            &dir.path().join("mail.db"),
            None,
            Some(("pw", mailbench::store::KdfParams::fast())),
        )
        .unwrap(),
    );
    std::fs::write(dir.path().join("log.plain"), "kept line\n").unwrap();
    mailbench::log::seal_all(dir.path(), &[7; 32]).unwrap();
    std::fs::write(dir.path().join("log.plain"), "open line\n").unwrap();
    let dest = dir.path().join("export.txt");
    for args in [
        vec!["log", "tail"],
        vec!["log", "since-crash"],
        vec!["log", "export", dest.to_str().unwrap()],
    ] {
        let out = run(dir.path(), &args);
        let err = String::from_utf8_lossy(&out.stderr);
        println!("{args:?}: {}{err}", String::from_utf8_lossy(&out.stdout));
        assert!(out.status.success(), "{args:?}: {err}");
        assert!(
            err.contains("skipped") && err.contains("log.sealed"),
            "{err}"
        );
    }
    assert_eq!(std::fs::read_to_string(dest).unwrap(), "open line\n");
}

fn serve(dir: &Path) -> Child {
    Command::new(env!("CARGO_BIN_EXE_mailbench"))
        .args(["mcp", "serve", "--port", "0"])
        .env("MAILBENCH_DATA", dir)
        .env("MAILBENCH_PASSWORD", "pw")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

fn marker_exists(dir: &Path) -> bool {
    std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .any(|e| e.file_name().to_string_lossy().ends_with(".marker"))
}

fn wait_for_marker(dir: &Path) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !marker_exists(dir) {
        assert!(Instant::now() < deadline, "the run marker never appeared");
        std::thread::sleep(Duration::from_millis(100));
    }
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
fn a_killed_server_is_reported_by_since_crash_and_a_fresh_data_dir_is_not() {
    let dir = sandbox();
    let quiet = run(dir.path(), &["log", "since-crash"]);
    let text = String::from_utf8_lossy(&quiet.stdout);
    assert!(text.contains("no panic and no unclean exit"), "{text}");

    let mut child = serve(dir.path());
    wait_for_marker(dir.path());
    let pid = child.id();
    child.kill().unwrap();
    child.wait().unwrap();

    let out = run(dir.path(), &["log", "since-crash"]);
    let text = String::from_utf8_lossy(&out.stdout);
    println!("{text}");
    assert!(text.contains("ended uncleanly"), "{text}");
    assert!(text.contains(&format!("pid {pid}")), "{text}");
}
