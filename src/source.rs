//! Databáze knih (databazeknih.cz) source: rate-limited HTTP client, search and lookup.

use std::collections::HashSet;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use regex::Regex;
use reqwest::header::{ACCEPT, ACCEPT_ENCODING, ACCEPT_LANGUAGE, CONNECTION, COOKIE, REFERER};
use serde::Serialize;
use tokio::sync::{Semaphore, SemaphorePermit};
use tokio::time::Instant as TokioInstant;

use crate::isbn::{is_same_isbn, isbn13_from_source};
use crate::matching::Candidate;
use crate::parser::{
    extract_meta_refresh, is_recognized_search_page, parse_book_page, parse_search_links,
    parse_search_results,
};

pub const SITE: &str = "https://www.databazeknih.cz";
/// More result pages than this would make a single lookup too slow at the site's 1500 ms pacing.
pub const MAX_LIMIT: usize = 5;

pub const USER_AGENT: &str =
    "Mozilla/5.0 (X11; Linux x86_64; rv:162.0) Gecko/20100101 Firefox/162.0";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const SEARCH_BUDGET: Duration = Duration::from_millis(8200);
const MAX_BODY_BYTES: usize = 4 << 20;
const MAX_REDIRECTS: usize = 5;
const DEFAULT_RETRY_AFTER_SECONDS: u64 = 60;

/// Metadata parsed from a databazeknih.cz book page. Empty fields are omitted when serialized.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BookMetadata {
    pub provider_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub media_type: String,
    pub title: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub subtitle: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub authors: Vec<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub publisher: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub published_year: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub cover: String,
    /// Of books from before ISBNs, e.g. "75-011-73".
    #[serde(skip_serializing_if = "String::is_empty")]
    pub publication_number: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub isbn13: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub isbn10: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub genres: Vec<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub language_code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pages: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rating: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rating_count: Option<u64>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub url: String,
}

/// What a caller asked the site's search for, already trimmed.
#[derive(Debug, Default)]
pub struct Query {
    pub title: String,
    /// Accepted for compatibility with the old search endpoint; the site searches titles/ISBNs.
    #[allow(dead_code)]
    pub author: String,
    pub isbn: String,
    pub media_type: String,
    pub limit: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct SearchResponse {
    pub matches: Vec<BookMetadata>,
    /// Some later result pages could not be fetched.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub partial: bool,
}

#[derive(Debug)]
pub enum SourceError {
    RateLimited { retry_after_seconds: u64 },
    Failed(String),
}

#[derive(Debug)]
pub enum UpstreamError {
    NotFound,
    RateLimited { retry_after_seconds: u64 },
    Failed(String),
}

impl From<UpstreamError> for SourceError {
    fn from(error: UpstreamError) -> Self {
        match error {
            UpstreamError::RateLimited {
                retry_after_seconds,
            } => SourceError::RateLimited {
                retry_after_seconds,
            },
            UpstreamError::NotFound => SourceError::Failed("databazeknih.cz answered 404".into()),
            UpstreamError::Failed(message) => SourceError::Failed(message),
        }
    }
}

pub struct DatabazeknihSource {
    client: Client,
}

impl DatabazeknihSource {
    pub fn new(site: &str) -> Self {
        Self {
            client: Client::new(site, Duration::from_millis(1500)),
        }
    }

