use super::{display, people_key, search_key};
use crate::backend::{Address, MessageSummary};
use std::sync::Arc;

#[derive(Debug, Default, PartialEq)]
pub(super) struct Letter {
    people: Box<[Address]>,
    from_len: u32,
    to_len: u32,
    cc_len: u32,
    cc_stands_in: bool,
    pub subject: String,
    pub message_id: Option<String>,
    pub refs: Box<[String]>,
    pub to_key: String,
    pub search_key: String,
}

pub(super) struct Text {
    pub from: Vec<Address>,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub bcc: Vec<Address>,
    pub subject: String,
    pub message_id: Option<String>,
    pub refs: Vec<String>,
    pub to_key: Option<String>,
    pub cc_stands_in: bool,
}

impl Letter {
    pub fn new(text: Text) -> Arc<Letter> {
        let to_key = text
            .to_key
            .unwrap_or_else(|| people_key(&text.to, &text.cc));
        let lens = [text.from.len(), text.to.len(), text.cc.len()].map(|n| n as u32);
        let mut people = text.from;
        let bcc_shown = text.to.is_empty() && text.cc.is_empty();
        people.extend(text.to);
        people.extend(text.cc);
        if bcc_shown {
            people.extend(text.bcc);
        }
        let mut letter = Letter {
            people: people.into_boxed_slice(),
            from_len: lens[0],
            to_len: lens[1],
            cc_len: lens[2],
            cc_stands_in: text.cc_stands_in,
            subject: text.subject,
            message_id: text.message_id,
            refs: text.refs.into_boxed_slice(),
            to_key,
            search_key: String::new(),
        };
        letter.search_key = search_key(letter.sender(), letter.sender_address(), &letter.subject);
        Arc::new(letter)
    }

    fn senders(&self) -> &[Address] {
        &self.people[..self.from_len as usize]
    }

    fn after_senders(&self) -> &[Address] {
        &self.people[self.from_len as usize..]
    }

    pub fn sender(&self) -> &str {
        self.senders().first().map_or("", display::person)
    }

    pub fn sender_address(&self) -> &str {
        self.senders().first().map_or("", |a| &a.address)
    }

    pub fn to(&self) -> Vec<String> {
        let all = self.after_senders();
        let shown = match (self.to_len as usize, self.cc_len as usize) {
            (0, 0) => all,
            (0, cc) if self.cc_stands_in => &all[..cc],
            (to, _) => &all[..to],
        };
        display::people(shown)
    }

    pub fn cc(&self) -> Vec<String> {
        display::people(&self.after_senders()[self.to_len as usize..][..self.cc_len as usize])
    }

    pub fn seen_people(&self) -> &[Address] {
        &self.people[..(self.from_len + self.to_len + self.cc_len) as usize]
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Stored {
    pub uid: u32,
    pub date: i64,
    pub seen: bool,
    pub flagged: bool,
    pub deleted: bool,
    pub labels: Vec<String>,
    pub letter: Arc<Letter>,
}

impl From<MessageSummary> for Stored {
    fn from(m: MessageSummary) -> Stored {
        let mut refs = m.references;
        refs.extend(m.in_reply_to);
        Stored {
            uid: m.uid,
            date: m.date.unwrap_or(0),
            seen: m.flags.seen,
            flagged: m.flags.flagged,
            deleted: m.flags.deleted,
            labels: m.flags.labels,
            letter: Letter::new(Text {
                from: m.from,
                to: m.to,
                cc: m.cc,
                bcc: m.bcc,
                subject: m.subject.unwrap_or_default(),
                message_id: m.message_id,
                refs,
                to_key: None,
                cc_stands_in: true,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_letter_shows_the_same_people_as_the_summary_it_came_from() {
        let list = |n: usize, tag: &str| -> Vec<Address> {
            (0..n)
                .map(|i| Address {
                    name: (i == 0).then(|| format!(" {tag} Name ")),
                    address: format!("{tag}{i}@x.test"),
                })
                .collect()
        };
        for mask in 0..16 {
            let [from, to, cc, bcc] = [("f", 1), ("t", 2), ("c", 4), ("b", 8)]
                .map(|(tag, bit)| list(if mask & bit != 0 { 2 } else { 0 }, tag));
            let m = MessageSummary {
                from: from.clone(),
                to: to.clone(),
                cc: cc.clone(),
                bcc: bcc.clone(),
                ..Default::default()
            };
            let letter = Stored::from(m).letter;
            assert_eq!(letter.sender(), from.first().map_or("", display::person));
            assert_eq!(letter.to(), display::recipients_of(&to, &cc, &bcc));
            assert_eq!(letter.cc(), display::people(&cc));
            assert_eq!(
                letter.seen_people(),
                [from, to.clone(), cc.clone()].concat()
            );

            let draft = Letter::new(Text {
                from: Vec::new(),
                to: to.clone(),
                cc: cc.clone(),
                bcc: Vec::new(),
                subject: String::new(),
                message_id: None,
                refs: Vec::new(),
                to_key: None,
                cc_stands_in: false,
            });
            assert_eq!(draft.to(), display::people(&to));
            assert_eq!(draft.cc(), display::people(&cc));
        }
    }
}
