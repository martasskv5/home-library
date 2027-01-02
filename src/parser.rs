//! HTML parsing for databazeknih.cz search redirects, result lists and book pages.

use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;
use scraper::{ElementRef, Html, Selector};
use serde_json::Value;

use crate::isbn::normalize_publication_number;
use crate::source::BookMetadata;

const SITE: &str = "https://www.databazeknih.cz";
pub(crate) const MAX_GENRES: usize = 16;
pub(crate) const MAX_DESCRIPTION_CHARS: usize = 50_000;

pub(crate) fn selector(css: &str) -> Selector {
    Selector::parse(css).expect("valid selector")
}

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("valid pattern")
}

static H1: LazyLock<Selector> = LazyLock::new(|| selector("h1"));
static H2: LazyLock<Selector> = LazyLock::new(|| selector("h2"));
static META: LazyLock<Selector> = LazyLock::new(|| selector("meta"));
pub(crate) static JSON_LD: LazyLock<Selector> =
    LazyLock::new(|| selector(r#"script[type="application/ld+json"]"#));
static CANONICAL: LazyLock<Selector> = LazyLock::new(|| selector(r#"link[rel="canonical"]"#));
static BOOK_H1: LazyLock<Selector> = LazyLock::new(|| selector(".bookRightDiv h1, h1.oddown_zero"));
static AUTHOR: LazyLock<Selector> =
    LazyLock::new(|| selector(".author a[href*='/autori/'], .author a"));
static PUBLISHER: LazyLock<Selector> = LazyLock::new(|| selector("a[href*='/nakladatelstvi/']"));
static GENRE: LazyLock<Selector> = LazyLock::new(|| selector("a[href*='/zanry/']"));
static TAG: LazyLock<Selector> = LazyLock::new(|| selector("a[href*='/stitky/']"));
static RATING_PERCENT: LazyLock<Selector> = LazyLock::new(|| selector(".ratValue"));
static RATING_COUNT: LazyLock<Selector> = LazyLock::new(|| selector(".rating_container_left i"));
static DETAIL_LINE: LazyLock<Selector> = LazyLock::new(|| selector(".bookRightDiv .lineHeightMid"));
static COVER_IMG: LazyLock<Selector> = LazyLock::new(|| selector(".coverDiv img"));
static LINKS: LazyLock<Selector> = LazyLock::new(|| selector("a[href]"));

static RESULT: LazyLock<Selector> = LazyLock::new(|| selector("p.new"));
static RESULT_TITLE: LazyLock<Selector> = LazyLock::new(|| selector("a[type='book'][href]"));
static RESULT_NOTE: LazyLock<Selector> = LazyLock::new(|| selector("span.pozn"));
static RESULT_COVER: LazyLock<Selector> = LazyLock::new(|| selector("picture img[src]"));

static BOOK_LINK: LazyLock<Regex> =
    LazyLock::new(|| regex(r"/prehled-knihy/([^/?#]+)-([0-9]+)(?:[/?#]|$)"));
static ID_SUFFIX: LazyLock<Regex> = LazyLock::new(|| regex(r"-([0-9]+)/?$"));
static BOOK_ID_ATTR: LazyLock<Regex> = LazyLock::new(|| regex(r#"bookId=['"]([0-9]+)['"]"#));
static YEAR: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?:^|[^0-9])(1[0-9]{3}|20[0-9]{2}|21[0-9]{2})(?:[^0-9]|$)"));
static DATA_ISBN: LazyLock<Regex> =
    LazyLock::new(|| regex(r#"(?i)isbn['"]?\s*[:=]\s*['"]([0-9Xx\s-]{10,20})['"]"#));
static PUBLISHER_LANG: LazyLock<Regex> = LazyLock::new(|| regex(r"\(([A-Za-z]{2})\)\s*$"));
static TOGGLE_SUFFIX: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?is)\s*(?:\.{3}|…)?\s*cel[ýy]\s+text\s*$"));
static WHITESPACE: LazyLock<Regex> = LazyLock::new(|| regex(r"\s+"));

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchResult {
    /// Like `SearchLink::path`.
    pub path: String,
    pub title: String,
    pub authors: Vec<String>,
    pub year: Option<String>,
    pub cover: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchLink {
    pub provider_id: String,
    /// The canonical path on databazeknih.cz, always starting with `/prehled-knihy/`.
    pub path: String,
}

/// A redirect target from `<meta http-equiv="refresh" content="0;url='...'">`, if present.
pub fn extract_meta_refresh(html: &str) -> Option<String> {
    let doc = Html::parse_document(html);
    for meta in doc.select(&META) {
        let is_refresh = meta
            .value()
            .attr("http-equiv")
            .is_some_and(|value| value.trim().eq_ignore_ascii_case("refresh"));
        if !is_refresh {
            continue;
        }
        let Some(content) = meta.value().attr("content") else {
            continue;
        };
        if let Some(target) = parse_refresh_content(content) {
            return Some(target);
        }
    }
    None
}

fn parse_refresh_content(content: &str) -> Option<String> {
    let lower = content.to_ascii_lowercase();
    let start = lower.find("url")?;
    let after = content.get(start + 3..)?.trim_start();
    let after = after.strip_prefix('=')?.trim_start();
    let raw = if let Some(rest) = after.strip_prefix('\'') {
        rest.split('\'').next().unwrap_or_default()
    } else if let Some(rest) = after.strip_prefix('"') {
        rest.split('"').next().unwrap_or_default()
    } else {
        after.split(';').next().unwrap_or_default().trim()
    };
    let target = raw.trim();
    (!target.is_empty()).then(|| target.to_string())
}

/// Book links from a databazeknih.cz search result page, in the order the site shows them.
pub fn parse_search_links(html: &str) -> Vec<SearchLink> {
    let doc = Html::parse_document(html);
    let mut links = Vec::new();
    let mut seen = HashSet::new();
    for anchor in doc.select(&LINKS) {
        let Some(href) = anchor.value().attr("href") else {
            continue;
        };
        let mut found = None;
        for captures in BOOK_LINK.captures_iter(href) {
            let slug = captures.get(1).map(|m| m.as_str()).unwrap_or_default();
            let id = captures.get(2).map(|m| m.as_str()).unwrap_or_default();
            if !slug.is_empty() && !id.is_empty() {
                found = Some((id.to_string(), format!("/prehled-knihy/{slug}-{id}")));
            }
        }
        if let Some((id, path)) = found {
            if seen.insert(id.clone()) {
                links.push(SearchLink {
                    provider_id: id,
                    path,
                });
            }
        }
    }
    links
}

/// The books on a search result page, without opening them.
pub fn parse_search_results(html: &str) -> Vec<SearchResult> {
    Html::parse_document(html)
        .select(&RESULT)
        .filter_map(|result| {
            let link = result.select(&RESULT_TITLE).next()?;
            let captures = BOOK_LINK.captures(link.value().attr("href")?)?;
            // "2015, Marcel Ihnačák", "2008, Vráťa Ebr (p)" for a pseudonym
            let note = result
                .select(&RESULT_NOTE)
                .next()
                .map(element_text)
                .unwrap_or_default();
            let mut parts: Vec<String> = note
                .split(',')
                .map(|part| clean_text(part.trim().trim_end_matches("(p)")))
                .filter(|part| !part.is_empty())
                .collect();
            let year = parts.first().and_then(|part| valid_year(part));
            if year.is_some() {
                parts.remove(0);
            }
            Some(SearchResult {
                path: format!("/prehled-knihy/{}-{}", &captures[1], &captures[2]),
                title: element_text(link),
                authors: parts,
                year,
                cover: result
                    .select(&RESULT_COVER)
                    .next()
                    .and_then(|img| img.value().attr("src"))
                    .filter(|src| src.starts_with("https://"))
                    .map(str::to_string),
            })
        })
        .collect()
}

/// Whether an empty result page is the site's real search page rather than a block/error page.
pub fn is_recognized_search_page(html: &str) -> bool {
    let lower = html.to_ascii_lowercase();
    let has_search_form = lower.contains("name=\"hledat\"")
        || lower.contains("name='hledat'")
        || lower.contains("action=\"/search\"")
        || lower.contains("action='/search'")
        || lower.contains("id='newicons'")
        || lower.contains("id=\"newicons\"");
    let has_heading = lower.contains("vyhledávání");
    let has_no_results = lower.contains("nenašli")
        || lower.contains("žádný výsledek")
        || lower.contains("nebyla nalezena")
        || lower.contains("nebyly nalezeny");
    has_search_form || has_heading || has_no_results
}

/// Parse a `/prehled-knihy/...` page into the provider's book shape.
/// Returns `None` when the page does not have the structure of a book page.
pub fn parse_book_page(html: &str, page_url: &str) -> Option<BookMetadata> {
    let doc = Html::parse_document(html);
    let ld = parse_json_ld(&doc);

    let heading = doc
        .select(&BOOK_H1)
        .next()
        .map(element_text)
        .filter(|text| !text.is_empty())
        .or_else(|| {
            doc.select(&H1)
                .next()
                .map(element_text)
                .filter(|text| !text.is_empty())
        });
    let full_title = heading
        .filter(|text| !text.is_empty())
        .or_else(|| ld.name.clone())
        .filter(|text| !text.is_empty())?;

    // Require at least one book-page marker so a proxy/challenge page with a stray <h1> is rejected.
    let has_book_marker = ld.is_book
        || doc.select(&BOOK_H1).next().is_some()
        || doc.select(&COVER_IMG).next().is_some();
    if !has_book_marker {
        return None;
    }

    let (title, subtitle) = split_title(&full_title);

    let canonical_url = doc
        .select(&CANONICAL)
        .next()
        .and_then(|el| el.value().attr("href"))
        .map(str::trim)
        .filter(|href| !href.is_empty())
        .map(|href| resolve_url(href, page_url))
        .or_else(|| {
            first_meta_content(&doc, "property", "og:url").map(|href| resolve_url(&href, page_url))
        })
        .or_else(|| ld.url.as_deref().map(|href| resolve_url(href, page_url)))
        .unwrap_or_else(|| page_url.to_string());

    let provider_id = extract_id_from_url(&canonical_url)
        .or_else(|| extract_id_from_url(page_url))
        .or_else(|| extract_book_id_attr(html))?;

    let (isbn13, isbn10) = extract_isbns(&doc, &ld, html);
    let publication_number = ld
        .isbns
        .iter()
        .find_map(|number| normalize_publication_number(number))
        .unwrap_or_default();
    let authors = if !ld.authors.is_empty() {
        ld.authors.clone()
    } else {
        unique_texts(doc.select(&AUTHOR).map(element_text))
    };

    let publisher = if !ld.publishers.is_empty() {
        ld.publishers.join(", ")
    } else {
        doc.select(&PUBLISHER)
            .next()
            .map(element_text)
            .unwrap_or_default()
    };

    let published_year = extract_published_year(&doc, &ld, html).unwrap_or_default();
    let language_code = extract_language(&doc, &ld, &publisher);
    let (rating, rating_count) = extract_rating(&doc, &ld);
    let genres = extract_genres(&doc, &ld);
    let description = extract_description(&doc)
        .or_else(|| ld.description.clone())
        .unwrap_or_default();
    let description = truncate_chars(strip_toggle_suffix(&description), MAX_DESCRIPTION_CHARS);
    let cover = extract_cover(&doc, &ld, page_url);

    Some(BookMetadata {
        provider_id,
        media_type: "book".into(),
        title,
        subtitle,
        authors,
        publisher,
        published_year,
        description,
        cover,
        publication_number,
        isbn13,
        isbn10,
        genres,
        language_code,
        pages: ld.pages,
        rating,
        rating_count,
        url: canonical_url,
        ..BookMetadata::default()
    })
}

fn split_title(full: &str) -> (String, String) {
    let full = clean_text(full);
    if let Some((title, subtitle)) = full.split_once(": ") {
        let title = title.trim();
        let subtitle = subtitle.trim();
        if !title.is_empty() && !subtitle.is_empty() {
            return (title.to_string(), subtitle.to_string());
        }
    }
    (full, String::new())
}

fn extract_id_from_url(value: &str) -> Option<String> {
    let path = match reqwest::Url::parse(value) {
        Ok(url) => url.path().to_string(),
        Err(_) => value.split(['?', '#']).next().unwrap_or(value).to_string(),
    };
    if !path.contains("/prehled-knihy/") {
        return None;
    }
    ID_SUFFIX
        .captures(path.trim_end_matches('/'))?
        .get(1)
        .map(|m| m.as_str().to_string())
}

fn extract_book_id_attr(html: &str) -> Option<String> {
    BOOK_ID_ATTR
        .captures(html)?
        .get(1)
        .map(|m| m.as_str().to_string())
}

fn extract_isbns(doc: &Html, ld: &JsonLd, html: &str) -> (String, String) {
    let mut isbn13 = String::new();
    let mut isbn10 = String::new();

    for raw in &ld.isbns {
        consider_isbn(raw, &mut isbn13, &mut isbn10);
    }
    if isbn13.is_empty() && isbn10.is_empty() {
        if let Some(captures) = DATA_ISBN.captures(html) {
            if let Some(raw) = captures.get(1) {
                consider_isbn(raw.as_str(), &mut isbn13, &mut isbn10);
            }
        }
    }
    // A final fallback for pages that carry an ISBN only in a meta tag.
    if isbn13.is_empty() && isbn10.is_empty() {
        for meta in doc.select(&META) {
            let name = meta
                .value()
                .attr("property")
                .or_else(|| meta.value().attr("name"));
            if name.is_some_and(|n| {
                n.eq_ignore_ascii_case("books:isbn") || n.eq_ignore_ascii_case("isbn")
            }) {
                if let Some(content) = meta.value().attr("content") {
                    consider_isbn(content, &mut isbn13, &mut isbn10);
                }
            }
        }
    }

    (isbn13, isbn10)
}

fn consider_isbn(raw: &str, isbn13: &mut String, isbn10: &mut String) {
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_digit() || matches!(c, 'X' | 'x'))
        .collect::<String>()
        .to_uppercase();
    match cleaned.len() {
        13 if cleaned.starts_with("978") || cleaned.starts_with("979") => {
            if isbn13.is_empty() {
                *isbn13 = cleaned;
            }
        }
        10 => {
            if isbn10.is_empty() {
                *isbn10 = cleaned;
            }
        }
        _ => {}
    }
}

fn extract_published_year(doc: &Html, ld: &JsonLd, html: &str) -> Option<String> {
    if let Some(year) = ld
        .date_published
        .as_deref()
        .and_then(first_year)
        .or_else(|| {
            ld.date_published
                .as_deref()
                .and_then(|date| date.get(..4))
                .and_then(valid_year)
        })
    {
        return Some(year);
    }
    for line in doc.select(&DETAIL_LINE) {
        let text = line.text().collect::<String>();
        if let Some(year) = first_year(&text) {
            return Some(year);
        }
    }
    // Last resort: the structured data script or the `<em class='year'>` cell on the page.
    if let Some(year) = first_year(html) {
        // Only use the broad fallback if the page clearly contains the Czech detail label.
        if html.contains("class='year'") || html.contains("class=\"year\"") {
            return Some(year);
        }
    }
    None
}

pub(crate) fn first_year(text: &str) -> Option<String> {
    for captures in YEAR.captures_iter(text) {
        let value = captures.get(1)?.as_str();
        if valid_year(value).is_some() {
            return Some(value.to_string());
        }
    }
    None
}

fn valid_year(value: &str) -> Option<String> {
    if value.len() == 4 && value.chars().all(|c| c.is_ascii_digit()) && value != "0000" {
        Some(value.to_string())
    } else {
        None
    }
}

fn extract_language(doc: &Html, ld: &JsonLd, publisher: &str) -> String {
    if let Some(language) = ld.language.as_deref().and_then(normalize_language) {
        return language;
    }
    let _ = doc;
    if let Some(captures) = PUBLISHER_LANG.captures(publisher) {
        if let Some(suffix) = captures.get(1) {
            let code = match suffix.as_str().to_ascii_uppercase().as_str() {
                "CZ" => "cs".to_string(),
                "SK" => "sk".to_string(),
                other => other.to_ascii_lowercase(),
            };
            if code.len() == 2 {
                return code;
            }
        }
    }
    String::new()
}

pub(crate) fn normalize_language(raw: &str) -> Option<String> {
    let value = raw.trim().to_lowercase();
    if value.is_empty() {
        return None;
    }
    let code = match value.as_str() {
        "sk" | "slk" | "slo" | "slovak" | "slovenčina" | "slovenština" | "slovakian" => "sk",
        "cs" | "ces" | "cze" | "czech" | "čeština" | "cestina" => "cs",
        "en" | "eng" | "english" | "angličtina" => "en",
        "de" | "deu" | "ger" | "german" | "němčina" | "nemčina" | "nemcina" => "de",
        "fr" | "fra" | "fre" | "french" | "francouzština" | "francúzština" => "fr",
        "pl" | "pol" | "polish" | "polština" | "poľština" => "pl",
        "hu" | "hun" | "hungarian" | "maďarština" | "maďarčina" => "hu",
        "it" | "ita" | "italian" | "italština" | "taliančina" => "it",
        "es" | "spa" | "spanish" | "španělština" | "španielčina" => "es",
        other if other.len() == 2 && other.chars().all(|c| c.is_ascii_alphabetic()) => {
            return Some(other.to_string());
        }
        other
            if other.len() >= 3
                && other.len() <= 5
                && other.chars().all(|c| c.is_ascii_alphabetic()) =>
        {
            return Some(other.chars().take(2).collect());
        }
        _ => return None,
    };
    Some(code.to_string())
}

fn extract_rating(doc: &Html, ld: &JsonLd) -> (Option<f64>, Option<u64>) {
    let percent = doc
        .select(&RATING_PERCENT)
        .next()
        .and_then(|el| parse_decimal(&el.text().collect::<String>()))
        .filter(|pct| (0.0..=100.0).contains(pct));

    let rating = if let Some(percent) = percent {
        if percent <= 0.0 {
            None
        } else {
            Some(round2(percent / 100.0 * 5.0))
        }
    } else {
        ld.rating_value.and_then(|value| {
            let best = ld.best_rating.unwrap_or(5.0);
            if value > 0.0 && best > 0.0 && value <= best {
                Some(round2(value / best * 5.0))
            } else {
                None
            }
        })
    };

    let count = doc
        .select(&RATING_COUNT)
        .next()
        .and_then(|el| first_u64(&el.text().collect::<String>()))
        .or(ld.rating_count);
    let rating_count = if rating.is_some() {
        count.filter(|c| *c > 0)
    } else {
        None
    };
    (rating, rating_count)
}

fn extract_genres(doc: &Html, ld: &JsonLd) -> Vec<String> {
    let mut genres = Vec::new();
    for el in doc.select(&GENRE) {
        add_genre(&mut genres, &element_text(el));
    }
    for el in doc.select(&TAG) {
        let text = element_text(el);
        let text = if text.is_empty() {
            el.value().attr("title").unwrap_or_default().to_string()
        } else {
            text
        };
        add_genre(&mut genres, &text);
    }
    if genres.is_empty() {
        for genre in &ld.genres {
            for part in genre.split(',') {
                add_genre(&mut genres, part);
            }
        }
    }
    genres
}

fn add_genre(genres: &mut Vec<String>, raw: &str) {
    let value = clean_text(raw);
    if !value.is_empty() && genres.len() < MAX_GENRES && !genres.iter().any(|g| g == &value) {
        genres.push(value);
    }
}

fn extract_cover(doc: &Html, ld: &JsonLd, page_url: &str) -> String {
    let raw = ld
        .image
        .clone()
        .or_else(|| first_meta_content(doc, "property", "og:image"))
        .or_else(|| {
            doc.select(&COVER_IMG)
                .next()
                .and_then(|el| {
                    el.value()
                        .attr("src")
                        .or_else(|| el.value().attr("data-src"))
                })
                .map(str::to_string)
        })
        .unwrap_or_default();
    if raw.trim().is_empty() {
        String::new()
    } else {
        resolve_url(raw.trim(), page_url)
    }
}

fn extract_description(doc: &Html) -> Option<String> {
    for heading in doc.select(&H2) {
        let heading_text = clean_text(&heading.text().collect::<String>());
        if !(heading_text.starts_with("O knize") || heading_text.starts_with("O knihe")) {
            continue;
        }
        for node in heading.next_siblings() {
            let Some(element) = ElementRef::wrap(node) else {
                continue;
            };
            if element.value().name() == "p" {
                let raw = description_block_text(element);
                let normalized = paragraphs(&raw);
                if !normalized.is_empty() {
                    return Some(normalized);
                }
                break;
            }
            if matches!(element.value().name(), "h2" | "hr" | "h3") {
                break;
            }
        }
    }
    None
}

/// Text of the description paragraph, skipping the "... celý text" UI toggle.
pub(crate) fn description_block_text(root: ElementRef<'_>) -> String {
    fn walk(el: ElementRef<'_>, out: &mut String) {
        for child in el.children() {
            if let Some(text) = child.value().as_text() {
                out.push_str(text);
            } else if let Some(element) = ElementRef::wrap(child) {
                let name = element.value().name();
                let classes = element.value().attr("class").unwrap_or_default();
                if name == "script"
                    || name == "style"
                    || classes.split_whitespace().any(|c| c == "show_hide_more")
                {
                    continue;
                }
                match name {
                    "br" => out.push('\n'),
                    "p" | "div" | "li" | "blockquote" => {
                        out.push('\n');
                        walk(element, out);
                        out.push('\n');
                    }
                    _ => walk(element, out),
                }
            }
        }
    }
    let mut raw = String::new();
    walk(root, &mut raw);
    raw
}

pub(crate) fn paragraphs(raw: &str) -> String {
    let mut out = String::new();
    let mut blank = false;
    for line in raw.split('\n') {
        let line = clean_text(line);
        if line.is_empty() {
            if !out.is_empty() {
                blank = true;
            }
            continue;
        }
        if !out.is_empty() {
            out.push_str(if blank { "\n\n" } else { "\n" });
        }
        out.push_str(&line);
        blank = false;
    }
    out
}

fn strip_toggle_suffix(text: &str) -> String {
    let mut value = text.trim().to_string();
    loop {
        let next = TOGGLE_SUFFIX.replace(&value, "").trim_end().to_string();
        if next == value {
            break;
        }
        value = next;
    }
    value
}

pub(crate) fn truncate_chars(value: String, max: usize) -> String {
    if value.chars().count() <= max {
        value
    } else {
        value.chars().take(max).collect()
    }
}

pub(crate) fn element_text(el: ElementRef<'_>) -> String {
    clean_text(&el.text().collect::<String>())
}

fn unique_texts(values: impl Iterator<Item = String>) -> Vec<String> {
    let mut out = Vec::new();
    for value in values {
        let value = clean_text(&value);
        if !value.is_empty() && !out.contains(&value) {
            out.push(value);
        }
    }
    out
}

pub(crate) fn clean_text(value: &str) -> String {
    let without_bom = value.replace('\u{feff}', " ");
    WHITESPACE.replace_all(&without_bom, " ").trim().to_string()
}

pub(crate) fn parse_decimal(raw: &str) -> Option<f64> {
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_digit() || *c == '.' || *c == ',')
        .collect();
    cleaned
        .replace(',', ".")
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
}

fn first_u64(raw: &str) -> Option<u64> {
    let digits: String = raw.chars().filter(|c| c.is_ascii_digit()).collect();
    (!digits.is_empty()).then(|| digits.parse().ok()).flatten()
}

fn round2(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

fn resolve_url(raw: &str, base: &str) -> String {
    let raw = raw.trim();
    if raw.starts_with("//") {
        return format!("https:{raw}");
    }
    if raw.starts_with("http://") || raw.starts_with("https://") {
        return raw.to_string();
    }
    let base = if base.is_empty() { SITE } else { base };
    reqwest::Url::parse(base)
        .ok()
        .and_then(|url| url.join(raw).ok())
        .map(|url| url.to_string())
        .unwrap_or_else(|| raw.to_string())
}

fn first_meta_content(doc: &Html, attr: &str, value: &str) -> Option<String> {
    for meta in doc.select(&META) {
        if meta
            .value()
            .attr(attr)
            .is_some_and(|v| v.eq_ignore_ascii_case(value))
        {
            if let Some(content) = meta.value().attr("content") {
                if !content.trim().is_empty() {
                    return Some(content.trim().to_string());
                }
            }
        }
    }
    None
}

#[derive(Debug, Default)]
struct JsonLd {
    is_book: bool,
    name: Option<String>,
    url: Option<String>,
    isbns: Vec<String>,
    authors: Vec<String>,
    image: Option<String>,
    description: Option<String>,
    date_published: Option<String>,
    publishers: Vec<String>,
    language: Option<String>,
    genres: Vec<String>,
    pages: Option<u32>,
    rating_value: Option<f64>,
    best_rating: Option<f64>,
    rating_count: Option<u64>,
}

fn parse_json_ld(doc: &Html) -> JsonLd {
    let mut fields = JsonLd::default();
    for script in doc.select(&JSON_LD) {
        let Ok(value) = serde_json::from_str::<Value>(&script.text().collect::<String>()) else {
            continue;
        };
        let Some(node) = find_book_node(&value) else {
            continue;
        };
        if matches!(
            node.get("@type").and_then(Value::as_str),
            Some("Book" | "Audiobook")
        ) {
            fields.is_book = true;
        }
        if fields.name.is_none() {
            fields.name = node
                .get("name")
                .and_then(Value::as_str)
                .map(clean_text)
                .filter(|s| !s.is_empty());
        }
        if fields.url.is_none() {
            fields.url = node.get("url").and_then(Value::as_str).map(str::to_string);
        }
        if fields.isbns.is_empty() {
            collect_strings(node.get("isbn"), &mut fields.isbns);
        }
        if fields.authors.is_empty() {
            fields.authors = named_values(node.get("author"));
        }
        if fields.image.is_none() {
            fields.image = first_string_or_url(node.get("image"));
        }
        if fields.description.is_none() {
            fields.description = node
                .get("description")
                .and_then(Value::as_str)
                .map(clean_text)
                .filter(|s| !s.is_empty());
        }
        if fields.date_published.is_none() {
            fields.date_published = node
                .get("datePublished")
                .and_then(Value::as_str)
                .map(str::to_string);
        }
        if fields.publishers.is_empty() {
            fields.publishers = named_values(node.get("publisher"));
        }
        if fields.language.is_none() {
            fields.language = node
                .get("inLanguage")
                .and_then(Value::as_str)
                .map(str::to_string);
        }
        if fields.genres.is_empty() {
            collect_strings(node.get("genre"), &mut fields.genres);
        }
        if fields.pages.is_none() {
            fields.pages = node
                .get("numberOfPages")
                .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| first_u64(s))))
                .filter(|n| *n > 0)
                .and_then(|n| u32::try_from(n).ok());
        }
        if fields.rating_value.is_none() {
            if let Some(rating) = node.get("aggregateRating").and_then(Value::as_object) {
                fields.rating_value = rating.get("ratingValue").and_then(json_decimal);
                fields.best_rating = rating.get("bestRating").and_then(json_decimal);
                fields.rating_count = rating
                    .get("ratingCount")
                    .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(first_u64)));
            }
        }
    }
    fields
}

pub(crate) fn find_book_node(value: &Value) -> Option<&serde_json::Map<String, Value>> {
    match value {
        Value::Array(items) => items.iter().find_map(find_book_node),
        Value::Object(node) => {
            if let Some(graph) = node.get("@graph") {
                if let Some(found) = find_book_node(graph) {
                    return Some(found);
                }
            }
            if matches!(
                node.get("@type").and_then(Value::as_str),
                Some("Book" | "Audiobook")
            ) {
                return Some(node);
            }
            let field_count = ["name", "isbn", "author", "publisher", "inLanguage"]
                .iter()
                .filter(|key| node.contains_key(**key))
                .count();
            (field_count >= 2).then_some(node)
        }
        _ => None,
    }
}

fn collect_strings(value: Option<&Value>, out: &mut Vec<String>) {
    match value {
        Some(Value::String(s)) => out.push(s.clone()),
        Some(Value::Array(items)) => {
            for item in items {
                if let Value::String(s) = item {
                    out.push(s.clone());
                }
            }
        }
        _ => {}
    }
}

pub(crate) fn named_values(value: Option<&Value>) -> Vec<String> {
    fn one(value: &Value) -> String {
        match value {
            Value::String(s) => clean_text(s),
            Value::Object(obj) => obj
                .get("name")
                .and_then(Value::as_str)
                .map(clean_text)
                .unwrap_or_default(),
            _ => String::new(),
        }
    }
    let mut out = Vec::new();
    match value {
        Some(Value::Array(items)) => {
            for item in items {
                let name = one(item);
                if !name.is_empty() && !out.contains(&name) {
                    out.push(name);
                }
            }
        }
        Some(item) => {
            let name = one(item);
            if !name.is_empty() {
                out.push(name);
            }
        }
        None => {}
    }
    out
}

fn first_string_or_url(value: Option<&Value>) -> Option<String> {
    match value {
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.trim().to_string()),
        Some(Value::Object(obj)) => obj
            .get("url")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string),
        Some(Value::Array(items)) => items
            .iter()
            .find_map(|item| first_string_or_url(Some(item))),
        _ => None,
    }
}

