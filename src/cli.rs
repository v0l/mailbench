use crate::accounts::{self, AccountConfig};
use crate::app::{Draft, Reply};
use crate::mailstore::{
    Filter, FlagChange, Folder, MailStore, Message, MessageId, OutAttachment, Outgoing, Query,
    Summary, move_target,
};
use crate::real::RealStore;
use crate::shell::default_data_dir;
use crate::store::{OsKeychain, Store, Unlock};
use clap::{Args, CommandFactory, Parser, Subcommand};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::log as applog;

#[derive(Parser, Debug)]
#[command(
    name = "mailbench",
    version,
    about = "A keyboard-first desktop mail client. Without a subcommand it opens the window."
)]
pub struct Cli {
    #[arg(long, global = true, hide = true)]
    pub demo: bool,
    #[arg(long, help = "Start without raising the window, as at login")]
    pub background: bool,
    #[arg(
        long,
        global = true,
        help = "Only use this account (id, name or address)"
    )]
    pub account: Option<String>,
    #[arg(value_name = "MAILTO", help = "Open the composer from a mailto: link")]
    pub mailto: Option<crate::mailto::Mailto>,
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    Accounts(JsonFlag),
    Folders(JsonFlag),
    List(ListArgs),
    Read(ReadArgs),
    Search(SearchArgs),
    Send(SendArgs),
    Sync,
    Archive(Ids),
    #[command(about = "Move to trash, or with --forever remove what is already in trash")]
    Delete(DeleteArgs),
    #[command(name = "move", about = "Move messages into a folder")]
    Move(MoveArgs),
    #[command(
        name = "save-attachments",
        about = "Write the attachments of a message to files"
    )]
    SaveAttachments(SaveArgs),
    Flag(Ids),
    #[command(name = "mark-read")]
    MarkRead(Ids),
    Unread(Ids),
    Snooze(SnoozeArgs),
    #[command(name = "mark-all-read")]
    MarkAllRead(FolderArg),
    #[command(subcommand)]
    Keys(KeysCmd),
    Decrypt(DecryptArgs),
    #[command(name = "verify-smime")]
    VerifySmime(VerifyArgs),
    #[command(subcommand)]
    Mcp(McpCmd),
    #[command(subcommand)]
    Log(LogCmd),
    #[command(subcommand)]
    Config(ConfigCmd),
    #[command(subcommand)]
    Contacts(ContactsCmd),

    #[command(subcommand)]
    Rules(RulesCmd),
    #[command(
        subcommand,
        about = "Copy accounts, settings and mail to another machine"
    )]
    Share(crate::share_cli::ShareCmd),
    Junk(Ids),
    NotJunk(Ids),

    Drafts(JsonFlag),
    #[command(name = "bench-select")]
    BenchSelect(BenchSelectArgs),
}

#[derive(Args, Debug)]
pub struct BenchSelectArgs {
    #[arg(long, default_value = "plain")]
    pub kind: String,
    #[arg(long, default_value_t = 20000)]
    pub mailbox: u32,
    #[arg(long, default_value_t = 30)]
    pub selections: u32,
    #[arg(long, default_value_t = 1500)]
    pub rows: usize,
    #[arg(long)]
    pub syncing: bool,
    #[arg(long, default_value_t = 0)]
    pub changed: u32,
    #[arg(long)]
    pub json: bool,
    #[arg(long)]
    pub log: bool,
}

#[derive(Subcommand, Debug)]
pub enum LogCmd {
    Path,
    Tail(TailArgs),
    SinceCrash,
    Export(ExportArgs),
    Level(LevelArgs),
}

#[derive(Args, Debug)]
pub struct TailArgs {
    #[arg(long, default_value_t = 40)]
    pub lines: usize,
}

#[derive(Args, Debug)]
pub struct ExportArgs {
    #[arg(value_name = "FILE")]
    pub dest: PathBuf,
}

#[derive(Args, Debug)]
pub struct LevelArgs {
    pub level: String,
}

#[derive(Subcommand, Debug)]
pub enum RulesCmd {
    List(JsonFlag),
    Add(RuleArgs),
    Remove { id: u32 },
}

#[derive(Args, Debug)]
pub struct RuleArgs {
    #[arg(long)]
    from: Option<String>,
    #[arg(long)]
    to: Option<String>,
    #[arg(long)]
    subject: Option<String>,
    #[arg(long = "move", value_name = "FOLDER")]
    move_to: Option<String>,
    #[arg(long)]
    flag: bool,
    #[arg(long)]
    mark_read: bool,
}

fn rules_cmd(c: &RulesCmd) -> Res<()> {
    let store = open_store()?;
    match c {
        RulesCmd::List(f) => {
            let rules = crate::rules::load(&store);
            if f.json {
                print_json(&json!(rules));
                return Ok(());
            }
            for r in rules {
                let mut parts = vec![r.id.to_string()];
                for (name, value) in [("from", &r.from), ("to", &r.to), ("subject", &r.subject)] {
                    if let Some(v) = value {
                        parts.push(format!("{name}={v:?}"));
                    }
                }
                parts.push("then".into());
                if let Some(to) = &r.move_to {
                    parts.push(format!("move={to:?}"));
                }
                if r.flag {
                    parts.push("flag".into());
                }
                if r.mark_read {
                    parts.push("mark-read".into());
                }
                println!("{}", parts.join(" "));
            }
        }
        RulesCmd::Add(a) => {
            let id = crate::rules::add(
                &store,
                crate::rules::Rule {
                    id: 0,
                    from: a.from.clone(),
                    to: a.to.clone(),
                    subject: a.subject.clone(),
                    move_to: a.move_to.clone(),
                    flag: a.flag,
                    mark_read: a.mark_read,
                },
            )?;
            println!("added rule {id}");
        }
        RulesCmd::Remove { id } => {
            crate::rules::remove(&store, *id)?;
            println!("removed rule {id}");
        }
    }
    Ok(())
}

#[derive(Subcommand, Debug)]
pub enum ConfigCmd {
    Get(GetArgs),
    Set(SetArgs),
    Export(ExportArgs),
    Import(ImportArgs),
}

#[derive(Subcommand, Debug)]
pub enum ContactsCmd {
    #[command(about = "Import the address books of a Thunderbird profile folder")]
    Import(ContactsImportArgs),
}

#[derive(Args, Debug)]
pub struct ContactsImportArgs {
    pub profile: PathBuf,
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug)]
pub struct GetArgs {
    pub key: Option<String>,
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug)]
pub struct ImportArgs {
    pub file: PathBuf,
}

#[derive(Args, Debug)]
pub struct SetArgs {
    pub key: String,
    pub value: String,
}

#[derive(Subcommand, Debug)]
pub enum McpCmd {
    Serve(ServeArgs),
    Token(TokenArgs),
    Allow(AllowArgs),
    Status,
    Audit(AuditArgs),
}