    #[cfg(test)]
    fn with_client(client: Client) -> Self {
        Self { client }
    }
}

impl DatabazeknihSource {
    /// Search the site and return up to `limit` book pages.
    #[allow(dead_code)]
    pub async fn search(&self, query: &Query) -> Result<SearchResponse, SourceError> {
        if !query.media_type.is_empty() && query.media_type != "book" {
            return Ok(SearchResponse {
                matches: Vec::new(),
                partial: false,
            });
        }
        let isbn = normalize_isbn(query);
        let term = if !isbn.is_empty() {
            isbn
        } else {
            query.title.trim().to_string()
        };
        if term.is_empty() {
            return Err(SourceError::Failed("query is required".into()));
        }

        let limit = query.limit.clamp(1, MAX_LIMIT);
        let deadline = TokioInstant::now() + SEARCH_BUDGET;
        let url = search_url(self.client.base(), &term);

        let page = match tokio::time::timeout_at(deadline, self.client.get_html(&url)).await {
            Ok(Ok(page)) => page,
            Ok(Err(UpstreamError::NotFound)) => {
                return Err(SourceError::Failed("search page answered 404".into()));
            }
            Ok(Err(error)) => return Err(error.into()),
            Err(_) => return Err(SourceError::Failed("search timed out".into())),
        };

        if is_book_path(&page.final_url) {
            return match parse_book_page(&page.body, &page.final_url) {
                Some(book) => Ok(SearchResponse {
                    matches: vec![book],
                    partial: false,
                }),
                None => Err(SourceError::Failed("book page could not be read".into())),
            };
        }

        let links = parse_search_links(&page.body);
        if links.is_empty() {
            if is_recognized_search_page(&page.body) {
                return Ok(SearchResponse {
                    matches: Vec::new(),
                    partial: false,
                });
            }
            return Err(SourceError::Failed("unexpected search page".into()));
        }

        let links: Vec<_> = links.into_iter().take(limit).collect();
        let mut found = Vec::new();
        let mut partial = false;
        let mut first_error: Option<UpstreamError> = None;

        for link in &links {
            if TokioInstant::now() >= deadline {
                partial = true;
                break;
            }
            let book_url = format!("{}{}", self.client.base(), link.path);
            match tokio::time::timeout_at(deadline, self.client.get_html(&book_url)).await {
                Ok(Ok(book_page)) => match parse_book_page(&book_page.body, &book_page.final_url) {
                    Some(book) => found.push(book),
                    None => {
                        partial = true;
                        first_error.get_or_insert(UpstreamError::Failed(
                            "book page could not be read".into(),
                        ));
                    }
                },
                Ok(Err(UpstreamError::RateLimited {
                    retry_after_seconds,
                })) => {
                    if found.is_empty() {
                        return Err(SourceError::RateLimited {
                            retry_after_seconds,
                        });
                    }
                    partial = true;
                    break;
                }
                Ok(Err(UpstreamError::NotFound)) => {
                    partial = true;
                    first_error
                        .get_or_insert(UpstreamError::Failed("book page answered 404".into()));
                }
                Ok(Err(error)) => {
                    partial = true;
                    first_error.get_or_insert(error);
                }
                Err(_) => {
                    partial = true;
                    first_error.get_or_insert(UpstreamError::Failed("book pages timed out".into()));
                    break;
                }
            }
        }

        if found.is_empty() {
            return Err(match first_error {
                Some(error) => error.into(),
                None => SourceError::Failed("no book page could be read".into()),
            });
        }
        if found.len() < links.len() {
            partial = true;
        }
        Ok(SearchResponse {
            matches: found,
            partial,
        })
    }

    /// Look up an exact ISBN or publication number. The site sometimes redirects an unknown ISBN to an unrelated book,
    /// so a match is only accepted when the parsed book carries the requested number.
    pub async fn lookup_isbn(&self, isbn13: &str) -> Result<Option<BookMetadata>, SourceError> {
        let result = self
            .search(&Query {
                isbn: isbn13.to_string(),
                media_type: "book".into(),
                limit: 1,
                ..Query::default()
            })
            .await?;
        let Some(book) = result.matches.into_iter().next() else {
            return Ok(None);
        };
        Ok(book_matches_isbn(&book, isbn13).then_some(book))
    }

    /// The first page of results for a title, in the site's order. It includes unrelated books.
    pub async fn search_title(&self, title: &str) -> Result<Vec<Candidate>, SourceError> {
        let page = self
            .client
            .get_html(&search_url(self.client.base(), title))
            .await?;
        if is_book_path(&page.final_url) {
            let book = parse_book_page(&page.body, &page.final_url)
                .ok_or_else(|| SourceError::Failed("book page could not be read".into()))?;
            let text = |value: String| (!value.is_empty()).then_some(value);
            return Ok(vec![Candidate {
                title: book.title,
                subtitle: text(book.subtitle),
                authors: book.authors,
                publisher: text(book.publisher),
                published_year: text(book.published_year),
                cover_url: text(book.cover),
                source_url: text(book.url),
                source: "databazeknih".into(),
            }]);
        }
        let results = parse_search_results(&page.body);
        if results.is_empty() && !is_recognized_search_page(&page.body) {
            return Err(SourceError::Failed("unexpected search page".into()));
        }
        Ok(results
            .into_iter()
            .map(|book| Candidate {
                title: book.title,
                subtitle: None,
                authors: book.authors,
                publisher: None,
                published_year: book.year,
                cover_url: book.cover,
                source_url: Some(format!("{SITE}{}", book.path)),
                source: "databazeknih".into(),
            })
            .collect())
    }

