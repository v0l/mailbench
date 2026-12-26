use mailbench::store::{KdfParams, Store, Unlock};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};

const PASSWORD: &str = "canary-store-password";
const MAIL: &str = "canary-mail-body-quokka";

fn mailbench(dir: &Path, args: &[&str]) -> Child {
    Command::new(env!("CARGO_BIN_EXE_mailbench"))
        .args(args)
        .env("MAILBENCH_DATA", dir)
        .env("MAILBENCH_PASSWORD", PASSWORD)
        .env("MAILBENCH_NEW_PASSWORD", PASSWORD)
        .env("MAILBENCH_LOG", "trace")
        .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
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
        &["share", "receive", "--listen", "127.0.0.1:0", "--no-keychain"],
    );
    let mut heard = BufReader::new(receiver.stdout.take().unwrap());
    let mut first = String::new();
    heard.read_line(&mut first).unwrap();
    let addr = first
        .split("listening on ")
        .nth(1)
        .and_then(|rest| rest.split(',').next())
        .unwrap_or_else(|| panic!("no address in {first:?}"))
        .to_string();
    receiver
        .stdin
        .take()
        .unwrap()
        .write_all(b"y\ny\n")
        .unwrap();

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
    assert_eq!(code.chars().filter(char::is_ascii_digit).count(), 6, "{code}");
    assert_eq!(got.lines().find_map(code_in), Some(code.clone()));
    let store = Store::open(&b.path().join("mail.db"), &[Unlock::Password(PASSWORD)]).unwrap();
    assert_eq!(&*store.get("local", "one").unwrap().unwrap(), MAIL.as_bytes());
    for dir in [a.path(), b.path()] {
        let log = log_of(dir);
        assert!(log.contains("command share"), "{log}");
        for secret in [PASSWORD, MAIL, &code, "PRIVATE KEY"] {
            assert!(!log.contains(secret), "{secret} reached the log: {log}");
        }
        assert!(!dir.join("share/identity.pem").exists());
        assert!(!dir.join("share/outgoing/mail.db").exists());
    }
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
