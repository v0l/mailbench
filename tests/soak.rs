use mailbench::accounts::{self, AccountConfig, Credential};
use mailbench::autodetect::ServerSettings;
use mailbench::backend::Security;
use mailbench::store::{KdfParams, Store};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::PathBuf;

mod common;

const BOUNDARY: &str = "soakbound";

fn config(name: &str) -> AccountConfig {
    AccountConfig {
        id: "acct".into(),
        name: "soak".into(),
        display_name: String::new(),
        signature: String::new(),
        address: format!("{name}@localhost"),
        username: name.to_string(),
        imap: ServerSettings::new("127.0.0.1", 3143, Security::Plain),
        smtp: ServerSettings::new("127.0.0.1", 3025, Security::Plain),
        credential: Credential::Password("secret".into()),
        backfill: Default::default(),
        notify: Default::default(),
        sync: Default::default(),
    }
}

fn expect(reader: &mut BufReader<TcpStream>, code: &str) {
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert!(line.starts_with(code), "{line}");
        if line.as_bytes().get(3) != Some(&b'-') {
            return;
        }
    }
}

fn deliver(to: &str, raw: &[u8]) {
    let stream = TcpStream::connect(("127.0.0.1", 3025)).unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut out = stream;
    expect(&mut reader, "220");
    out.write_all(b"HELO soak\r\n").unwrap();
    expect(&mut reader, "250");
    out.write_all(b"MAIL FROM:<soak@localhost>\r\n").unwrap();
    expect(&mut reader, "250");
    out.write_all(format!("RCPT TO:<{to}@localhost>\r\n").as_bytes())
        .unwrap();
    expect(&mut reader, "250");
    out.write_all(b"DATA\r\n").unwrap();
    expect(&mut reader, "354");
    out.write_all(raw).unwrap();
    out.write_all(b"\r\n.\r\n").unwrap();
    expect(&mut reader, "250");
    out.write_all(b"QUIT\r\n").unwrap();
}

fn headers(to: &str, n: usize, kind: &str) -> String {
    format!(
        "From: Soak {n} <soak{}@example.org>\r\nTo: {to}@localhost\r\nSubject: soak {kind} {n}\r\nMessage-ID: <soak-{kind}-{n}@example.org>\r\nDate: Mon, 01 Dec 2025 10:{:02}:00 +0000\r\n",
        n % 50,
        n % 60
    )
}

fn plain(to: &str, n: usize) -> Vec<u8> {
    let body = format!("line {n} of a plain soak message\r\n").repeat(40 + n % 200);
    format!(
        "{}Content-Type: text/plain; charset=utf-8\r\n\r\n{body}",
        headers(to, n, "plain")
    )
    .into_bytes()
}

fn base64_lines(bytes: usize) -> String {
    let line = "QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVphYmNkZWZnaGlqa2xtbm9wcXJzdHV2d3h5ejAxMjM0NTY3";
    let count = bytes * 4 / 3 / line.len() + 1;
    let mut out = String::with_capacity(count * (line.len() + 2));
    for _ in 0..count {
        out.push_str(line);
        out.push_str("\r\n");
    }
    out
}

fn with_attachment(to: &str, n: usize, bytes: usize) -> Vec<u8> {
    format!(
        "{}MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary={BOUNDARY}\r\n\r\n--{BOUNDARY}\r\nContent-Type: text/plain\r\n\r\nattached {bytes}\r\n--{BOUNDARY}\r\nContent-Type: application/octet-stream; name=\"blob.bin\"\r\nContent-Transfer-Encoding: base64\r\nContent-Disposition: attachment; filename=\"blob.bin\"\r\n\r\n{}--{BOUNDARY}--\r\n",
        headers(to, n, "attach"),
        base64_lines(bytes)
    )
    .into_bytes()
}

fn huge_html(to: &str, n: usize, bytes: usize) -> Vec<u8> {
    let cell = "<div style=\"margin:1px;color:#123\"><table><tr><td><b>cell</b></td></tr></table></div>";
    let body = cell.repeat(bytes / cell.len());
    format!(
        "{}Content-Type: text/html; charset=utf-8\r\n\r\n<html><body>{body}</body></html>",
        headers(to, n, "html")
    )
    .into_bytes()
}

fn broken_mime(to: &str, n: usize, variant: usize) -> Vec<u8> {
    let tail = match variant % 5 {
        0 => format!("Content-Type: multipart/mixed; boundary={BOUNDARY}\r\n\r\n--{BOUNDARY}\r\nContent-Type: text/plain\r\n\r\nno closing boundary"),
        1 => "Content-Type: multipart/alternative\r\n\r\n--x\r\nbody".to_string(),
        2 => "Content-Type: text/plain; charset=nonsense-9\r\nContent-Transfer-Encoding: base64\r\n\r\n!!!not base64!!!\r\n====".to_string(),
        3 => format!("Content-Type: multipart/mixed; boundary={BOUNDARY}\r\n\r\n{}", format!("--{BOUNDARY}\r\nContent-Type: multipart/mixed; boundary={BOUNDARY}\r\n\r\n").repeat(200)),
        _ => "Content-Type: text/html; charset=utf-8\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n=ZZ=3D=\r\n<p style=\"x:y\"><<<>>>&amp;&#99999999;&#xD800;<script>".to_string(),
    };
    format!("{}MIME-Version: 1.0\r\n{tail}", headers(to, n, "broken")).into_bytes()
}

#[test]
#[ignore]
fn seed_the_soak_store() {
    assert!(common::greenmail());
    let dir = PathBuf::from(std::env::var("SOAK_DIR").expect("SOAK_DIR"));
    let count: usize = std::env::var("SOAK_COUNT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2000);
    let name = format!("soak{}", std::process::id());
    common::create_greenmail_user(&name);
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::create(
        &dir.join("mail.db"),
        None,
        Some(("pw", KdfParams::fast())),
    )
    .unwrap();
    accounts::save(&store, &config(&name)).unwrap();
    let mut total = 0usize;
    for n in 0..count {
        let raw = match n % 20 {
            0 => with_attachment(&name, n, 100 * 1024),
            1 => huge_html(&name, n, 200 * 1024),
            2 => broken_mime(&name, n, n / 20),
            _ => plain(&name, n),
        };
        total += raw.len();
        deliver(&name, &raw);
    }
    let big = with_attachment(&name, count, 10 * 1024 * 1024);
    total += big.len();
    deliver(&name, &big);
    let html = huge_html(&name, count + 1, 5 * 1024 * 1024);
    total += html.len();
    deliver(&name, &html);
    println!("seeded {} messages, {total} bytes, user {name}", count + 2);
}
