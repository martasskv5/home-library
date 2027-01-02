//! ISBN metadata lookup. Library catalogues give the bibliographic data; a book site adds the cover,
//! description and rating, or everything if no library has the book. The sites are asked in turn:
//! databazeknih.cz, then Martinus, then Open Library for foreign ISBNs.

use std::future::Future;

use serde::{Deserialize, Serialize};

use crate::isbn::{is_czech_slovak, normalize_publication_number, parse_own_number};
use crate::library::LibraryClient;
use crate::martinus::MartinusClient;
use crate::matching::{Candidate, WantedBook, best_candidates};
use crate::openlibrary::OpenLibraryClient;
use crate::source::{BookMetadata, DatabazeknihSource, SourceError, book_number};
use crate::z3950::Server;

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
    /// Joined by "+" if there are more.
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

    /// Books with a similar title, the best match first.
    fn search_title(
        &self,
        wanted: &WantedBook,
    ) -> impl Future<Output = Result<Vec<Candidate>, LookupError>> + Send;

    /// The book at the `source_url` of a candidate. Its `isbn13` is empty if the source has no number.
    fn lookup_source(
        &self,
        source_url: &str,
    ) -> impl Future<Output = Result<Option<LookupMetadata>, LookupError>> + Send;
}

pub struct MetadataService {
    library: LibraryClient,
    databazeknih: DatabazeknihSource,
    martinus: MartinusClient,
    openlibrary: OpenLibraryClient,
}

impl MetadataService {
    pub fn new(
        library_servers: Vec<Server>,
        site: &str,
        martinus_site: &str,
        openlibrary_site: &str,
    ) -> Self {
        Self {
            library: LibraryClient::new(library_servers),
            databazeknih: DatabazeknihSource::new(site),
            martinus: MartinusClient::new(martinus_site),
            openlibrary: OpenLibraryClient::new(openlibrary_site),
        }
    }

    /// Search for the whole title, then for the main one if nothing similar was found.
    async fn search_site(
        &self,
        site: Site,
        wanted: &WantedBook,
    ) -> Result<Vec<Candidate>, LookupError> {
        for term in wanted.search_terms() {
            let results = match site {
                Site::Databazeknih => self.databazeknih.search_title(term).await?,
                Site::Martinus => self.martinus.search_title(term).await?,
            };
            let books = best_candidates(wanted, results);
            if !books.is_empty() {
                return Ok(books);
            }
        }
        Ok(Vec::new())
    }

    async fn lookup_on_sites(&self, isbn13: &str) -> Result<Option<LookupMetadata>, LookupError> {
        if let Some(book) = self.databazeknih.lookup_isbn(isbn13).await? {
            return Ok(Some(from_databazeknih(book, isbn13)));
        }
        // The other sources are asked only after a real no-match.
        let martinus = self.martinus.lookup_isbn(isbn13).await;
        if matches!(martinus, Ok(Some(_))) || is_czech_slovak(isbn13) {
            return martinus;
        }
        match self.openlibrary.lookup_isbn(isbn13).await? {
            Some(book) => Ok(Some(book)),
            // If Martinus failed, it is not known whether the book exists.
            None => martinus,
        }
    }
}

#[derive(Clone, Copy)]
enum Site {
    Databazeknih,
    Martinus,
}

impl IsbnLookup for MetadataService {
    async fn lookup_isbn(&self, isbn13: &str) -> Result<Option<LookupMetadata>, LookupError> {
        if parse_own_number(isbn13).is_some() {
            return Ok(None);
        }
        // Only databazeknih.cz knows the publication numbers of books from before ISBNs.
        if normalize_publication_number(isbn13).is_some() {
            let book = self.databazeknih.lookup_isbn(isbn13).await?;
            return Ok(book.map(|book| from_databazeknih(book, isbn13)));
        }
        let (library, site) = tokio::join!(
            self.library.lookup_isbn(isbn13),
            self.lookup_on_sites(isbn13)
        );
        match (library, site) {
            (Some(library), Ok(Some(site))) => Ok(Some(merge(library, site))),
            (Some(library), Ok(None)) => Ok(Some(library)),
            // Better than nothing. Without a source URL, the book can be looked up again later.
            (Some(library), Err(error)) => {
                eprintln!("[home-library] only library data for {isbn13}: {error:?}");
                Ok(Some(library))
            }
            (None, site) => site,
        }
    }

