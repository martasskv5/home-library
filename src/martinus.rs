//! Martinus (martinus.sk) bookshop: metadata for books that databazeknih.cz does not have.
//!
//! The search never redirects to a book and pads its results with unrelated ones, so the first
//! result is opened and accepted only if its page carries the requested ISBN.

use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use regex::Regex;
use reqwest::StatusCode;
use reqwest::header::{ACCEPT, RETRY_AFTER, USER_AGENT};
use scraper::{Html, Selector};
use serde_json::{Map, Value};
use tokio::time::Instant;

use crate::isbn::isbn13_from_source;
use crate::lookup::{LookupError, LookupMetadata};
use crate::matching::Candidate;
use crate::parser::{
    JSON_LD, MAX_DESCRIPTION_CHARS, MAX_GENRES, clean_text, description_block_text, element_text,
    find_book_node, first_year, named_values, normalize_language, paragraphs, parse_decimal,
    selector, truncate_chars,
};

pub const MARTINUS_SITE: &str = "https://www.martinus.sk";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
/// For one lookup, including waiting for other lookups.
const LOOKUP_BUDGET: Duration = Duration::from_secs(8);
/// Pause between requests, the same pace as for databazeknih.cz.
const REQUEST_INTERVAL: Duration = Duration::from_millis(1500);
const MAX_BODY_BYTES: usize = 4 << 20;
const DEFAULT_RETRY_AFTER_SECONDS: u64 = 60;
const USER_AGENT_VALUE: &str = concat!(
    "home-library/",
    env!("CARGO_PKG_VERSION"),
    " (self-hosted physical book catalog; metadata lookup)"
);

static RESULT_LINK: LazyLock<Selector> =
    LazyLock::new(|| selector(".listing__item a.mj-product__link[href]"));
static RESULT: LazyLock<Selector> = LazyLock::new(|| selector(".listing__item"));
static RESULT_TITLE: LazyLock<Selector> =
    LazyLock::new(|| selector(".listing__item__title a[href]"));
static RESULT_SUBTITLE: LazyLock<Selector> =
    LazyLock::new(|| selector(".listing__item__title > span"));
static RESULT_AUTHOR: LazyLock<Selector> = LazyLock::new(|| selector("a[href^='/authors/']"));
static RESULT_COVER: LazyLock<Selector> = LazyLock::new(|| selector(".product-cover img[title]"));
/// The end of "Kniha: Mrazené maškrty (Doro Van Zandt). Ikar, 2016"
static RESULT_EDITION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\. ([^.]+), ([0-9]{4})$").unwrap());
static DESCRIPTION: LazyLock<Selector> = LazyLock::new(|| selector("#description .cms-article"));
static DETAIL: LazyLock<Selector> = LazyLock::new(|| selector("#details dl"));
static DETAIL_NAME: LazyLock<Selector> = LazyLock::new(|| selector("dt"));
static DETAIL_VALUE: LazyLock<Selector> = LazyLock::new(|| selector("dd"));

pub struct MartinusClient {
    base: String,
    http: reqwest::Client,
    /// When the next request may start. Held during a request, so there is only one at a time.
    next_request: tokio::sync::Mutex<Instant>,
    paused_until: Mutex<Option<Instant>>,
    interval: Duration,
}

impl MartinusClient {
    pub fn new(base: &str) -> Self {
        let http = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .redirect(reqwest::redirect::Policy::limited(5))
            .build()
            .expect("could not build Martinus HTTP client");
        Self {
            base: base.trim_end_matches('/').to_string(),
            http,
            next_request: tokio::sync::Mutex::new(Instant::now()),
            paused_until: Mutex::new(None),
            interval: REQUEST_INTERVAL,
        }
    }

    /// Returns `Ok(None)` only when the site answered and does not have the ISBN.
    pub async fn lookup_isbn(&self, isbn13: &str) -> Result<Option<LookupMetadata>, LookupError> {
        tokio::time::timeout(LOOKUP_BUDGET, self.search(isbn13))
            .await
            .unwrap_or_else(|_| Err(failed("lookup timed out")))
    }

