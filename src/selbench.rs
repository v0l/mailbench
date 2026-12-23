use crate::backend::*;
use crate::htmlview::{RenderKey, render};
use crate::mailstore::{self as ms, BodyState, FlagChange, MailStore, MessageId, Query};
use crate::real::{AccountSetup, RealStore};
use crate::store::{KdfParams, Store, Unlock};
use base64::Engine;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const PASSWORD: &str = "bench";
const BODY_WAIT: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Plain,
    Html,
    Attachments,
    Thread,
}

impl Kind {
    pub const ALL: [Kind; 4] = [Kind::Plain, Kind::Html, Kind::Attachments, Kind::Thread];

    pub fn name(self) -> &'static str {
        match self {
            Kind::Plain => "plain",
            Kind::Html => "html",
            Kind::Attachments => "attachments",
            Kind::Thread => "thread",
        }
    }

    pub fn parse(text: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.name() == text)
    }
}

#[derive(Clone, Debug)]
pub struct Plan {
    pub mailbox: u32,
    pub selections: u32,
    pub kind: Kind,
    pub rows: usize,
    pub syncing: bool,
    pub changed: u32,
}

pub const STAGES: [&str; 9] = [
    "list",
    "thread",
    "first_get",
    "body_wait",
    "repeat_get",
    "store_read",
    "mark_read",
    "next_frame",
    "html_layout",
];

#[derive(Clone, Debug, Default)]
pub struct Report {
    pub kind: Option<Kind>,
    pub mailbox: u32,
    pub selections: u32,
    pub samples: Vec<[Duration; STAGES.len()]>,
    pub body_reads: u64,
    pub builds: u64,
    pub total: Duration,
    pub changed: u32,
    pub rebuild: Duration,
    pub rebuild_messages_read: u64,
}

impl Report {
    pub fn mean(&self, stage: usize) -> Duration {
        let n = self.samples.len().max(1) as u32;
        self.samples.iter().map(|s| s[stage]).sum::<Duration>() / n
    }

    pub fn max(&self, stage: usize) -> Duration {
        self.samples
            .iter()
            .map(|s| s[stage])
            .max()
            .unwrap_or_default()
    }

    pub fn per_selection(&self) -> Duration {
        self.total / self.samples.len().max(1) as u32
    }

    pub fn json(&self) -> Value {
        let stages: Vec<Value> = STAGES
            .iter()
            .enumerate()
            .map(|(i, name)| {
                json!({
                    "stage": name,
                    "mean_ms": ms_of(self.mean(i)),
                    "max_ms": ms_of(self.max(i)),
                })
            })
            .collect();
        json!({
            "kind": self.kind.map(Kind::name),
            "mailbox": self.mailbox,
            "selections": self.selections,
            "encrypted_store": true,
            "stages": stages,
            "total_ms": ms_of(self.total),
            "cache_builds": self.builds,
            "body_reads": self.body_reads,
            "changed": self.changed,
            "rebuild_ms": ms_of(self.rebuild),
            "rebuild_messages_read": self.rebuild_messages_read,
            "per_selection_ms": ms_of(self.per_selection()),
        })
    }

    pub fn text(&self) -> String {
        let mut out = format!(
            "kind={} mailbox={} selections={} encrypted_store=true\n{:<12} {:>10} {:>10}\n",
            self.kind.map(Kind::name).unwrap_or("-"),
            self.mailbox,
            self.selections,
            "stage",
            "mean_ms",
            "max_ms"
        );
        for (i, name) in STAGES.iter().enumerate() {
            out.push_str(&format!(
                "{:<12} {:>10.3} {:>10.3}\n",
                name,
                ms_of(self.mean(i)),
                ms_of(self.max(i))
            ));
        }
        out.push_str(&format!(
            "total_ms={:.3} per_selection_ms={:.3} cache_builds={} body_reads={}\n",
            ms_of(self.total),
            ms_of(self.per_selection()),
            self.builds,
            self.body_reads
        ));
        if self.changed > 0 {
            out.push_str(&format!(
                "changed={} rebuild_ms={:.3} rebuild_messages_read={}\n",
                self.changed,
                ms_of(self.rebuild),
                self.rebuild_messages_read
            ));
        }
        out
    }
}

