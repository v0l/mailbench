use super::*;

#[derive(Clone, Debug)]
pub(super) enum Action {
    Flags(FlagChange),
    Move(ms::Folder),
    Delete,
    Restore(Restore),
}

pub(super) struct Later {
    target: u64,
    account: usize,
    message_id: String,
    id: MessageId,
    action: Action,
}

type Waiting = (usize, String, MessageId, Action);

impl Shared {
    fn rebuild_owed(&self) -> bool {
        self.built.load(Ordering::SeqCst) < self.generation.load(Ordering::SeqCst)
            || lock(&self.states)
                .iter()
                .any(|(s, _)| *s == SyncState::Syncing)
    }

    pub(super) fn action_waits_for_build(&self) -> bool {
        let built = self.built.load(Ordering::SeqCst);
        lock(&self.later).iter().any(|l| l.target > built)
    }

    fn moved_on(&self, e: &Entry) -> bool {
        if e.local.is_some() {
            return false;
        }
        let account = &self.accounts[e.account].id;
        self.validity(account, &e.server_folder)
            .is_some_and(|v| v != e.validity)
            || self
                .stored_flags(account, &e.server_folder, e.uid)
                .is_none()
    }

    fn queue_later(&self, waiting: Vec<Waiting>) {
        if waiting.is_empty() {
            return;
        }
        log::debug!("select stage=action_deferred count={}", waiting.len());
        self.refresh();
        let target = self.generation.load(Ordering::SeqCst);
        lock(&self.later).extend(
            waiting
                .into_iter()
                .map(|(account, message_id, id, action)| Later {
                    target,
                    account,
                    message_id,
                    id,
                    action,
                }),
        );
        self.wake.notify_all();
    }
}

impl RealStore {
    pub(super) fn defer_moved(&mut self, ids: &[MessageId], action: Action) -> Vec<MessageId> {
        if !self.shared.rebuild_owed() {
            return ids.to_vec();
        }
        let mut live = Vec::new();
        let mut waiting = Vec::new();
        let mut shown = Vec::new();
        for id in ids {
            let moved = self.entry(*id).ok().filter(|e| self.shared.moved_on(e));
            match moved.and_then(|e| e.message_id.clone().map(|m| (e.account, m))) {
                Some((account, message_id)) => {
                    shown.push(id.0);
                    waiting.push((account, message_id, *id, action.clone()));
                }
                None => live.push(*id),
            }
        }
        match &action {
            Action::Flags(c) => self.shared.patch_many(&shown, |x| {
                x.unread = c.unread.unwrap_or(x.unread);
                x.flagged = c.flagged.unwrap_or(x.flagged);
            }),
            Action::Move(to) => self.shared.patch_many(&shown, |x| x.folder = to.clone()),
            Action::Delete => shown.iter().for_each(|id| self.shared.remove_entry(*id)),
            Action::Restore(_) => {}
        }
        self.shared.queue_later(waiting);
        live
    }

    pub(super) fn defer_restore(&mut self, items: &[Restore]) -> Vec<Restore> {
        if !self.shared.rebuild_owed() {
            return items.to_vec();
        }
        let mut live = Vec::new();
        let mut waiting = Vec::new();
        for r in items {
            let gone = self.entry(r.id).map_or(true, |e| self.shared.moved_on(&e));
            match &r.message_id {
                Some(m) if gone => {
                    waiting.push((r.account, m.clone(), r.id, Action::Restore(r.clone())))
                }
                _ => live.push(r.clone()),
            }
        }
        self.shared.queue_later(waiting);
        live
    }

    fn found_again(&self, later: &Later) -> Option<MessageId> {
        if self.entry(later.id).is_ok() {
            return Some(later.id);
        }
        let wanted = later.message_id.to_lowercase();
        let target = match &later.action {
            Action::Move(to) => Some(to),
            _ => None,
        };
        self.shared.with_cache(|c| {
            let same: Vec<&Entry> = c
                .entries
                .iter()
                .filter(|e| {
                    e.account == later.account
                        && e.message_id
                            .as_ref()
                            .is_some_and(|m| m.to_lowercase() == wanted)
                })
                .collect();
            same.iter()
                .find(|e| target != Some(&e.folder))
                .or(same.first())
                .map(|e| MessageId(e.id))
        })
    }

    fn apply(&mut self, later: &Later, id: MessageId) -> Result<(), StoreError> {
        match &later.action {
            Action::Flags(c) => self.bulk_flags(&[id], *c),
            Action::Move(to) => self.move_to(id, to.clone()),
            Action::Delete => self.delete_forever(&[id]),
            Action::Restore(r) => self.restore(&[Restore { id, ..r.clone() }]),
        }
    }
}

pub(super) fn run_due(shared: &Arc<Shared>) {
    let built = shared.built.load(Ordering::SeqCst);
    let due: Vec<Later> = {
        let mut queue = lock(&shared.later);
        if queue.iter().all(|l| l.target > built) {
            return;
        }
        let (due, rest) = std::mem::take(&mut *queue)
            .into_iter()
            .partition(|l| l.target <= built);
        *queue = rest;
        due
    };
    let mut actor = RealStore {
        shared: shared.clone(),
        threads: Vec::new(),
        tasks: Vec::new(),
    };
    for later in due {
        match actor.found_again(&later) {
            Some(id) => {
                if let Err(e) = actor.apply(&later, id) {
                    log::error!("{:?} was not applied: {e:?}", later.action);
                }
            }
            None if shared.rebuild_owed() => lock(&shared.later).push(later),
            None => log::error!("{:?} was not applied: the message is gone", later.action),
        }
    }
}