    async fn search(&self, isbn13: &str) -> Result<Option<LookupMetadata>, LookupError> {
        let page = self.search_page(isbn13).await?;
        let Some(path) = first_result(&page)? else {
            return Ok(None);
        };
        let book = self.book(&path).await?;
        Ok(book.filter(|book| book.isbn13 == isbn13))
    }

    /// The first page of results for a title, in the site's order. It includes unrelated books.
    pub async fn search_title(&self, title: &str) -> Result<Vec<Candidate>, LookupError> {
        let page = self.search_page(title).await?;
        parse_results(&page, &self.site()?)
    }

    /// The book at this address or path, or `None` if there is none or it is something else.
    pub async fn book(&self, address: &str) -> Result<Option<LookupMetadata>, LookupError> {
        let site = self.site()?;
        let url = site
            .join(address)
            .ok()
            .filter(|url| url.origin() == site.origin())
            .ok_or_else(|| failed("the link leads to another site"))?;
        let Some(page) = self.get(url.clone()).await? else {
            return Ok(None);
        };
        parse_book_page(&page, url.as_str())
    }

    /// Whether the address is on this site.
    pub fn has(&self, address: &str) -> bool {
        let address = reqwest::Url::parse(address).map(|url| url.origin()).ok();
        address.is_some() && address == self.site().map(|url| url.origin()).ok()
    }

    fn site(&self) -> Result<reqwest::Url, LookupError> {
        reqwest::Url::parse(&self.base).map_err(|_| failed("the site URL is not valid"))
    }

    async fn search_page(&self, term: &str) -> Result<String, LookupError> {
        let mut url = self
            .site()?
            .join("/search")
            .map_err(|_| failed("the site URL is not valid"))?;
        url.query_pairs_mut().append_pair("q", term);
        self.get(url)
            .await?
            .ok_or_else(|| failed("the search page answered 404"))
    }

    /// The page, or `None` for 404.
    async fn get(&self, url: reqwest::Url) -> Result<Option<String>, LookupError> {
        let mut next_request = self.next_request.lock().await;
        self.check_paused()?;
        tokio::time::sleep_until(*next_request).await;
        *next_request = Instant::now() + self.interval;

        let request_failed =
            |error: reqwest::Error| failed(&format!("the request failed: {}", error.without_url()));
        let mut response = self
            .http
            .get(url)
            .header(ACCEPT, "text/html")
            .header(USER_AGENT, USER_AGENT_VALUE)
            .send()
            .await
            .map_err(request_failed)?;
        match response.status() {
            StatusCode::NOT_FOUND => return Ok(None),
            StatusCode::TOO_MANY_REQUESTS => {
                let seconds = response
                    .headers()
                    .get(RETRY_AFTER)
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.trim().parse().ok())
                    .filter(|seconds| (1..=86_400).contains(seconds))
                    .unwrap_or(DEFAULT_RETRY_AFTER_SECONDS);
                let until = Instant::now() + Duration::from_secs(seconds);
                *self.paused_until.lock().expect("pause lock poisoned") = Some(until);
                return Err(LookupError::RateLimited {
                    retry_after_seconds: seconds,
                });
            }
            status if status.is_success() => {}
            status => return Err(failed(&format!("the site answered {}", status.as_u16()))),
        }

        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(request_failed)? {
            if body.len() + chunk.len() > MAX_BODY_BYTES {
                return Err(failed("the page is too large"));
            }
            body.extend_from_slice(&chunk);
        }
        Ok(Some(String::from_utf8_lossy(&body).into_owned()))
    }

    fn check_paused(&self) -> Result<(), LookupError> {
        let until = *self.paused_until.lock().expect("pause lock poisoned");
        match until.map(|until| until.saturating_duration_since(Instant::now())) {
            Some(left) if !left.is_zero() => Err(LookupError::RateLimited {
                retry_after_seconds: left.as_secs() + 1,
            }),
            _ => Ok(()),
        }
    }
}