fn ms_of(d: Duration) -> f64 {
    (d.as_secs_f64() * 1000.0 * 1000.0).round() / 1000.0
}

struct Offline;

fn imap_like() -> Capabilities {
    Capabilities {
        server_folders: true,
        server_search: true,
        server_flags: true,
        ..Default::default()
    }
}

#[async_trait::async_trait]
impl Backend for Offline {
    fn kind(&self) -> &'static str {
        "offline"
    }

    async fn capabilities(&mut self) -> Result<Capabilities> {
        Ok(imap_like())
    }

    async fn list_folders(&mut self) -> Result<Vec<Folder>> {
        Err(BackendError::Connection("offline".into()))
    }

    async fn set_flags(
        &mut self,
        _folder: &str,
        _uids: &[u32],
        _update: &FlagUpdate,
    ) -> Result<()> {
        Err(BackendError::Connection("offline".into()))
    }
}

fn mailbox_summary(uid: u32, unread: bool) -> MessageSummary {
    MessageSummary {
        uid,
        subject: Some(format!(
            "Newsletter number {uid} about topic{} and offers",
            uid % 97
        )),
        from: vec![Address {
            name: Some(format!("Sender {}", uid % 300)),
            address: format!("s{}@example{}.test", uid % 300, uid % 17),
        }],
        to: vec![Address {
            name: None,
            address: "me@example.test".into(),
        }],
        date: Some(1_700_000_000 + uid as i64),
        message_id: Some(format!("<{uid}@example.test>")),
        flags: Flags {
            seen: !unread && !uid.is_multiple_of(3),
            ..Default::default()
        },
        ..Default::default()
    }
}

fn thread_summary(uid: u32, first: u32) -> MessageSummary {
    let mut m = mailbox_summary(uid, true);
    m.subject = Some(if uid == first {
        "Long running topic".into()
    } else {
        "Re: Long running topic".into()
    });
    if uid > first {
        m.in_reply_to = vec![format!("<{}@example.test>", uid - 1)];
        m.references = (first..uid)
            .map(|u| format!("<{u}@example.test>"))
            .collect();
    }
    m
}

fn headers(uid: u32, content_type: &str) -> String {
    format!(
        "From: Sender {s} <s{s}@example{d}.test>\r\nTo: me@example.test\r\nSubject: Newsletter number {uid}\r\nMessage-ID: <{uid}@example.test>\r\nDate: Tue, 14 Nov 2023 22:13:20 +0000\r\nMIME-Version: 1.0\r\nContent-Type: {content_type}\r\n\r\n",
        s = uid % 300,
        d = uid % 17
    )
}

fn plain_body(uid: u32) -> Vec<u8> {
    let text = format!("Hello number {uid}, here is the news.\r\n").repeat(200);
    format!("{}{text}", headers(uid, "text/plain; charset=utf-8")).into_bytes()
}

fn html_body(uid: u32, rows: usize) -> Vec<u8> {
    let rows: String = (0..rows)
        .map(|n| {
            format!(
                "<tr><td style=\"padding:4px;color:#333\"><a href=\"https://example.test/p/{n}\">Offer {n} for {uid}</a></td><td><img src=\"https://cdn.example.test/i{n}.png\" width=\"40\" height=\"40\"></td><td style=\"font-size:12px\">Some description text for the item number {n} that wraps around</td></tr>"
            )
        })
        .collect();
    let html =
        format!("<html><body><h1>News {uid}</h1><table width=\"600\">{rows}</table></body></html>");
    format!("{}{html}", headers(uid, "text/html; charset=utf-8")).into_bytes()
}

