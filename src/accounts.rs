use crate::autodetect::{Provider, ServerSettings};
use crate::backend::*;
use crate::oauth::{self, OAuthTokens};
use crate::real::AccountSetup;
use crate::store::Store;
use serde::{Deserialize, Serialize};

pub const KIND: &str = "account";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Credential {
    Password(String),
    OAuth {
        provider: Provider,
        tokens: OAuthTokens,
    },
    Nostr {
        secret: String,
        #[serde(default)]
        relays: Vec<String>,
        #[serde(default)]
        publish_inbox: bool,
    },
    Jmap {
        url: String,
        password: String,
    },
    NostrBunker {
        url: String,
        app_key: String,
        user: String,
        #[serde(default)]
        relays: Vec<String>,
        #[serde(default)]
        publish_inbox: bool,
    },
    Chat {
        backend: String,
    },
}

pub const DEFAULT_POLL_SECONDS: u32 = 60;
pub const MIN_POLL_SECONDS: u32 = 15;
const SECONDS_PER_MONTH: i64 = 30 * 86_400;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncOptions {
    #[serde(default)]
    pub excluded_folders: Vec<String>,
    #[serde(default)]
    pub window_months: u32,
    #[serde(default)]
    pub poll_seconds: u32,
}

impl SyncOptions {
    pub fn poll(&self) -> std::time::Duration {
        let secs = if self.poll_seconds == 0 {
            DEFAULT_POLL_SECONDS
        } else {
            self.poll_seconds.max(MIN_POLL_SECONDS)
        };
        std::time::Duration::from_secs(secs as u64)
    }

    pub fn filter(&self, now: i64) -> SyncFilter {
        SyncFilter {
            excluded: self.excluded_folders.clone(),
            since: (self.window_months > 0)
                .then(|| now - self.window_months as i64 * SECONDS_PER_MONTH),
        }
    }

    pub fn syncs(&self, folder: &str) -> bool {
        !self.excluded_folders.iter().any(|f| f == folder)
    }