fn failed(message: &str) -> LookupError {
    LookupError::Failed(format!("Martinus: {message}"))
}

/// Link of the first search result, or `None` if there are no results.
fn first_result(html: &str) -> Result<Option<String>, LookupError> {
    let doc = Html::parse_document(html);
    if let Some(link) = doc.select(&RESULT_LINK).next() {
        return Ok(link.value().attr("href").map(str::to_string));
    }
    // Shown above the results even when there are none, unlike on a block or error page.
    if html.contains("Hľadali ste") {
        return Ok(None);
    }
    Err(failed("unexpected search page"))
}

/// The books among the search results.
fn parse_results(html: &str, site: &reqwest::Url) -> Result<Vec<Candidate>, LookupError> {
    first_result(html)?; // tells a block page from no results
    let doc = Html::parse_document(html);
    let books = doc.select(&RESULT).filter_map(|result| {
        let link = result.select(&RESULT_TITLE).next()?;
        let cover = result.select(&RESULT_COVER).next()?.value();
        // Anything else is a calendar, a game and so on.
        let edition = cover.attr("title")?.strip_prefix("Kniha: ")?;
        let edition = RESULT_EDITION.captures(edition);
        Some(Candidate {
            title: element_text(link),
            subtitle: result.select(&RESULT_SUBTITLE).next().map(element_text),
            authors: result.select(&RESULT_AUTHOR).map(element_text).collect(),
            publisher: edition.as_ref().map(|edition| clean_text(&edition[1])),
            published_year: edition.as_ref().map(|edition| edition[2].to_string()),
            cover_url: cover
                .attr("src")
                .and_then(|src| site.join(src).ok())
                .map(String::from),
            source_url: Some(site.join(link.value().attr("href")?).ok()?.to_string()),
            source: "martinus".into(),
        })
    });
    Ok(books.collect())
}

/// The book on a product page, or `None` if it is not a book. `isbn13` is empty if the page has none.
fn parse_book_page(html: &str, page_url: &str) -> Result<Option<LookupMetadata>, LookupError> {
    let doc = Html::parse_document(html);
    let data: Vec<Value> = doc
        .select(&JSON_LD)
        .filter_map(|script| serde_json::from_str(&script.text().collect::<String>()).ok())
        .collect();
    if data.is_empty() {
        return Err(failed("the book page could not be read"));
    }
    // Anything else in the shop, such as a game, is not a book.
    let Some(book) = data.iter().find_map(find_book_node) else {
        return Ok(None);
    };
    let title = text(book, "name").ok_or_else(|| failed("the book has no title"))?;

    let detail = |names: &[&str]| {
        doc.select(&DETAIL).find_map(|row| {
            let name = element_text(row.select(&DETAIL_NAME).next()?);
            let value = element_text(row.select(&DETAIL_VALUE).next()?);
            names.contains(&name.as_str()).then_some(value)
        })
    };
    // The structured data has the description cut short.
    let description = doc
        .select(&DESCRIPTION)
        .next()
        .map(|el| paragraphs(&description_block_text(el)))
        .filter(|description| !description.is_empty())
        .or_else(|| text(book, "description"))
        .map(|description| truncate_chars(description, MAX_DESCRIPTION_CHARS));
    let publishers = named_values(book.get("publisher"));

    Ok(Some(LookupMetadata {
        // Older books are listed under their ISBN-10.
        isbn13: text(book, "isbn")
            .and_then(|isbn| isbn13_from_source(&isbn))
            .unwrap_or_default(),
        title,
        subtitle: text(book, "alternativeHeadline"),
        authors: named_values(book.get("author")),
        publisher: (!publishers.is_empty()).then(|| publishers.join(", ")),
        published_year: detail(&["Dátum vydania", "Rok vydania"])
            .and_then(|date| first_year(&date)),
        language: detail(&["Jazyk"]).and_then(|language| normalize_language(&language)),
        pages: text(book, "numberOfPages")
            .and_then(|pages| pages.parse().ok())
            .filter(|pages| *pages > 0),
        rating: book
            .get("aggregateRating")
            .and_then(Value::as_object)
            .and_then(|rating| text(rating, "ratingValue"))
            .and_then(|rating| parse_decimal(&rating))
            .filter(|rating| *rating > 0.0 && *rating <= 5.0),
        genres: data.iter().find_map(genres).unwrap_or_default(),
        description,
        cover_url: text(book, "image"),
        source_id: text(book, "sku"),
        source_url: Some(text(book, "url").unwrap_or_else(|| page_url.to_string())),
        source: "martinus".into(),
    }))
}