    /// Look up a book by its address, stored numeric id or `/prehled-knihy/...` path.
    pub async fn lookup(&self, id: &str) -> Result<Option<BookMetadata>, SourceError> {
        let Some(path) = lookup_path(id) else {
            return Ok(None);
        };
        let url = format!("{}{}", self.client.base(), path);
        match self.client.get_html(&url).await {
            Ok(page) => {
                if !is_book_path(&page.final_url) {
                    return Ok(None);
                }
                match parse_book_page(&page.body, &page.final_url) {
                    Some(book) => Ok(Some(book)),
                    None => Err(SourceError::Failed("book page could not be read".into())),
                }
            }
            Err(UpstreamError::NotFound) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }
}

fn book_matches_isbn(book: &BookMetadata, isbn13: &str) -> bool {
    if book.isbn13 == isbn13 || book.publication_number == isbn13 {
        return true;
    }
    is_same_isbn(&book.isbn10, isbn13)
}

/// The ISBN-13 or publication number, or "" if the site has neither.
pub fn book_number(book: &BookMetadata) -> String {
    isbn13_from_source(&book.isbn13)
        .or_else(|| isbn13_from_source(&book.isbn10))
        .unwrap_or_else(|| book.publication_number.clone())
}

fn normalize_isbn(query: &Query) -> String {
    query
        .isbn
        .chars()
        .filter(|c| c.is_ascii_digit() || matches!(c, 'X' | 'x'))
        .collect::<String>()
        .to_uppercase()
}

fn search_url(base: &str, term: &str) -> String {
    let Ok(mut url) =
        reqwest::Url::parse(&format!("{}/vyhledavani/knihy", base.trim_end_matches('/')))
    else {
        return format!(
            "{}/vyhledavani/knihy?q={}",
            base.trim_end_matches('/'),
            encode_component(term)
        );
    };
    url.query_pairs_mut().append_pair("q", term);
    url.to_string()
}

fn encode_component(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn is_book_path(url: &str) -> bool {
    url_path(url).is_some_and(|path| path.starts_with("/prehled-knihy/"))
}

fn url_path(url: &str) -> Option<String> {
    reqwest::Url::parse(url)
        .ok()
        .map(|url| url.path().to_string())
}

static SLUG_ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9._-]+-[0-9]+$").unwrap());

/// Turn a stored provider id into a databazeknih.cz path. Numeric ids use the site's slug-tolerant
/// `/prehled-knihy/x-<id>` form, which redirects to the canonical slug.
fn lookup_path(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() || raw.len() > 512 {
        return None;
    }
    let path = if raw.starts_with("http://") || raw.starts_with("https://") {
        let url = reqwest::Url::parse(raw).ok()?;
        if !is_site_host(url.host_str()) {
            return None;
        }
        url.path().to_string()
    } else if raw.starts_with('/') {
        raw.split(['?', '#']).next().unwrap_or(raw).to_string()
    } else if raw.chars().all(|c| c.is_ascii_digit()) {
        format!("/prehled-knihy/x-{raw}")
    } else if let Some(rest) = raw.strip_prefix("prehled-knihy/") {
        format!(
            "/prehled-knihy/{}",
            rest.split(['?', '#']).next().unwrap_or(rest)
        )
    } else if SLUG_ID.is_match(raw) {
        format!("/prehled-knihy/{raw}")
    } else {
        return None;
    };

    let rest = path.strip_prefix("/prehled-knihy/")?.trim_end_matches('/');
    if rest.is_empty()
        || rest.contains('/')
        || rest.contains("..")
        || !rest
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return None;
    }
    Some(format!("/prehled-knihy/{rest}"))
}

fn is_site_host(host: Option<&str>) -> bool {
    host.is_some_and(|host| {
        let host = host.to_ascii_lowercase();
        host == "databazeknih.cz"
            || host == "www.databazeknih.cz"
            || host.ends_with(".databazeknih.cz")
    })
}

pub struct Client {
    base: String,
    http: reqwest::Client,
    slots: Semaphore,
    interval: Duration,
    next: Mutex<Instant>,
    paused_until: Mutex<Option<Instant>>,
}

struct FetchedPage {
    final_url: String,
    body: String,
}

enum Step {
    Page(String),
    Redirect(String),
}

impl Client {
    pub fn new(base: &str, interval: Duration) -> Self {
        let http = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("could not build HTTP client");
        Self {
            base: base.trim_end_matches('/').to_string(),
            http,
            slots: Semaphore::new(1),
            interval,
            next: Mutex::new(Instant::now()),
            paused_until: Mutex::new(None),
        }
    }

    fn base(&self) -> &str {
        &self.base
    }

