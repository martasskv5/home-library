//! Open Library fallback for foreign ISBNs that databazeknih.cz does not have.

use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use reqwest::header::{ACCEPT, HeaderMap, USER_AGENT};
use serde_json::Value;

use crate::lookup::{LookupError, LookupMetadata};

pub const OPEN_LIBRARY_SITE: &str = "https://openlibrary.org";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(6);
const MAX_BODY_BYTES: usize = 2 << 20;
const DEFAULT_RETRY_AFTER_SECONDS: u64 = 60;
const USER_AGENT_VALUE: &str =
    "home-library/0.1 (self-hosted physical book catalog; metadata lookup)";

static YEAR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|[^0-9])(1[0-9]{3}|20[0-9]{2}|21[0-9]{2})(?:[^0-9]|$)").unwrap()
});
static WHITESPACE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").unwrap());

pub struct OpenLibraryClient {
    base: String,
    http: reqwest::Client,
}

impl OpenLibraryClient {
    pub fn new(base: &str) -> Self {
        let http = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .redirect(reqwest::redirect::Policy::limited(5))
            .build()
            .expect("could not build Open Library HTTP client");
        Self {
            base: base.trim_end_matches('/').to_string(),
            http,
        }
    }

    /// Returns `Ok(None)` only when Open Library answers with a valid, empty result set.
    /// Network failures, timeouts, throttling and malformed/blocked pages are errors.
    pub async fn lookup_isbn(&self, isbn13: &str) -> Result<Option<LookupMetadata>, LookupError> {
        let mut url = reqwest::Url::parse(&format!("{}/api/books", self.base))
            .map_err(|_| LookupError::Failed("invalid Open Library URL".into()))?;
        url.query_pairs_mut()
            .append_pair("bibkeys", &format!("ISBN:{isbn13}"))
            .append_pair("format", "json")
            .append_pair("jscmd", "data");

        let response = self
            .http
            .get(url)
            .header(ACCEPT, "application/json")
            .header(USER_AGENT, USER_AGENT_VALUE)
            .send()
            .await
            .map_err(|error| {
                if error.is_timeout() {
                    LookupError::Failed("Open Library request timed out".into())
                } else {
                    LookupError::Failed(format!(
                        "Open Library request failed: {}",
                        error.without_url()
                    ))
                }
            })?;

        match response.status().as_u16() {
            200..=299 => {
                let body = read_body(response).await?;
                parse_openlibrary_response(&body, isbn13)
            }
            404 => Ok(None),
            429 => Err(LookupError::RateLimited {
                retry_after_seconds: retry_after(response.headers()),
            }),
            status => Err(LookupError::Failed(format!(
                "Open Library answered {status}"
            ))),
        }
    }
}

async fn read_body(mut response: reqwest::Response) -> Result<String, LookupError> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|error| {
        LookupError::Failed(format!(
            "Open Library response failed: {}",
            error.without_url()
        ))
    })? {
        if body.len() + chunk.len() > MAX_BODY_BYTES {
            return Err(LookupError::Failed(format!(
                "Open Library response over {MAX_BODY_BYTES} bytes"
            )));
        }
        body.extend_from_slice(&chunk);
    }
    String::from_utf8(body)
        .map_err(|_| LookupError::Failed("Open Library response was not UTF-8".into()))
}

fn retry_after(headers: &HeaderMap) -> u64 {
    headers
        .get("retry-after")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|seconds| *seconds > 0)
        .unwrap_or(DEFAULT_RETRY_AFTER_SECONDS)
}