#[derive(Args, Debug)]
pub struct AuditArgs {
    #[arg(
        long,
        default_value_t = 0,
        help = "Only rows at or after this unix time"
    )]
    pub since: i64,
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug)]
pub struct AllowArgs {
    pub account: String,
    #[arg(long, help = "Also let agents send from this account without asking")]
    pub send: bool,
    #[arg(long, help = "Stop agents seeing this account")]
    pub off: bool,
}

#[derive(Args, Debug)]
pub struct ServeArgs {
    #[arg(long, default_value_t = crate::mcp::DEFAULT_PORT)]
    pub port: u16,
    #[arg(
        long,
        default_value = "127.0.0.1",
        help = "Only 127.0.0.1 and ::1 are accepted"
    )]
    pub bind: String,
}

#[derive(Args, Debug)]
pub struct TokenArgs {
    #[arg(
        long,
        help = "Replace the token; clients using the old one stop working"
    )]
    pub rotate: bool,
}

#[derive(Subcommand, Debug)]
pub enum KeysCmd {
    List,
    #[command(name = "import-pgp")]
    ImportPgp {
        file: PathBuf,
    },
    #[command(name = "import-p12")]
    ImportP12 {
        file: PathBuf,
    },
    Remove {
        kind: String,
        id: String,
    },
}

#[derive(Args, Debug)]
pub struct DecryptArgs {
    pub file: PathBuf,
    #[arg(long, help = "Treat the file as S/MIME instead of PGP")]
    pub smime: bool,
}

#[derive(Args, Debug)]
pub struct VerifyArgs {
    pub file: PathBuf,
}

#[derive(Args, Debug)]
pub struct SnoozeArgs {
    #[arg(required = true)]
    pub ids: Vec<String>,
    #[arg(long, help = "Hours until the mail returns to the inbox")]
    pub hours: f64,
}

#[derive(Args, Debug)]
pub struct FolderArg {
    #[arg(long, default_value = "inbox")]
    pub folder: String,
}

#[derive(Args, Debug)]
pub struct JsonFlag {
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug)]
pub struct ListArgs {
    #[arg(long, default_value = "inbox")]
    pub folder: String,
    #[arg(long)]
    pub unread: bool,
    #[arg(long, default_value_t = 50)]
    pub limit: usize,
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug)]
pub struct ReadArgs {
    pub id: String,
    #[arg(long, conflicts_with_all = ["text", "json"])]
    pub raw: bool,
    #[arg(long, conflicts_with = "json")]
    pub text: bool,
    #[arg(long)]
    pub json: bool,
    #[arg(long, value_name = "FILE", conflicts_with_all = ["raw", "text", "json"])]
    pub png: Option<std::path::PathBuf>,
    #[arg(long, default_value_t = 900, requires = "png")]
    pub width: u32,
}

#[derive(Args, Debug)]
pub struct SearchArgs {
    pub query: String,
    #[arg(long, default_value_t = 50)]
    pub limit: usize,
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug)]
pub struct SendArgs {
    #[arg(long, required_unless_present_any = ["reply", "reply_all"])]
    pub to: Vec<String>,
    #[arg(long)]
    pub cc: Vec<String>,
    #[arg(long, required_unless_present_any = ["reply", "reply_all", "forward"])]
    pub subject: Option<String>,
    #[arg(
        long,
        value_name = "ID",
        conflicts_with_all = ["reply_all", "forward"],
        help = "Reply to the sender of a message"
    )]
    pub reply: Option<String>,
    #[arg(
        long,
        value_name = "ID",
        conflicts_with = "forward",
        help = "Reply to everyone on a message"
    )]
    pub reply_all: Option<String>,
    #[arg(
        long,
        value_name = "ID",
        help = "Forward a message with its attachments"
    )]
    pub forward: Option<String>,
    #[arg(
        long,
        value_name = "FILE",
        help = "Body from a file, or - for standard input"
    )]
    pub body_file: Option<String>,
    #[arg(long)]
    pub attach: Vec<PathBuf>,
    #[arg(long, help = "Show what would be sent and send nothing")]
    pub dry_run: bool,
}

#[derive(Args, Debug)]
pub struct DeleteArgs {
    #[arg(required = true)]
    pub ids: Vec<String>,
    #[arg(long, help = "Delete for good; only for messages in trash")]
    pub forever: bool,
}

#[derive(Args, Debug)]
pub struct MoveArgs {
    #[arg(required = true)]
    pub ids: Vec<String>,
    #[arg(long, help = "inbox, archive, trash, junk or a folder of the account")]
    pub to: String,
}

#[derive(Args, Debug)]
pub struct SaveArgs {
    pub id: String,
    #[arg(
        long,
        default_value = ".",
        help = "Folder to write into; existing files are kept"
    )]
    pub dir: PathBuf,
}

#[derive(Args, Debug)]
pub struct Ids {
    #[arg(required = true)]
    pub ids: Vec<String>,
}

type Res<T> = Result<T, String>;

const SETTLE: Duration = Duration::from_secs(120);

