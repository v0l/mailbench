use mailbench::store::{KdfParams, OsKeychain, Store, Unlock};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};

const PASSWORD: &str = "canary-store-password";
const MAIL: &str = "canary-mail-body-quokka";

fn binary(dir: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_mailbench"));
    command
        .args(args)
        .env("MAILBENCH_DATA", dir)
        .env("MAILBENCH_PASSWORD", PASSWORD)
        .env("MAILBENCH_NEW_PASSWORD", PASSWORD)
        .env("MAILBENCH_LOG", "trace")
        .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

fn mailbench(dir: &Path, args: &[&str]) -> Child {
    binary(dir, args).spawn().unwrap()
}

fn address_in(line: &str) -> String {
    line.split("listening on ")
        .nth(1)
        .and_then(|rest| rest.split(',').next())
        .unwrap_or_else(|| panic!("no address in {line:?}"))
        .to_string()
}

fn assert_no_pairing_file(dir: &Path) {
    for name in ["identity.pem", "peers.json", "history.jsonl"] {
        let path = dir.join("share").join(name);
        assert!(!path.exists(), "{} is in plain text", path.display());
    }
}

fn send_again_without_pairing(from: &Path, to: &Path) {
    let mut receiver = mailbench(
        to,
        &[
            "share",
            "receive",
            "--listen",
            "127.0.0.1:0",
            "--no-keychain",
            "--replace",
        ],
    );
    let mut heard = BufReader::new(receiver.stdout.take().unwrap());
    let mut first = String::new();
    heard.read_line(&mut first).unwrap();
    assert_no_pairing_file(to);
    receiver.stdin.take().unwrap().write_all(b"y\n").unwrap();

    let sent = mailbench(from, &["share", "send", &address_in(&first)])
        .wait_with_output()
        .unwrap();
    let said = String::from_utf8_lossy(&sent.stdout).into_owned();
    let failed = String::from_utf8_lossy(&sent.stderr).into_owned();
    assert!(sent.status.success(), "{said}{failed}");
    assert_eq!(said.lines().find_map(code_in), None, "paired again: {said}");
    let mut got = String::new();
    heard.read_to_string(&mut got).unwrap();
    let received = receiver.wait_with_output().unwrap();
    let failed = String::from_utf8_lossy(&received.stderr).into_owned();
    assert!(received.status.success(), "{got}{failed}");
    assert!(got.contains("are on this machine now"), "{got}{failed}");
}

fn log_of(dir: &Path) -> String {
    let out = mailbench(dir, &["log", "tail", "--lines", "100000"])
        .wait_with_output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn code_in(line: &str) -> Option<String> {
    let after = line.split("shows the code ").nth(1)?;
    Some(after.chars().take(7).collect())
}

#[test]
fn a_store_goes_between_two_processes_and_no_secret_reaches_a_log() {
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    {
        let store = Store::create(
            &a.path().join("mail.db"),
            None,
            Some((PASSWORD, KdfParams::fast())),
        )
        .unwrap();
        store.put("local", "one", MAIL.as_bytes()).unwrap();
    }

    let mut receiver = mailbench(
        b.path(),
        &[
            "share",
            "receive",
            "--listen",
            "127.0.0.1:0",
            "--no-keychain",
        ],
    );
    let mut heard = BufReader::new(receiver.stdout.take().unwrap());
    let mut first = String::new();
    heard.read_line(&mut first).unwrap();
    let addr = address_in(&first);
    assert_no_pairing_file(b.path());
    receiver.stdin.take().unwrap().write_all(b"y\ny\n").unwrap();

    let mut sender = mailbench(a.path(), &["share", "send", &addr]);
    sender.stdin.take().unwrap().write_all(b"y\n").unwrap();
    let sent = sender.wait_with_output().unwrap();
    let said = String::from_utf8_lossy(&sent.stdout).into_owned();
    assert!(
        sent.status.success(),
        "{said}{}",
        String::from_utf8_lossy(&sent.stderr)
    );
    let mut got = String::new();
    heard.read_to_string(&mut got).unwrap();
    let received = receiver.wait_with_output().unwrap();
    assert!(
        received.status.success(),
        "{got}{}",
        String::from_utf8_lossy(&received.stderr)
    );

    let code = said.lines().find_map(code_in).unwrap();
    assert_eq!(
        code.chars().filter(char::is_ascii_digit).count(),
        6,
        "{code}"
    );
    assert_eq!(got.lines().find_map(code_in), Some(code.clone()));
    let store = Store::open(&b.path().join("mail.db"), &[Unlock::Password(PASSWORD)]).unwrap();
    assert_eq!(
        &*store.get("local", "one").unwrap().unwrap(),
        MAIL.as_bytes()
    );
    drop(store);
    for _ in 0..2 {
        send_again_without_pairing(a.path(), b.path());
    }
    for dir in [a.path(), b.path()] {
        assert_no_pairing_file(dir);
        let log = log_of(dir);
        assert!(log.contains("command share"), "{log}");
        assert!(
            log.contains("the pairing is kept in the mail store"),
            "{log}"
        );
        for secret in [PASSWORD, MAIL, &code, "PRIVATE KEY"] {
            assert!(!log.contains(secret), "{secret} reached the log: {log}");
        }
        assert!(!dir.join("share/outgoing/mail.db").exists());
    }
}

#[test]
#[ignore = "needs a real OS keychain: run inside dbus-run-session with gnome-keyring unlocked"]
fn a_keychain_only_store_is_given_a_password_sent_and_opened_by_the_receivers_keychain() {
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    Store::create(&a.path().join("mail.db"), Some(&OsKeychain), None)
        .unwrap()
        .put("local", "one", MAIL.as_bytes())
        .unwrap();
    let run = |dir: &Path, args: &[&str]| {
        let mut command = binary(dir, args);
        if let Some(bus) = std::env::var_os("DBUS_SESSION_BUS_ADDRESS") {
            command.env("DBUS_SESSION_BUS_ADDRESS", bus);
        }
        command.spawn().unwrap()
    };

    let mut receiver = run(b.path(), &["share", "receive", "--listen", "127.0.0.1:0"]);
    let mut heard = BufReader::new(receiver.stdout.take().unwrap());
    let mut first = String::new();
    heard.read_line(&mut first).unwrap();
    let addr = address_in(&first);
    receiver.stdin.take().unwrap().write_all(b"y\ny\n").unwrap();
    let mut sender = run(a.path(), &["share", "send", &addr]);
    sender.stdin.take().unwrap().write_all(b"y\ny\n").unwrap();
    let sent = sender.wait_with_output().unwrap();
    let said = String::from_utf8_lossy(&sent.stdout).into_owned();
    assert!(
        sent.status.success(),
        "{said}{}",
        String::from_utf8_lossy(&sent.stderr)
    );
    assert!(said.contains("has no password"), "{said}");
    let mut got = String::new();
    heard.read_to_string(&mut got).unwrap();
    assert!(receiver.wait().unwrap().success(), "{got}");
    println!("--- sender\n{said}--- receiver\n{first}{got}");

    let store = Store::open(&b.path().join("mail.db"), &[Unlock::Keychain(&OsKeychain)]).unwrap();
    assert_eq!(
        &*store.get("local", "one").unwrap().unwrap(),
        MAIL.as_bytes()
    );
    println!("--- receiver log\n{}", log_of(b.path()));
}

#[test]
fn opening_with_nothing_waiting_says_so() {
    let a = tempfile::tempdir().unwrap();
    let out = mailbench(a.path(), &["share", "open"])
        .wait_with_output()
        .unwrap();

    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("no copy from another machine"),
        "{out:?}"
    );
}