    async fn get_html(&self, start_url: &str) -> Result<FetchedPage, UpstreamError> {
        let mut current = start_url.to_string();
        let mut visited = HashSet::new();
        for _ in 0..=MAX_REDIRECTS {
            if !visited.insert(current.clone()) {
                return Err(UpstreamError::Failed("redirect loop".into()));
            }
            match self.fetch_once(&current).await? {
                Step::Redirect(target) => {
                    current = self.resolve_target(&current, &target)?;
                }
                Step::Page(body) => {
                    if let Some(target) = extract_meta_refresh(&body) {
                        let next = self.resolve_target(&current, &target)?;
                        if next == current {
                            return Err(UpstreamError::Failed("redirect loop".into()));
                        }
                        current = next;
                    } else {
                        return Ok(FetchedPage {
                            final_url: current,
                            body,
                        });
                    }
                }
            }
        }
        Err(UpstreamError::Failed("too many redirects".into()))
    }

    fn resolve_target(&self, current: &str, target: &str) -> Result<String, UpstreamError> {
        let base = reqwest::Url::parse(current)
            .map_err(|_| UpstreamError::Failed("invalid redirect base URL".into()))?;
        let joined = base
            .join(target.trim())
            .map_err(|_| UpstreamError::Failed("invalid redirect URL".into()))?;
        if !matches!(joined.scheme(), "http" | "https") {
            return Err(UpstreamError::Failed("unsupported redirect scheme".into()));
        }
        let allowed = is_site_host(joined.host_str())
            || reqwest::Url::parse(&self.base)
                .ok()
                .and_then(|base| {
                    base.host_str().map(|host| {
                        host.eq_ignore_ascii_case(joined.host_str().unwrap_or_default())
                    })
                })
                .unwrap_or(false);
        if !allowed {
            return Err(UpstreamError::Failed(
                "redirect left databazeknih.cz".into(),
            ));
        }
        Ok(joined.to_string())
    }

    async fn fetch_once(&self, url: &str) -> Result<Step, UpstreamError> {
        let _permit = self.acquire().await?;
        let response = self
            .http
            .get(url)
            .header(
                ACCEPT,
                "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
            )
            .header(ACCEPT_LANGUAGE, "en-US,en;q=0.9")
            .header(ACCEPT_ENCODING, "gzip, deflate, br, zstd")
            .header("Sec-GPC", "1")
            .header(CONNECTION, "keep-alive")
            .header(COOKIE, "state=Czech%20Republic")
            .header("Upgrade-Insecure-Requests", "1")
            .header("Sec-Fetch-Dest", "document")
            .header("Sec-Fetch-Mode", "navigate")
            .header("Sec-Fetch-Site", "same-origin")
            .header("Sec-Fetch-User", "?1")
            .header("Priority", "u=0, i")
            .header(REFERER, format!("{}/", self.base))
            .header(reqwest::header::USER_AGENT, USER_AGENT)
            .send()
            .await
            .map_err(|error| UpstreamError::Failed(error.without_url().to_string()))?;

        let status = response.status().as_u16();
        match status {
            404 => Err(UpstreamError::NotFound),
            429 => {
                let retry_after_seconds = retry_after(response.headers());
                self.pause(Duration::from_secs(retry_after_seconds));
                Err(UpstreamError::RateLimited {
                    retry_after_seconds,
                })
            }
            301 | 302 | 303 | 307 | 308 => {
                if let Some(location) = response
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|value| value.to_str().ok())
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                {
                    return Ok(Step::Redirect(location.to_string()));
                }
                let body = read_body(response).await?;
                if let Some(target) = extract_meta_refresh(&body) {
                    return Ok(Step::Redirect(target));
                }
                Err(UpstreamError::Failed("redirect without a target".into()))
            }
            200..=299 => Ok(Step::Page(read_body(response).await?)),
            other => Err(UpstreamError::Failed(format!(
                "databazeknih.cz answered {other}"
            ))),
        }
    }

    async fn acquire(&self) -> Result<SemaphorePermit<'_>, UpstreamError> {
        self.check_paused()?;
        let permit = self
            .slots
            .acquire()
            .await
            .map_err(|error| UpstreamError::Failed(error.to_string()))?;
        let start = {
            let mut next = self.next.lock().expect("limiter lock poisoned");
            let start = (*next).max(Instant::now());
            *next = start + self.interval;
            start
        };
        tokio::time::sleep_until(tokio::time::Instant::from_std(start)).await;
        self.check_paused()?;
        Ok(permit)
    }

    fn pause(&self, duration: Duration) {
        let until = Instant::now() + duration;
        let mut paused = self.paused_until.lock().expect("pause lock poisoned");
        if paused.is_none_or(|current| current < until) {
            *paused = Some(until);
        }
    }

    fn check_paused(&self) -> Result<(), UpstreamError> {
        let paused = *self.paused_until.lock().expect("pause lock poisoned");
        match paused {
            Some(until) if until > Instant::now() => Err(UpstreamError::RateLimited {
                retry_after_seconds: (until - Instant::now()).as_secs_f64().ceil().max(1.0) as u64,
            }),
            _ => Ok(()),
        }
    }
}