fn until(timeout: Duration, mut cond: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while !cond() {
        if Instant::now() > deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    true
}

fn prompt_password() -> Res<String> {
    if let Ok(p) = std::env::var("MAILBENCH_PASSWORD") {
        return Ok(p);
    }
    rpassword::prompt_password("Password: ")
        .map_err(|e| format!("could not read the password: {e}"))
}

fn open_store() -> Res<Store> {
    let db = default_data_dir().join("mail.db");
    if !db.exists() {
        return Err(format!(
            "no data file at {}; open the app once to set it up",
            db.display()
        ));
    }
    let store = unlock_store(&db)?;
    applog::apply_settings(&store);
    Ok(store)
}

fn unlock_store(db: &std::path::Path) -> Res<Store> {
    let methods = Store::methods(db).map_err(|e| format!("could not read the data file: {e:?}"))?;
    if methods.keychain {
        if let Ok(store) = Store::open(db, &[Unlock::Keychain(&OsKeychain)]) {
            return Ok(store);
        }
        if !methods.password {
            return Err(
                "the system keychain did not unlock the data and there is no password".into(),
            );
        }
    }
    let password = prompt_password()?;
    Store::open(db, &[Unlock::Password(&password)]).map_err(|e| format!("could not unlock: {e:?}"))
}

fn chosen(store: &Store, wanted: &Option<String>) -> Res<Vec<AccountConfig>> {
    let all = accounts::mail_accounts(store);
    if all.is_empty() {
        return Err("no accounts; add one in the app".into());
    }
    let Some(w) = wanted else { return Ok(all) };
    let w = w.to_lowercase();
    let found: Vec<_> = all
        .into_iter()
        .filter(|c| {
            c.id.to_lowercase() == w || c.name.to_lowercase() == w || c.address.to_lowercase() == w
        })
        .collect();
    if found.is_empty() {
        Err(format!("no account matches {w}"))
    } else {
        Ok(found)
    }
}

struct Session {
    real: RealStore,
}

fn session(cli: &Cli) -> Res<Session> {
    let store = open_store()?;
    let configs = chosen(&store, &cli.account)?;
    let setups: Vec<_> = configs
        .iter()
        .filter_map(|c| accounts::setup_for(c, &store).ok())
        .collect();
    let clone = store.try_clone().map_err(|e| format!("{e:?}"))?;
    let real = RealStore::open(clone, setups);
    real.set_send_hold(Duration::ZERO);
    if !until(SETTLE, || real.settled()) {
        return Err("timed out waiting for the first sync".into());
    }
    for a in real.accounts() {
        if let Some(d) = a.detail {
            log::warn!("account sync: {}", scrub(&d, &typed_values()));
            eprintln!("warning: {}: {d}", a.address);
        }
    }
    Ok(Session { real })
}

fn parse_id(text: &str) -> Res<MessageId> {
    u64::from_str_radix(text.trim_start_matches("0x"), 16)
        .map(MessageId)
        .map_err(|_| format!("{text} is not a message id"))
}

fn folder_query(name: &str, unread: bool) -> Query {
    let known = Folder::UNIFIED
        .iter()
        .chain(std::iter::once(&Folder::Snoozed))
        .find(|f| f.name() == name.to_lowercase());
    let filter = if unread { Filter::Unread } else { Filter::All };
    match known {
        Some(f) => Query {
            folder: f.clone(),
            filter,
            text: String::new(),
            account: None,
        },
        None => Query {
            folder: Folder::Inbox,
            filter,
            text: format!("in:{name}"),
            account: None,
        },
    }
}

fn id_text(id: MessageId) -> String {
    format!("{:x}", id.0)
}

fn summary_json(s: &Summary) -> Value {
    json!({
        "id": id_text(s.id),
        "from": s.from,
        "subject": s.subject,
        "when": s.when,
        "unread": s.unread,
        "flagged": s.flagged,
        "attachments": s.attachments,
        "account": s.account,
        "thread": s.thread,
    })
}

fn print_json(v: &Value) {
    println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
}

fn print_summaries(items: &[Summary], json: bool) {
    if json {
        print_json(&Value::Array(items.iter().map(summary_json).collect()));
        return;
    }
    for s in items {
        let flags = format!(
            "{}{}{}",
            if s.unread { "N" } else { "-" },
            if s.flagged { "F" } else { "-" },
            if s.attachments { "A" } else { "-" }
        );
        println!(
            "{}\t{}\t{}\t{}\t{}",
            id_text(s.id),
            flags,
            s.when,
            s.from,
            s.subject
        );
    }
}

fn accounts_cmd(cli: &Cli, json: bool) -> Res<()> {
    let store = open_store()?;
    let configs = chosen(&store, &cli.account)?;
    if json {
        print_json(&Value::Array(
            configs
                .iter()
                .map(|c| json!({"id": c.id, "name": c.name, "address": c.address, "imap": c.imap.host, "smtp": c.smtp.host}))
                .collect(),
        ));
    } else {
        for c in &configs {
            println!("{}\t{}\t{}", c.id, c.name, c.address);
        }
    }
    Ok(())
}

fn folders_cmd(cli: &Cli, json: bool) -> Res<()> {
    let s = session(cli)?;
    let tree = s.real.tree();
    if json {
        print_json(&Value::Array(
            tree.iter()
                .map(|t| json!({"account": t.account, "path": t.path, "unread": t.unread, "total": t.total}))
                .collect(),
        ));
    } else {
        for t in &tree {
            println!("{}\t{}\t{}\t{}", t.account, t.path, t.unread, t.total);
        }
    }
    Ok(())
}

fn list_cmd(cli: &Cli, a: &ListArgs) -> Res<()> {
    let s = session(cli)?;
    let q = folder_query(&a.folder, a.unread);
    let first = s.real.list(&q, 0, a.limit);
    until(Duration::from_secs(20), || !s.real.searching(&q));
    let page = if q.text.is_empty() {
        first
    } else {
        s.real.list(&q, 0, a.limit)
    };
    print_summaries(&page.items, a.json);
    Ok(())
}

fn search_cmd(cli: &Cli, a: &SearchArgs) -> Res<()> {
    let s = session(cli)?;
    let folders: Vec<Folder> = if a.query.contains("in:") {
        vec![Folder::Inbox]
    } else {
        Folder::UNIFIED.to_vec()
    };
    let queries: Vec<Query> = folders
        .into_iter()
        .map(|folder| Query {
            folder,
            filter: Filter::All,
            text: a.query.clone(),
            account: None,
        })
        .collect();
    s.real.list(&queries[0], 0, a.limit);
    until(Duration::from_secs(20), || !s.real.searching(&queries[0]));
    let mut seen = std::collections::HashSet::new();
    let mut items = Vec::new();
    for q in &queries {
        for item in s.real.list(q, 0, a.limit).items {
            if seen.insert(item.id) {
                items.push(item);
            }
        }
    }
    items.truncate(a.limit);
    print_summaries(&items, a.json);
    Ok(())
}

fn loaded(real: &RealStore, id: MessageId, text: &str) -> Res<Message> {
    let mut message = real.get(id).map_err(|_| format!("no message {text}"))?;
    until(Duration::from_secs(30), || {
        message = real.get(id).unwrap_or(message.clone());
        message.body_state != crate::mailstore::BodyState::Loading
    });
    if message.body_state != crate::mailstore::BodyState::Ready {
        return Err("the message body could not be fetched".into());
    }
    Ok(message)
}

fn read_cmd(cli: &Cli, a: &ReadArgs) -> Res<()> {
    let s = session(cli)?;
    let id = parse_id(&a.id)?;
    if a.raw {
        s.real.get(id).map_err(|_| format!("no message {}", a.id))?;
        let mut raw = None;
        until(Duration::from_secs(30), || {
            let _ = s.real.get(id);
            raw = s.real.raw(id).ok().flatten();
            raw.is_some()
        });
        let raw = raw.ok_or("the message body could not be fetched")?;
        std::io::stdout()
            .write_all(&raw)
            .map_err(|e| e.to_string())?;
        return Ok(());
    }
    let message = loaded(&s.real, id, &a.id)?;
    if let Some(path) = &a.png {
        if message.html.is_empty() {
            return Err(format!("message {} has no HTML part", a.id));
        }
        let page = crate::htmlview::page_image(&message.html, a.width)
            .ok_or("the page could not be painted")?;
        page.save_with_format(path, image::ImageFormat::Png)
            .map_err(|e| e.to_string())?;
        println!(
            "html_bytes={} page={}x{} file={}",
            message.html.html.len(),
            page.width(),
            page.height(),
            path.display()
        );
        return Ok(());
    }
    let body = message.paragraphs.join("\n\n");
    if a.json {
        print_json(&json!({
            "id": id_text(id),
            "from": message.summary.from,
            "from_address": message.from_address,
            "to": message.to,
            "cc": message.cc,
            "subject": message.summary.subject,
            "sent": message.sent,
            "folder": message.folder.name(),
            "unread": message.summary.unread,
            "flagged": message.summary.flagged,
            "message_id": message.message_id,
            "attachments": message.attachments.iter().map(|x| json!({"name": x.name, "size": x.size, "mime": x.mime})).collect::<Vec<_>>(),
            "body": body,
            "quoted": message.quoted,
        }));
        return Ok(());
    }
    if !a.text {
        println!("From: {} <{}>", message.summary.from, message.from_address);
        println!("To: {}", message.to.join(", "));
        if !message.cc.is_empty() {
            println!("Cc: {}", message.cc.join(", "));
        }
        println!("Date: {}", message.sent);
        println!("Subject: {}", message.summary.subject);
        for x in &message.attachments {
            println!("Attachment: {} ({}, {})", x.name, x.mime, x.size);
        }
        println!();
    }
    println!("{body}");
    Ok(())
}

fn read_body(source: &Option<String>) -> Res<String> {
    match source.as_deref() {
        None => Ok(String::new()),
        Some("-") => {
            let mut text = String::new();
            std::io::stdin()
                .read_to_string(&mut text)
                .map_err(|e| e.to_string())?;
            Ok(text)
        }
        Some(path) => std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}")),
    }
}