fn attachments_body(uid: u32) -> Vec<u8> {
    let mut out = headers(uid, "multipart/mixed; boundary=\"b\"");
    out.push_str(
        "--b\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nSee the attached files.\r\n",
    );
    for n in 0..40 {
        let data: Vec<u8> = (0..30_000u32)
            .map(|i| (i.wrapping_mul(n + 7) % 251) as u8)
            .collect();
        let encoded = base64::engine::general_purpose::STANDARD.encode(data);
        let wrapped: Vec<&str> = encoded
            .as_bytes()
            .chunks(76)
            .map(|c| std::str::from_utf8(c).unwrap_or_default())
            .collect();
        out.push_str(&format!(
            "--b\r\nContent-Type: application/octet-stream; name=\"file{n}.bin\"\r\nContent-Disposition: attachment; filename=\"file{n}.bin\"\r\nContent-Transfer-Encoding: base64\r\n\r\n{}\r\n",
            wrapped.join("\r\n")
        ));
    }
    out.push_str("--b--\r\n");
    out.into_bytes()
}

fn body_for(kind: Kind, uid: u32, rows: usize) -> Vec<u8> {
    match kind {
        Kind::Plain | Kind::Thread => plain_body(uid),
        Kind::Html => html_body(uid, rows),
        Kind::Attachments => attachments_body(uid),
    }
}

fn build(path: &std::path::Path, plan: &Plan) -> std::result::Result<(), String> {
    let store = Store::create(path, None, Some((PASSWORD, KdfParams::fast())))
        .map_err(|e| format!("{e:?}"))?;
    let mut sink = StoreSink::new(&store, "acct", true);
    let err = |e: BackendError| e.to_string();
    sink.put_folders(&[Folder {
        name: "INBOX".into(),
        delimiter: None,
        role: Some(FolderRole::Inbox),
        selectable: true,
    }])
    .map_err(err)?;
    let top = plan.mailbox;
    let first_open = top - plan.selections + 1;
    let uids: Vec<u32> = (1..=top).collect();
    for batch in uids.chunks(5000) {
        let messages: Vec<_> = batch
            .iter()
            .map(|u| {
                if *u >= first_open {
                    if plan.kind == Kind::Thread {
                        thread_summary(*u, first_open)
                    } else {
                        mailbox_summary(*u, true)
                    }
                } else {
                    mailbox_summary(*u, false)
                }
            })
            .collect();
        sink.put_summaries("INBOX", &messages).map_err(err)?;
    }
    sink.put_token(
        "INBOX",
        &SyncToken {
            uid_validity: 7,
            uid_next: top + 1,
            highest_mod_seq: None,
        },
    )
    .map_err(err)?;
    for uid in first_open..=top {
        sink.put_body("INBOX", uid, &body_for(plan.kind, uid, plan.rows))
            .map_err(err)?;
    }
    Ok(())
}

fn timed<T>(f: impl FnOnce() -> T) -> (T, Duration) {
    let start = Instant::now();
    let out = f();
    (out, start.elapsed())
}

fn wait_settled(real: &RealStore) -> std::result::Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(300);
    while !real.settled() {
        if Instant::now() > deadline {
            return Err("the cache never settled".into());
        }
        std::thread::yield_now();
    }
    Ok(())
}

fn sync_change(
    path: &std::path::Path,
    real: &RealStore,
    changed: u32,
    report: &mut Report,
) -> std::result::Result<(), String> {
    wait_settled(real)?;
    let store = Store::open(path, &[Unlock::Password(PASSWORD)]).map_err(|e| format!("{e:?}"))?;
    let flags: Vec<(u32, Flags)> = (1..=changed)
        .map(|uid| {
            let flags = Flags {
                seen: true,
                flagged: true,
                ..Default::default()
            };
            (uid, flags)
        })
        .collect();
    StoreSink::new(&store, "acct", true)
        .put_flags("INBOX", &flags)
        .map_err(|e| e.to_string())?;
    let before = real.messages_read();
    let started = Instant::now();
    real.request_rebuild();
    wait_settled(real)?;
    report.rebuild = started.elapsed();
    report.rebuild_messages_read = real.messages_read() - before;
    report.changed = changed;
    let flagged = real.counts(&Query::new(ms::Folder::Inbox)).flagged as u32;
    if flagged != changed {
        return Err(format!(
            "{flagged} of {changed} changed messages reached the list"
        ));
    }
    Ok(())
}