    pub fn set_syncs(&mut self, folder: &str, on: bool) {
        self.excluded_folders.retain(|f| f != folder);
        if !on {
            self.excluded_folders.push(folder.to_string());
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountConfig {
    pub id: String,
    pub name: String,
    pub display_name: String,
    pub signature: String,
    pub address: String,
    pub username: String,
    pub imap: ServerSettings,
    pub smtp: ServerSettings,
    pub credential: Credential,
    #[serde(default)]
    pub backfill: crate::search::BackfillPolicy,
    #[serde(default)]
    pub notify: crate::notify::NotifyPrefs,
    #[serde(default)]
    pub sync: SyncOptions,
}

impl AccountConfig {
    pub fn is_nostr(&self) -> bool {
        matches!(
            self.credential,
            Credential::Nostr { .. } | Credential::NostrBunker { .. }
        )
    }

    pub fn is_jmap(&self) -> bool {
        matches!(self.credential, Credential::Jmap { .. })
    }

    pub fn is_chat(&self) -> bool {
        matches!(self.credential, Credential::Chat { .. })
    }
}

pub fn chat_config(backend: &str) -> Result<AccountConfig> {
    if backend != "fake" {
        return Err(BackendError::Protocol(format!(
            "no chat backend called {backend}"
        )));
    }
    let none = ServerSettings::new("", 0, Security::Plain);
    Ok(AccountConfig {
        id: new_id(),
        name: "Chats (fake)".into(),
        display_name: String::new(),
        signature: String::new(),
        address: String::new(),
        username: String::new(),
        imap: none.clone(),
        smtp: none,
        credential: Credential::Chat {
            backend: backend.into(),
        },
        backfill: Default::default(),
        notify: Default::default(),
        sync: Default::default(),
    })
}

pub fn chat_backend(cfg: &AccountConfig) -> Result<Box<dyn crate::chat::ChatBackend>> {
    match &cfg.credential {
        Credential::Chat { backend } if backend == "fake" => {
            let (chat, handle) = crate::chat::FakeChat::demo();
            handle.set_auto_reply(true);
            Ok(Box::new(chat))
        }
        _ => Err(BackendError::Auth("not a chat account".into())),
    }
}

pub fn jmap_backend(cfg: &AccountConfig) -> Result<JmapBackend> {
    match &cfg.credential {
        Credential::Jmap { url, .. } => Ok(JmapBackend::new(JmapConfig::new(url, auth_of(cfg)))),
        _ => Err(BackendError::Auth("not a jmap account".into())),
    }
}

pub fn jmap_config(url: &str, address: &str, user: &str, password: &str) -> AccountConfig {
    let none = ServerSettings::new("", 0, Security::Plain);
    let address = address.trim().to_string();
    AccountConfig {
        id: new_id(),
        name: address.split('@').next().unwrap_or(&address).to_string(),
        display_name: String::new(),
        signature: String::new(),
        username: if user.trim().is_empty() {
            address.clone()
        } else {
            user.trim().to_string()
        },
        address,
        imap: none.clone(),
        smtp: none,
        credential: Credential::Jmap {
            url: url.trim().to_string(),
            password: password.to_string(),
        },
        backfill: Default::default(),
        notify: Default::default(),
        sync: Default::default(),
    }
}

pub fn new_id() -> String {
    let bytes: [u8; 8] = rand::random();
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn mail_accounts(store: &Store) -> Vec<AccountConfig> {
    load_all(store)
        .into_iter()
        .filter(|c| !c.is_chat())
        .collect()
}

pub fn chat_account(store: &Store) -> Option<AccountConfig> {
    load_all(store).into_iter().find(|c| c.is_chat())
}

pub fn ensure_chat_account(store: &Store) -> Result<AccountConfig> {
    if let Some(existing) = chat_account(store) {
        return Ok(existing);
    }
    let cfg = chat_config("fake")?;
    save(store, &cfg)?;
    Ok(cfg)
}

pub fn load_all(store: &Store) -> Vec<AccountConfig> {
    let mut out: Vec<AccountConfig> = store
        .list(KIND)
        .unwrap_or_default()
        .iter()
        .filter_map(|id| store.get(KIND, id).ok().flatten())
        .filter_map(|raw| serde_json::from_slice(&raw).ok())
        .collect();
    out.sort_by(|a, b| a.id.cmp(&b.id));
    let order = saved_order(store);
    out.sort_by_key(|c| {
        order
            .iter()
            .position(|id| *id == c.id)
            .unwrap_or(usize::MAX)
    });
    out
}

pub const ORDER_KIND: &str = "account-order";
const ORDER_ID: &str = "order";

pub fn saved_order(store: &Store) -> Vec<String> {
    store
        .get(ORDER_KIND, ORDER_ID)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_slice(&raw).ok())
        .unwrap_or_default()
}

pub fn save_order(store: &Store, ids: &[String]) -> Result<()> {
    let raw = serde_json::to_vec(ids).map_err(|e| BackendError::Store(e.to_string()))?;
    store.put(ORDER_KIND, ORDER_ID, &raw)?;
    Ok(())
}

pub fn save(store: &Store, cfg: &AccountConfig) -> Result<()> {
    let raw = serde_json::to_vec(cfg).map_err(|e| BackendError::Store(e.to_string()))?;
    store.put(KIND, &cfg.id, &raw)?;
    Ok(())
}

pub fn remove(store: &Store, id: &str) -> Result<()> {
    crate::real::purge_account(store, id).map_err(|e| BackendError::Store(format!("{e:?}")))?;
    store.delete(KIND, id)?;
    Ok(())
}

pub fn auth_of(cfg: &AccountConfig) -> Auth {
    match &cfg.credential {
        Credential::Password(p) => Auth::Password {
            user: cfg.username.clone(),
            password: p.clone(),
        },
        Credential::OAuth { tokens, .. } => Auth::XOAuth2 {
            user: cfg.username.clone(),
            access_token: tokens.access_token.clone(),
        },
        Credential::Jmap { password, .. } => Auth::Password {
            user: cfg.username.clone(),
            password: password.clone(),
        },
        Credential::Nostr { secret, .. } => Auth::Password {
            user: cfg.username.clone(),
            password: secret.clone(),
        },
        Credential::NostrBunker { app_key, .. } => Auth::Password {
            user: cfg.username.clone(),
            password: app_key.clone(),
        },
        Credential::Chat { .. } => Auth::Password {
            user: String::new(),
            password: String::new(),
        },
    }
}

pub fn build_account(cfg: &AccountConfig) -> Account {
    let auth = auth_of(cfg);
    Account {
        mail: Box::new(ImapBackend::new(ImapConfig::new(
            &cfg.imap.host,
            cfg.imap.port,
            cfg.imap.security.clone(),
            auth.clone(),
        ))),
        outbound: Box::new(SmtpBackend::new(SmtpConfig::new(
            &cfg.smtp.host,
            cfg.smtp.port,
            cfg.smtp.security.clone(),
            auth,
        ))),
    }
}

struct Fresh {
    cfg: AccountConfig,
    store_path: Option<Store>,
    inner: Option<Account>,
    oauth_override: Option<(oauth::Endpoints, oauth::Client)>,
}

const REFRESH_MARGIN: i64 = 120;

fn refresh_lock(account_id: &str) -> std::sync::Arc<tokio::sync::Mutex<()>> {
    static LOCKS: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, std::sync::Arc<tokio::sync::Mutex<()>>>>,
    > = std::sync::OnceLock::new();
    let mut map = LOCKS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    map.entry(account_id.to_string()).or_default().clone()
}

fn oauth_tokens(cfg: &AccountConfig) -> Option<&OAuthTokens> {
    match &cfg.credential {
        Credential::OAuth { tokens, .. } => Some(tokens),
        _ => None,
    }
}

fn save_tokens(store: &Store, cfg: &AccountConfig) -> Result<()> {
    let stored = store
        .get(KIND, &cfg.id)?
        .and_then(|raw| serde_json::from_slice::<AccountConfig>(&raw).ok());
    let newer_stored = match (stored.as_ref().and_then(oauth_tokens), oauth_tokens(cfg)) {
        (Some(on_disk), Some(ours)) => on_disk.expires_at > ours.expires_at,
        _ => false,
    };
    if newer_stored {
        return Ok(());
    }
    save(store, cfg)
}

impl Fresh {
    fn new(cfg: AccountConfig, store: Option<Store>) -> Self {
        Fresh {
            cfg,
            store_path: store,
            inner: None,
            oauth_override: None,
        }
    }

    fn forked(&self) -> Fresh {
        let store = self.store_path.as_ref().and_then(|s| s.try_clone().ok());
        Fresh {
            cfg: self.cfg.clone(),
            store_path: store,
            inner: None,
            oauth_override: self.oauth_override.clone(),
        }
    }

    fn adopt_stored_tokens(&mut self) {
        let Some(store) = &self.store_path else {
            return;
        };
        let Some(raw) = store.get(KIND, &self.cfg.id).ok().flatten() else {
            return;
        };
        let Ok(stored) = serde_json::from_slice::<AccountConfig>(&raw) else {
            return;
        };
        let (Some(theirs), Some(ours)) = (oauth_tokens(&stored), oauth_tokens(&self.cfg)) else {
            return;
        };
        if theirs.expires_at > ours.expires_at {
            self.cfg.credential = stored.credential.clone();
            self.inner = None;
        }
    }

    async fn refresh_if_due(&mut self) -> Result<()> {
        let due = |cfg: &AccountConfig| {
            oauth_tokens(cfg).is_some_and(|t| t.expires_at - now() < REFRESH_MARGIN)
        };
        if !due(&self.cfg) {
            return Ok(());
        }
        let lock = refresh_lock(&self.cfg.id);
        let _guard = lock.lock().await;
        self.adopt_stored_tokens();
        let Credential::OAuth { provider, tokens } = &self.cfg.credential else {
            return Ok(());
        };
        if tokens.expires_at - now() >= REFRESH_MARGIN {
            return Ok(());
        }
        let provider = *provider;
        let refresh_token = tokens.refresh_token.clone();
        let (endpoints, client) = match &self.oauth_override {
            Some(pair) => pair.clone(),
            None => (
                oauth::endpoints(provider),
                oauth::client_for(provider)
                    .ok_or_else(|| BackendError::Auth(oauth::missing_client_note(provider)))?,
            ),
        };
        let fresh = tokio::task::spawn_blocking(move || {
            oauth::refresh(&endpoints, &client, &refresh_token)
        })
        .await
        .map_err(|e| BackendError::Connection(e.to_string()))?
        .map_err(|e| match e {
            oauth::TokenError::Network(m) => BackendError::Connection(m),
            oauth::TokenError::Rejected(m) => BackendError::Auth(m),
        })?;
        self.cfg.credential = Credential::OAuth {
            provider,
            tokens: fresh,
        };
        if let Some(store) = &self.store_path {
            save_tokens(store, &self.cfg)?;
        }
        self.inner = None;
        Ok(())
    }

    async fn ready(&mut self) -> Result<&mut Account> {
        self.refresh_if_due().await?;
        if self.inner.is_none() {
            self.inner = Some(build_account(&self.cfg));
        }
        Ok(self.inner.as_mut().expect("just built"))
    }
}

#[async_trait::async_trait]
impl Backend for Fresh {
    fn kind(&self) -> &'static str {
        "imap"
    }
    fn fork(&self) -> Option<Box<dyn Backend>> {
        Some(Box::new(self.forked()))
    }
    async fn capabilities(&mut self) -> Result<Capabilities> {
        self.ready().await?.capabilities().await
    }
    async fn check(&mut self) -> Result<()> {
        self.ready().await?.check().await
    }
    async fn list_folders(&mut self) -> Result<Vec<Folder>> {
        self.ready().await?.list_folders().await
    }
    async fn create_folder(&mut self, name: &str) -> Result<()> {
        self.ready().await?.create_folder(name).await
    }
    async fn open_folder(&mut self, folder: &str) -> Result<FolderState> {
        self.ready().await?.open_folder(folder).await
    }
    async fn fetch_summaries(&mut self, folder: &str, uids: &[u32]) -> Result<Vec<MessageSummary>> {
        self.ready().await?.fetch_summaries(folder, uids).await
    }
    async fn changed_flags(
        &mut self,
        folder: &str,
        below: u32,
        since: Option<u64>,
    ) -> Result<Vec<(u32, Flags)>> {
        self.ready()
            .await?
            .changed_flags(folder, below, since)
            .await
    }
    async fn sync_folder(
        &mut self,
        folder: &str,
        since: Option<&SyncToken>,
    ) -> Result<FolderDelta> {
        self.ready().await?.sync_folder(folder, since).await
    }
    async fn fetch(&mut self, folder: &str, uid: u32) -> Result<Vec<u8>> {
        self.ready().await?.fetch(folder, uid).await
    }
    async fn set_flags(&mut self, folder: &str, uids: &[u32], update: &FlagUpdate) -> Result<()> {
        self.ready().await?.set_flags(folder, uids, update).await
    }
    async fn move_messages(&mut self, folder: &str, uids: &[u32], destination: &str) -> Result<()> {
        self.ready()
            .await?
            .move_messages(folder, uids, destination)
            .await
    }
    async fn delete_messages(&mut self, folder: &str, uids: &[u32]) -> Result<()> {
        self.ready().await?.delete_messages(folder, uids).await
    }
    async fn search(&mut self, folder: &str, query: &str) -> Result<Vec<u32>> {
        self.ready().await?.search(folder, query).await
    }
    async fn append(&mut self, folder: &str, raw: &[u8]) -> Result<()> {
        self.ready().await?.append(folder, raw).await
    }
    async fn append_flagged(&mut self, folder: &str, flags: &Flags, raw: &[u8]) -> Result<()> {
        self.ready().await?.append_flagged(folder, flags, raw).await
    }
    fn sent_copy_by_server(&self) -> bool {
        self.inner
            .as_ref()
            .map(|a| a.sent_copy_by_server())
            .unwrap_or_else(|| {
                let h = self.cfg.imap.host.to_ascii_lowercase();
                h.ends_with("gmail.com") || h.ends_with("googlemail.com")
            })
    }
    async fn send(&mut self, message: &OutgoingMessage) -> Result<()> {
        self.ready().await?.send(message).await
    }
    async fn watch(&mut self, folder: &str) -> Result<Watch> {
        self.ready().await?.watch(folder).await
    }
}

pub fn nostr_backend(cfg: &AccountConfig) -> Result<NostrBackend> {
    match &cfg.credential {
        Credential::Nostr {
            secret,
            relays,
            publish_inbox,
        } => {
            let mut c = NostrConfig::new(secret, relays.clone());
            c.publish_inbox = *publish_inbox;
            NostrBackend::new(c)
        }
        Credential::NostrBunker {
            url,
            app_key,
            user,
            relays,
            publish_inbox,
        } => {
            let user = nostr_sdk::PublicKey::from_hex(user)
                .map_err(|e| BackendError::Auth(format!("bad bunker user key: {e}")))?;
            let mut c = NostrConfig::bunker(url, app_key, user, relays.clone());
            c.publish_inbox = *publish_inbox;
            NostrBackend::new(c)
        }
        _ => Err(BackendError::Auth("not a nostr account".into())),
    }
}

pub async fn nostr_bunker_config(url: &str, relays: Vec<String>) -> Result<AccountConfig> {
    let app_key = new_app_key();
    let user = bunker_user(url, &app_key).await?;
    nostr_bunker_account(url, &app_key, &user.to_hex(), relays)
}

pub fn nostr_bunker_account(
    url: &str,
    app_key: &str,
    user_hex: &str,
    relays: Vec<String>,
) -> Result<AccountConfig> {
    let user = nostr_sdk::PublicKey::from_hex(user_hex)
        .map_err(|e| BackendError::Auth(format!("bad bunker user key: {e}")))?;
    let credential = Credential::NostrBunker {
        url: url.trim().to_string(),
        app_key: app_key.trim().to_string(),
        user: user.to_hex(),
        relays,
        publish_inbox: false,
    };
    let address = address_of(&user);
    let none = ServerSettings::new("", 0, Security::Plain);
    Ok(AccountConfig {
        id: new_id(),
        name: short_npub(&address),
        display_name: String::new(),
        signature: String::new(),
        username: address.clone(),
        address,
        imap: none.clone(),
        smtp: none,
        credential,
        backfill: Default::default(),
        notify: Default::default(),
        sync: Default::default(),
    })
}

pub fn short_npub(address: &str) -> String {
    let npub = address.split('@').next().unwrap_or(address);
    let chars: Vec<char> = npub.chars().collect();
    if chars.len() <= 16 {
        return npub.to_string();
    }
    let head: String = chars[..8].iter().collect();
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("{head}...{tail}")
}

pub fn unique_name(wanted: &str, id: &str, existing: &[AccountConfig]) -> String {
    let taken = |n: &str| {
        existing
            .iter()
            .any(|c| c.id != id && c.name.trim().eq_ignore_ascii_case(n))
    };
    let base = wanted.trim();
    if !taken(base) {
        return base.to_string();
    }
    (2..)
        .map(|i| format!("{base} {i}"))
        .find(|n| !taken(n))
        .unwrap_or_default()
}

pub fn nostr_profile(cfg: &AccountConfig) -> Option<(String, String)> {
    let mut backend = nostr_backend(cfg).ok()?;
    crate::runtime::block_on(backend.own_profile())
        .ok()
        .flatten()
}

pub fn nostr_config(secret: &str, relays: Vec<String>) -> Result<AccountConfig> {
    let backend = NostrBackend::new(NostrConfig::new(secret, relays.clone()))?;
    let address = backend.address();
    let none = ServerSettings::new("", 0, Security::Plain);
    Ok(AccountConfig {
        id: new_id(),
        name: short_npub(&address),
        display_name: String::new(),
        signature: String::new(),
        username: address.clone(),
        address,
        imap: none.clone(),
        smtp: none,
        credential: Credential::Nostr {
            secret: secret.trim().to_string(),
            relays,
            publish_inbox: false,
        },
        backfill: Default::default(),
        notify: Default::default(),
        sync: Default::default(),
    })
}

pub fn nostr_lacks_inbox_list(cfg: &AccountConfig) -> bool {
    match nostr_backend(cfg) {
        Ok(mut b) => crate::runtime::block_on(b.lacks_inbox_list()).unwrap_or(false),
        Err(_) => false,
    }
}

pub fn setup_for(cfg: &AccountConfig, store: &Store) -> Result<AccountSetup> {
    let backend: Box<dyn Backend> = match cfg.credential {
        Credential::Nostr { .. } | Credential::NostrBunker { .. } => Box::new(nostr_backend(cfg)?),
        Credential::Jmap { .. } => Box::new(jmap_backend(cfg)?),
        Credential::Password(_) => Box::new(build_account(cfg)),
        Credential::Chat { .. } => {
            return Err(BackendError::Auth(
                "chat accounts have no mail backend".into(),
            ));
        }
        Credential::OAuth { .. } => Box::new(Fresh::new(cfg.clone(), Some(store.try_clone()?))),
    };
    Ok(AccountSetup {
        id: cfg.id.clone(),
        name: cfg.name.clone(),
        address: cfg.address.clone(),
        sender: cfg.display_name.clone(),
        backend,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Imap,
    Smtp,
}

impl Step {
    pub const ALL: [Step; 2] = [Step::Imap, Step::Smtp];

    pub fn label_for(self, cfg: Option<&AccountConfig>) -> &'static str {
        match (self, cfg.is_some_and(|c| c.is_jmap())) {
            (Step::Imap, true) => "JMAP session",
            (Step::Smtp, true) => "sending (EmailSubmission)",
            _ => self.label(),
        }
    }

    pub fn ok_text_for(self, cfg: Option<&AccountConfig>) -> &'static str {
        match (self, cfg.is_some_and(|c| c.is_jmap())) {
            (Step::Smtp, true) => "ready",
            _ => "connected and signed in",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Step::Imap => "incoming mail (IMAP)",
            Step::Smtp => "outgoing mail (SMTP)",
        }
    }
}

pub fn run_checks(
    cfg: &AccountConfig,
    mut report: impl FnMut(Step, std::result::Result<(), String>),
) {
    let mut cfg = cfg.clone();
    if let Credential::OAuth { provider, tokens } = &cfg.credential
        && tokens.expires_at - now() < 60
    {
        let fresh = oauth::client_for(*provider)
            .ok_or_else(|| oauth::missing_client_note(*provider))
            .and_then(|c| {
                oauth::refresh(&oauth::endpoints(*provider), &c, &tokens.refresh_token)
                    .map_err(|e| e.to_string())
            });
        match fresh {
            Ok(t) => {
                cfg.credential = Credential::OAuth {
                    provider: *provider,
                    tokens: t,
                }
            }
            Err(e) => {
                report(Step::Imap, Err(e));
                return;
            }
        }
    }
    if matches!(
        cfg.credential,
        Credential::Nostr { .. } | Credential::NostrBunker { .. }
    ) {
        let result = nostr_backend(&cfg)
            .map_err(|e| e.to_string())
            .and_then(|mut b| crate::runtime::block_on(b.check()).map_err(|e| e.to_string()));
        report(Step::Imap, result.clone());
        if result.is_ok() {
            report(Step::Smtp, Ok(()));
        }
        return;
    }
    if cfg.is_jmap() {
        let result = jmap_backend(&cfg)
            .map_err(|e| e.to_string())
            .and_then(|mut b| crate::runtime::block_on(b.check()).map_err(|e| e.to_string()));
        report(Step::Imap, result.clone());
        if result.is_ok() {
            report(Step::Smtp, Ok(()));
        }
        return;
    }
    let mut account = build_account(&cfg);
    let imap = crate::runtime::block_on(account.mail.check()).map_err(|e| e.to_string());
    let imap_ok = imap.is_ok();
    report(Step::Imap, imap);
    if imap_ok {
        report(
            Step::Smtp,
            crate::runtime::block_on(account.outbound.check()).map_err(|e| e.to_string()),
        );
    }
}

pub fn fix_hint(cfg: &AccountConfig, error: &str, oauth_offered: bool) -> String {
    let host = cfg.imap.host.to_lowercase();
    let lower = error.to_lowercase();
    let auth_problem = lower.contains("auth")
        || lower.contains("login")
        || lower.contains("password")
        || lower.contains("credentials")
        || lower.contains("invalid");
    if auth_problem {
        if host.contains("gmail") || host.contains("google") {
            return if oauth_offered {
                "Gmail needs an app password or Sign in with Google".into()
            } else {
                "Gmail needs an app password (Google account, Security, App passwords)".into()
            };
        }
        if host.contains("office365") || host.contains("outlook") || host.contains("hotmail") {
            return "Microsoft accounts need Sign in with Microsoft or an app password".into();
        }
        if host.contains("yahoo")
            || host.contains("icloud")
            || host.contains("me.com")
            || host.contains("aol")
        {
            return "This provider needs an app password, not your account password".into();
        }
        return "Check the user name and password. Some providers want the full address as the user name".into();
    }
    if lower.contains("certificate") || lower.contains("tls") || lower.contains("ssl") {
        return "The server certificate was not accepted. Check the host name and the security setting".into();
    }
    if lower.contains("connection")
        || lower.contains("refused")
        || lower.contains("resolve")
        || lower.contains("timed out")
    {
        return "Check the host, the port and the security setting, and that you are online".into();
    }
    "Check the server settings under edit server settings".into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::Security;

    fn cfg(host: &str) -> AccountConfig {
        AccountConfig {
            id: "1".into(),
            name: "n".into(),
            display_name: String::new(),
            signature: String::new(),
            address: "a@b.c".into(),
            username: "a@b.c".into(),
            imap: ServerSettings::new(host, 993, Security::Tls),
            smtp: ServerSettings::new(host, 465, Security::Tls),
            credential: Credential::Password("x".into()),
            backfill: Default::default(),
            notify: Default::default(),
            sync: Default::default(),
        }
    }

    #[test]
    fn jmap_checks_are_labelled_for_jmap() {
        let jmap = jmap_config("https://x.test/jmap", "a@b.c", "a@b.c", "pw");
        assert_eq!(Step::Imap.label_for(Some(&jmap)), "JMAP session");
        assert_eq!(
            Step::Smtp.label_for(Some(&jmap)),
            "sending (EmailSubmission)"
        );
        assert_eq!(Step::Smtp.ok_text_for(Some(&jmap)), "ready");
        let imap = cfg("x.test");
        assert_eq!(Step::Imap.label_for(Some(&imap)), "incoming mail (IMAP)");
        assert_eq!(Step::Smtp.label_for(Some(&imap)), "outgoing mail (SMTP)");
        assert_eq!(
            Step::Smtp.ok_text_for(Some(&imap)),
            "connected and signed in"
        );
    }

    #[test]
    fn old_saved_accounts_load_with_backfill_off() {
        let mut v = serde_json::to_value(cfg("x.test")).unwrap();
        v.as_object_mut().unwrap().remove("backfill");
        let back: AccountConfig = serde_json::from_value(v).unwrap();
        assert!(!back.backfill.enabled);
    }

    #[test]
    fn gmail_auth_failure_points_to_app_passwords() {
        let hint = fix_hint(
            &cfg("imap.gmail.com"),
            "authentication failed: [AUTHENTICATIONFAILED] Invalid credentials",
            true,
        );
        assert_eq!(hint, "Gmail needs an app password or Sign in with Google");
    }

    #[test]
    fn connection_failure_points_to_server_settings() {
        let hint = fix_hint(
            &cfg("mail.example.com"),
            "connection failed: Connection refused",
            false,
        );
        assert!(hint.contains("host, the port"), "{hint}");
    }

    #[test]
    fn nostr_account_derives_its_address_and_round_trips() {
        let cfg = nostr_config(&"0a".repeat(32), vec!["wss://relay.example".into()]).unwrap();
        assert!(cfg.address.ends_with("@nostr"));
        let back: AccountConfig =
            serde_json::from_slice(&serde_json::to_vec(&cfg).unwrap()).unwrap();
        assert_eq!(back, cfg);
        assert_eq!(nostr_backend(&back).unwrap().address(), cfg.address);
        assert!(nostr_config("not a key", vec![]).is_err());
    }

    #[test]
    fn new_nostr_accounts_are_named_by_short_npub_and_made_distinct() {
        let a = nostr_config(&"0a".repeat(32), vec![]).unwrap();
        let b = nostr_config(&"0b".repeat(32), vec![]).unwrap();
        assert_ne!(a.name, "nostr");
        assert!(
            a.name.starts_with("npub1") && a.name.contains("..."),
            "{}",
            a.name
        );
        assert_ne!(a.name, b.name);
        let twin = AccountConfig {
            id: "other".into(),
            ..a.clone()
        };
        assert_eq!(
            unique_name(&twin.name, &twin.id, std::slice::from_ref(&a)),
            format!("{} 2", a.name)
        );
        assert_eq!(
            unique_name(&a.name, &a.id, std::slice::from_ref(&a)),
            a.name
        );
    }

    #[test]
    fn saved_account_order_is_applied_and_new_accounts_go_last() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::create(
            &dir.path().join("mail.db"),
            None,
            Some(("pw", crate::store::KdfParams::fast())),
        )
        .unwrap();
        let mut ids = Vec::new();
        for (i, key) in ["0a", "0b", "0c"].iter().enumerate() {
            let mut cfg = nostr_config(&key.repeat(32), vec![]).unwrap();
            cfg.id = format!("id{i}");
            save(&store, &cfg).unwrap();
            ids.push(cfg.id);
        }
        let listed = |s: &Store| load_all(s).into_iter().map(|c| c.id).collect::<Vec<_>>();
        assert_eq!(listed(&store), ["id0", "id1", "id2"]);
        save_order(&store, &["id2".into(), "id0".into()]).unwrap();
        assert_eq!(listed(&store), ["id2", "id0", "id1"]);
    }

    #[test]
    fn old_nostr_configs_named_nostr_load_unchanged() {
        let mut v = serde_json::to_value(nostr_config(&"0a".repeat(32), vec![]).unwrap()).unwrap();
        v["name"] = "nostr".into();
        let back: AccountConfig = serde_json::from_value(v).unwrap();
        assert_eq!(back.name, "nostr");
        assert_eq!(
            unique_name(&back.name, &back.id, std::slice::from_ref(&back)),
            "nostr"
        );
    }

    struct TokenServer {
        url: String,
        requests: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    fn token_server(reject: bool) -> TokenServer {
        use std::io::{Read, Write};
        use std::sync::atomic::Ordering;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!(
            "http://127.0.0.1:{}/token",
            listener.local_addr().unwrap().port()
        );
        let requests = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = requests.clone();
        std::thread::spawn(move || {
            let mut current = "refresh-0".to_string();
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { break };
                let mut raw = Vec::new();
                let mut buf = [0u8; 4096];
                let body = loop {
                    let n = s.read(&mut buf).unwrap_or(0);
                    raw.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&raw).into_owned();
                    if let Some((head, body)) = text.split_once("\r\n\r\n") {
                        let len: usize = head
                            .lines()
                            .find_map(|l| {
                                l.to_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(|v| v.trim().parse().unwrap())
                            })
                            .unwrap_or(0);
                        if body.len() >= len {
                            break body.to_string();
                        }
                    }
                    if n == 0 {
                        break String::new();
                    }
                };
                let n = counter.fetch_add(1, Ordering::SeqCst) + 1;
                let presented = body
                    .split('&')
                    .find_map(|p| p.strip_prefix("refresh_token="))
                    .unwrap_or("")
                    .to_string();
                let (status, json) = if reject || presented != current {
                    (
                        "400 Bad Request",
                        r#"{"error":"invalid_grant","error_description":"token already used"}"#
                            .to_string(),
                    )
                } else {
                    current = format!("refresh-{n}");
                    (
                        "200 OK",
                        format!(
                            r#"{{"access_token":"access-token-rotated-{n}","refresh_token":"{current}","expires_in":3600}}"#
                        ),
                    )
                };
                let _ = s.write_all(
                    format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}", json.len())
                        .as_bytes(),
                );
            }
        });
        TokenServer { url, requests }
    }

    fn oauth_cfg(expires_in: i64) -> AccountConfig {
        let mut c = cfg("imap.example.test");
        c.id = "oauth-acct".into();
        c.credential = Credential::OAuth {
            provider: Provider::Microsoft,
            tokens: OAuthTokens {
                access_token: "access-token-original".into(),
                refresh_token: "refresh-0".into(),
                expires_at: now() + expires_in,
            },
        };
        c
    }

    fn forkable(cfg: &AccountConfig, store: &Store, url: &str) -> Fresh {
        let mut f = Fresh::new(cfg.clone(), Some(store.try_clone().unwrap()));
        let mut ep = oauth::endpoints(Provider::Microsoft);
        ep.token_url = url.to_string();
        f.oauth_override = Some((
            ep,
            oauth::Client {
                id: "cid".into(),
                secret: None,
            },
        ));
        f
    }

    fn new_store(dir: &std::path::Path) -> Store {
        Store::create(
            &dir.join("mail.db"),
            None,
            Some(("pw", crate::store::KdfParams::fast())),
        )
        .unwrap()
    }

    fn stored_tokens(store: &Store, id: &str) -> OAuthTokens {
        let raw = store.get(KIND, id).unwrap().unwrap();
        oauth_tokens(&serde_json::from_slice::<AccountConfig>(&raw).unwrap())
            .unwrap()
            .clone()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn three_forks_of_an_expired_account_refresh_once() {
        let dir = tempfile::tempdir().unwrap();
        let store = new_store(dir.path());
        let server = token_server(false);
        let cfg = oauth_cfg(-10);
        save(&store, &cfg).unwrap();
        let root = forkable(&cfg, &store, &server.url);
        let mut tasks = Vec::new();
        for _ in 0..3 {
            let mut f = root.forked();
            tasks.push(tokio::spawn(async move { f.refresh_if_due().await }));
        }
        for t in tasks {
            t.await.unwrap().unwrap();
        }
        assert_eq!(server.requests.load(std::sync::atomic::Ordering::SeqCst), 1);
        let saved = stored_tokens(&store, &cfg.id);
        assert_eq!(saved.refresh_token, "refresh-1");
        assert_eq!(saved.access_token, "access-token-rotated-1");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_fork_started_after_a_refresh_uses_the_saved_tokens() {
        let dir = tempfile::tempdir().unwrap();
        let store = new_store(dir.path());
        let server = token_server(false);
        let cfg = oauth_cfg(-10);
        save(&store, &cfg).unwrap();
        forkable(&cfg, &store, &server.url)
            .refresh_if_due()
            .await
            .unwrap();
        let mut late = forkable(&cfg, &store, &server.url);
        late.refresh_if_due().await.unwrap();
        assert_eq!(server.requests.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(oauth_tokens(&late.cfg).unwrap().refresh_token, "refresh-1");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn tokens_are_refreshed_only_inside_the_margin() {
        let dir = tempfile::tempdir().unwrap();
        let store = new_store(dir.path());
        let server = token_server(false);
        let outside = oauth_cfg(130);
        forkable(&outside, &store, &server.url)
            .refresh_if_due()
            .await
            .unwrap();
        assert_eq!(server.requests.load(std::sync::atomic::Ordering::SeqCst), 0);
        let inside = oauth_cfg(100);
        forkable(&inside, &store, &server.url)
            .refresh_if_due()
            .await
            .unwrap();
        assert_eq!(server.requests.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn invalid_grant_is_an_auth_failure() {
        let dir = tempfile::tempdir().unwrap();
        let store = new_store(dir.path());
        let server = token_server(true);
        let err = forkable(&oauth_cfg(-10), &store, &server.url)
            .refresh_if_due()
            .await
            .unwrap_err();
        assert!(
            matches!(err, BackendError::Auth(ref m) if m.contains("invalid_grant")),
            "{err:?}"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_unreachable_token_server_is_a_connection_error() {
        let dir = tempfile::tempdir().unwrap();
        let store = new_store(dir.path());
        let dead = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            format!("http://127.0.0.1:{}/token", l.local_addr().unwrap().port())
        };
        let err = forkable(&oauth_cfg(-10), &store, &dead)
            .refresh_if_due()
            .await
            .unwrap_err();
        assert!(matches!(err, BackendError::Connection(_)), "{err:?}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_save_never_moves_expiry_backwards() {
        let dir = tempfile::tempdir().unwrap();
        let store = new_store(dir.path());
        let newer = oauth_cfg(3000);
        save(&store, &newer).unwrap();
        save_tokens(&store, &oauth_cfg(500)).unwrap();
        assert_eq!(
            stored_tokens(&store, &newer.id),
            oauth_tokens(&newer).unwrap().clone()
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn refreshed_tokens_are_encrypted_in_the_store() {
        let dir = tempfile::tempdir().unwrap();
        let store = new_store(dir.path());
        let server = token_server(false);
        let cfg = oauth_cfg(-10);
        save(&store, &cfg).unwrap();
        forkable(&cfg, &store, &server.url)
            .refresh_if_due()
            .await
            .unwrap();
        drop(store);
        for entry in std::fs::read_dir(dir.path()).unwrap() {
            let bytes = std::fs::read(entry.unwrap().path()).unwrap();
            for needle in [
                "access-token-rotated-1",
                "refresh-1",
                "access-token-original",
            ] {
                assert!(
                    !bytes.windows(needle.len()).any(|w| w == needle.as_bytes()),
                    "{needle} found in the store files"
                );
            }
        }
    }
}