impl SendArgs {
    fn original(&self) -> Option<(&str, Reply)> {
        [
            (&self.reply, Reply::One),
            (&self.reply_all, Reply::All),
            (&self.forward, Reply::Forward),
        ]
        .into_iter()
        .find_map(|(id, mode)| id.as_deref().map(|id| (id, mode)))
    }
}

fn answer(real: &RealStore, text: &str, mode: Reply) -> Res<Outgoing> {
    let message = loaded(real, parse_id(text)?, text)?;
    let accounts = real.accounts();
    let own: Vec<String> = accounts.iter().map(|a| a.address.clone()).collect();
    let signature = accounts
        .get(message.summary.account)
        .map(|a| a.signature.clone())
        .unwrap_or_default();
    let attachments = if mode == Reply::Forward && !message.attachments.is_empty() {
        real.attachments(message.summary.id)
            .map_err(|e| e.to_string())?
            .into_iter()
            .map(OutAttachment::from)
            .collect()
    } else {
        Vec::new()
    };
    Ok(Draft::reply(&message, mode, &signature, &own, attachments, None).outgoing())
}

fn send_cmd(cli: &Cli, a: &SendArgs) -> Res<()> {
    let typed = read_body(&a.body_file)?;
    let store = open_store()?;
    let configs = chosen(&store, &cli.account)?;
    drop(store);
    let mut opened = None;
    let (config, mut message) = match a.original() {
        None => {
            if configs.len() > 1 && cli.account.is_none() {
                eprintln!(
                    "note: sending from {}; pick another with --account",
                    configs[0].address
                );
            }
            let message = Outgoing {
                body: typed,
                ..Default::default()
            };
            (&configs[0], message)
        }
        Some((id, mode)) => {
            let s = session(cli)?;
            let mut message = answer(&s.real, id, mode)?;
            message.body = format!("{}{}", typed.trim_end(), message.body);
            let address = s
                .real
                .accounts()
                .get(message.account)
                .map(|x| x.address.clone())
                .ok_or("the account of that message is gone")?;
            let config = configs
                .iter()
                .find(|c| c.address == address)
                .ok_or_else(|| format!("no account for {address}"))?;
            opened = Some(s.real);
            (config, message)
        }
    };
    if !a.to.is_empty() {
        message.to = a.to.join(", ");
    }
    if !a.cc.is_empty() {
        message.cc = Draft::recipients(&message.cc, &a.cc.join(", "));
    }
    if let Some(subject) = &a.subject {
        message.subject = subject.clone();
    }
    for path in &a.attach {
        let data = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "attachment".into());
        message.attachments.push(OutAttachment {
            name,
            mime: "application/octet-stream".into(),
            data,
            cid: None,
        });
    }
    let from = config.address.clone();
    if matches!(
        config.credential,
        accounts::Credential::Nostr { .. } | accounts::Credential::NostrBunker { .. }
    ) && !message.attachments.is_empty()
    {
        return Err("nostr accounts cannot send attachments yet".into());
    }
    if a.dry_run {
        println!(
            "From: {from}\nTo: {}\nSubject: {}\nAttachments: {}\nBytes: {}",
            message.to,
            message.subject,
            message.attachments.len(),
            message.body.len()
        );
        return Ok(());
    }
    let mut real = match opened {
        Some(real) => real,
        None => {
            session(&Cli {
                demo: false,
                background: false,
                account: Some(config.id.clone()),
                mailto: None,
                command: None,
            })?
            .real
        }
    };
    real.append(Folder::Sent, message)
        .map_err(|e| e.to_string())?;
    if !until(SETTLE, || real.pending() == 0) {
        return Err("the message is queued but the server did not take it; it will go out next time the app or the CLI syncs".into());
    }
    println!("sent from {from}");
    Ok(())
}

fn save_cmd(cli: &Cli, a: &SaveArgs) -> Res<()> {
    let s = session(cli)?;
    let message = loaded(&s.real, parse_id(&a.id)?, &a.id)?;
    if message.attachments.is_empty() {
        return Err(format!("{} has no attachments", a.id));
    }
    let items = s
        .real
        .attachments(message.summary.id)
        .map_err(|e| e.to_string())?;
    let names = crate::attach::unique_names(&items);
    PRIVATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .extend(names.clone());
    let paths: Vec<PathBuf> = names.iter().map(|name| a.dir.join(name)).collect();
    if let Some(taken) = paths.iter().find(|p| p.exists()) {
        return Err(format!("{} already exists", taken.display()));
    }
    std::fs::create_dir_all(&a.dir).map_err(|e| format!("{}: {e}", a.dir.display()))?;
    for (path, item) in paths.iter().zip(&items) {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .and_then(|mut file| file.write_all(&item.data))
            .map_err(|e| format!("{}: {e}", path.display()))?;
        println!("{}", path.display());
    }
    Ok(())
}

fn change_cmd(
    cli: &Cli,
    ids: &[String],
    apply: impl Fn(&mut RealStore, &[MessageId]) -> Result<(), crate::mailstore::StoreError>,
) -> Res<()> {
    let mut s = session(cli)?;
    let parsed = ids.iter().map(|t| parse_id(t)).collect::<Res<Vec<_>>>()?;
    apply(&mut s.real, &parsed).map_err(|e| format!("{e:?}"))?;
    sent_to_server(&s.real)
}

fn sent_to_server(real: &RealStore) -> Res<()> {
    if !until(SETTLE, || real.pending() == 0) {
        return Err("changes are queued but the server did not take them yet".into());
    }
    Ok(())
}

fn found(real: &RealStore, ids: &[String]) -> Res<Vec<Message>> {
    ids.iter()
        .map(|t| {
            real.get(parse_id(t)?)
                .map_err(|_| format!("no message {t}"))
        })
        .collect()
}

