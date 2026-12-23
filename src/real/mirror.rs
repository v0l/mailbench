use super::letter::Stored;
use super::{BUILD_PAGE, lock};
use crate::backend::{Result, StoreSink};
use crate::store::Store;
use std::collections::{BTreeMap, HashSet};
use std::sync::Mutex;

#[derive(Default)]
pub(super) struct Mirror {
    mark: u64,
    loaded: HashSet<String>,
    messages: BTreeMap<String, Stored>,
}

impl Mirror {
    pub fn catch_up(&mut self, store: &Mutex<Store>) -> u64 {
        match self.apply_changes(store) {
            Ok(read) => read,
            Err(e) => {
                log::error!("changed messages were not read, reloading all: {e:?}");
                self.loaded.clear();
                self.messages.clear();
                0
            }
        }
    }

    fn apply_changes(&mut self, store: &Mutex<Store>) -> Result<u64> {
        let (mark, changed) = StoreSink::changed_since(&lock(store), self.mark)?;
        let changed: Vec<String> = changed
            .into_iter()
            .filter(|id| self.loaded.contains(StoreSink::prefix_of(id)))
            .collect();
        for batch in changed.chunks(BUILD_PAGE) {
            let store = lock(store);
            for id in batch {
                match StoreSink::summary_at(&store, id)? {
                    Some(m) => self.messages.insert(id.clone(), m.into()),
                    None => self.messages.remove(id),
                };
            }
        }
        self.mark = mark;
        Ok(changed.len() as u64)
    }

    pub fn load(&mut self, store: &Mutex<Store>, account: &str, folder: &str) -> (String, u64) {
        let prefix = StoreSink::new(&lock(store), account, true)
            .folder_prefix(folder)
            .unwrap_or_default();
        if prefix.is_empty() || self.loaded.contains(&prefix) {
            return (prefix, 0);
        }
        let stale: Vec<String> = self.range(&prefix).map(|(id, _)| id.clone()).collect();
        for id in stale {
            self.messages.remove(&id);
        }
        let mut read = 0;
        let mut after: Option<String> = None;
        loop {
            let page = StoreSink::new(&lock(store), account, true).messages_page(
                folder,
                after.as_deref(),
                BUILD_PAGE,
            );
            let page = match page {
                Ok(page) => page,
                Err(e) => {
                    log::error!("a folder was not read whole: {e:?}");
                    return (prefix, read);
                }
            };
            let Some((last, _)) = page.last() else { break };
            after = Some(last.clone());
            read += page.len() as u64;
            self.messages
                .extend(page.into_iter().map(|(id, m)| (id, m.into())));
        }
        self.loaded.insert(prefix.clone());
        (prefix, read)
    }

    pub fn folder<'a>(&'a self, prefix: &'a str) -> impl Iterator<Item = &'a Stored> {
        self.range(prefix).map(|(_, m)| m)
    }

    fn range<'a>(&'a self, prefix: &'a str) -> impl Iterator<Item = (&'a String, &'a Stored)> {
        self.messages
            .range(prefix.to_string()..)
            .take_while(move |(id, _)| !prefix.is_empty() && id.starts_with(prefix))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{Flags, MessageSummary, SyncSink};
    use crate::store::KdfParams;

    fn message(uid: u32) -> MessageSummary {
        MessageSummary {
            uid,
            subject: Some(format!("m{uid}")),
            ..Default::default()
        }
    }

    type Change = fn(&Store, &mut StoreSink<'_>);

    #[test]
    fn every_sync_change_reaches_the_mirror_by_reading_only_what_changed() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::create(
            &dir.path().join("mail.db"),
            None,
            Some(("pw", KdfParams::fast())),
        )
        .unwrap();
        let mut sink = StoreSink::new(&store, "a", true);
        sink.put_summaries("INBOX", &(1..=20).map(message).collect::<Vec<_>>())
            .unwrap();
        sink.put_summaries("Sent", &[message(1)]).unwrap();
        let other = store.try_clone().unwrap();
        let store = Mutex::new(store);
        let mut mirror = Mirror::default();
        mirror.catch_up(&store);
        assert_eq!(mirror.load(&store, "a", "INBOX").1, 20);
        assert_eq!(mirror.load(&store, "a", "Sent").1, 1);

        let changes: [(&str, Change, u64); 6] = [
            (
                "put_summaries",
                |_, s| s.put_summaries("INBOX", &[message(21)]).unwrap(),
                1,
            ),
            (
                "put_flags",
                |_, s| {
                    let seen = Flags {
                        seen: true,
                        ..Default::default()
                    };
                    s.put_flags("INBOX", &[(2, seen.clone()), (3, seen)])
                        .unwrap();
                },
                2,
            ),
            (
                "retain_uids",
                |_, s| {
                    s.retain_uids("INBOX", &(2..=21).collect::<Vec<_>>())
                        .unwrap()
                },
                1,
            ),
            ("reset_folder", |_, s| s.reset_folder("Sent").unwrap(), 1),
            (
                "put_body",
                |_, s| s.put_body("INBOX", 2, b"Subject: m2\r\n\r\nx").unwrap(),
                0,
            ),
            (
                "purge",
                |store, _| StoreSink::purge(store, "a").unwrap(),
                20,
            ),
        ];
        for (name, change, expected) in changes {
            let prefixes = [
                mirror.load(&store, "a", "INBOX").0,
                mirror.load(&store, "a", "Sent").0,
            ];
            change(&other, &mut StoreSink::new(&other, "a", true));
            assert_eq!(mirror.catch_up(&store), expected, "{name}");
            for (folder, prefix) in ["INBOX", "Sent"].into_iter().zip(&prefixes) {
                let stored = StoreSink::new(&other, "a", true).messages(folder).unwrap();
                let stored: Vec<Stored> = stored.into_iter().map(Stored::from).collect();
                let held: Vec<Stored> = mirror.folder(prefix).cloned().collect();
                if name != "purge" {
                    assert_eq!(held, stored, "{name} {folder}");
                } else {
                    assert!(held.is_empty(), "{name} {folder}");
                }
            }
        }
    }
}
