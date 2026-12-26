use std::io::{BufRead, Write};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::mpsc::{Sender, channel};
use std::time::Duration;

use clap::{Args, Subcommand};

use crate::share::{self, Pairing, ShareError, Talk};
use crate::shell::{MIN_PASSWORD, default_data_dir};
use crate::store::{Keychain, OsKeychain, Store};

#[derive(Subcommand, Debug)]
pub enum ShareCmd {
    #[command(about = "List the machines waiting to receive on this network")]
    Peers,
    #[command(about = "Wait for another machine to send its accounts, settings and mail")]
    Receive(ReceiveArgs),
    #[command(about = "Open a copy that has already arrived")]
    Open(OpenArgs),
    #[command(about = "Pair with a machine that is receiving")]
    Pair(PeerArgs),
    #[command(about = "Send the accounts, settings and mail to a machine that is receiving")]
    Send(SendArgs),
}

#[derive(Args, Debug)]
pub struct ReceiveArgs {
    #[arg(long, help = "Address to listen on, default any free port")]
    pub listen: Option<SocketAddr>,
    #[arg(long, help = "How this machine appears to the sender")]
    pub name: Option<String>,
    #[command(flatten)]
    pub open: OpenArgs,
}

#[derive(Args, Debug)]
pub struct OpenArgs {
    #[arg(
        long,
        help = "Replace the mail on this machine without asking. The old store is kept"
    )]
    pub replace: bool,
    #[arg(long, help = "Do not add this machine's keychain as a way to unlock")]
    pub no_keychain: bool,
}

#[derive(Args, Debug)]
pub struct PeerArgs {
    #[arg(help = "A name, an id or ADDR:PORT of a machine running share receive")]
    pub peer: String,
    #[arg(long, help = "How this machine appears to the other one")]
    pub name: Option<String>,
}

#[derive(Args, Debug)]
pub struct SendArgs {
    #[command(flatten)]
    pub to: PeerArgs,
    #[arg(long, help = "Take a new copy instead of carrying on with a cut one")]
    pub fresh: bool,
}

fn line() -> Option<String> {
    let mut text = String::new();
    match std::io::stdin().lock().read_line(&mut text) {
        Ok(0) | Err(_) => None,
        Ok(_) => Some(text.trim().to_string()),
    }
}

fn yes(question: &str) -> bool {
    print!("{question} [y/N] ");
    let _ = std::io::stdout().flush();
    let said = line().is_some_and(|l| l.eq_ignore_ascii_case("y") || l.eq_ignore_ascii_case("yes"));
    log::info!("share: asked a yes or no question, answered {said}");
    said
}

struct Terminal {
    arrived: Sender<()>,
}

impl Talk for Terminal {
    fn say(&self, line: String) {
        println!("{line}");
    }

    fn ask(&self, question: String) -> bool {
        yes(&question)
    }

    fn arrived(&self) {
        let _ = self.arrived.send(());
    }
}

fn text(e: ShareError) -> String {
    e.to_string()
}

fn name_of(given: &Option<String>) -> String {
    given.clone().unwrap_or_else(share::machine_name)
}

fn password(env: &str, prompt: &str) -> Result<String, String> {
    if let Ok(p) = std::env::var(env) {
        return Ok(p);
    }
    rpassword::prompt_password(format!("{prompt}: "))
        .map_err(|e| format!("could not read the password: {e}"))
}

fn require_password(store: &Store) -> Result<(), String> {
    if store.has_password().map_err(|e| e.to_string())? {
        return Ok(());
    }
    println!("{}.", ShareError::NoPassword);
    if !yes("Set a password now?") {
        return Err(text(ShareError::NoPassword));
    }
    let first = password("MAILBENCH_NEW_PASSWORD", "New password")?;
    if first.chars().count() < MIN_PASSWORD {
        return Err(format!("use at least {MIN_PASSWORD} characters"));
    }
    if first != password("MAILBENCH_NEW_PASSWORD", "Again")? {
        return Err("the two passwords do not match".into());
    }
    share::set_password(store, &first, None).map_err(text)
}