fn delete_cmd(cli: &Cli, a: &DeleteArgs) -> Res<()> {
    let mut s = session(cli)?;
    let messages = found(&s.real, &a.ids)?;
    for (m, text) in messages.iter().zip(&a.ids) {
        match (a.forever, m.folder == Folder::Trash) {
            (true, false) => return Err(format!("{text} is not in trash; delete it first")),
            (false, true) => {
                return Err(format!(
                    "{text} is already in trash; add --forever to delete it for good"
                ));
            }
            _ => {}
        }
    }
    let ids: Vec<MessageId> = messages.iter().map(|m| m.summary.id).collect();
    let done = if a.forever {
        s.real.delete_forever(&ids)
    } else {
        s.real.bulk_move(&ids, Folder::Trash)
    };
    done.map_err(|e| e.to_string())?;
    sent_to_server(&s.real)
}

fn move_cmd(cli: &Cli, ids: &[String], to: &str) -> Res<()> {
    let mut s = session(cli)?;
    let tree = s.real.tree();
    let moves = found(&s.real, ids)?
        .iter()
        .map(|m| Ok((m.summary.id, move_target(&tree, m.summary.account, to)?)))
        .collect::<Res<Vec<_>>>()?;
    for (id, folder) in moves {
        s.real.move_to(id, folder).map_err(|e| e.to_string())?;
    }
    sent_to_server(&s.real)
}

fn flags(unread: Option<bool>, flagged: Option<bool>) -> FlagChange {
    FlagChange { unread, flagged }
}

fn mark_all_read_cmd(cli: &Cli, folder: &str) -> Res<()> {
    let mut s = session(cli)?;
    let q = folder_query(folder, false);
    let done = s
        .real
        .mark_all_read(&q.folder)
        .map_err(|e| format!("{e:?}"))?;
    if !until(SETTLE, || s.real.pending() == 0) {
        return Err("changes are queued but the server did not take them yet".into());
    }
    println!("marked {} read", done.len());
    Ok(())
}

fn secret_prompt(what: &str, env: &str) -> Res<String> {
    if let Ok(p) = std::env::var(env) {
        return Ok(p);
    }
    rpassword::prompt_password(format!("{what}: ")).map_err(|e| e.to_string())
}

fn keys_cmd(k: &KeysCmd) -> Res<()> {
    use crate::crypt;
    let store = open_store()?;
    let e = |e: crypt::CryptError| e.to_string();
    match k {
        KeysCmd::List => {
            for i in crypt::list_keys(&store).map_err(e)? {
                println!("{}\t{}\t{}", i.kind, i.id, i.label);
            }
        }
        KeysCmd::ImportPgp { file } => {
            let data = std::fs::read(file).map_err(|x| format!("{}: {x}", file.display()))?;
            let i = crypt::import_pgp(
                &store,
                &data,
                &std::env::var("MAILBENCH_PGP_PASSPHRASE").unwrap_or_default(),
            )
            .map_err(e)?;
            println!("imported {} {}", i.id, i.label);
        }
        KeysCmd::ImportP12 { file } => {
            let data = std::fs::read(file).map_err(|x| format!("{}: {x}", file.display()))?;
            let pw = secret_prompt("PKCS#12 password", "MAILBENCH_P12_PASSWORD")?;
            let i = crypt::import_pkcs12(&store, &data, &pw).map_err(e)?;
            println!("imported {} {}", i.id, i.label);
        }
        KeysCmd::Remove { kind, id } => {
            let kind = match kind.as_str() {
                "pgp" => crypt::PGP_KIND,
                "smime" => crypt::SMIME_KIND,
                other => return Err(format!("unknown key kind {other}, use pgp or smime")),
            };
            crypt::remove_key(&store, kind, id).map_err(e)?;
        }
    }
    Ok(())
}

fn decrypt_cmd(a: &DecryptArgs) -> Res<()> {
    use crate::crypt;
    let store = open_store()?;
    let data = std::fs::read(&a.file).map_err(|x| format!("{}: {x}", a.file.display()))?;
    let plain = if a.smime {
        crypt::smime_decrypt(&store, &data).map_err(|e| e.to_string())?
    } else {
        let pass = std::env::var("MAILBENCH_PGP_PASSPHRASE").unwrap_or_default();
        crypt::pgp_decrypt(&store, &data, &pass)
            .map_err(|e| e.to_string())?
            .plain
    };
    std::io::stdout()
        .write_all(&plain)
        .map_err(|e| e.to_string())
}

fn verify_cmd(a: &VerifyArgs) -> Res<()> {
    use crate::crypt::{self, SmimeState};
    let data = std::fs::read(&a.file).map_err(|x| format!("{}: {x}", a.file.display()))?;
    let v = crypt::smime_verify_default(&data).map_err(|e| e.to_string())?;
    match &v.state {
        SmimeState::Trusted => println!("signature valid, signer trusted"),
        SmimeState::Untrusted(why) => println!("signature valid, signer not trusted: {why}"),
        SmimeState::BadSignature(why) => println!("signature invalid: {why}"),
    }
    if let Some(s) = &v.signer {
        println!(
            "Signer: {}\nIssuer: {}\nEmail: {}\nSHA-256: {}\nValid: {} to {}{}",
            s.subject,
            s.issuer,
            s.emails.join(", "),
            s.fingerprint,
            s.not_before,
            s.not_after,
            if s.expired { " (expired)" } else { "" }
        );
    }
    match v.state {
        SmimeState::BadSignature(_) => Err("verification failed".into()),
        _ => Ok(()),
    }
}

fn mcp_token_cmd(a: &TokenArgs) -> Res<()> {
    let store = open_store()?;
    let token = if a.rotate {
        crate::mcp::token::rotate(&store)?
    } else {
        crate::mcp::token::load_or_create(&store)?.0
    };
    println!("{token}");
    Ok(())
}

fn mcp_serve_cmd(a: &ServeArgs) -> Res<()> {
    crate::mcp::ensure_loopback(&a.bind)?;
    let store = open_store()?;
    let dir = default_data_dir();
    let (token, fresh) = crate::mcp::token::load_or_create(&store)?;
    if fresh {
        eprintln!("new access token: {token}");
    }
    let port = if a.port == crate::mcp::DEFAULT_PORT {
        None
    } else {
        Some(a.port)
    };
    applog::start_run(&dir);
    applog::start_resource_log(crate::real::sync_interval());
    let running = crate::mcp::runner::start(&store, &dir, port, true)?;
    for addr in &running.server.addrs {
        eprintln!("listening on http://{addr}/mcp");
    }
    let prefs = crate::mcp::prefs::load(&store);
    if prefs.allowed.is_empty() {
        eprintln!("no accounts are allowed for agents yet: tick them in Settings > agents");
    }
    loop {
        std::thread::sleep(Duration::from_secs(3600));
    }
}

