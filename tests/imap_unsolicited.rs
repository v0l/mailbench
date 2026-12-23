use mailbench::backend::*;
use std::io::{BufRead, BufReader, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::thread;

const HEADERS: &str = "Subject: first\r\n\r\n";
const RAW: &str = "Subject: first\r\n\r\nfirst body\r\n";

fn answer(command: &str) -> String {
    let flags_only = "* 1 FETCH (FLAGS (\\Seen) UID 7)\r\n";
    if command.starts_with("CAPABILITY") {
        "* CAPABILITY IMAP4rev1\r\n".into()
    } else if command.starts_with("SELECT") {
        "* 1 EXISTS\r\n* OK [UIDVALIDITY 1] ok\r\n* OK [UIDNEXT 8] ok\r\n".into()
    } else if command.contains("HEADER.FIELDS") {
        format!(
            "{flags_only}* 1 FETCH (UID 7 FLAGS () RFC822.SIZE {} BODY[HEADER.FIELDS (SUBJECT)] {{{}}}\r\n{HEADERS})\r\n",
            RAW.len(),
            HEADERS.len()
        )
    } else if command.starts_with("UID FETCH") {
        format!(
            "{flags_only}* 1 FETCH (UID 7 BODY[] {{{}}}\r\n{RAW})\r\n",
            RAW.len()
        )
    } else {
        String::new()
    }
}

fn serve(stream: TcpStream, fetches: usize) {
    let mut out = stream.try_clone().unwrap();
    let mut input = BufReader::new(stream);
    out.write_all(b"* OK ready\r\n").unwrap();
    let mut left = fetches;
    let mut line = String::new();
    while input.read_line(&mut line).unwrap_or(0) > 0 {
        let (tag, command) = line.trim().split_once(' ').unwrap();
        let reply = format!("{}{tag} OK done\r\n", answer(command));
        out.write_all(reply.as_bytes()).unwrap();
        if command.starts_with("UID FETCH") {
            left -= 1;
            if left == 0 {
                out.shutdown(Shutdown::Write).unwrap();
                std::io::copy(&mut input, &mut std::io::sink()).unwrap();
                return;
            }
        }
        line.clear();
    }
}

fn server_announcing_flags_before_the_data() -> ImapBackend {
    server_hanging_up_after(usize::MAX)
}

fn server_hanging_up_after(fetches: usize) -> ImapBackend {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let stream = stream.unwrap();
            thread::spawn(move || serve(stream, fetches));
        }
    });
    ImapBackend::new(ImapConfig::new(
        "127.0.0.1",
        port,
        Security::Plain,
        Auth::Password {
            user: "u".into(),
            password: "p".into(),
        },
    ))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_flag_update_ahead_of_the_body_does_not_hide_the_message() {
    let raw = server_announcing_flags_before_the_data()
        .fetch("INBOX", 7)
        .await
        .unwrap();
    assert_eq!(raw, RAW.as_bytes());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_connection_the_server_dropped_is_reported_as_one() {
    let seen = FlagUpdate::Add(Flags {
        seen: true,
        ..Default::default()
    });
    for command in ["fetch", "summaries", "flags", "search", "set_flags"] {
        let mut imap = server_hanging_up_after(1);
        imap.fetch("INBOX", 7).await.unwrap();
        let result = match command {
            "fetch" => imap.fetch("INBOX", 7).await.map(drop),
            "summaries" => imap.fetch_summaries("INBOX", &[7]).await.map(drop),
            "flags" => imap.changed_flags("INBOX", 8, None).await.map(drop),
            "search" => imap.search("INBOX", "ALL").await.map(drop),
            _ => imap.set_flags("INBOX", &[7], &seen).await,
        };
        assert!(
            matches!(result, Err(BackendError::Connection(_))),
            "{command}: {result:?}"
        );
        assert_eq!(imap.fetch("INBOX", 7).await.unwrap(), RAW.as_bytes());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_flag_update_is_not_listed_as_a_message() {
    let summaries = server_announcing_flags_before_the_data()
        .fetch_summaries("INBOX", &[7])
        .await
        .unwrap();
    let subjects: Vec<_> = summaries.iter().map(|m| m.subject.as_deref()).collect();
    assert_eq!(subjects, vec![Some("first")]);
}
