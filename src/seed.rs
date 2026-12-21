use crate::accounts::{self, AccountConfig, Credential};
use crate::autodetect::ServerSettings;
use crate::backend::Security;
use crate::store::Store;
use serde::Deserialize;

pub const SEED_FILE: &str = "mailbench.toml";
pub const SEED_MARKER: &str = "seeded";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Seed {
    #[serde(default)]
    pub log_level: Option<String>,
    #[serde(default)]
    pub log_keep: Option<u32>,
    #[serde(default)]
    pub prefs: PrefsSeed,
    #[serde(default)]
    pub agents: AgentsSeed,
    #[serde(default)]
    pub accounts: Vec<AccountSeed>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrefsSeed {
    #[serde(default)]
    pub theme: Option<String>,
    #[serde(default)]
    pub plain_text_only: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentsSeed {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub port: Option<u16>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountSeed {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    pub address: String,
    pub imap: ServerSeed,
    pub smtp: ServerSeed,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerSeed {
    pub host: String,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub security: Option<String>,
}

pub fn seed_path(dir: &std::path::Path) -> std::path::PathBuf {
    dir.join(SEED_FILE)
}

fn security_of(text: &str) -> Option<Security> {
    match text.to_lowercase().as_str() {
        "tls" => Some(Security::Tls),
        "starttls" => Some(Security::StartTls),
        "plain" | "none" => Some(Security::Plain),
        _ => None,
    }
}

pub fn parse(text: &str) -> Result<Seed, String> {
    toml::from_str(text).map_err(|e| e.to_string())
}

pub fn applied(store: &Store) -> bool {
    store
        .get(crate::prefs::SETTINGS_KIND, SEED_MARKER)
        .ok()
        .flatten()
        .is_some()
}

pub fn mark_applied(store: &Store) -> Result<(), String> {
    store
        .put(crate::prefs::SETTINGS_KIND, SEED_MARKER, b"1")
        .map_err(|e| e.to_string())
}

pub fn apply(store: &Store, seed: &Seed) -> Result<Vec<String>, String> {
    let mut notes = Vec::new();
    if let Some(level) = &seed.log_level {
        let parsed = crate::log::level_from_name(level)
            .ok_or_else(|| format!("unknown log level {level}"))?;
        crate::log::save_level(store, parsed)?;
        notes.push(format!("log level {level}"));
    }
    if let Some(keep) = seed.log_keep {
        crate::log::save_keep(store, keep)?;
        notes.push(format!("log keep {keep}"));
    }
    if seed.prefs.theme.is_some() || seed.prefs.plain_text_only.is_some() {
        let mut prefs = crate::prefs::load(store);
        if let Some(theme) = &seed.prefs.theme {
            prefs.theme = match theme.to_lowercase().as_str() {
                "light" => crate::prefs::Theme::Light,
                "dark" => crate::prefs::Theme::Dark,
                _ => crate::prefs::Theme::System,
            };
            notes.push(format!("theme {theme}"));
        }
        if let Some(plain) = seed.prefs.plain_text_only {
            prefs.plain_text_only = plain;
            notes.push(format!("plain_text_only {plain}"));
        }
        crate::prefs::save(store, &prefs)?;
    }
    if seed.agents.enabled.is_some() || seed.agents.port.is_some() {
        let mut prefs = crate::mcp::prefs::load(store);
        if let Some(enabled) = seed.agents.enabled {
            prefs.enabled = enabled;
            notes.push(format!("agents {enabled}"));
        }
        if let Some(port) = seed.agents.port {
            prefs.port = port;
            notes.push(format!("agent port {port}"));
        }
        crate::mcp::prefs::save(store, &prefs)?;
    }
    for account in &seed.accounts {
        let security = |s: &ServerSeed, fallback: Security| -> Result<Security, String> {
            match &s.security {
                Some(text) => security_of(text)
                    .ok_or_else(|| format!("account {}: unknown security {text}", account.id)),
                None => Ok(fallback),
            }
        };
        let imap_port = account
            .imap
            .port
            .ok_or_else(|| format!("account {} has no incoming port", account.id))?;
        let smtp_port = account
            .smtp
            .port
            .ok_or_else(|| format!("account {} has no outgoing port", account.id))?;
        let cfg = AccountConfig {
            id: account.id.clone(),
            name: account
                .name
                .clone()
                .unwrap_or_else(|| account.address.clone()),
            display_name: String::new(),
            signature: String::new(),
            address: account.address.clone(),
            username: account.address.clone(),
            imap: ServerSettings::new(
                &account.imap.host,
                imap_port,
                security(&account.imap, Security::Tls)?,
            ),
            smtp: ServerSettings::new(
                &account.smtp.host,
                smtp_port,
                security(&account.smtp, Security::StartTls)?,
            ),
            credential: Credential::Password(String::new()),
            backfill: Default::default(),
            notify: Default::default(),
            sync: Default::default(),
        };
        accounts::save(store, &cfg).map_err(|e| format!("{e:?}"))?;
        notes.push(format!("account {}", account.id));
    }
    Ok(notes)
}

pub fn run(dir: &std::path::Path, store: &Store) -> Result<Vec<String>, String> {
    let path = seed_path(dir);
    if !path.exists() || applied(store) {
        return Ok(Vec::new());
    }
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let seed = parse(&text)?;
    let notes = apply(store, &seed)?;
    mark_applied(store)?;
    let renamed = path.with_extension("toml.seeded");
    std::fs::rename(&path, &renamed).ok();
    Ok(notes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::create(
            &dir.path().join("mail.db"),
            None,
            Some(("pw", crate::store::KdfParams::fast())),
        )
        .unwrap();
        (dir, store)
    }

    #[test]
    fn an_unknown_key_is_an_error_naming_it() {
        let err = parse("[prefs]\nnonsense = true\n").unwrap_err();
        assert!(err.contains("nonsense"), "{err}");
    }

    #[test]
    fn the_seed_is_read_once_and_then_renamed() {
        let (dir, store) = store();
        std::fs::write(
            seed_path(dir.path()),
            r#"
log_level = "debug"

[prefs]
plain_text_only = true

[[accounts]]
id = "work"
address = "me@work.example"
imap = { host = "imap.work.example", port = 993 }
smtp = { host = "smtp.work.example", port = 465 }
"#,
        )
        .unwrap();
        let notes = run(dir.path(), &store).unwrap();
        assert_eq!(
            notes,
            vec!["log level debug", "plain_text_only true", "account work"]
        );
        assert!(!seed_path(dir.path()).exists());
        assert!(seed_path(dir.path()).with_extension("toml.seeded").exists());
        assert!(applied(&store));
        let prefs = crate::prefs::load(&store);
        assert!(prefs.plain_text_only);
        let cfg = accounts::load_all(&store);
        assert_eq!(cfg.len(), 1);
        assert_eq!(cfg[0].id, "work");
        assert_eq!(cfg[0].imap.port, 993);
        assert_eq!(cfg[0].smtp.port, 465);
        assert!(matches!(cfg[0].smtp.security, Security::StartTls));
        assert!(run(dir.path(), &store).unwrap().is_empty());
    }

    #[test]
    fn a_missing_seed_file_changes_nothing() {
        let (dir, store) = store();
        assert!(run(dir.path(), &store).unwrap().is_empty());
        assert!(!applied(&store));
    }
}