fn mcp_allow_cmd(cli: &Cli, a: &AllowArgs) -> Res<()> {
    let store = open_store()?;
    let wanted = Some(a.account.clone());
    let configs = chosen(&store, &wanted.or_else(|| cli.account.clone()))?;
    let mut prefs = crate::mcp::prefs::load(&store);
    for c in &configs {
        prefs.set_allowed(&c.id, !a.off);
        if !a.off {
            prefs.set_send(&c.id, a.send);
        }
    }
    crate::mcp::prefs::save(&store, &prefs)?;
    mcp_status_cmd()
}

fn mcp_audit_cmd(a: &AuditArgs) -> Res<()> {
    let store = open_store()?;
    crate::mcp::audit::import_legacy(&store, &default_data_dir())?;
    let rows = crate::mcp::audit::entries(&store, a.since);
    if a.json {
        print_json(&Value::Array(rows));
        return Ok(());
    }
    for r in &rows {
        let recipients = r["recipients"]
            .as_array()
            .map(|l| {
                l.iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(",")
            })
            .unwrap_or_default();
        println!(
            "{}\t{}\t{}\t{}\t{}\t{}",
            r["time"].as_str().unwrap_or_default(),
            r["tool"].as_str().unwrap_or_default(),
            r["account"].as_str().unwrap_or_default(),
            recipients,
            r["subject"].as_str().unwrap_or_default(),
            r["result"].as_str().unwrap_or_default()
        );
    }
    Ok(())
}

fn mcp_status_cmd() -> Res<()> {
    let store = open_store()?;
    let prefs = crate::mcp::prefs::load(&store);
    println!("port {}", prefs.port);
    for c in accounts::load_all(&store) {
        println!(
            "{}\t{}\tagents {}\tsend {}",
            c.id,
            c.address,
            if prefs.allows(&c.id) {
                "allowed"
            } else {
                "not allowed"
            },
            if prefs.may_send(&c.id, c.is_nostr()) {
                "without asking"
            } else {
                "asks first"
            }
        );
    }
    Ok(())
}

fn log_path_cmd() -> Res<()> {
    println!("{}", applog::path_in(&default_data_dir()).display());
    Ok(())
}

fn log_key(store: &Store) -> Res<[u8; 32]> {
    applog::store_key(store)
}

fn log_tail_cmd(a: &TailArgs) -> Res<()> {
    let store = open_store()?;
    let key = log_key(&store)?;
    let dir = default_data_dir();
    let read = applog::tail(&dir, &key, a.lines).map_err(|e| e.to_string())?;
    report_skipped(&read);
    for line in read.lines {
        println!("{line}");
    }
    Ok(())
}

fn log_since_crash_cmd() -> Res<()> {
    let store = open_store()?;
    let key = log_key(&store)?;
    let read = applog::since_crash(&default_data_dir(), &key).map_err(|e| e.to_string())?;
    report_skipped(&read);
    if read.lines.is_empty() {
        println!("no panic and no unclean exit on record");
    }
    for line in read.lines {
        println!("{line}");
    }
    Ok(())
}

fn report_skipped(read: &applog::Tail) {
    for skipped in &read.skipped {
        eprintln!("warning: {skipped}");
    }
}

fn log_export_cmd(a: &ExportArgs) -> Res<()> {
    let store = open_store()?;
    let key = log_key(&store)?;
    let dir = default_data_dir();
    let read = applog::export(&dir, &a.dest, &key).map_err(|e| e.to_string())?;
    report_skipped(&read);
    println!(
        "{} lines written to {}",
        read.lines.len(),
        a.dest.display()
    );
    Ok(())
}

fn log_level_cmd(a: &LevelArgs) -> Res<()> {
    let level = applog::level_from_name(&a.level).ok_or_else(|| {
        format!(
            "unknown level {}, use {}",
            a.level,
            applog::LEVELS.join(", ")
        )
    })?;
    let store = open_store()?;
    applog::save_level(&store, level).map_err(|e| format!("could not save the level: {e}"))?;
    println!(
        "level {} saved; it applies from the next start",
        applog::level_name(level)
    );
    Ok(())
}

fn log_cmd(c: &LogCmd) -> Res<()> {
    match c {
        LogCmd::Path => log_path_cmd(),
        LogCmd::Tail(a) => log_tail_cmd(a),
        LogCmd::SinceCrash => log_since_crash_cmd(),
        LogCmd::Export(a) => log_export_cmd(a),
        LogCmd::Level(a) => log_level_cmd(a),
    }
}

const SECRET_KEYS: [&str; 4] = ["credential", "password", "token", "secret"];

fn is_secret_key(key: &str) -> bool {
    let lower = key.to_lowercase();
    SECRET_KEYS.iter().any(|s| lower.contains(s))
}

fn redact(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (k, v) in map {
                out.insert(
                    k.clone(),
                    if is_secret_key(k) {
                        json!("(hidden)")
                    } else {
                        redact(v)
                    },
                );
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(redact).collect()),
        other => other.clone(),
    }
}

fn config_dump(store: &Store) -> Value {
    let mut out = serde_json::Map::new();
    let prefs = crate::prefs::load(store);
    out.insert("prefs".into(), json!(prefs));
    let agents = crate::mcp::prefs::load(store);
    out.insert("agents".into(), json!(agents));
    out.insert("rules".into(), json!(crate::rules::load(store)));
    out.insert(
        "log".into(),
        json!({
            "level": applog::level_name(applog::level_from_store(store).unwrap_or(applog::current_level())),
            "keep": applog::keep_from_store(store).unwrap_or_else(applog::default_keep),
        }),
    );
    let accounts: Vec<Value> = crate::accounts::mail_accounts(store)
        .iter()
        .map(|c| json!({"id": c.id, "name": c.name, "address": c.address, "imap": c.imap, "smtp": c.smtp}))
        .collect();
    out.insert("accounts".into(), Value::Array(accounts));
    Value::Object(out)
}

fn config_key<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    let mut current = v;
    for part in key.split('.') {
        current = current.get(part)?;
    }
    Some(current)
}

fn config_get_cmd(a: &GetArgs) -> Res<()> {
    let store = open_store()?;
    let dump = config_dump(&store);
    match &a.key {
        None => {
            if a.json {
                print_json(&redact(&dump));
            } else {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&redact(&dump)).unwrap_or_default()
                );
            }
        }
        Some(key) => {
            let value = config_key(&dump, key).ok_or_else(|| format!("no setting {key}"))?;
            if a.json {
                print_json(&redact(value));
            } else if let Value::String(s) = redact(value) {
                println!("{s}");
            } else {
                println!(
                    "{}",
                    serde_json::to_string_pretty(value).unwrap_or_default()
                );
            }
        }
    }
    Ok(())
}

