//! National library catalogues, asked over Z39.50. Their records are made by librarians, so they
//! are the best source of titles, authors and publishing data, but have no covers or annotations.

use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use regex::Regex;

use crate::isbn::normalize_to_isbn13;
use crate::lookup::LookupMetadata;
use crate::parser::{MAX_GENRES, clean_text, first_year, normalize_language};
use crate::z3950::{self, Server};

/// Union catalogue of Czech libraries. It has older Slovak books too, but few recent ones.
pub const DEFAULT_SERVERS: &str = "aleph.nkp.cz:9991/SKC-UTF";
/// How long to leave a server alone after it failed.
const RETRY_AFTER: Duration = Duration::from_secs(600);

/// Everything up to the pages in e.g. "xxxvii, 1277 s. ;" or "221 stran".
static PAGES: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(.*?[0-9][\])]*)\s*(?:s\b|str|p\b|pages)").unwrap());
static NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[0-9]+").unwrap());

pub struct LibraryClient {
    servers: Vec<(Server, Mutex<Option<Instant>>)>,
}

impl LibraryClient {
    pub fn new(servers: Vec<Server>) -> Self {
        Self {
            servers: servers
                .into_iter()
                .map(|server| (server, Mutex::new(None)))
                .collect(),
        }
    }

    /// Comma-separated `host:port/database`, or `none`.
    pub fn parse_servers(raw: &str) -> Result<Vec<Server>, String> {
        if raw.trim().eq_ignore_ascii_case("none") {
            return Ok(Vec::new());
        }
        raw.split(',').map(str::parse).collect()
    }

    /// The first server that has the book wins. Failing servers are logged and skipped: they only
    /// improve on the other sources, so they must not get in the way of a lookup.
    pub async fn lookup_isbn(&self, isbn13: &str) -> Option<LookupMetadata> {
        for (server, failed_at) in &self.servers {
            let last_failure = *failed_at.lock().expect("server lock poisoned");
            if last_failure.is_some_and(|at| at.elapsed() < RETRY_AFTER) {
                continue;
            }
            match z3950::find_by_isbn(server, isbn13).await {
                Ok(records) => {
                    if let Some(book) = best_record(&records, &server.database, isbn13) {
                        return Some(book);
                    }
                }
                Err(error) => {
                    eprintln!("[home-library] library server {server} failed: {error}");
                    *failed_at.lock().expect("server lock poisoned") = Some(Instant::now());
                }
            }
        }
        None
    }
}

/// A record of the national bibliography if there is one, otherwise the most thorough one. A union
/// catalogue also has sketchy or inaccurate records from other libraries.
fn best_record(records: &[Vec<u8>], database: &str, isbn13: &str) -> Option<LookupMetadata> {
    let quality = |record: &MarcRecord| {
        let is_national = record.all("015").next().is_some();
        // Fields from 900 up are local, such as the list of owners.
        let fields = record.fields.iter().filter(|(tag, _)| *tag < "900");
        (is_national, fields.count())
    };
    records
        .iter()
        .filter_map(|record| MarcRecord::parse(record))
        .filter(|record| record.has_isbn(isbn13))
        .max_by_key(quality)
        .and_then(|record| record.metadata(database, isbn13))
}

struct MarcRecord<'a> {
    fields: Vec<(&'a str, &'a str)>,
}

impl<'a> MarcRecord<'a> {
    /// Parse a UTF-8 record: a 24-byte leader, a directory of 12-byte entries, then the fields.
    fn parse(raw: &'a [u8]) -> Option<Self> {
        let number = |from: usize, to: usize| -> Option<usize> {
            std::str::from_utf8(raw.get(from..to)?).ok()?.parse().ok()
        };
        let data_start = number(12, 17)?;
        let mut fields = Vec::new();
        let mut entry = 24;
        while entry + 12 < data_start {
            let start = data_start + number(entry + 7, entry + 12)?;
            let end = start + number(entry + 3, entry + 7)?;
            let field = std::str::from_utf8(raw.get(start..end)?).ok()?;
            let tag = std::str::from_utf8(raw.get(entry..entry + 3)?).ok()?;
            fields.push((tag, field.trim_end_matches('\u{1e}')));
            entry += 12;
        }
        Some(Self { fields })
    }