async fn read_body(mut response: reqwest::Response) -> Result<String, UpstreamError> {
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| UpstreamError::Failed(error.without_url().to_string()))?
    {
        if body.len() + chunk.len() > MAX_BODY_BYTES {
            return Err(UpstreamError::Failed(format!(
                "page over {MAX_BODY_BYTES} bytes"
            )));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(String::from_utf8_lossy(&body).into_owned())
}

fn retry_after(headers: &reqwest::header::HeaderMap) -> u64 {
    headers
        .get("retry-after")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|seconds| *seconds > 0)
        .unwrap_or(DEFAULT_RETRY_AFTER_SECONDS)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;

    use axum::Router;
    use axum::extract::Request;
    use axum::http::{StatusCode, header};
    use axum::response::IntoResponse;

    use super::*;

    const META_REFRESH: &str = include_str!("../testdata/meta_refresh.html");
    const BOOK_HTML: &str = include_str!("../testdata/book-528635.html");
    const BOOK_PATH: &str =
        "/prehled-knihy/tajny-zivot-knih-preco-knihy-znamenaju-viac-nez-slova-528635";

    #[derive(Clone)]
    enum Reply {
        Html(String),
        Redirect(String),
        Status(u16),
        RateLimited(u64),
    }

    struct Fake {
        pages: Mutex<HashMap<String, Reply>>,
        requests: Mutex<Vec<String>>,
        times: Mutex<Vec<Instant>>,
        cookies: Mutex<Vec<String>>,
        user_agents: Mutex<Vec<String>>,
    }

    impl Fake {
        fn new(pages: &[(&str, Reply, &str)]) -> Arc<Self> {
            let fake = Arc::new(Self {
                pages: Mutex::new(HashMap::new()),
                requests: Mutex::new(Vec::new()),
                times: Mutex::new(Vec::new()),
                cookies: Mutex::new(Vec::new()),
                user_agents: Mutex::new(Vec::new()),
            });
            for (path, reply, _) in pages {
                fake.pages
                    .lock()
                    .unwrap()
                    .insert((*path).to_string(), reply.clone());
            }
            fake
        }

        fn requests(&self) -> Vec<String> {
            self.requests.lock().unwrap().clone()
        }
    }

    async fn fake_site(fake: Arc<Fake>) -> String {
        let app = Router::new().fallback(move |req: Request| {
            let fake = fake.clone();
            async move {
                let path = req.uri().path().to_string();
                let uri = req
                    .uri()
                    .query()
                    .map_or_else(|| path.clone(), |q| format!("{path}?{q}"));
                fake.requests.lock().unwrap().push(uri);
                fake.times.lock().unwrap().push(Instant::now());
                let cookie = req
                    .headers()
                    .get(header::COOKIE)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or_default()
                    .to_string();
                fake.cookies.lock().unwrap().push(cookie);
                let ua = req
                    .headers()
                    .get(header::USER_AGENT)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or_default()
                    .to_string();
                fake.user_agents.lock().unwrap().push(ua);
                let reply = fake.pages.lock().unwrap().get(&path).cloned();
                match reply {
                    Some(Reply::Html(body)) => (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                        body,
                    )
                        .into_response(),
                    Some(Reply::Redirect(location)) => {
                        (StatusCode::FOUND, [(header::LOCATION, location)]).into_response()
                    }
                    Some(Reply::Status(status)) => {
                        StatusCode::from_u16(status).unwrap().into_response()
                    }
                    Some(Reply::RateLimited(seconds)) => (
                        StatusCode::TOO_MANY_REQUESTS,
                        [(header::RETRY_AFTER, seconds.to_string())],
                    )
                        .into_response(),
                    None => (StatusCode::NOT_FOUND, "not found").into_response(),
                }
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{addr}")
    }

    async fn source_with(fake: Arc<Fake>, interval: Duration) -> (DatabazeknihSource, String) {
        let base = fake_site(fake).await;
        (
            DatabazeknihSource::with_client(Client::new(&base, interval)),
            base,
        )
    }

    fn query_isbn(isbn: &str) -> Query {
        Query {
            isbn: isbn.into(),
            media_type: "book".into(),
            limit: 5,
            ..Query::default()
        }
    }

    fn simple_book_html(id: &str, title: &str) -> String {
        format!(
            r#"<html><head>
            <link rel="canonical" href="https://www.databazeknih.cz/prehled-knihy/book-{id}">
            </head><body>
            <div class="bookRightDiv"><h1>{title}</h1></div>
            <div class="coverDiv"><img src="https://www.databazeknih.cz/img/books/{id}.jpg"></div>
            </body></html>"#
        )
    }

    #[tokio::test]
    async fn title_search_reads_the_result_page_only() {
        let html = include_str!("../testdata/search-results-duna.html");
        let fake = Fake::new(&[("/vyhledavani/knihy", Reply::Html(html.into()), "")]);
        let (source, _) = source_with(fake.clone(), Duration::ZERO).await;
        let books = source.search_title("Duna").await.unwrap();
        assert!(books.len() > 1);
        assert_eq!(books[0].title, "Duna");
        assert_eq!(books[0].authors, ["Frank Herbert"]);
        assert_eq!(books[0].published_year.as_deref(), Some("2016"));
        assert_eq!(
            books[0].source_url.as_deref(),
            Some("https://www.databazeknih.cz/prehled-knihy/duna-duna-297486")
        );
        assert!(books[0].cover_url.as_ref().unwrap().contains("297486"));
        assert_eq!(fake.requests().len(), 1);

        let blocked = Fake::new(&[(
            "/vyhledavani/knihy",
            Reply::Html("<h1>Wait</h1>".into()),
            "",
        )]);
        let (source, _) = source_with(blocked, Duration::ZERO).await;
        assert!(source.search_title("Duna").await.is_err());
    }

    #[tokio::test]
    async fn isbn_search_follows_meta_refresh_and_maps_the_book() {
        let fake = Fake::new(&[
            ("/vyhledavani/knihy", Reply::Html(META_REFRESH.into()), ""),
            (BOOK_PATH, Reply::Html(BOOK_HTML.into()), ""),
        ]);
        let (source, _) = source_with(fake.clone(), Duration::ZERO).await;
        let result = source
            .search(&query_isbn("978-80-551-8937-6"))
            .await
            .expect("search");
        assert!(!result.partial);
        assert_eq!(result.matches.len(), 1);
        let book = &result.matches[0];
        assert_eq!(book.provider_id, "528635");
        assert_eq!(book.title, "Tajný život kníh");
        assert_eq!(book.subtitle, "Prečo knihy znamenajú viac než slová");
        assert_eq!(book.authors, ["Tom Mole"]);
        assert_eq!(book.isbn13, "9788055189376");
        assert_eq!(book.published_year, "2023");
        assert_eq!(book.rating, Some(4.15));
        assert_eq!(book.language_code, "sk");
        assert!(book.description.starts_with("Dokonalá kniha"));
        assert_eq!(
            fake.requests(),
            ["/vyhledavani/knihy?q=9788055189376", BOOK_PATH,]
        );
        assert_eq!(
            fake.cookies.lock().unwrap().as_slice(),
            ["state=Czech%20Republic", "state=Czech%20Republic"]
        );
        assert!(
            fake.user_agents
                .lock()
                .unwrap()
                .iter()
                .all(|ua| ua.contains("Firefox"))
        );
    }

    #[tokio::test]
    async fn follows_http_location_redirects() {
        let fake = Fake::new(&[
            ("/vyhledavani/knihy", Reply::Redirect(BOOK_PATH.into()), ""),
            (BOOK_PATH, Reply::Html(BOOK_HTML.into()), ""),
        ]);
        let (source, _) = source_with(fake.clone(), Duration::ZERO).await;
        let result = source.search(&query_isbn("9788055189376")).await.unwrap();
        assert_eq!(result.matches.len(), 1);
        assert_eq!(result.matches[0].provider_id, "528635");
    }

    #[tokio::test]
    async fn search_list_fetches_only_the_limit_in_site_order() {
        let list = r#"<html><body>
            <a href="/prehled-knihy/first-1">First</a>
            <a href="/prehled-knihy/second-2">Second</a>
            <a href="/prehled-knihy/third-3">Third</a>
        </body></html>"#;
        let fake = Fake::new(&[
            ("/vyhledavani/knihy", Reply::Html(list.into()), ""),
            (
                "/prehled-knihy/first-1",
                Reply::Html(simple_book_html("1", "First")),
                "",
            ),
            (
                "/prehled-knihy/second-2",
                Reply::Html(simple_book_html("2", "Second")),
                "",
            ),
            (
                "/prehled-knihy/third-3",
                Reply::Html(simple_book_html("3", "Third")),
                "",
            ),
        ]);
        let (source, _) = source_with(fake.clone(), Duration::ZERO).await;
        let query = Query {
            title: "test".into(),
            media_type: "book".into(),
            limit: 2,
            ..Query::default()
        };
        let result = source.search(&query).await.unwrap();
        let titles: Vec<&str> = result.matches.iter().map(|b| b.title.as_str()).collect();
        assert_eq!(titles, ["First", "Second"]);
        assert_eq!(fake.requests().len(), 3);
        assert!(!fake.requests().iter().any(|r| r.contains("third")));
    }

    #[tokio::test]
    async fn search_limit_is_capped_at_five() {
        let mut list = String::from("<html><body>");
        for id in 1..=8 {
            list.push_str(&format!(
                r#"<a href="/prehled-knihy/book-{id}">Book {id}</a>"#
            ));
        }
        list.push_str("</body></html>");
        let fake = Arc::new(Fake {
            pages: Mutex::new(HashMap::new()),
            requests: Mutex::new(Vec::new()),
            times: Mutex::new(Vec::new()),
            cookies: Mutex::new(Vec::new()),
            user_agents: Mutex::new(Vec::new()),
        });
        fake.pages
            .lock()
            .unwrap()
            .insert("/vyhledavani/knihy".into(), Reply::Html(list));
        for id in 1..=8 {
            fake.pages.lock().unwrap().insert(
                format!("/prehled-knihy/book-{id}"),
                Reply::Html(simple_book_html(&id.to_string(), &format!("Book {id}"))),
            );
        }
        let (source, _) = source_with(fake.clone(), Duration::ZERO).await;
        let query = Query {
            title: "book".into(),
            media_type: "book".into(),
            limit: 50,
            ..Query::default()
        };
        let result = source.search(&query).await.unwrap();
        assert_eq!(result.matches.len(), MAX_LIMIT);
        assert_eq!(fake.requests().len(), 1 + MAX_LIMIT);
    }

    #[tokio::test]
    async fn legitimate_no_results_is_empty_but_unexpected_html_fails() {
        let no_results = r#"<html><body>
            <form name="hledat" action="/search"></form>
            <p>Na hledaný výraz jsme bohužel nenašli žádný výsledek v kategorii Knihy.</p>
        </body></html>"#;
        let fake = Fake::new(&[("/vyhledavani/knihy", Reply::Html(no_results.into()), "")]);
        let (source, _) = source_with(fake, Duration::ZERO).await;
        let result = source.search(&query_isbn("9780000000000")).await.unwrap();
        assert!(result.matches.is_empty());
        assert!(!result.partial);

        let blocked = r#"<html><head><title>Just a moment...</title></head>
            <body><h1>Checking your browser</h1></body></html>"#;
        let fake = Fake::new(&[("/vyhledavani/knihy", Reply::Html(blocked.into()), "")]);
        let (source, _) = source_with(fake, Duration::ZERO).await;
        assert!(matches!(
            source.search(&query_isbn("9780000000000")).await,
            Err(SourceError::Failed(_))
        ));
    }

    #[tokio::test]
    async fn unreadable_book_pages_fail_the_search_instead_of_returning_empty() {
        let list = r#"<a href="/prehled-knihy/a-1">A</a><a href="/prehled-knihy/b-2">B</a>"#;
        let fake = Fake::new(&[
            ("/vyhledavani/knihy", Reply::Html(list.into()), ""),
            (
                "/prehled-knihy/a-1",
                Reply::Html("<html></html>".into()),
                "",
            ),
            (
                "/prehled-knihy/b-2",
                Reply::Html("<html></html>".into()),
                "",
            ),
        ]);
        let (source, _) = source_with(fake, Duration::ZERO).await;
        let query = Query {
            title: "x".into(),
            media_type: "book".into(),
            limit: 5,
            ..Query::default()
        };
        assert!(matches!(
            source.search(&query).await,
            Err(SourceError::Failed(_))
        ));
    }

    #[tokio::test]
    async fn upstream_429_is_passed_on_and_pauses_outbound_requests() {
        let fake = Fake::new(&[("/vyhledavani/knihy", Reply::RateLimited(42), "")]);
        let (source, _) = source_with(fake.clone(), Duration::ZERO).await;
        match source
            .search(&query_isbn("9788055189376"))
            .await
            .unwrap_err()
        {
            SourceError::RateLimited {
                retry_after_seconds,
            } => assert_eq!(retry_after_seconds, 42),
            other => panic!("unexpected error: {other:?}"),
        }
        // The pause applies before another outbound request is made.
        match source.lookup("528635").await.unwrap_err() {
            SourceError::RateLimited {
                retry_after_seconds,
            } => assert!((40..=42).contains(&retry_after_seconds)),
            other => panic!("unexpected error: {other:?}"),
        }
        assert_eq!(fake.requests().len(), 1);
    }

    #[tokio::test]
    async fn lookup_numeric_id_follows_canonical_redirect() {
        let fake = Fake::new(&[
            (
                "/prehled-knihy/x-528635",
                Reply::Redirect(BOOK_PATH.into()),
                "",
            ),
            (BOOK_PATH, Reply::Html(BOOK_HTML.into()), ""),
        ]);
        let (source, _) = source_with(fake.clone(), Duration::ZERO).await;
        let book = source.lookup("528635").await.unwrap().expect("book");
        assert_eq!(book.provider_id, "528635");
        assert_eq!(book.url, format!("https://www.databazeknih.cz{BOOK_PATH}"));
        assert_eq!(fake.requests(), ["/prehled-knihy/x-528635", BOOK_PATH]);

        // Invalid ids are rejected before making a request.
        assert!(
            source
                .lookup("conformance-unknown-id")
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(fake.requests().len(), 2);
    }

    #[tokio::test]
    async fn unknown_upstream_id_redirecting_to_knihy_is_none() {
        let fake = Fake::new(&[
            (
                "/prehled-knihy/x-999999999",
                Reply::Redirect("/knihy".into()),
                "",
            ),
            (
                "/knihy",
                Reply::Html(r#"<form name="hledat"></form>"#.into()),
                "",
            ),
        ]);
        let (source, _) = source_with(fake, Duration::ZERO).await;
        assert!(source.lookup("999999999").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn upstream_404_is_not_found_for_lookup_but_an_error_for_search() {
        let fake = Fake::new(&[]);
        let (source, _) = source_with(fake, Duration::ZERO).await;
        assert!(source.lookup("528635").await.unwrap().is_none());
        assert!(matches!(
            source.search(&query_isbn("9788055189376")).await,
            Err(SourceError::Failed(_))
        ));
    }

    #[tokio::test]
    async fn outbound_requests_are_spaced_by_the_configured_interval() {
        let fake = Fake::new(&[
            ("/vyhledavani/knihy", Reply::Html(META_REFRESH.into()), ""),
            (BOOK_PATH, Reply::Html(BOOK_HTML.into()), ""),
        ]);
        let (source, _) = source_with(fake.clone(), Duration::from_millis(120)).await;
        source.search(&query_isbn("9788055189376")).await.unwrap();
        let times = fake.times.lock().unwrap().clone();
        assert_eq!(times.len(), 2);
        let gap = times[1].duration_since(times[0]);
        assert!(gap >= Duration::from_millis(100), "gap was {gap:?}");
    }

    #[tokio::test]
    async fn blocked_status_is_an_error_not_an_empty_result() {
        let fake = Fake::new(&[("/vyhledavani/knihy", Reply::Status(403), "")]);
        let (source, _) = source_with(fake, Duration::ZERO).await;
        assert!(matches!(
            source.search(&query_isbn("9788055189376")).await,
            Err(SourceError::Failed(_))
        ));
    }

    #[tokio::test]
    async fn isbn_lookup_requires_the_parsed_book_to_carry_that_isbn() {
        let fake = Fake::new(&[
            ("/vyhledavani/knihy", Reply::Html(META_REFRESH.into()), ""),
            (BOOK_PATH, Reply::Html(BOOK_HTML.into()), ""),
        ]);
        let (source, _) = source_with(fake.clone(), Duration::ZERO).await;
        assert!(source.lookup_isbn("9788055189376").await.unwrap().is_some());

        // The site can redirect an ISBN search to an unrelated book; it must not count as a match.
        let fake = Fake::new(&[
            ("/vyhledavani/knihy", Reply::Html(META_REFRESH.into()), ""),
            (BOOK_PATH, Reply::Html(BOOK_HTML.into()), ""),
        ]);
        let (source, _) = source_with(fake, Duration::ZERO).await;
        assert!(source.lookup_isbn("9780140328721").await.unwrap().is_none());

        // Blocked HTML is still an error, never "not found".
        let fake = Fake::new(&[(
            "/vyhledavani/knihy",
            Reply::Html("<html><h1>Just a moment...</h1></html>".into()),
            "",
        )]);
        let (source, _) = source_with(fake, Duration::ZERO).await;
        assert!(matches!(
            source.lookup_isbn("9788055189376").await,
            Err(SourceError::Failed(_))
        ));
    }
}