fn open(args: &OpenArgs, pairing: impl FnOnce() -> Arc<Pairing>) -> Result<(), String> {
    let dir = default_data_dir();
    if !share::incoming_path(&dir).exists() {
        return Err(text(ShareError::NothingWaiting));
    }
    let password = zeroize::Zeroizing::new(password(
        "MAILBENCH_PASSWORD",
        "Password of the machine that sent it",
    )?);
    let incoming = share::unlock_incoming(&dir, &password).map_err(text)?;
    let replace = args.replace
        || (dir.join("mail.db").exists()
            && yes("Replace the mail on this machine? The old store is kept beside it."));
    let keychain: Option<&dyn Keychain> = (!args.no_keychain).then_some(&OsKeychain);
    let installed = share::adopt(&dir, incoming, keychain, replace, &pairing()).map_err(text)?;
    println!("The accounts, settings and mail are on this machine now.");
    if let Some(kept) = installed.kept {
        println!("The old store is kept at {}", kept.display());
    }
    if !installed.keychain_added {
        println!("Unlock it with the password.");
    }
    if installed.held_sends > 0 {
        println!(
            "Mail that was still waiting to be sent ({}) is held back. Retry it from the app.",
            installed.held_sends
        );
    }
    Ok(())
}

const RESPONSE_FLUSH: Duration = Duration::from_millis(500);

fn remembered(unlocked: impl FnOnce() -> Result<Store, String>) -> Arc<Pairing> {
    let pairing = Arc::new(Pairing::default());
    if default_data_dir().join("mail.db").exists()
        && let Err(e) = unlocked().and_then(|s| pairing.keep_in(&s).map_err(text))
    {
        log::warn!("share: the pairing is not remembered: {e}");
        println!("Pairing will not be remembered: {e}");
    }
    pairing
}

fn receive(
    args: &ReceiveArgs,
    unlocked: impl FnOnce() -> Result<Store, String>,
) -> Result<(), String> {
    let dir = default_data_dir();
    let pairing = remembered(unlocked);
    let name = name_of(&args.name);
    let (arrived, waiting) = channel();
    let receiving = crate::runtime::block_on(share::receive(
        &dir,
        &name,
        args.listen.unwrap_or_else(share::any_address),
        pairing.clone(),
        Arc::new(Terminal { arrived }),
    ))
    .map_err(text)?;
    println!("{name:?} listening on {}, Ctrl+C to stop", receiving.addr);
    waiting
        .recv()
        .map_err(|_| "the listener stopped".to_string())?;
    std::thread::sleep(RESPONSE_FLUSH);
    let opened = open(&args.open, || pairing);
    drop(receiving);
    opened.map_err(|e| format!("{e}. Run `mailbench share open` to try again"))
}

fn peers() -> Result<(), String> {
    for found in share::look().map_err(text)? {
        println!("{}  {}", found.id, found.name);
    }
    Ok(())
}

fn node(name: &Option<String>, store: &Store) -> Result<sharebench::Node, String> {
    let (arrived, _) = channel();
    let pairing = Arc::new(Pairing::default());
    pairing.keep_in(store).map_err(text)?;
    share::node(
        &default_data_dir(),
        &name_of(name),
        pairing,
        Arc::new(Terminal { arrived }),
    )
    .map_err(text)
}

fn pair(store: &Store, args: &PeerArgs) -> Result<(), String> {
    let target = share::find(&args.peer).map_err(text)?;
    let node = node(&args.name, store)?;
    let peer = crate::runtime::block_on(share::pair(&node, &target)).map_err(text)?;
    println!("Paired with {peer:?}");
    Ok(())
}

fn send(store: &Store, args: &SendArgs) -> Result<(), String> {
    let dir = default_data_dir();
    require_password(store)?;
    let target = share::find(&args.to.peer).map_err(text)?;
    if !args.fresh && share::resumable(&dir) {
        println!("Carrying on with the copy that was cut off. Use --fresh for a new one.");
    }
    let outgoing = share::prepare(store, &dir, args.fresh).map_err(text)?;
    let node = node(&args.to.name, store)?;
    println!(
        "Sending {}. It goes encrypted and opens with your password.",
        share::size_text(outgoing.size)
    );
    crate::runtime::block_on(share::send(&node, &dir, &target, &outgoing)).map_err(text)?;
    println!("Sent. Type the password on the other machine to open it.");
    Ok(())
}

pub fn run(cmd: &ShareCmd, unlocked: impl FnOnce() -> Result<Store, String>) -> Result<(), String> {
    match cmd {
        ShareCmd::Peers => peers(),
        ShareCmd::Receive(a) => receive(a, unlocked),
        ShareCmd::Open(a) => open(a, || remembered(unlocked)),
        ShareCmd::Pair(a) => pair(&unlocked()?, a),
        ShareCmd::Send(a) => send(&unlocked()?, a),
    }
}
