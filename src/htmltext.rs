use html_to_markdown_rs::{ConversionOptions, OutputFormat, convert};
use mail_parser::{Message, PartKind};

pub fn html_to_text(html: &str) -> String {
    convert(
        html,
        ConversionOptions {
            output_format: OutputFormat::Plain,
            ..Default::default()
        },
    )
    .ok()
    .and_then(|r| r.content)
    .filter(|c| !c.trim().is_empty())
    .unwrap_or_else(|| mail_parser::html_to_text(html))
}

pub fn message_text(msg: &Message<'_>) -> String {
    msg.text_body()
        .filter_map(|p| {
            let text = p.text()?;
            Some(match p.kind() {
                PartKind::Html => html_to_text(&text),
                _ => text.into_owned(),
            })
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heading_and_paragraph_become_separate_blocks() {
        let t = html_to_text("<h2>Invoice ready</h2><p>Your total is 90 EUR.</p>");
        assert_eq!(t.trim(), "Invoice ready\n\nYour total is 90 EUR.");
    }

    #[test]
    fn html_only_mail_has_paragraphs_per_block() {
        let raw = b"From: a@x.test\r\nSubject: s\r\nContent-Type: text/html\r\n\r\n<h2>Invoice ready</h2><p>Your total is 90 EUR.</p>\r\n";
        let msg = mail_parser::MessageParser::default().parse(raw).unwrap();
        assert_eq!(
            message_text(&msg).trim(),
            "Invoice ready\n\nYour total is 90 EUR."
        );
    }
}