    async fn search_title(&self, wanted: &WantedBook) -> Result<Vec<Candidate>, LookupError> {
        let (databazeknih, martinus) = tokio::join!(
            self.search_site(Site::Databazeknih, wanted),
            self.search_site(Site::Martinus, wanted)
        );
        match (databazeknih, martinus) {
            (Ok(mut books), Ok(more)) => {
                books.extend(more);
                Ok(best_candidates(wanted, books))
            }
            (Ok(books), Err(error)) | (Err(error), Ok(books)) if !books.is_empty() => {
                eprintln!("[home-library] title search on one site only: {error:?}");
                Ok(books)
            }
            (Err(error), _) | (_, Err(error)) => Err(error),
        }
    }

    async fn lookup_source(&self, source_url: &str) -> Result<Option<LookupMetadata>, LookupError> {
        if self.martinus.has(source_url) {
            return self.martinus.book(source_url).await;
        }
        let book = self.databazeknih.lookup(source_url).await?;
        Ok(book.map(|book| {
            let number = book_number(&book);
            from_databazeknih(book, &number)
        }))
    }
}

/// Bibliographic data from the library, the rest from the site.
fn merge(library: LookupMetadata, site: LookupMetadata) -> LookupMetadata {
    LookupMetadata {
        title: library.title,
        subtitle: library.subtitle.or(site.subtitle),
        authors: if library.authors.is_empty() {
            site.authors
        } else {
            library.authors
        },
        publisher: library.publisher.or(site.publisher),
        published_year: library.published_year.or(site.published_year),
        language: library.language.or(site.language),
        pages: library.pages.or(site.pages),
        // Libraries name the form of a book ("anthologies") rather than what readers call a genre.
        genres: if site.genres.is_empty() {
            library.genres
        } else {
            site.genres
        },
        description: site.description.or(library.description),
        source: format!("{}+{}", library.source, site.source),
        ..site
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

    fn martinus_no_results_page() -> Response {
        axum::response::Html("<p>Hľadali ste: 9788055189376</p>").into_response()
    }

    fn martinus_with_book(uri: &str) -> Response {
        axum::response::Html(if uri.starts_with("/search") {
            include_str!("../testdata/martinus-search.html")
        } else {
            include_str!("../testdata/martinus-book.html")
        })
        .into_response()
    }

    #[tokio::test]
    async fn martinus_is_asked_after_databazeknih_and_before_open_library() {
        let isbn = "9788055147079";
        let site = fake_server(|_| no_results_page()).await;
        let martinus = fake_server(|uri| martinus_with_book(&uri)).await;
        let service = MetadataService::new(Vec::new(), &site, &martinus, "http://127.0.0.1:1");
        let book = service.lookup_isbn(isbn).await.unwrap().unwrap();
        assert_eq!(book.source, "martinus");
        assert_eq!(book.title, "Mrazené maškrty");
    }

    #[tokio::test]
    async fn a_martinus_failure_is_not_a_no_match() {
        let site = fake_server(|_| no_results_page()).await;
        let martinus = fake_server(|_| StatusCode::FORBIDDEN.into_response()).await;
        let ol = fake_server(|uri| {
            if uri.contains("9780140328721") {
                openlibrary_response("9780140328721")
            } else {
                "{}".into_response()
            }
        })
        .await;
        let service = MetadataService::new(Vec::new(), &site, &martinus, &ol);

        // Slovak, foreign but unknown to Open Library, and foreign and known to it.
        let (slovak, unknown, known) = tokio::join!(
            service.lookup_isbn("9788055147079"),
            service.lookup_isbn("9780306406157"),
            service.lookup_isbn("9780140328721"),
        );
        assert!(matches!(slovak, Err(LookupError::Failed(_))));
        assert!(matches!(unknown, Err(LookupError::Failed(_))));
        assert_eq!(known.unwrap().unwrap().source, "openlibrary");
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
        let martinus = fake_server(|_| martinus_no_results_page()).await;
        let service = MetadataService::new(Vec::new(), &site, &martinus, &ol);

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
        let martinus = fake_server(|_| martinus_no_results_page()).await;
        let service = MetadataService::new(Vec::new(), &site, &martinus, &ol);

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
        let martinus = fake_server(|_| martinus_no_results_page()).await;
        let service = MetadataService::new(Vec::new(), &site, &martinus, &ol);

        assert!(matches!(
            service.lookup_isbn("9780140328721").await,
            Err(LookupError::Failed(_))
        ));
        assert_eq!(ol_calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn library_data_is_completed_by_a_site_and_enough_without_one() {
        use crate::z3950::tests::{HITS, fake_server as fake_library};
        let isbn = "9788085927481";
        let martinus = fake_server(|uri| {
            if uri.starts_with("/search") {
                return martinus_with_book(&uri);
            }
            let page = include_str!("../testdata/martinus-book.html");
            axum::response::Html(page.replace("9788055147079", "9788085927481")).into_response()
        })
        .await;
        let site = fake_server(|_| no_results_page()).await;
        let service =
            MetadataService::new(vec![fake_library(HITS).await], &site, &martinus, "http://x");
        let book = service.lookup_isbn(isbn).await.unwrap().unwrap();
        assert_eq!(book.source, "library+martinus");
        assert_eq!(book.title, "Anglicko-český, česko-anglický slovník");
        assert_eq!(book.authors, ["Josef Fronek"]);
        assert_eq!(book.pages, Some(1277));
        assert_eq!(book.genres, ["Kuchárky", "Podľa úpravy"]);
        assert!(book.cover_url.is_some() && book.description.is_some());
        assert!(book.source_url.unwrap().contains("martinus.sk"));

        // Both when no site has the book and when they cannot be reached.
        let empty = fake_server(|_| martinus_no_results_page()).await;
        for site in [site.as_str(), "http://127.0.0.1:1"] {
            let servers = vec![fake_library(HITS).await];
            let service = MetadataService::new(servers, site, &empty, "http://x");
            let book = service.lookup_isbn(isbn).await.unwrap().unwrap();
            assert_eq!(book.source, "library");
            assert_eq!(book.source_url, None);
        }
    }

    #[tokio::test]
    async fn a_title_is_searched_on_both_sites() {
        let duna = |_: String| {
            axum::response::Html(include_str!("../testdata/search-results-duna.html"))
                .into_response()
        };
        let site = fake_server(duna).await;
        let martinus = fake_server(|uri| martinus_with_book(&uri)).await;
        let blocked = fake_server(|_| StatusCode::FORBIDDEN.into_response()).await;
        let wanted = |title: &str| WantedBook {
            title: title.into(),
            ..WantedBook::default()
        };
        let service = MetadataService::new(Vec::new(), &site, &martinus, "http://127.0.0.1:1");
        let (dune, sweets) = (wanted("Duna"), wanted("Mrazene maskrty"));
        let (dune, sweets) =
            tokio::join!(service.search_title(&dune), service.search_title(&sweets));
        assert_eq!(dune.unwrap()[0].source, "databazeknih");
        let sweets = sweets.unwrap();
        assert_eq!(sweets.len(), 1);

        let url = sweets[0].source_url.as_ref().unwrap();
        let book = service.lookup_source(url).await.unwrap().unwrap();
        assert_eq!(book.isbn13, "9788055147079");
        // Only the book sites can be asked for a page.
        let other = service
            .lookup_source("http://127.0.0.1:1/prehled-knihy/x-1")
            .await;
        assert!(other.unwrap().is_none());

        // One site is enough to suggest a book, but not to say that there is none.
        let service = MetadataService::new(Vec::new(), &site, &blocked, "http://127.0.0.1:1");
        assert!(
            !service
                .search_title(&wanted("Duna"))
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            service
                .search_title(&wanted("Mrazene maskrty"))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn publication_numbers_are_looked_up_on_databazeknih_only() {
        let site = fake_server(|uri| {
            if uri.ends_with("q=9999999") {
                return no_results_page();
            }
            if uri.starts_with("/vyhledavani") {
                let link = r#"<a href="/prehled-knihy/nekonecna-noc-24495">Nekonečná noc</a>"#;
                return axum::response::Html(link).into_response();
            }
            axum::response::Html(
                r#"<script type="application/ld+json">{"@type": "Book", "name": "Nekonečná noc",
                "isbn": "75\u002D011\u002D73", "datePublished": "1973"}</script>
                <h1 class="oddown_zero">Nekonečná noc</h1>"#,
            )
            .into_response()
        })
        .await;
        let unused = "http://127.0.0.1:1";
        // Separate services, so that their request pacing does not add up.
        let service = || MetadataService::new(Vec::new(), &site, unused, unused);
        let (found, unrelated, none) = (service(), service(), service());
        let (found, unrelated, none) = tokio::join!(
            found.lookup_isbn("75-011-73"),
            unrelated.lookup_isbn("75-011-74"),
            none.lookup_isbn("99-999-99"),
        );
        let book = found.unwrap().unwrap();
        assert_eq!(book.isbn13, "75-011-73");
        assert_eq!(book.title, "Nekonečná noc");
        assert_eq!(book.published_year.as_deref(), Some("1973"));
        assert_eq!(unrelated.unwrap(), None);
        assert_eq!(none.unwrap(), None);
    }

    #[test]
    fn site_constant_is_databazeknih() {
        assert_eq!(SITE, "https://www.databazeknih.cz");
    }
}