fn config_set_cmd(a: &SetArgs) -> Res<()> {
    let store = open_store()?;
    if is_secret_key(&a.key) {
        return Err(format!("{} is a secret and cannot be set here", a.key));
    }
    match a.key.as_str() {
        "prefs.plain_text_only" | "plain_text_only" => {
            let on = parse_bool(&a.value)?;
            let mut prefs = crate::prefs::load(&store);
            prefs.plain_text_only = on;
            crate::prefs::save(&store, &prefs)?;
        }
        "prefs.start_at_login" | "start_at_login" => {
            let mut prefs = crate::prefs::load(&store);
            prefs.start_at_login = parse_bool(&a.value)?;
            crate::autostart::save_prefs(&store, &prefs)?;
        }
        "prefs.close_to_tray" | "close_to_tray" => {
            let mut prefs = crate::prefs::load(&store);
            prefs.close_to_tray = parse_bool(&a.value)?;
            crate::prefs::save(&store, &prefs)?;
        }
        "log_level" | "log.level" | "log" => {
            let level = applog::level_from_name(&a.value)
                .ok_or_else(|| format!("unknown level {}", a.value))?;
            applog::save_level(&store, level)?;
        }
        "log_keep" | "log.keep" => {
            let keep: u32 = a
                .value
                .parse()
                .ok()
                .filter(|v| *v > 0)
                .ok_or_else(|| format!("{} is not a count above zero", a.value))?;
            applog::save_keep(&store, keep)?;
        }
        other => {
            return Err(format!(
                "no setting {other}; see `mailbench config get` for the list"
            ));
        }
    }
    println!("{} = {}", a.key, a.value);
    Ok(())
}

fn parse_bool(text: &str) -> Res<bool> {
    match text.trim().to_lowercase().as_str() {
        "true" | "1" | "on" | "yes" => Ok(true),
        "false" | "0" | "off" | "no" => Ok(false),
        other => Err(format!("{other} is not true or false")),
    }
}

fn config_export_cmd(a: &ExportArgs) -> Res<()> {
    let store = open_store()?;
    let text =
        serde_json::to_string_pretty(&redact(&config_dump(&store))).map_err(|e| e.to_string())?;
    std::fs::write(&a.dest, format!("{text}\n")).map_err(|e| e.to_string())?;
    println!("settings written to {}", a.dest.display());
    Ok(())
}

fn config_import_cmd(a: &ImportArgs) -> Res<()> {
    let text =
        std::fs::read_to_string(&a.file).map_err(|e| format!("{}: {e}", a.file.display()))?;
    let value: Value =
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", a.file.display()))?;
    let store = open_store()?;
    if let Some(prefs) = value.get("prefs") {
        let parsed: crate::prefs::Prefs =
            serde_json::from_value(prefs.clone()).map_err(|e| e.to_string())?;
        crate::autostart::save_prefs(&store, &parsed)?;
    }
    if let Some(agents) = value.get("agents") {
        let parsed: crate::mcp::prefs::AgentPrefs =
            serde_json::from_value(agents.clone()).map_err(|e| e.to_string())?;
        crate::mcp::prefs::save(&store, &parsed)?;
    }
    if let Some(rules) = value.get("rules") {
        let parsed: Vec<crate::rules::Rule> =
            serde_json::from_value(rules.clone()).map_err(|e| e.to_string())?;
        crate::rules::save(&store, &parsed)?;
    }
    if let Some(log) = value.get("log") {
        if let Some(level) = log.get("level").and_then(Value::as_str) {
            let parsed =
                applog::level_from_name(level).ok_or_else(|| format!("unknown level {level}"))?;
            applog::save_level(&store, parsed)?;
        }
        if let Some(keep) = log.get("keep").and_then(Value::as_u64) {
            applog::save_keep(&store, u32::try_from(keep).map_err(|e| e.to_string())?)?;
        }
    }
    if let Some(accounts) = value.get("accounts").and_then(Value::as_array) {
        for account in accounts {
            let id = account["id"].as_str().ok_or("an account has no id")?;
            let existing = crate::accounts::load_all(&store)
                .into_iter()
                .find(|c| c.id == id);
            let Some(mut cfg) = existing else {
                return Err(format!("no account {id} to import settings into"));
            };
            if let Some(name) = account["name"].as_str() {
                cfg.name = name.to_string();
            }
            if let Some(imap) = account.get("imap") {
                cfg.imap = serde_json::from_value(imap.clone()).map_err(|e| e.to_string())?;
            }
            if let Some(smtp) = account.get("smtp") {
                cfg.smtp = serde_json::from_value(smtp.clone()).map_err(|e| e.to_string())?;
            }
            crate::accounts::save(&store, &cfg).map_err(|e| format!("{e:?}"))?;
        }
    }
    println!("settings imported from {}", a.file.display());
    Ok(())
}

fn config_cmd(c: &ConfigCmd) -> Res<()> {
    match c {
        ConfigCmd::Get(a) => config_get_cmd(a),
        ConfigCmd::Set(a) => config_set_cmd(a),
        ConfigCmd::Export(a) => config_export_cmd(a),
        ConfigCmd::Import(a) => config_import_cmd(a),
    }
}

fn contacts_import_cmd(a: &ContactsImportArgs) -> Res<()> {
    let start = Instant::now();
    let books = crate::thunderbird::read(&a.profile)?;
    let real = RealStore::open(open_store()?, Vec::new());
    let (added, updated) = real
        .import_contacts(&books.entries)
        .map_err(|e| format!("could not save contacts: {e:?}"))?;
    log::info!(
        "contacts import books={} addresses={} added={added} updated={updated} ms={}",
        books.files,
        books.entries.len(),
        start.elapsed().as_millis()
    );
    if a.json {
        print_json(&json!({
            "books": books.files,
            "addresses": books.entries.len(),
            "added": added,
            "updated": updated,
        }));
    } else {
        println!(
            "{} address books, {} addresses: added {added}, updated {updated}. Restart an open mailbench to see them.",
            books.files,
            books.entries.len()
        );
    }
    Ok(())
}

fn is_agent(real: &RealStore, id: MessageId) -> bool {
    let mut agent = false;
    until(Duration::from_secs(15), || match real.get(id) {
        Ok(m) if m.body_state == crate::mailstore::BodyState::Loading => false,
        Ok(m) => {
            agent = crate::mailstore::is_agent_draft(&m.headers);
            true
        }
        Err(_) => true,
    });
    agent
}

fn drafts_cmd(cli: &Cli, json: bool) -> Res<()> {
    let s = session(cli)?;
    let q = Query::new(Folder::Drafts);
    let page = s.real.list(&q, 0, 200);
    if json {
        let items: Vec<Value> = page
            .items
            .iter()
            .map(|i| {
                let agent = is_agent(&s.real, i.id);
                let mut v = summary_json(i);
                v["agent"] = json!(agent);
                v
            })
            .collect();
        print_json(&Value::Array(items));
        return Ok(());
    }
    for i in &page.items {
        let agent = is_agent(&s.real, i.id);
        let note = if agent {
            crate::mailstore::AGENT_BANNER
        } else {
            ""
        };
        println!("{}\t{}\t{}\t{}", id_text(i.id), i.when, i.subject, note);
    }
    Ok(())
}