pub fn run(plan: &Plan) -> std::result::Result<Report, String> {
    if plan.selections == 0 || plan.selections > plan.mailbox {
        return Err("selections must be between 1 and the mailbox size".into());
    }
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let path = dir.path().join("mail.db");
    build(&path, plan)?;
    let store = Store::open(&path, &[Unlock::Password(PASSWORD)]).map_err(|e| format!("{e:?}"))?;
    let real = RealStore::open(
        store,
        vec![AccountSetup {
            id: "acct".into(),
            name: "bench".into(),
            address: "me@example.test".into(),
            sender: String::new(),
            backend: Box::new(Offline),
        }],
    );
    let mut real = real;
    let query = Query::new(ms::Folder::Inbox);
    let deadline = Instant::now() + Duration::from_secs(300);
    while real.counts(&query).all == 0 || !real.settled() {
        if Instant::now() > deadline {
            return Err("the mailbox never finished loading".into());
        }
        std::thread::yield_now();
    }
    let ids: Vec<MessageId> = if plan.kind == Kind::Thread {
        let head = real
            .list(&query, 0, 1)
            .items
            .first()
            .map(|s| s.id)
            .ok_or("empty mailbox")?;
        real.thread(head)
            .into_iter()
            .map(|t| t.summary.id)
            .collect()
    } else {
        (0..plan.selections as usize)
            .filter_map(|i| real.list(&query, i, 1).items.first().map(|s| s.id))
            .collect()
    };
    let mut report = Report {
        kind: Some(plan.kind),
        mailbox: plan.mailbox,
        selections: ids.len() as u32,
        ..Default::default()
    };
    let walk = Instant::now();
    let builds_before = real.builds();
    for (n, id) in ids.iter().enumerate() {
        let mut s = [Duration::ZERO; STAGES.len()];
        let offset = if plan.kind == Kind::Thread { 0 } else { n };
        let (_, d) = timed(|| real.list(&query, offset, 1));
        s[0] = d;
        let (_, d) = timed(|| real.thread(*id));
        s[1] = d;
        let (first, d) = timed(|| real.get(*id));
        s[2] = d;
        let mut message = first.map_err(|e| format!("{e:?}"))?;
        let started = Instant::now();
        while message.body_state == BodyState::Loading {
            if started.elapsed() > BODY_WAIT {
                return Err("a message body never opened".into());
            }
            std::thread::yield_now();
            message = real.get(*id).map_err(|e| format!("{e:?}"))?;
        }
        s[3] = started.elapsed();
        let (again, d) = timed(|| real.get(*id));
        s[4] = d;
        again.map_err(|e| format!("{e:?}"))?;
        let (raw, d) = timed(|| real.raw(*id));
        s[5] = d;
        raw.map_err(|e| format!("{e:?}"))?;
        if plan.syncing {
            real.request_rebuild();
        }
        let (marked, d) = timed(|| {
            real.set_flags(
                *id,
                FlagChange {
                    unread: Some(false),
                    flagged: None,
                },
            )
        });
        s[6] = d;
        marked.map_err(|e| format!("{e:?}"))?;
        let (_, d) = timed(|| {
            real.counts(&query);
            real.list(&query, offset, 1);
            real.thread(*id);
            real.get(*id)
        });
        s[7] = d;
        if !message.html.is_empty() {
            let key = RenderKey {
                id: id.0,
                width: 900,
                scale_milli: 1000,
                remote: false,
                zoom_milli: 1000,
                dark: false,
            };
            let (_, d) = timed(|| render(&message.html, &key));
            s[8] = d;
        }
        report.samples.push(s);
    }
    report.total = walk.elapsed();
    report.body_reads = real.body_reads();
    report.builds = real.builds() - builds_before;
    if plan.changed > 0 {
        sync_change(&path, &real, plan.changed, &mut report)?;
    }
    Ok(report)
}
