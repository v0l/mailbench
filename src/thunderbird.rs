use rusqlite::{Connection, OpenFlags};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub address: String,
    pub popularity: u32,
}

pub struct Books {
    pub files: usize,
    pub entries: Vec<Entry>,
}

fn is_book(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n == "history.sqlite" || n.starts_with("abook") && n.ends_with(".sqlite"))
}

fn books_in(profile: &Path) -> Result<Vec<PathBuf>, String> {
    let dir = std::fs::read_dir(profile)
        .map_err(|e| format!("could not read {}: {e}", profile.display()))?;
    let mut books: Vec<PathBuf> = dir
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| is_book(p))
        .collect();
    books.sort();
    Ok(books)
}

pub fn read(profile: &Path) -> Result<Books, String> {
    let books = books_in(profile)?;
    if books.is_empty() {
        return Err(format!(
            "no address book in {}; give the Thunderbird profile folder",
            profile.display()
        ));
    }
    let mut entries = Vec::new();
    for book in &books {
        let cards = cards(book).map_err(|e| format!("could not read {}: {e}", book.display()))?;
        for card in cards.values() {
            entries.extend(card_entries(card));
        }
    }
    Ok(Books {
        files: books.len(),
        entries,
    })
}

type Card = BTreeMap<String, String>;

fn cards(book: &Path) -> rusqlite::Result<BTreeMap<String, Card>> {
    let conn = Connection::open_with_flags(book, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut statement = conn.prepare("SELECT card, name, value FROM properties")?;
    let mut rows = statement.query([])?;
    let mut cards: BTreeMap<String, Card> = BTreeMap::new();
    while let Some(row) = rows.next()? {
        let value: Option<String> = row.get(2)?;
        cards
            .entry(row.get(0)?)
            .or_default()
            .insert(row.get(1)?, value.unwrap_or_default());
    }
    Ok(cards)
}

fn card_entries(card: &Card) -> impl Iterator<Item = Entry> {
    let field = |key: &str| card.get(key).map_or("", |v| v.trim());
    let mut name = field("DisplayName").to_string();
    if name.is_empty() {
        name = format!("{} {}", field("FirstName"), field("LastName"))
            .trim()
            .to_string();
    }
    let popularity = field("PopularityIndex").parse().unwrap_or(0);
    ["PrimaryEmail", "SecondEmail"]
        .map(|key| field(key).to_string())
        .into_iter()
        .filter(|address| address.contains('@'))
        .map(move |address| Entry {
            name: name.clone(),
            address,
            popularity,
        })
}
