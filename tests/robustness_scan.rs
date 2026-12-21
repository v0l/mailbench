use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const SERVER_FACING: [&str; 7] = [
    "src/backend",
    "src/real",
    "src/mcp",
    "src/search.rs",
    "src/htmlview.rs",
    "src/attach.rs",
    "src/notify.rs",
];

const PANICKING_CALLS: [&str; 4] = [".unwrap()", ".expect(", "unreachable!(", "panic!("];

const INVARIANT_EXPECTS: [(&str, usize); 7] = [
    ("src/attach.rs", 1),
    ("src/backend/imap.rs", 3),
    ("src/backend/smtp.rs", 3),
    ("src/htmlview.rs", 1),
    ("src/notify.rs", 1),
    ("src/real/mod.rs", 1),
    ("src/runtime.rs", 1),
];

const UNBOUNDED_CHANNELS: [(&str, usize); 6] = [
    ("src/backend/imap.rs", 1),
    ("src/backend/jmap.rs", 1),
    ("src/chat/controller.rs", 1),
    ("src/chat/fake.rs", 1),
    ("src/real/mod.rs", 3),
    ("src/runtime.rs", 0),
];

fn sources(root: &Path, out: &mut Vec<PathBuf>) {
    if root.is_file() {
        out.push(root.to_path_buf());
        return;
    }
    for entry in std::fs::read_dir(root).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            sources(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

fn production_text(path: &Path) -> String {
    let text = std::fs::read_to_string(path).unwrap();
    match text.find("#[cfg(test)]") {
        Some(at) => text[..at].to_string(),
        None => text,
    }
}

fn counts(roots: &[&str], needles: &[&str]) -> BTreeMap<String, usize> {
    let base = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    for root in roots {
        sources(&base.join(root), &mut files);
    }
    let mut out = BTreeMap::new();
    for file in files {
        let text = production_text(&file);
        let n: usize = text
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .map(|l| needles.iter().map(|n| l.matches(n).count()).sum::<usize>())
            .sum();
        if n > 0 {
            let rel = file
                .strip_prefix(base)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            out.insert(rel, n);
        }
    }
    out
}

#[test]
fn server_facing_code_adds_no_new_panicking_call() {
    let found = counts(&SERVER_FACING, &PANICKING_CALLS);
    let known: BTreeMap<String, usize> = INVARIANT_EXPECTS
        .iter()
        .filter(|(f, _)| SERVER_FACING.iter().any(|r| f.starts_with(r)))
        .map(|(f, n)| (f.to_string(), *n))
        .collect();
    assert_eq!(
        found, known,
        "a panicking call was added to code that handles server data: return an error instead, or review it and list it in INVARIANT_EXPECTS"
    );
}

#[test]
fn the_unbounded_channels_are_the_reviewed_ones() {
    let found = counts(&["src"], &["unbounded_channel("]);
    let known: BTreeMap<String, usize> = UNBOUNDED_CHANNELS
        .iter()
        .filter(|(_, n)| *n > 0)
        .map(|(f, n)| (f.to_string(), *n))
        .collect();
    assert_eq!(
        found, known,
        "an unbounded channel was added: bound it, or review its producer and list it in UNBOUNDED_CHANNELS"
    );
}