/// A string or number as text.
fn text(object: &Map<String, Value>, key: &str) -> Option<String> {
    let value = match object.get(key)? {
        Value::String(value) => clean_text(value),
        Value::Number(value) => value.to_string(),
        _ => return None,
    };
    (!value.is_empty()).then_some(value)
}

/// The breadcrumbs without the first one, which is "Books" for every book.
fn genres(data: &Value) -> Option<Vec<String>> {
    if data.get("@type")? != "BreadcrumbList" {
        return None;
    }
    let genres = data
        .get("itemListElement")?
        .as_array()?
        .iter()
        .skip(1)
        .filter_map(|entry| text(entry.get("item")?.as_object()?, "name"))
        .take(MAX_GENRES)
        .collect();
    Some(genres)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::Router;
    use axum::extract::Request;
    use axum::response::{Html as HtmlResponse, IntoResponse};

    use super::*;

    const ISBN: &str = "9788055147079";
    const BOOK_PATH: &str = "/785245-mrazene-maskrty/224983";
    const SEARCH_HTML: &str = include_str!("../testdata/martinus-search.html");
    const BOOK_HTML: &str = include_str!("../testdata/martinus-book.html");

    fn parse(html: &str, isbn13: &str) -> Result<Option<LookupMetadata>, LookupError> {
        let book = parse_book_page(html, "https://www.martinus.sk/x")?;
        Ok(book.filter(|book| book.isbn13 == isbn13))
    }

    #[test]
    fn reads_all_metadata_from_a_book_page() {
        let mut book = parse(BOOK_HTML, ISBN).unwrap().unwrap();
        let description = book.description.take().unwrap();
        assert!(description.starts_with("Nanuky už dávno nie sú"));
        assert!(description.ends_with("prichádzajú nanuky novej generácie!"));
        assert_eq!(
            book,
            LookupMetadata {
                isbn13: ISBN.into(),
                title: "Mrazené maškrty".into(),
                subtitle: Some("Tradičné aj nevšedné ľadové osvieženie".into()),
                authors: vec!["Doro Van Zandt".into()],
                publisher: Some("Ikar".into()),
                published_year: Some("2016".into()),
                language: Some("sk".into()),
                pages: Some(128),
                rating: Some(5.0),
                genres: vec!["Kuchárky".into(), "Podľa úpravy".into()],
                description: None,
                cover_url: Some("https://mrtns.sk/tovar/_l/224/l224983.jpg?v=17736655852".into()),
                source_id: Some("224983".into()),
                source_url: Some(format!("{MARTINUS_SITE}{BOOK_PATH}")),
                source: "martinus".into(),
            }
        );
    }

    #[test]
    fn accepts_only_the_requested_isbn() {
        assert!(parse(BOOK_HTML, "9788055150406").unwrap().is_none());
        let isbn10 = BOOK_HTML.replace(r#""isbn": "9788055147079""#, r#""isbn": "8089246214""#);
        assert!(parse(&isbn10, "9788089246212").unwrap().is_some());
        assert!(parse(&isbn10, ISBN).unwrap().is_none());
        let shortened = BOOK_HTML.replace(r#""isbn": "978"#, r#""isbn": ""#);
        assert!(parse(&shortened, ISBN).unwrap().is_some());
        let game = BOOK_HTML.replace(r#""isbn": "9788055147079", "#, "");
        assert!(parse(&game, ISBN).unwrap().is_none());
        assert!(parse("<h1>Just a moment...</h1>", ISBN).is_err());
    }

    #[test]
    fn finds_the_first_result_and_tells_no_results_from_a_block_page() {
        assert_eq!(first_result(SEARCH_HTML).unwrap().unwrap(), BOOK_PATH);
        let empty = r#"<p>Hľadali ste:</p><a class="mj-product__link" href="/1-tip/kniha">Tip</a>"#;
        assert!(first_result(empty).unwrap().is_none());
        assert!(first_result("<h1>Just a moment...</h1>").is_err());
    }

    #[test]
    fn reads_the_books_among_the_results() {
        let site = reqwest::Url::parse(MARTINUS_SITE).unwrap();
        let books = parse_results(SEARCH_HTML, &site).unwrap();
        assert_eq!(
            books[0],
            Candidate {
                title: "Mrazené maškrty".into(),
                subtitle: Some("Tradičné aj nevšedné ľadové osvieženie".into()),
                authors: vec!["Doro Van Zandt".into()],
                publisher: Some("Ikar".into()),
                published_year: Some("2016".into()),
                cover_url: Some("https://mrtns.sk/tovar/_l/224/l224983.jpg?v=17736655852".into()),
                source_url: Some(format!("{MARTINUS_SITE}{BOOK_PATH}")),
                source: "martinus".into(),
            }
        );
        let game = SEARCH_HTML.replace("title=\"Kniha: Mraz", "title=\"Hra: Mraz");
        assert_eq!(parse_results(&game, &site).unwrap().len(), books.len() - 1);
        assert!(parse_results("<h1>Just a moment...</h1>", &site).is_err());
    }

    async fn client(respond: fn(&str) -> axum::response::Response) -> (MartinusClient, Requests) {
        let requests = Requests::default();
        let log = requests.clone();
        let app = Router::new().fallback(move |request: Request| async move {
            let uri = request.uri().to_string();
            let response = respond(&uri);
            log.lock().unwrap().push(uri);
            response
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let site = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut client = MartinusClient::new(&site);
        client.interval = Duration::from_millis(50);
        (client, requests)
    }

    type Requests = Arc<Mutex<Vec<String>>>;

    #[tokio::test]
    async fn searches_and_opens_the_first_result() {
        let (client, requests) = client(|uri| match uri {
            BOOK_PATH => HtmlResponse(BOOK_HTML).into_response(),
            _ => HtmlResponse(SEARCH_HTML).into_response(),
        })
        .await;
        let started = Instant::now();
        let book = client.lookup_isbn(ISBN).await.unwrap().unwrap();
        assert_eq!(book.title, "Mrazené maškrty");
        assert!(started.elapsed() >= client.interval);
        let expected = [format!("/search?q={ISBN}"), BOOK_PATH.to_string()];
        assert_eq!(*requests.lock().unwrap(), expected);
        // The same unrelated result for another ISBN.
        assert!(client.lookup_isbn("9788055150406").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn throttling_stops_further_requests() {
        let (client, requests) =
            client(|_| (StatusCode::TOO_MANY_REQUESTS, [(RETRY_AFTER, "30")]).into_response())
                .await;
        for _ in 0..2 {
            let result = client.lookup_isbn(ISBN).await;
            assert!(matches!(
                result,
                Err(LookupError::RateLimited {
                    retry_after_seconds: 30
                })
            ));
        }
        assert_eq!(requests.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn server_errors_and_links_to_other_sites_are_errors() {
        let (broken, _) = client(|_| StatusCode::FORBIDDEN.into_response()).await;
        assert!(broken.lookup_isbn(ISBN).await.is_err());
        let (foreign, _) = client(|_| {
            HtmlResponse(SEARCH_HTML.replace(BOOK_PATH, "//example.test/x")).into_response()
        })
        .await;
        assert!(foreign.lookup_isbn(ISBN).await.is_err());
    }
}