/// Parse the `jscmd=data` response. An empty JSON object means Open Library has no record.
pub fn parse_openlibrary_response(
    body: &str,
    isbn13: &str,
) -> Result<Option<LookupMetadata>, LookupError> {
    let value: Value = serde_json::from_str(body).map_err(|_| {
        LookupError::Failed("Open Library returned invalid JSON (possibly blocked)".into())
    })?;
    let root = value.as_object().ok_or_else(|| {
        LookupError::Failed("Open Library returned an unexpected response".into())
    })?;
    if root.is_empty() {
        return Ok(None);
    }

    let expected_key = format!("ISBN:{isbn13}");
    let Some(record) = root.get(&expected_key).or_else(|| {
        root.iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(&expected_key))
            .map(|(_, value)| value)
    }) else {
        return Err(LookupError::Failed(
            "Open Library answered without the requested ISBN".into(),
        ));
    };
    let Some(book) = record.as_object() else {
        return Err(LookupError::Failed(
            "Open Library returned an unexpected book record".into(),
        ));
    };

    let title = clean_optional(book.get("title").and_then(Value::as_str))
        .ok_or_else(|| LookupError::Failed("Open Library record has no title".into()))?;

    let authors = named_list(book.get("authors"));
    let authors = if authors.is_empty() {
        clean_optional(book.get("by_statement").and_then(Value::as_str))
            .into_iter()
            .collect()
    } else {
        authors
    };

    let publisher = {
        let names = named_list(book.get("publishers"));
        (!names.is_empty()).then(|| names.join(", "))
    };

    let published_year = book
        .get("publish_date")
        .and_then(Value::as_str)
        .and_then(first_year);

    let pages = book
        .get("number_of_pages")
        .and_then(|value| {
            value
                .as_u64()
                .or_else(|| value.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
        })
        .filter(|pages| *pages > 0)
        .and_then(|pages| u32::try_from(pages).ok());

    let genres = {
        let mut genres = Vec::new();
        for genre in named_list(book.get("subjects")) {
            if genres.len() >= 16 {
                break;
            }
            if !genres.contains(&genre) {
                genres.push(genre);
            }
        }
        genres
    };

    let cover_url = book
        .get("cover")
        .and_then(Value::as_object)
        .and_then(|cover| {
            ["large", "medium", "small"]
                .iter()
                .find_map(|key| clean_optional(cover.get(*key).and_then(Value::as_str)))
        })
        .map(normalize_http_url);

    let source_url =
        clean_optional(book.get("url").and_then(Value::as_str)).map(normalize_http_url);
    let source_id = clean_optional(book.get("key").and_then(Value::as_str))
        .map(|key| key.trim_start_matches("/books/").to_string())
        .or_else(|| {
            book.get("identifiers")
                .and_then(Value::as_object)
                .and_then(|ids| ids.get("openlibrary"))
                .and_then(Value::as_array)
                .and_then(|ids| ids.first())
                .and_then(Value::as_str)
                .map(str::to_string)
        });

    let description = book
        .get("description")
        .or_else(|| book.get("notes"))
        .and_then(text_value)
        .or_else(|| book.get("excerpt").and_then(text_value));

    let language = book
        .get("languages")
        .and_then(Value::as_array)
        .and_then(|languages| languages.first())
        .and_then(|language| match language {
            Value::String(value) => Some(value.as_str()),
            Value::Object(object) => object
                .get("key")
                .and_then(Value::as_str)
                .or_else(|| object.get("name").and_then(Value::as_str)),
            _ => None,
        })
        .and_then(normalize_language);

    Ok(Some(LookupMetadata {
        isbn13: isbn13.to_string(),
        title,
        subtitle: clean_optional(book.get("subtitle").and_then(Value::as_str)),
        authors,
        publisher,
        published_year,
        language,
        pages,
        rating: None,
        genres,
        description,
        cover_url,
        source_id,
        source_url,
        source: "openlibrary".into(),
    }))
}

fn clean_optional(value: Option<&str>) -> Option<String> {
    value
        .map(|text| WHITESPACE.replace_all(text.trim(), " ").trim().to_string())
        .filter(|text| !text.is_empty())
}

fn named_list(value: Option<&Value>) -> Vec<String> {
    let mut out = Vec::new();
    let Some(value) = value else {
        return out;
    };
    let items: Vec<&Value> = match value {
        Value::Array(items) => items.iter().collect(),
        Value::Object(_) | Value::String(_) => vec![value],
        _ => Vec::new(),
    };
    for item in items {
        let name = match item {
            Value::String(text) => clean_optional(Some(text)),
            Value::Object(object) => clean_optional(object.get("name").and_then(Value::as_str)),
            _ => None,
        };
        if let Some(name) = name {
            if !out.contains(&name) {
                out.push(name);
            }
        }
    }
    out
}

