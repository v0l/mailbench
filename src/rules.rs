use crate::backend::{Address, MessageSummary};
use crate::store::Store;
use serde::{Deserialize, Serialize};

const KIND: &str = "settings";
const KEY: &str = "rules";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rule {
    pub id: u32,
    pub from: Option<String>,
    pub to: Option<String>,
    pub subject: Option<String>,
    pub move_to: Option<String>,
    pub flag: bool,
    pub mark_read: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Verdict {
    pub rules: Vec<u32>,
    pub move_to: Option<String>,
    pub flag: bool,
    pub mark_read: bool,
    pub junk: bool,
}

impl Rule {
    pub fn check(&self) -> Result<(), String> {
        let wanted = [&self.from, &self.to, &self.subject];
        if wanted.iter().all(|w| w.is_none()) {
            return Err("a rule needs from, to or subject".into());
        }
        if wanted.iter().any(|w| w.as_deref() == Some("")) {
            return Err("a rule cannot match an empty text".into());
        }
        if self.move_to.is_none() && !self.flag && !self.mark_read {
            return Err("a rule needs move, flag or mark read".into());
        }
        if self
            .move_to
            .as_deref()
            .is_some_and(|f| f.trim().is_empty() || f.eq_ignore_ascii_case("inbox"))
        {
            return Err("a rule cannot move mail to that folder".into());
        }
        Ok(())
    }

    pub fn matches(&self, m: &MessageSummary) -> bool {
        holds(&self.from, || people(&m.from))
            && holds(&self.to, || people(&m.to))
            && holds(&self.subject, || m.subject.clone().unwrap_or_default())
    }
}

fn holds(wanted: &Option<String>, text: impl FnOnce() -> String) -> bool {
    wanted
        .as_ref()
        .is_none_or(|w| text().to_lowercase().contains(&w.to_lowercase()))
}

fn people(list: &[Address]) -> String {
    list.iter()
        .map(|a| format!("{} <{}>", a.name.as_deref().unwrap_or(""), a.address))
        .collect::<Vec<_>>()
        .join(", ")
}

fn server_says_junk(m: &MessageSummary) -> bool {
    let has = |names: [&str; 2]| {
        m.flags
            .keywords
            .iter()
            .any(|k| names.iter().any(|n| k.eq_ignore_ascii_case(n)))
    };
    has(["$junk", "junk"]) && !has(["$notjunk", "nonjunk"])
}

pub fn decide(rules: &[Rule], m: &MessageSummary) -> Verdict {
    let mut out = Verdict::default();
    for rule in rules.iter().filter(|r| r.matches(m)) {
        out.rules.push(rule.id);
        if out.move_to.is_none() {
            out.move_to = rule.move_to.clone();
        }
        out.flag |= rule.flag;
        out.mark_read |= rule.mark_read;
    }
    out.junk = out.move_to.is_none() && server_says_junk(m);
    out
}

pub fn load(store: &Store) -> Vec<Rule> {
    match store.get(KIND, KEY) {
        Ok(Some(raw)) => serde_json::from_slice(&raw).unwrap_or_else(|e| {
            log::error!("the saved rules cannot be read: {e}");
            Vec::new()
        }),
        Ok(None) => Vec::new(),
        Err(e) => {
            log::error!("the saved rules cannot be read: {e:?}");
            Vec::new()
        }
    }
}

pub fn save(store: &Store, rules: &[Rule]) -> Result<(), String> {
    for rule in rules {
        rule.check()?;
    }
    let raw = serde_json::to_vec(rules).map_err(|e| e.to_string())?;
    store.put(KIND, KEY, &raw).map_err(|e| format!("{e:?}"))
}

pub fn add(store: &Store, mut rule: Rule) -> Result<u32, String> {
    let mut rules = load(store);
    rule.id = rules.iter().map(|r| r.id).max().unwrap_or(0) + 1;
    let id = rule.id;
    rules.push(rule);
    save(store, &rules)?;
    log::info!("rule {id} added");
    Ok(id)
}

pub fn remove(store: &Store, id: u32) -> Result<(), String> {
    let mut rules = load(store);
    let before = rules.len();
    rules.retain(|r| r.id != id);
    if rules.len() == before {
        return Err(format!("no rule {id}"));
    }
    save(store, &rules)?;
    log::info!("rule {id} removed");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mail(from: &str, to: &str, subject: &str, keywords: &[&str]) -> MessageSummary {
        let person = |a: &str| Address {
            name: Some("Pat Example".into()),
            address: a.into(),
        };
        let mut m = MessageSummary {
            from: vec![person(from)],
            to: vec![person(to)],
            subject: Some(subject.into()),
            ..Default::default()
        };
        m.flags.keywords = keywords.iter().map(|k| k.to_string()).collect();
        m
    }

    #[test]
    fn every_condition_must_hold_and_case_is_ignored() {
        let rule = Rule {
            id: 1,
            from: Some("BOSS@".into()),
            subject: Some("report".into()),
            flag: true,
            ..Default::default()
        };
        assert!(rule.matches(&mail("boss@x.org", "me@x.org", "Weekly Report", &[])));
        assert!(!rule.matches(&mail("boss@x.org", "me@x.org", "lunch", &[])));
        assert!(!rule.matches(&mail("peer@x.org", "me@x.org", "report", &[])));
        let to = Rule {
            to: Some("pat example".into()),
            mark_read: true,
            ..Default::default()
        };
        assert!(to.matches(&mail("a@x.org", "list@x.org", "s", &[])));
    }

    #[test]
    fn first_move_wins_and_marks_add_up() {
        let rules = [
            Rule {
                id: 1,
                from: Some("a@".into()),
                move_to: Some("work".into()),
                ..Default::default()
            },
            Rule {
                id: 2,
                from: Some("a@".into()),
                move_to: Some("other".into()),
                mark_read: true,
                ..Default::default()
            },
        ];
        let got = decide(&rules, &mail("a@x.org", "me@x.org", "s", &["$Junk"]));
        assert_eq!(got.rules, [1, 2]);
        assert_eq!(got.move_to.as_deref(), Some("work"));
        assert!(got.mark_read && !got.flag && !got.junk);
    }

    #[test]
    fn the_server_junk_keyword_is_believed_unless_it_says_not_junk() {
        let junk = |k: &[&str]| decide(&[], &mail("a@x.org", "b@x.org", "s", k)).junk;
        assert!(junk(&["$Junk"]));
        assert!(junk(&["Junk"]));
        assert!(!junk(&["$Junk", "$NotJunk"]));
        assert!(!junk(&[]));
    }

    #[test]
    fn a_rule_without_a_condition_or_action_is_refused() {
        assert!(Rule::default().check().is_err());
        let no_action = Rule {
            from: Some("a".into()),
            ..Default::default()
        };
        assert!(no_action.check().is_err());
        let to_inbox = Rule {
            move_to: Some("INBOX".into()),
            ..no_action.clone()
        };
        assert!(to_inbox.check().is_err());
    }
}
