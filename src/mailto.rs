use percent_encoding::percent_decode_str;
use std::str::FromStr;
use url::Url;

#[derive(Clone, PartialEq, Eq)]
pub struct Mailto {
    link: String,
    pub to: String,
    pub cc: String,
    pub subject: String,
    pub body: String,
    pub in_reply_to: Option<String>,
}

impl std::fmt::Debug for Mailto {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Mailto")
    }
}

impl Mailto {
    pub fn link(&self) -> &str {
        &self.link
    }
}

fn decoded(part: &str) -> String {
    percent_decode_str(part).decode_utf8_lossy().into_owned()
}

fn one_line(part: &str) -> String {
    decoded(part)
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .trim()
        .to_string()
}

fn lines(part: &str) -> String {
    decoded(part).replace("\r\n", "\n").replace('\r', "\n")
}

fn add(list: &mut String, more: String) {
    if more.is_empty() {
        return;
    }
    if !list.is_empty() {
        list.push_str(", ");
    }
    list.push_str(&more);
}

impl FromStr for Mailto {
    type Err = String;

    fn from_str(text: &str) -> Result<Mailto, String> {
        let url = Url::parse(text).map_err(|e| format!("not a mailto link: {e}"))?;
        if url.scheme() != "mailto" {
            return Err("not a mailto link".into());
        }
        let mut mail = Mailto {
            link: url.as_str().to_string(),
            to: one_line(url.path()),
            cc: String::new(),
            subject: String::new(),
            body: String::new(),
            in_reply_to: None,
        };
        for field in url.query().unwrap_or_default().split('&') {
            let (name, value) = field.split_once('=').unwrap_or((field, ""));
            match decoded(name).to_ascii_lowercase().as_str() {
                "to" => add(&mut mail.to, one_line(value)),
                "cc" => add(&mut mail.cc, one_line(value)),
                "subject" => mail.subject = one_line(value),
                "body" => mail.body = lines(value),
                "in-reply-to" => mail.in_reply_to = Some(one_line(value)).filter(|v| !v.is_empty()),
                _ => {}
            }
        }
        Ok(mail)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields_are_decoded_and_plus_stays_a_plus() {
        let m: Mailto = "mailto:a+b@x.test,c@x.test?to=d@x.test&cc=e@x.test&Subject=1+1%20%C3%A9&body=one%0D%0Atwo&in-reply-to=%3Cid@x%3E"
            .parse()
            .unwrap();
        assert_eq!(m.to, "a+b@x.test,c@x.test, d@x.test");
        assert_eq!(m.cc, "e@x.test");
        assert_eq!(m.subject, "1+1 é");
        assert_eq!(m.body, "one\ntwo");
        assert_eq!(m.in_reply_to.as_deref(), Some("<id@x>"));
    }

    #[test]
    fn hidden_recipients_and_header_breaks_are_not_taken() {
        let m: Mailto = "mailto:a@x.test?bcc=spy@x.test&from=me@x.test&subject=a%0D%0ABcc:%20s@x"
            .parse()
            .unwrap();
        assert_eq!(m.to, "a@x.test");
        assert_eq!(m.cc, "");
        assert_eq!(m.subject, "a  Bcc: s@x");
        assert!(!format!("{m:?}").contains("x.test"));
    }

    #[test]
    fn other_schemes_and_words_are_refused() {
        assert!("https://x.test".parse::<Mailto>().is_err());
        assert!("lsit".parse::<Mailto>().is_err());
    }
}