fn bench_select_cmd(a: &BenchSelectArgs) -> Res<()> {
    use crate::selbench::{Kind, Plan, run as bench};
    let kinds: Vec<Kind> = if a.kind == "all" {
        Kind::ALL.to_vec()
    } else {
        vec![Kind::parse(&a.kind).ok_or_else(|| format!("unknown kind {}", a.kind))?]
    };
    let mut reports = Vec::new();
    let logdir = tempfile::tempdir().map_err(|e| e.to_string())?;
    if a.log {
        applog::init_with(
            logdir.path(),
            [0u8; 32],
            log::LevelFilter::Debug,
            Vec::new(),
        )?;
    }
    for kind in kinds {
        let report = bench(&Plan {
            mailbox: a.mailbox,
            selections: a.selections,
            rows: a.rows,
            syncing: a.syncing,
            changed: a.changed,
            kind,
        })?;
        if !a.json {
            print!("{}", report.text());
        }
        reports.push(report.json());
    }
    if a.log {
        log::logger().flush();
        let text = std::fs::read(applog::path_in(logdir.path()))
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default();
        for line in text.lines().filter(|l| l.contains("select stage=")) {
            eprintln!("{line}");
        }
    }
    if a.json {
        print_json(&Value::Array(reports));
    }
    Ok(())
}

fn command_words() -> (Vec<String>, Vec<String>) {
    let root = Cli::command();
    let mut current = &root;
    let mut names = Vec::new();
    let mut values = Vec::new();
    for arg in std::env::args_os().skip(1) {
        let arg = arg.to_string_lossy().into_owned();
        if let Some(flag) = arg.strip_prefix("--") {
            values.extend(flag.split_once('=').map(|(_, v)| v.to_string()));
        } else if let Some(sub) = current.find_subcommand(&arg) {
            names.push(arg);
            current = sub;
        } else {
            values.push(arg);
        }
    }
    (names, values)
}

static PRIVATE: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn typed_values() -> Vec<String> {
    let mut values = command_words().1;
    values.extend(PRIVATE.lock().unwrap_or_else(|e| e.into_inner()).clone());
    values.retain(|v| !v.is_empty());
    values.sort_by_key(|v| std::cmp::Reverse(v.len()));
    values
}

fn scrub(text: &str, values: &[String]) -> String {
    let mut out = text.to_string();
    for value in values {
        let mut kept = String::new();
        let mut from = 0;
        for (at, found) in out.match_indices(value.as_str()) {
            let end = at + found.len();
            let inside = out[..at].ends_with(char::is_alphanumeric)
                || out[end..].starts_with(char::is_alphanumeric);
            if !inside {
                kept.push_str(&out[from..at]);
                kept.push_str("<arg>");
                from = end;
            }
        }
        kept.push_str(&out[from..]);
        out = kept;
    }
    out.split(' ')
        .map(|word| {
            if word.contains('@') {
                "<address>"
            } else {
                word
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn run(cli: &Cli) -> Res<()> {
    let Some(command) = &cli.command else {
        return Ok(());
    };
    let reads_the_log = matches!(
        command,
        Command::Log(LogCmd::Path | LogCmd::Tail(_) | LogCmd::SinceCrash | LogCmd::Export(_))
    );
    if reads_the_log || matches!(command, Command::BenchSelect(_)) {
        return dispatch(cli, command);
    }
    let dir = default_data_dir();
    if let Err(e) = applog::start(&dir, applog::current_level().to_level_filter(), Vec::new()) {
        eprintln!("warning: {e}");
    }
    applog::startup_block(&dir);
    let name = command_words().0.join(" ");
    log::info!("command {name} started");
    let began = Instant::now();
    let result = dispatch(cli, command);
    let ms = began.elapsed().as_millis();
    match &result {
        Ok(()) => log::info!("command {name} done in {ms} ms"),
        Err(e) => log::error!(
            "command {name} failed after {ms} ms: {}",
            scrub(e, &typed_values())
        ),
    }
    log::logger().flush();
    result
}

fn dispatch(cli: &Cli, command: &Command) -> Res<()> {
    match command {
        Command::Keys(k) => keys_cmd(k),
        Command::BenchSelect(a) => bench_select_cmd(a),
        Command::Decrypt(a) => decrypt_cmd(a),
        Command::VerifySmime(a) => verify_cmd(a),
        Command::Mcp(McpCmd::Serve(a)) => mcp_serve_cmd(a),
        Command::Mcp(McpCmd::Token(a)) => mcp_token_cmd(a),
        Command::Mcp(McpCmd::Allow(a)) => mcp_allow_cmd(cli, a),
        Command::Mcp(McpCmd::Status) => mcp_status_cmd(),
        Command::Mcp(McpCmd::Audit(a)) => mcp_audit_cmd(a),
        Command::Log(c) => log_cmd(c),
        Command::Config(c) => config_cmd(c),
        Command::Rules(c) => rules_cmd(c),
        Command::Share(c) => crate::share_cli::run(c, open_store),
        Command::Junk(i) => change_cmd(cli, &i.ids, |r, ids| r.bulk_move(ids, Folder::Junk)),
        Command::NotJunk(i) => change_cmd(cli, &i.ids, |r, ids| r.bulk_move(ids, Folder::Inbox)),
        Command::Contacts(ContactsCmd::Import(a)) => contacts_import_cmd(a),
        Command::Drafts(f) => drafts_cmd(cli, f.json),
        Command::Accounts(f) => accounts_cmd(cli, f.json),
        Command::Folders(f) => folders_cmd(cli, f.json),
        Command::List(a) => list_cmd(cli, a),
        Command::Read(a) => read_cmd(cli, a),
        Command::Search(a) => search_cmd(cli, a),
        Command::Send(a) => send_cmd(cli, a),
        Command::Sync => session(cli).and_then(|s| {
            if until(SETTLE, || s.real.pending() == 0) {
                Ok(())
            } else {
                Err("changes are queued but the server did not take them yet".into())
            }
        }),
        Command::Archive(i) => change_cmd(cli, &i.ids, |r, ids| r.bulk_move(ids, Folder::Archive)),
        Command::Delete(a) => delete_cmd(cli, a),
        Command::Move(a) => move_cmd(cli, &a.ids, &a.to),
        Command::SaveAttachments(a) => save_cmd(cli, a),
        Command::Flag(i) => change_cmd(cli, &i.ids, |r, ids| {
            r.bulk_flags(ids, flags(None, Some(true)))
        }),
        Command::MarkRead(i) => change_cmd(cli, &i.ids, |r, ids| {
            r.bulk_flags(ids, flags(Some(false), None))
        }),
        Command::Unread(i) => change_cmd(cli, &i.ids, |r, ids| {
            r.bulk_flags(ids, flags(Some(true), None))
        }),
        Command::Snooze(a) => {
            if a.hours.is_nan() || a.hours <= 0.0 {
                return Err("--hours must be above zero".into());
            }
            let wake = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0)
                + (a.hours * 3600.0) as i64;
            change_cmd(cli, &a.ids, move |r, ids| r.bulk_snooze(ids, wake))
        }
        Command::MarkAllRead(f) => mark_all_read_cmd(cli, &f.folder),
    }
}