    fn all(&self, tag: &str) -> impl Iterator<Item = &'a str> {
        self.fields
            .iter()
            .filter(move |(other, _)| *other == tag)
            .map(|(_, field)| *field)
    }

    fn has_isbn(&self, isbn13: &str) -> bool {
        self.all("020")
            .filter_map(|field| subfield(field, 'a'))
            // Old records have the binding after the number: "80-7237-180-0 (brož.)".
            .filter_map(|isbn| normalize_to_isbn13(isbn.split(' ').next()?).ok())
            .any(|isbn| isbn == isbn13)
    }

    fn metadata(&self, database: &str, isbn13: &str) -> Option<LookupMetadata> {
        let title_field = self.all("245").next()?;
        let mut title = trim_punctuation(&subfield(title_field, 'a')?);
        // Number and name of the volume.
        for part in ['n', 'p']
            .iter()
            .filter_map(|code| subfield(title_field, *code))
        {
            title = format!("{title}. {}", trim_punctuation(&part));
        }
        // After "=" comes the title in another language, not a subtitle.
        let is_parallel = title_field.contains("=\u{1f}b");
        let subtitle = subfield(title_field, 'b')
            .filter(|_| !is_parallel)
            .map(|subtitle| trim_punctuation(&subtitle));

        let is_author = |field: &&str| subfields(field).any(|(code, v)| code == '4' && v == "aut");
        let mut authors: Vec<String> = Vec::new();
        for field in self.all("100").chain(self.all("700").filter(is_author)) {
            let name = subfield(field, 'a').map(|name| person_name(&name));
            authors.extend(name.filter(|name| !authors.contains(name)));
        }

        // 264 replaced 260; its second indicator tells the publisher from the printer.
        let published = self
            .all("264")
            .find(|field| field.as_bytes().get(1) == Some(&b'1'))
            .or_else(|| self.all("260").next());
        let published = |code| published.and_then(|field| subfield(field, code));
        let fixed = self.all("008").next();
        let fixed = |from, to| fixed.and_then(|field| field.get(from..to));

        let mut genres: Vec<String> = Vec::new();
        for genre in self.all("655").filter_map(|field| subfield(field, 'a')) {
            let genre = trim_punctuation(&genre);
            if genres.len() < MAX_GENRES && !genres.contains(&genre) {
                genres.push(genre);
            }
        }

        Some(LookupMetadata {
            isbn13: isbn13.to_string(),
            title: Some(title).filter(|title| !title.is_empty())?,
            subtitle: subtitle.filter(|subtitle| !subtitle.is_empty()),
            authors,
            publisher: published('b')
                .map(|name| trim_punctuation(&name))
                .filter(|name| !name.is_empty()),
            published_year: published('c')
                .and_then(|date| first_year(&date))
                .or_else(|| fixed(7, 11).and_then(first_year)),
            language: fixed(35, 38)
                // Undetermined, several languages, no language.
                .filter(|code| !["und", "mul", "zxx", "|||", "   "].contains(code))
                .and_then(normalize_language),
            pages: self
                .all("300")
                .next()
                .and_then(|field| pages(&subfield(field, 'a')?)),
            rating: None,
            genres,
            description: self.all("520").find_map(|field| subfield(field, 'a')),
            cover_url: None,
            source_id: self.all("001").next().map(|id| format!("{database}:{id}")),
            source_url: None,
            source: "library".into(),
        })
    }
}

fn subfields(field: &str) -> impl Iterator<Item = (char, &str)> {
    field.split('\u{1f}').skip(1).filter_map(|part| {
        let code = part.chars().next()?;
        Some((code, &part[code.len_utf8()..]))
    })
}

fn subfield(field: &str, wanted: char) -> Option<String> {
    let (_, value) = subfields(field).find(|(code, _)| *code == wanted)?;
    // Control characters mark an initial article, which is not sorted by.
    let value = clean_text(&value.replace(|ch: char| ch.is_control(), ""));
    (!value.is_empty()).then_some(value)
}

/// Remove the punctuation that introduces the next part of a library record.
fn trim_punctuation(value: &str) -> String {
    let value = value.trim_end_matches([' ', '/', ':', ';', '=', ',']);
    let is_sentence_end = value.ends_with('.') && !value.ends_with("..");
    let word = value
        .trim_end_matches('.')
        .rsplit(' ')
        .next()
        .unwrap_or_default();
    // Keep the dot of an abbreviation or initial, such as "a.s." or "Co.".
    if is_sentence_end && word.chars().count() > 3 && !word.contains('.') {
        return value.trim_end_matches('.').to_string();
    }
    value.to_string()
}

/// "Fronek, Josef," -> "Josef Fronek"
fn person_name(name: &str) -> String {
    let name = trim_punctuation(name);
    match name.split_once(", ") {
        Some((last, first)) => format!("{first} {last}"),
        None => name,
    }
}

