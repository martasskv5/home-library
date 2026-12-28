//! ISBN metadata lookup: databazeknih.cz first, Open Library for foreign ISBNs without a match.

use std::future::Future;

use serde::{Deserialize, Serialize};

use crate::isbn::is_czech_slovak;
use crate::openlibrary::OpenLibraryClient;
use crate::source::{BookMetadata, DatabazeknihSource, SourceError};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LookupMetadata {
    pub isbn13: String,
    pub title: String,
    pub subtitle: Option<String>,
    #[serde(default)]
    pub authors: Vec<String>,
    pub publisher: Option<String>,
    pub published_year: Option<String>,
    pub language: Option<String>,
    pub pages: Option<u32>,
    pub rating: Option<f64>,
    #[serde(default)]
    pub genres: Vec<String>,
    pub description: Option<String>,
    pub cover_url: Option<String>,
    pub source_id: Option<String>,
    pub source_url: Option<String>,
    pub source: String,
}

#[derive(Debug)]
pub enum LookupError {
    RateLimited { retry_after_seconds: u64 },
    Failed(String),
}

impl From<SourceError> for LookupError {
    fn from(error: SourceError) -> Self {
        match error {
            SourceError::RateLimited {
                retry_after_seconds,
            } => LookupError::RateLimited {
                retry_after_seconds,
            },
            SourceError::Failed(message) => LookupError::Failed(message),
        }
    }
}

pub trait IsbnLookup: Send + Sync + 'static {
    fn lookup_isbn(
        &self,
        isbn13: &str,
    ) -> impl Future<Output = Result<Option<LookupMetadata>, LookupError>> + Send;
}

pub struct MetadataService {
    databazeknih: DatabazeknihSource,
    openlibrary: OpenLibraryClient,
}

impl MetadataService {
    pub fn new(site: &str, openlibrary_site: &str) -> Self {
        Self {
            databazeknih: DatabazeknihSource::new(site),
            openlibrary: OpenLibraryClient::new(openlibrary_site),
        }
    }
}

impl IsbnLookup for MetadataService {
    async fn lookup_isbn(&self, isbn13: &str) -> Result<Option<LookupMetadata>, LookupError> {
        if let Some(book) = self.databazeknih.lookup_isbn(isbn13).await? {
            return Ok(Some(from_databazeknih(book, isbn13)));
        }
        // The fallback is only for foreign ISBNs, and only after a real no-match.
        if is_czech_slovak(isbn13) {
            return Ok(None);
        }
        self.openlibrary.lookup_isbn(isbn13).await
    }
}

fn from_databazeknih(book: BookMetadata, isbn13: &str) -> LookupMetadata {
    fn non_empty(value: String) -> Option<String> {
        let trimmed = value.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    }

    LookupMetadata {
        isbn13: isbn13.to_string(),
        title: book.title,
        subtitle: non_empty(book.subtitle),
        authors: book.authors.into_iter().filter_map(non_empty).collect(),
        publisher: non_empty(book.publisher),
        published_year: non_empty(book.published_year),
        language: non_empty(book.language_code),
        pages: book.pages,
        rating: book.rating,
        genres: book.genres.into_iter().filter_map(non_empty).collect(),
        description: non_empty(book.description),
        cover_url: non_empty(book.cover),
        source_id: non_empty(book.provider_id),
        source_url: non_empty(book.url),
        source: "databazeknih".into(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::Router;
    use axum::extract::Request;
    use axum::http::StatusCode;
    use axum::response::{IntoResponse, Response};

    use super::*;
    use crate::source::SITE;

    async fn fake_server<F>(handler: F) -> String
    where
        F: Fn(String) -> Response + Send + Sync + 'static,
    {
        let handler = Arc::new(handler);
        let app = Router::new().fallback(move |req: Request| {
            let handler = handler.clone();
            async move {
                let uri = req
                    .uri()
                    .path_and_query()
                    .map(|value| value.as_str().to_string())
                    .unwrap_or_default();
                handler(uri)
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{addr}")
    }

    fn no_results_page() -> Response {
        (
            StatusCode::OK,
            [(axum::http::header::CONTENT_TYPE, "text/html")],
            r#"<html><body><form name="hledat"></form><p>Na hledaný výraz jsme bohužel nenašli žádný výsledek.</p></body></html>"#,
        )
            .into_response()
    }

    fn openlibrary_response(isbn: &str) -> Response {
        (
            StatusCode::OK,
            [(axum::http::header::CONTENT_TYPE, "application/json")],
            format!(
                r#"{{"ISBN:{isbn}":{{"title":"Foreign Book","authors":[{{"name":"Jane Doe"}}],"number_of_pages":123}}}}"#
            ),
        )
            .into_response()
    }

    #[tokio::test]
    async fn foreign_isbn_falls_back_to_open_library_after_no_match() {
        let ol_calls = Arc::new(AtomicUsize::new(0));
        let ol_calls_handler = ol_calls.clone();
        let site = fake_server(|_| no_results_page()).await;
        let ol = fake_server(move |uri| {
            ol_calls_handler.fetch_add(1, Ordering::SeqCst);
            if uri.contains("9780140328721") {
                openlibrary_response("9780140328721")
            } else {
                (
                    StatusCode::OK,
                    [(axum::http::header::CONTENT_TYPE, "application/json")],
                    "{}",
                )
                    .into_response()
            }
        })
        .await;
        let service = MetadataService::new(&site, &ol);

        let book = service
            .lookup_isbn("9780140328721")
            .await
            .unwrap()
            .expect("fallback book");
        assert_eq!(book.title, "Foreign Book");
        assert_eq!(book.authors, ["Jane Doe"]);
        assert_eq!(book.pages, Some(123));
        assert_eq!(book.source, "openlibrary");
        assert_eq!(ol_calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn czech_or_slovak_isbn_does_not_use_fallback() {
        let ol_calls = Arc::new(AtomicUsize::new(0));
        let ol_calls_handler = ol_calls.clone();
        let site = fake_server(|_| no_results_page()).await;
        let ol = fake_server(move |_| {
            ol_calls_handler.fetch_add(1, Ordering::SeqCst);
            openlibrary_response("9788055189376")
        })
        .await;
        let service = MetadataService::new(&site, &ol);

        assert!(
            service
                .lookup_isbn("9788055189376")
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(ol_calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn upstream_error_is_not_treated_as_no_match_or_fallback() {
        let ol_calls = Arc::new(AtomicUsize::new(0));
        let ol_calls_handler = ol_calls.clone();
        let site = fake_server(|_| {
            (
                StatusCode::OK,
                r#"<html><head><title>Just a moment...</title></head><body>Checking your browser</body></html>"#,
            )
                .into_response()
        })
        .await;
        let ol = fake_server(move |_| {
            ol_calls_handler.fetch_add(1, Ordering::SeqCst);
            openlibrary_response("9780140328721")
        })
        .await;
        let service = MetadataService::new(&site, &ol);

        assert!(matches!(
            service.lookup_isbn("9780140328721").await,
            Err(LookupError::Failed(_))
        ));
        assert_eq!(ol_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn site_constant_is_databazeknih() {
        assert_eq!(SITE, "https://www.databazeknih.cz");
    }
}