fn text_value(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => clean_optional(Some(text)),
        Value::Object(object) => clean_optional(object.get("value").and_then(Value::as_str)),
        _ => None,
    }
}

fn first_year(raw: &str) -> Option<String> {
    YEAR.captures(raw)
        .and_then(|captures| captures.get(1))
        .map(|year| year.as_str().to_string())
}

fn normalize_http_url(url: String) -> String {
    if let Some(rest) = url.strip_prefix("http://") {
        format!("https://{rest}")
    } else {
        url
    }
}

fn normalize_language(raw: &str) -> Option<String> {
    let last = raw
        .rsplit('/')
        .next()
        .unwrap_or(raw)
        .trim()
        .to_ascii_lowercase();
    let code = match last.as_str() {
        "eng" | "english" | "en" => "en",
        "ger" | "deu" | "german" | "de" => "de",
        "fre" | "fra" | "french" | "fr" => "fr",
        "spa" | "spanish" | "es" => "es",
        "ita" | "italian" | "it" => "it",
        "pol" | "polish" | "pl" => "pl",
        "hun" | "hungarian" | "hu" => "hu",
        "cze" | "ces" | "czech" | "cs" => "cs",
        "slo" | "slk" | "slovak" | "sk" => "sk",
        other if other.len() == 2 && other.chars().all(|ch| ch.is_ascii_alphabetic()) => other,
        other if other.len() == 3 && other.chars().all(|ch| ch.is_ascii_alphabetic()) => other,
        _ => return None,
    };
    Some(code.to_string())
}

/// Small helper used by tests to check response parsing without duplicate fixtures.
#[cfg(test)]
fn sample_response() -> &'static str {
    r#"{
      "ISBN:9780140328721": {
        "url": "http://openlibrary.org/books/OL7353617M/Fantastic_Mr._Fox",
        "key": "/books/OL7353617M",
        "title": "Fantastic Mr. Fox",
        "authors": [{"name": "Roald Dahl"}],
        "number_of_pages": 96,
        "publishers": [{"name": "Puffin"}],
        "publish_date": "October 1, 1988",
        "subjects": [{"name": "Animals"}, {"name": "Foxes"}, {"name": "Animals"}],
        "cover": {"large": "http://covers.openlibrary.org/b/id/123-L.jpg"},
        "languages": [{"key": "/languages/eng"}]
      }
    }"#
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_open_library_data() {
        let book = parse_openlibrary_response(sample_response(), "9780140328721")
            .unwrap()
            .unwrap();
        assert_eq!(book.isbn13, "9780140328721");
        assert_eq!(book.title, "Fantastic Mr. Fox");
        assert_eq!(book.authors, ["Roald Dahl"]);
        assert_eq!(book.publisher.as_deref(), Some("Puffin"));
        assert_eq!(book.published_year.as_deref(), Some("1988"));
        assert_eq!(book.pages, Some(96));
        assert_eq!(book.language.as_deref(), Some("en"));
        assert_eq!(book.genres, ["Animals", "Foxes"]);
        assert_eq!(
            book.cover_url.as_deref(),
            Some("https://covers.openlibrary.org/b/id/123-L.jpg")
        );
        assert_eq!(
            book.source_url.as_deref(),
            Some("https://openlibrary.org/books/OL7353617M/Fantastic_Mr._Fox")
        );
        assert_eq!(book.source_id.as_deref(), Some("OL7353617M"));
        assert_eq!(book.source, "openlibrary");
    }

    #[test]
    fn empty_result_is_not_found_but_malformed_or_blocked_is_an_error() {
        assert!(
            parse_openlibrary_response("{}", "9780140328721")
                .unwrap()
                .is_none()
        );
        assert!(parse_openlibrary_response("<html>blocked</html>", "9780140328721").is_err());
        assert!(parse_openlibrary_response("[]", "9780140328721").is_err());
        assert!(
            parse_openlibrary_response("{}", "9780140328721")
                .unwrap()
                .is_none()
        );
        assert!(
            parse_openlibrary_response(
                r#"{"ISBN:9780140328721": {"authors": []}}"#,
                "9780140328721"
            )
            .is_err()
        );
    }
}