fn pages(extent: &str) -> Option<u32> {
    let numbers = PAGES.captures(extent)?.get(1)?.as_str();
    NUMBER
        .find_iter(numbers)
        .filter_map(|number| number.as_str().parse().ok())
        .max()
        .filter(|pages| *pages > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::z3950::tests::{HITS, NO_HITS, fake_server};

    const ISBN: &str = "9788085927481";

    /// `$` stands for the subfield separator.
    fn marc(fields: &[(&str, &str)]) -> Vec<u8> {
        let mut directory = String::new();
        let mut data = String::new();
        for (tag, value) in fields {
            let value = format!("{}\u{1e}", value.replace('$', "\u{1f}"));
            directory += &format!("{tag}{:04}{:05}", value.len(), data.len());
            data += &value;
        }
        let start = 24 + directory.len() + 1;
        let length = start + data.len() + 1;
        format!("{length:05}nam a22{start:05} i 4500{directory}\u{1e}{data}\u{1d}").into_bytes()
    }

    fn read(fields: &[(&str, &str)]) -> LookupMetadata {
        let isbn = [("020", "  $a80-85927-48-9 (brož.)")];
        best_record(&[marc(&[&isbn, fields].concat())], "DB", ISBN).unwrap()
    }

    #[tokio::test]
    async fn reads_the_best_record_and_skips_failing_servers() {
        let closed: Server = "127.0.0.1:1/X".parse().unwrap();
        let without = fake_server(NO_HITS).await;
        let client = LibraryClient::new(vec![closed, without, fake_server(HITS).await]);
        let expected = LookupMetadata {
            isbn13: ISBN.into(),
            title: "Anglicko-český, česko-anglický slovník".into(),
            subtitle: None,
            authors: vec!["Josef Fronek".into()],
            publisher: Some("Leda".into()),
            published_year: Some("1998".into()),
            language: Some("en".into()),
            pages: Some(1277),
            rating: None,
            genres: vec!["dvojjazyčné překladové slovníky".into()],
            description: Some(
                "Největší jednosvazkový oboustranný slovník určený pro nejširší použití z obou jazykových stran - pro Čechy i anglofonní uživatele."
                    .into(),
            ),
            cover_url: None,
            source_id: Some("SKC-UTF:990006218420106986".into()),
            source_url: None,
            source: "library".into(),
        };
        assert_eq!(client.lookup_isbn(ISBN).await, Some(expected));
        let failures: Vec<bool> = client
            .servers
            .iter()
            .map(|(_, failed_at)| failed_at.lock().unwrap().is_some())
            .collect();
        assert_eq!(failures, [true, false, false]);
        // Records of another book are not accepted.
        assert_eq!(client.lookup_isbn("9788055147079").await, None);
    }

    #[test]
    fn reads_a_slovak_record() {
        let book = read(&[
            ("008", "241127s2023    xo            001 0 slo  "),
            ("100", "1 $aMole, Tom,$d1976-$4aut"),
            (
                "245",
                "10$aTajný život kníh :$bprečo knihy znamenajú viac /$cpreložila I. K.",
            ),
            ("264", " 4$c©2020"),
            ("264", " 1$aBratislava :$bIkar,$c2023"),
            ("300", "  $a221 stran"),
            ("700", "1 $aKrekáňová, Ivana$4trl"),
            ("700", "1 $aNovák, Ján,$4aut"),
        ]);
        assert_eq!(book.title, "Tajný život kníh");
        assert_eq!(book.subtitle.as_deref(), Some("prečo knihy znamenajú viac"));
        assert_eq!(book.authors, ["Tom Mole", "Ján Novák"]);
        assert_eq!(book.publisher.as_deref(), Some("Ikar"));
        assert_eq!(book.published_year.as_deref(), Some("2023"));
        assert_eq!(book.language.as_deref(), Some("sk"));
        assert_eq!(book.pages, Some(221));
    }

    #[test]
    fn reads_volumes_and_incomplete_records() {
        let book = read(&[
            ("008", "940418s1993    xr a          000 p und  "),
            ("245", "14$a\u{98}The \u{9c}saga.$n2. díl,$pNávrat /$cX"),
        ]);
        assert_eq!(book.title, "The saga. 2. díl. Návrat");
        assert_eq!(book.published_year.as_deref(), Some("1993"));
        assert_eq!(book.language, None);
        assert!(book.authors.is_empty());
        assert!(best_record(&[marc(&[("020", "  $a80-85927-48-9")])], "DB", ISBN).is_none());
        let mut cut = marc(&[("245", "10$aX")]);
        cut.truncate(40);
        assert!(MarcRecord::parse(&cut).is_none());
        assert!(MarcRecord::parse(b"00010").is_none());
    }

    #[test]
    fn reads_page_counts_and_trims_punctuation() {
        assert_eq!(pages("xxxvii, 1277 s. ;"), Some(1277));
        assert_eq!(pages("[12] s., 350 s."), Some(12));
        assert_eq!(pages("223, [5] s."), Some(223));
        assert_eq!(pages("1 online zdroj (123 stran)"), Some(123));
        assert_eq!(pages("1 svazek (nestránkováno)"), None);
        assert_eq!(trim_punctuation("Svojtka & Co.,"), "Svojtka & Co.");
        assert_eq!(trim_punctuation("Ikar, a.s."), "Ikar, a.s.");
        assert_eq!(trim_punctuation("Koniec..."), "Koniec...");
        assert_eq!(trim_punctuation("Houby. /"), "Houby");
    }

    #[test]
    fn parses_the_server_list() {
        assert_eq!(
            LibraryClient::parse_servers(DEFAULT_SERVERS).unwrap().len(),
            1
        );
        assert_eq!(
            LibraryClient::parse_servers("a:1/A, b:2/B").unwrap().len(),
            2
        );
        assert!(LibraryClient::parse_servers("none").unwrap().is_empty());
        assert!(LibraryClient::parse_servers("a:1/A,").is_err());
    }
}