fn json_decimal(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64().filter(|v| v.is_finite()),
        Value::String(text) => parse_decimal(text),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const META_REFRESH: &str = include_str!("../testdata/meta_refresh.html");
    const BOOK_HTML: &str = include_str!("../testdata/book-528635.html");
    const SEARCH_HTML: &str = include_str!("../testdata/search-results-duna.html");
    const CANONICAL: &str = "https://www.databazeknih.cz/prehled-knihy/tajny-zivot-knih-preco-knihy-znamenaju-viac-nez-slova-528635";

    #[test]
    fn meta_refresh_fixture_points_to_the_book_page() {
        assert_eq!(
            extract_meta_refresh(META_REFRESH).as_deref(),
            Some("/prehled-knihy/tajny-zivot-knih-preco-knihy-znamenaju-viac-nez-slova-528635")
        );
        assert_eq!(
            extract_meta_refresh("<html><body>no redirect</body></html>"),
            None
        );
    }

    #[test]
    fn meta_refresh_accepts_varied_quoting() {
        for body in [
            r#"<meta http-equiv="refresh" content="0; URL=/prehled-knihy/a-1">"#,
            r#"<meta HTTP-EQUIV='Refresh' content="0;url='/prehled-knihy/a-1'">"#,
            r#"<meta http-equiv=refresh content="0;url=/prehled-knihy/a-1">"#,
        ] {
            assert_eq!(
                extract_meta_refresh(body).as_deref(),
                Some("/prehled-knihy/a-1")
            );
        }
    }

    #[test]
    fn parses_the_saved_book_page_fixture() {
        let book = parse_book_page(BOOK_HTML, CANONICAL).expect("a book");
        assert_eq!(book.provider_id, "528635");
        assert_eq!(book.title, "Tajný život kníh");
        assert_eq!(book.subtitle, "Prečo knihy znamenajú viac než slová");
        assert_eq!(book.authors, ["Tom Mole"]);
        assert_eq!(book.publisher, "Ikar (SK)");
        assert_eq!(book.published_year, "2023");
        assert_eq!(book.language_code, "sk");
        assert_eq!(book.isbn13, "9788055189376");
        assert!(book.isbn10.is_empty());
        assert_eq!(book.rating, Some(4.15));
        assert_eq!(book.rating_count, Some(3));
        for genre in [
            "Literatura naučná",
            "O literatuře",
            "Umění",
            "dějiny knihy",
            "čtenářství",
            "knižní kultura",
        ] {
            assert!(
                book.genres.iter().any(|g| g == genre),
                "missing genre {genre}: {:?}",
                book.genres
            );
        }
        assert_eq!(
            book.cover,
            "https://www.databazeknih.cz/img/books/52_/528635/bmid_tajny-zivot-knih-preco-knihy-znamen-6582c1b0412fd.jpg"
        );
        assert!(
            book.description
                .starts_with("Dokonalá kniha pre milovníkov kníh")
        );
        assert!(
            book.description
                .contains("Lahôdka pre všetkých bibliofilov.")
        );
        assert!(!book.description.contains("celý text"));
        assert_eq!(book.url, CANONICAL);
        assert_eq!(book.media_type, "book");
    }

    #[test]
    fn parses_search_result_links_in_order_without_duplicates() {
        let links = parse_search_links(SEARCH_HTML);
        let ids: Vec<&str> = links
            .iter()
            .take(5)
            .map(|l| l.provider_id.as_str())
            .collect();
        assert_eq!(ids, ["297486", "344418", "474689", "486046", "506765"]);
        assert_eq!(links[0].path, "/prehled-knihy/duna-duna-297486");
    }

    #[test]
    fn simple_search_page_is_recognized_but_a_challenge_page_is_not() {
        assert!(is_recognized_search_page(SEARCH_HTML));
        assert!(is_recognized_search_page(
            "<form name=\"hledat\"></form><p>Na hledaný výraz jsme bohužel nenašli žádný výsledek.</p>"
        ));
        assert!(!is_recognized_search_page(
            "<html><body><h1>Just a moment...</h1><p>Checking your browser</p></body></html>"
        ));
        assert!(!is_recognized_search_page(""));
    }

    #[test]
    fn empty_or_unrelated_html_is_not_a_book() {
        assert!(
            parse_book_page(
                "<html><body><h1>Just a moment...</h1></body></html>",
                CANONICAL
            )
            .is_none()
        );
        assert!(parse_book_page("", CANONICAL).is_none());
    }
}
