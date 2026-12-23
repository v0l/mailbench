use super::model::*;
use super::{FlagWrite, LOCAL_MOVE, Shared, backend_err};
use crate::backend::{Folder as Remote, MessageSummary};
use crate::mailstore::StoreError;
use crate::rules::{self, Rule, Verdict};
use crate::store::Store;
use std::collections::HashSet;
use std::sync::atomic::Ordering;

const RULED: &str = "ruled";
const RETURNING: &str = "$returning";

fn ruled_key(account: &str, message_id: &str) -> String {
    format!("{account}\0{message_id}")
}

fn destination(folders: &[Remote], name: &str) -> String {
    match folder_from_name(&name.to_lowercase()) {
        Some(f) => server_folder(folders, &f).unwrap_or_else(|| default_name(&f).to_string()),
        None => folders
            .iter()
            .find(|f| f.name.eq_ignore_ascii_case(name))
            .map_or_else(|| name.to_string(), |f| f.name.clone()),
    }
}

impl Shared {
    pub(super) fn put_local_move(
        &self,
        store: &Store,
        account: &str,
        folder: &str,
        uid: u32,
        to: &str,
    ) -> Result<(), StoreError> {
        let key = format!("{account}\0{folder}\0{uid:010}");
        store
            .put(LOCAL_MOVE, &key, to.as_bytes())
            .map_err(backend_err)
    }

    pub(super) fn never_rule(&self, account: &str, message_ids: &[String]) {
        let store = self.lock_store();
        for id in message_ids {
            if let Err(e) = store.put(RULED, &ruled_key(account, id), b"") {
                log::error!("a message could not be kept out of the rules: {e:?}");
            }
        }
    }

    pub(super) fn apply_rules(
        &self,
        index: usize,
        folder: &str,
        rules: &[Rule],
        messages: &[MessageSummary],
    ) -> HashSet<u32> {
        let account = self.accounts[index].id.clone();
        let verdicts: Vec<(&MessageSummary, Verdict)> = messages
            .iter()
            .filter(|m| {
                !m.flags.deleted
                    && !m
                        .flags
                        .keywords
                        .iter()
                        .any(|k| k.eq_ignore_ascii_case(RETURNING))
            })
            .map(|m| (m, rules::decide(rules, m)))
            .filter(|(_, v)| v.junk || !v.rules.is_empty())
            .collect();
        let mut handled = HashSet::new();
        if verdicts.is_empty() {
            return handled;
        }
        let folders = self.folders_of(&account);
        let validity = self.validity(&account, folder).unwrap_or(0);
        for (m, verdict) in verdicts {
            match self.file(index, folder, validity, &folders, m, &verdict) {
                Ok(true) => {
                    handled.insert(m.uid);
                }
                Ok(false) => {}
                Err(e) => log::error!("rules {account} uid={}: {e:?}", m.uid),
            }
        }
        self.user_gen.fetch_add(1, Ordering::SeqCst);
        self.refresh();
        self.kick(index);
        handled
    }

    fn file(
        &self,
        index: usize,
        folder: &str,
        validity: u32,
        folders: &[Remote],
        m: &MessageSummary,
        verdict: &Verdict,
    ) -> Result<bool, StoreError> {
        let account = self.accounts[index].id.clone();
        let caps = self.caps_of(index);
        let store = self.lock_store();
        if let Some(id) = &m.message_id {
            let key = ruled_key(&account, id);
            if store.get(RULED, &key).map_err(backend_err)?.is_some() {
                return Ok(false);
            }
            store.put(RULED, &key, b"").map_err(backend_err)?;
        }
        let seen = (verdict.mark_read && !m.flags.seen).then_some(true);
        let flagged = (verdict.flag && !m.flags.flagged).then_some(true);
        if seen.is_some() || flagged.is_some() {
            self.write_flags(
                &store,
                &FlagWrite {
                    index,
                    account: account.clone(),
                    folder: folder.to_string(),
                    uid: m.uid,
                    validity,
                    seen,
                    flagged,
                    server: caps.server_flags,
                },
            )?;
        }
        let to = match &verdict.move_to {
            Some(name) => Some(destination(folders, name)),
            None => verdict.junk.then(|| destination(folders, "junk")),
        };
        if let Some(to) = &to {
            if caps.server_folders {
                self.enqueue(
                    &store,
                    &Op::Move {
                        account: account.clone(),
                        folder: folder.to_string(),
                        uid: m.uid,
                        uid_validity: validity,
                        to: to.clone(),
                    },
                )?;
            } else {
                self.put_local_move(&store, &account, folder, m.uid, to)?;
            }
        }
        log::info!(
            "rules {account} uid={}: rules={:?} junk={} move={to:?} flag={} read={}",
            m.uid,
            verdict.rules,
            verdict.junk,
            verdict.flag,
            verdict.mark_read
        );
        Ok(to.is_some() || verdict.mark_read)
    }
}
