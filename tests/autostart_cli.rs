use mailbench::store::{KdfParams, Store};
#[cfg(target_os = "linux")]
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::Command;

fn mailbench(data: &Path, home: &Path, args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_mailbench"))
        .args(args)
        .env("MAILBENCH_DATA", data)
        .env("MAILBENCH_PASSWORD", "pw")
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env_remove("APPIMAGE")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn close_to_tray_is_on_until_turned_off() {
    let data = tempfile::tempdir().unwrap();
    Store::create(
        &data.path().join("mail.db"),
        None,
        Some(("pw", KdfParams::fast())),
    )
    .unwrap();
    let run = |args: &[&str]| mailbench(data.path(), data.path(), args);
    let get = ["config", "get", "prefs.close_to_tray"];
    assert_eq!(run(&get).trim(), "true");
    run(&["config", "set", "close_to_tray", "off"]);
    assert_eq!(run(&get).trim(), "false");
}

#[test]
fn a_second_launch_hands_over_to_the_running_one() {
    let dir = tempfile::tempdir().unwrap();
    assert!(!mailbench::background::hand_over(dir.path(), true));
    mailbench::background::serve(dir.path()).unwrap();
    assert!(mailbench::background::hand_over(dir.path(), true));
    let other = tempfile::tempdir().unwrap();
    assert!(!mailbench::background::hand_over(other.path(), true));
}

#[cfg(target_os = "linux")]
#[test]
fn a_session_bus_with_no_tray_host_shows_no_icon() {
    let mut bus = Command::new("dbus-daemon")
        .args(["--session", "--nofork", "--print-address"])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut address = String::new();
    BufReader::new(bus.stdout.take().unwrap())
        .read_line(&mut address)
        .unwrap();
    let shown = mailbench::background::tray_shown(Some(address.trim()));
    bus.kill().unwrap();
    bus.wait().unwrap();
    assert!(!shown);
}

#[cfg(target_os = "linux")]
#[test]
fn start_at_login_writes_and_removes_the_autostart_entry() {
    let data = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    Store::create(
        &data.path().join("mail.db"),
        None,
        Some(("pw", KdfParams::fast())),
    )
    .unwrap();
    let entry = home.path().join(".config/autostart/mailbench.desktop");
    let run = |args: &[&str]| mailbench(data.path(), home.path(), args);

    run(&["config", "set", "start_at_login", "on"]);
    let text = std::fs::read_to_string(&entry).unwrap();
    assert!(
        text.contains(env!("CARGO_BIN_EXE_mailbench")) && text.contains("--background"),
        "{text}"
    );
    assert_eq!(
        run(&["config", "get", "prefs.start_at_login"]).trim(),
        "true"
    );

    run(&["config", "set", "start_at_login", "off"]);
    assert!(!entry.exists());
    assert_eq!(
        run(&["config", "get", "prefs.start_at_login"]).trim(),
        "false"
    );
}
