//! Self-hosted physical book catalog with ISBN lookup, stored in PostgreSQL or SQLite.

mod covers;
mod db;
mod import;
mod isbn;
mod library;
mod lookup;
mod martinus;
mod matching;
mod openlibrary;
mod parser;
mod source;
mod web;
mod z3950;

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, JsonRejection};
use axum::extract::{DefaultBodyLimit, Multipart, Path, Query as QueryParams, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum_server::tls_rustls::RustlsConfig;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;

use covers::Covers;
use db::{
    BookFilters, BookSort, CreateLocationOutcome, Db, DbError, FieldValue, InsertOutcome, Location,
    NewBook, RenameLocationOutcome, clean_location_name,
};
use import::CsvError;
use isbn::{IsbnError, normalize_book_number, normalize_to_isbn13};
use lookup::{IsbnLookup, LookupError, LookupMetadata, MetadataService};
use matching::{Candidate, WantedBook, could_be_same_book};
use source::SITE;

const DEFAULT_DATABASE_PATH: &str = "/data/books.db";
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(25);

#[derive(Clone)]
struct AppState<L: IsbnLookup> {
    db: Db,
    lookup: Arc<L>,
    covers: Covers,
}

#[tokio::main]
async fn main() {
    let port: u16 = std::env::var("PORT")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(8080);
    let site = env_value("DATABAZEKNIH_SITE").unwrap_or_else(|| SITE.to_string());
    let library_servers =
        env_value("Z3950_SERVERS").unwrap_or_else(|| library::DEFAULT_SERVERS.to_string());
    let library_servers = library::LibraryClient::parse_servers(&library_servers)
        .unwrap_or_else(|error| fail(format!("Z3950_SERVERS: {error}")));
    let martinus_site =
        env_value("MARTINUS_SITE").unwrap_or_else(|| martinus::MARTINUS_SITE.to_string());
    let openlibrary_site =
        env_value("OPENLIBRARY_SITE").unwrap_or_else(|| openlibrary::OPEN_LIBRARY_SITE.to_string());

    // Never log DATABASE_URL: it may contain a password.
    let (db, database) = match env_value("DATABASE_URL") {
        Some(url) => {
            let db = Db::open_postgres(&url)
                .unwrap_or_else(|error| fail(format!("could not open PostgreSQL: {error}")));
            (db, "postgresql".to_string())
        }
        None => {
            let path =
                env_value("DATABASE_PATH").unwrap_or_else(|| DEFAULT_DATABASE_PATH.to_string());
            let db = Db::open_sqlite(&path)
                .unwrap_or_else(|error| fail(format!("could not open database {path}: {error}")));
            (db, path)
        }
    };
    let covers = Covers::new(covers_dir());
    tokio::spawn(covers.clone().run(db.clone()));
    let lookup = MetadataService::new(library_servers, &site, &martinus_site, &openlibrary_site);
    let app = routes(db, lookup, covers);

    let tls = match (env_value("TLS_CERT"), env_value("TLS_KEY")) {
        (Some(cert), Some(key)) => {
            let config = RustlsConfig::from_pem_file(&cert, &key)
                .await
                .unwrap_or_else(|error| {
                    fail(format!(
                        "could not load TLS files {cert} and {key}: {error}"
                    ))
                });
            Some(config)
        }
        (None, None) => None,
        _ => fail("TLS_CERT and TLS_KEY must be set together".into()),
    };

    let listener = std::net::TcpListener::bind(("0.0.0.0", port))
        .and_then(|listener| listener.set_nonblocking(true).map(|()| listener))
        .unwrap_or_else(|error| fail(format!("could not bind port {port}: {error}")));
    let scheme = if tls.is_some() { "https" } else { "http" };
    eprintln!("[home-library] listening on {scheme}://0.0.0.0:{port} database={database}");
    match tls {
        Some(config) => {
            axum_server::from_tcp_rustls(listener, config)
                .expect("could not start the TLS listener")
                .serve(app.into_make_service())
                .await
        }
        None => {
            let listener = tokio::net::TcpListener::from_std(listener)
                .expect("could not start the HTTP listener");
            axum::serve(listener, app).await
        }
    }
    .expect("server stopped");
}

/// Environment variable, treating blank values as unset.
fn env_value(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
}

/// `COVERS_DIR`, or `covers` next to the SQLite database file (`/data/covers` by default).
fn covers_dir() -> PathBuf {
    if let Some(dir) = env_value("COVERS_DIR") {
        return dir.into();
    }
    let database = env_value("DATABASE_PATH").unwrap_or_else(|| DEFAULT_DATABASE_PATH.to_string());
    PathBuf::from(database).with_file_name("covers")
}

fn fail(message: String) -> ! {
    eprintln!("[home-library] {message}");
    std::process::exit(1);
}

fn routes<L: IsbnLookup>(db: Db, lookup: L, covers: Covers) -> Router {
    Router::new()
        .route("/", get(web::index))
        // The browser script reads the id from the address.
        .route("/books/{id}", get(web::index))
        .route("/assets/styles.css", get(web::styles))
        .route("/assets/i18n.js", get(web::i18n_js))
        .route("/assets/bulk.js", get(web::bulk_js))
        .route("/assets/app.js", get(web::app_js))
        .route("/assets/html5-qrcode.min.js", get(web::html5_qrcode))
        .route("/healthz", get(healthz))
        .route("/api/lookup", get(api_lookup::<L>))
        .route(
            "/api/books",
            get(api_list_books::<L>).post(api_create_book::<L>),
        )
        .route(
            "/api/books/{id}",
            get(api_get_book::<L>)
                .patch(api_patch_book::<L>)
                .delete(api_delete_book::<L>),
        )
        .route("/api/books/unmatched", get(api_unmatched_books::<L>))
        .route("/api/books/own-numbers", post(api_give_own_numbers::<L>))
        .route("/api/books/{id}/lookup", post(api_lookup_book::<L>))
        .route("/api/books/{id}/candidates", get(api_book_candidates::<L>))
        .route("/api/books/{id}/cover", get(api_book_cover::<L>))
        .route(
            "/api/locations",
            get(api_list_locations::<L>).post(api_create_location::<L>),
        )
        .route(
            "/api/locations/{id}",
            axum::routing::patch(api_rename_location::<L>).delete(api_delete_location::<L>),
        )
        .route("/api/export.csv", get(api_export_csv::<L>))
        .route(
            "/api/import.csv",
            post(api_import_csv::<L>).layer(DefaultBodyLimit::max(MAX_CSV_BYTES)),
        )
        .route(
            "/api/barcode/decode",
            // Slightly above the photo limit, so that the handler can report a too large photo.
            post(api_decode_barcode::<L>)
                .layer(DefaultBodyLimit::max(MAX_PHOTO_BYTES as usize + (1 << 20))),
        )
        .with_state(Arc::new(AppState {
            db,
            lookup: Arc::new(lookup),
            covers,
        }))
}

async fn healthz() -> &'static str {
    "ok"
}

#[derive(Debug, Deserialize, Default)]
struct LookupParams {
    isbn: Option<String>,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct LookupResponse {
    #[serde(flatten)]
    metadata: LookupMetadata,
    already_owned_count: i64,
}

async fn api_lookup<L: IsbnLookup>(
    State(app): State<Arc<AppState<L>>>,
    QueryParams(params): QueryParams<LookupParams>,
) -> Response {
    let Some(raw_isbn) = params.isbn else {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_isbn",
            "Missing ISBN. Enter an ISBN, or the number of an older book such as 75-011-73.",
        );
    };
    let isbn13 = match normalize_book_number(&raw_isbn) {
        Ok(isbn13) => isbn13,
        Err(_) => {
            return api_error(
                StatusCode::BAD_REQUEST,
                "invalid_isbn",
                "Invalid ISBN. Check the digits and try again (ISBN-10, ISBN-13, or the number of an older book such as 75-011-73).",
            );
        }
    };

    let metadata = match find_metadata(app.lookup.as_ref(), &isbn13).await {
        Ok(metadata) => metadata,
        Err(response) => return response,
    };
    match app.db.count_by_isbn(&isbn13) {
        Ok(already_owned_count) => Json(LookupResponse {
            metadata,
            already_owned_count,
        })
        .into_response(),
        Err(error) => database_error(error),
    }
}

/// Ask the metadata sources; everything but a match is an error response.
async fn find_metadata(lookup: &impl IsbnLookup, isbn13: &str) -> Result<LookupMetadata, Response> {
    ask_sources(lookup.lookup_isbn(isbn13))
        .await?
        .ok_or_else(|| {
            api_error(
                StatusCode::NOT_FOUND,
                "isbn_not_found",
                "No metadata was found for this ISBN in the library catalogues, Databáze knih, Martinus or Open Library.",
            )
        })
}

/// The answer of the metadata sources, or the error response.
async fn ask_sources<T>(
    answer: impl Future<Output = Result<T, LookupError>>,
) -> Result<T, Response> {
    let Ok(result) = tokio::time::timeout(LOOKUP_TIMEOUT, answer).await else {
        return Err(api_error(
            StatusCode::BAD_GATEWAY,
            "lookup_failed",
            "Metadata lookup timed out. The metadata sites may be slow or unreachable; please try again.",
        ));
    };
    match result {
        Ok(answer) => Ok(answer),
        Err(LookupError::RateLimited {
            retry_after_seconds,
        }) => Err(rate_limit_error(retry_after_seconds)),
        Err(LookupError::Failed(detail)) => {
            eprintln!("[home-library] metadata lookup failed: {detail}");
            Err(api_error(
                StatusCode::BAD_GATEWAY,
                "lookup_failed",
                &format!(
                    "Could not fetch metadata from Databáze knih, Martinus or Open Library; the request failed or the site returned an unexpected page. Please try again. ({detail})"
                ),
            ))
        }
    }
}

async fn api_unmatched_books<L: IsbnLookup>(State(app): State<Arc<AppState<L>>>) -> Response {
    match app.db.unmatched_books() {
        Ok(books) => Json(json!({ "books": books })).into_response(),
        Err(error) => database_error(error),
    }
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct BookLookupRequest {
    /// Use the book at this address, one of the candidates, instead of looking up the number.
    source_url: Option<String>,
    /// The saved number is not real: replace it with that of the book at `source_url`, or with an own
    /// number if the source has none.
    replace_number: bool,
    /// Accept what the number leads to even if it has a different title.
    confirm: bool,
}

/// Look a saved book up again and replace its metadata with what was found.
async fn api_lookup_book<L: IsbnLookup>(
    State(app): State<Arc<AppState<L>>>,
    Path(id): Path<i64>,
    request: Option<Json<BookLookupRequest>>,
) -> Response {
    let request = request.map(|Json(request)| request).unwrap_or_default();
    let book = match app.db.get_book(id) {
        Ok(Some(book)) => book,
        Ok(None) => return api_error(StatusCode::NOT_FOUND, "book_not_found", "Book not found."),
        Err(error) => return database_error(error),
    };
    if let Some(source_url) = filled(&request.source_url) {
        let found = match ask_sources(app.lookup.lookup_source(source_url)).await {
            Ok(Some(found)) => found,
            Ok(None) => {
                return api_error(
                    StatusCode::NOT_FOUND,
                    "source_not_found",
                    "There is no book at this address on Databáze knih or Martinus.",
                );
            }
            Err(response) => return response,
        };
        let number = found.isbn13.clone();
        let mut updates = metadata_updates(found);
        if request.replace_number {
            if !number.is_empty() {
                updates.push(("isbn13", FieldValue::Text(number)));
            } else if let Err(error) = app.db.give_own_numbers(&[id]) {
                return database_error(error);
            }
        }
        return save_updates(&app, id, &updates).await;
    }
    let found = match find_metadata(app.lookup.as_ref(), &book.isbn13).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    // A number that the user made up may belong to another book.
    if !request.confirm && !could_be_same_book(&book.title, &found.title, found.subtitle.as_deref())
    {
        return different_book_error(found);
    }
    save_updates(&app, id, &metadata_updates(found)).await
}

/// Books that could be this one, going by what was entered by hand.
async fn api_book_candidates<L: IsbnLookup>(
    State(app): State<Arc<AppState<L>>>,
    Path(id): Path<i64>,
) -> Response {
    let book = match app.db.get_book(id) {
        Ok(Some(book)) => book,
        Ok(None) => return api_error(StatusCode::NOT_FOUND, "book_not_found", "Book not found."),
        Err(error) => return database_error(error),
    };
    let wanted = WantedBook {
        title: book.title,
        authors: book.authors,
        publisher: book.publisher,
        published_year: book.published_year,
    };
    match ask_sources(app.lookup.search_title(&wanted)).await {
        Ok(candidates) => Json(json!({ "candidates": candidates })).into_response(),
        Err(response) => response,
    }
}

#[derive(Debug, Deserialize)]
struct OwnNumbersRequest {
    ids: Vec<i64>,
}

async fn api_give_own_numbers<L: IsbnLookup>(
    State(app): State<Arc<AppState<L>>>,
    payload: Result<Json<OwnNumbersRequest>, JsonRejection>,
) -> Response {
    let Json(request) = match payload {
        Ok(payload) => payload,
        Err(rejection) => {
            return api_error(
                StatusCode::BAD_REQUEST,
                "invalid_request",
                &format!("Invalid JSON body: {}", rejection.body_text()),
            );
        }
    };
    match app.db.give_own_numbers(&request.ids) {
        Ok(books) => Json(json!({ "books": books })).into_response(),
        Err(error) => database_error(error),
    }
}

/// Only what the source has; the other columns keep what the user entered.
fn metadata_updates(found: LookupMetadata) -> Vec<(&'static str, FieldValue)> {
    let list = |values: Vec<String>| {
        (!values.is_empty()).then(|| serde_json::to_string(&values).unwrap_or_else(|_| "[]".into()))
    };
    let texts = [
        ("title", Some(found.title)),
        ("subtitle", found.subtitle),
        ("authors", list(found.authors)),
        ("publisher", found.publisher),
        ("published_year", found.published_year),
        ("language", found.language),
        ("genres", list(found.genres)),
        ("description", found.description),
        ("cover_url", found.cover_url),
        ("source_id", found.source_id),
        ("source_url", found.source_url),
    ];
    let mut updates: Vec<_> = texts
        .into_iter()
        .filter_map(|(column, value)| Some((column, FieldValue::Text(value?))))
        .collect();
    if let Some(pages) = found.pages {
        updates.push(("pages", FieldValue::Integer(pages.into())));
    }
    if let Some(rating) = found.rating {
        updates.push(("rating", FieldValue::Real(rating)));
    }
    updates
}

#[derive(Debug, Deserialize, Default)]
struct BooksParams {
    q: Option<String>,
    location: Option<String>,
    author: Option<String>,
    #[serde(default, rename = "authorExact")]
    author_exact: bool,
    genre: Option<String>,
    #[serde(rename = "yearMin")]
    year_min: Option<i64>,
    #[serde(rename = "yearMax")]
    year_max: Option<i64>,
    sort: Option<String>,
    limit: Option<usize>,
    offset: Option<usize>,
}

const MAX_BOOKS_PAGE_SIZE: usize = 100;

async fn api_list_books<L: IsbnLookup>(
    State(app): State<Arc<AppState<L>>>,
    QueryParams(params): QueryParams<BooksParams>,
) -> Response {
    let limit = match params.limit {
        Some(limit) if !(1..=MAX_BOOKS_PAGE_SIZE).contains(&limit) => {
            return api_error(
                StatusCode::BAD_REQUEST,
                "invalid_request",
                &format!("limit must be between 1 and {MAX_BOOKS_PAGE_SIZE}."),
            );
        }
        other => other,
    };
    let sort = match params.sort.as_deref().map(str::trim) {
        None | Some("") => BookSort::Newest,
        Some(value) => match BookSort::parse(value) {
            Some(sort) => sort,
            None => {
                return api_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_request",
                    "sort must be one of newest, title, author, or year.",
                );
            }
        },
    };
    let offset = params.offset.unwrap_or(0);
    let filters = BookFilters {
        query: filled(&params.q),
        location: filled(&params.location),
        author: filled(&params.author),
        author_exact: params.author_exact,
        genre: filled(&params.genre),
        year_min: params.year_min,
        year_max: params.year_max,
    };
    let page = match app.db.list_books_page(&filters, sort, limit, offset) {
        Ok(page) => page,
        Err(error) => return database_error(error),
    };
    let locations = match app.db.locations() {
        Ok(locations) => locations,
        Err(error) => return database_error(error),
    };
    Json(json!({
        "books": page.books,
        "locations": locations,
        "total": page.total,
        "facets": page.facets,
    }))
    .into_response()
}

/// A query parameter without surrounding spaces, unless it is empty.
fn filled(value: &Option<String>) -> Option<&str> {
    value
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct NewBookRequest {
    #[serde(default, alias = "isbn")]
    isbn13: Option<String>,
    #[serde(default)]
    source_id: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    subtitle: Option<String>,
    #[serde(default, deserialize_with = "deserialize_string_list")]
    authors: Vec<String>,
    #[serde(default)]
    publisher: Option<String>,
    #[serde(default, alias = "published_year")]
    published_year: Option<String>,
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    pages: Option<u32>,
    #[serde(default)]
    rating: Option<f64>,
    #[serde(default, deserialize_with = "deserialize_string_list")]
    genres: Vec<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default, alias = "cover_url")]
    cover_url: Option<String>,
    #[serde(default, alias = "source_url")]
    source_url: Option<String>,
    #[serde(default)]
    location: Option<String>,
    #[serde(default)]
    confirm_duplicate: bool,
    /// The book has no number; give it the next own one.
    #[serde(default)]
    own_number: bool,
}

#[derive(Debug, Deserialize, Default)]
struct CreateParams {
    #[serde(default, alias = "confirmDuplicate")]
    confirm_duplicate: bool,
}

mod string_list {
    use serde::de::Error as DeError;
    use serde::{Deserialize, Deserializer};
    use serde_json::Value;

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = Option::<Value>::deserialize(deserializer)?;
        value_to_list(value).map_err(D::Error::custom)
    }

    pub fn value_to_list(value: Option<Value>) -> Result<Vec<String>, String> {
        match value {
            None | Some(Value::Null) => Ok(Vec::new()),
            Some(Value::String(text)) => Ok(split_text(&text)),
            Some(Value::Array(items)) => {
                let mut out = Vec::new();
                for item in items {
                    let Some(text) = item.as_str() else {
                        return Err("list entries must be strings".into());
                    };
                    let text = text.trim();
                    if !text.is_empty() && !out.iter().any(|existing| existing == text) {
                        out.push(text.to_string());
                    }
                }
                Ok(out)
            }
            Some(_) => Err("expected a string or an array of strings".into()),
        }
    }

    fn split_text(text: &str) -> Vec<String> {
        let mut out = Vec::new();
        for part in text.split([',', ';']) {
            let part = part.trim();
            if !part.is_empty() && !out.iter().any(|existing| existing == part) {
                out.push(part.to_string());
            }
        }
        out
    }
}

use string_list::deserialize as deserialize_string_list;

async fn api_create_book<L: IsbnLookup>(
    State(app): State<Arc<AppState<L>>>,
    QueryParams(params): QueryParams<CreateParams>,
    payload: Result<Json<NewBookRequest>, JsonRejection>,
) -> Response {
    let Json(request) = match payload {
        Ok(payload) => payload,
        Err(rejection) => {
            return api_error(
                StatusCode::BAD_REQUEST,
                "invalid_request",
                &format!("Invalid JSON body: {}", rejection.body_text()),
            );
        }
    };

    let confirmed = request.confirm_duplicate || params.confirm_duplicate;
    let own_number = request.own_number;
    let mut new_book = match validate_new_book(request) {
        Ok(book) => book,
        Err(message) => return api_error(StatusCode::BAD_REQUEST, "invalid_request", &message),
    };
    if let Some(raw_location) = new_book.location.take() {
        match canonical_book_location(&app.db, &raw_location) {
            Ok(location) => new_book.location = Some(location),
            Err(response) => return response,
        }
    }

    let inserted = if own_number {
        app.db
            .insert_book_with_own_number(&new_book)
            .map(InsertOutcome::Inserted)
    } else {
        app.db.insert_book_checked(&new_book, confirmed)
    };
    match inserted {
        Ok(InsertOutcome::Inserted(book)) => {
            app.covers.wake();
            let mut response = (StatusCode::CREATED, Json(book.clone())).into_response();
            if let Ok(location) = HeaderValue::from_str(&format!("/api/books/{}", book.id)) {
                response.headers_mut().insert(header::LOCATION, location);
            }
            response
        }
        Ok(InsertOutcome::Duplicate(owned)) => duplicate_error(owned),
        Err(error) => database_error(error),
    }
}

fn validate_new_book(request: NewBookRequest) -> Result<NewBook, String> {
    let isbn13 = if request.own_number {
        String::new() // given when it is saved
    } else {
        let raw_isbn = request
            .isbn13
            .ok_or_else(|| "isbn13 is required".to_string())?;
        normalize_book_number(&raw_isbn)
            .map_err(|_| "Invalid ISBN. Use a valid ISBN-10 or ISBN-13, or the number of an older book such as 75-011-73.".to_string())?
    };
    let title = clean_required(request.title, "title is required")?;
    if let Some(rating) = request.rating {
        if !rating.is_finite() || !(0.0..=5.0).contains(&rating) {
            return Err("rating must be between 0 and 5".into());
        }
    }
    if request.pages == Some(0) {
        return Err("pages must be a positive integer".into());
    }

    Ok(NewBook {
        isbn13,
        source_id: clean_optional(request.source_id),
        title,
        subtitle: clean_optional(request.subtitle),
        authors: clean_list(request.authors),
        publisher: clean_optional(request.publisher),
        published_year: clean_optional(request.published_year),
        language: clean_optional(request.language),
        pages: request.pages,
        rating: request.rating,
        genres: clean_list(request.genres),
        description: clean_optional(request.description),
        cover_url: clean_optional(request.cover_url),
        source_url: clean_optional(request.source_url),
        location: clean_optional(request.location),
        created_at: None,
    })
}

async fn api_get_book<L: IsbnLookup>(
    State(app): State<Arc<AppState<L>>>,
    Path(id): Path<i64>,
) -> Response {
    match app.db.get_book(id) {
        Ok(Some(book)) => Json(book).into_response(),
        Ok(None) => api_error(StatusCode::NOT_FOUND, "book_not_found", "Book not found."),
        Err(error) => database_error(error),
    }
}

/// The saved cover, or a redirect to the original image while it has not been saved.
async fn api_book_cover<L: IsbnLookup>(
    State(app): State<Arc<AppState<L>>>,
    Path(id): Path<i64>,
    request_headers: HeaderMap,
) -> Response {
    let book = match app.db.get_book(id) {
        Ok(Some(book)) => book,
        Ok(None) => return api_error(StatusCode::NOT_FOUND, "book_not_found", "Book not found."),
        Err(error) => return database_error(error),
    };
    let Some(url) = book.cover_url.as_deref().and_then(covers::http_url) else {
        return api_error(
            StatusCode::NOT_FOUND,
            "cover_not_found",
            "This book has no cover.",
        );
    };
    let Some(cover) = app.covers.load(id, &url).await else {
        let no_store = [(header::CACHE_CONTROL, "no-store")];
        return (no_store, Redirect::temporary(url.as_str())).into_response();
    };
    let etag = format!("\"{}\"", cover.name);
    let unchanged = request_headers
        .get(header::IF_NONE_MATCH)
        .is_some_and(|value| value.as_bytes() == etag.as_bytes());
    let headers = [
        (header::ETAG, etag.as_str()),
        (header::CACHE_CONTROL, "no-cache"),
        (header::CONTENT_TYPE, cover.content_type),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    ];
    if unchanged {
        return (StatusCode::NOT_MODIFIED, headers).into_response();
    }
    (headers, cover.bytes).into_response()
}

async fn api_patch_book<L: IsbnLookup>(
    State(app): State<Arc<AppState<L>>>,
    Path(id): Path<i64>,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    let Json(body) = match payload {
        Ok(payload) => payload,
        Err(rejection) => {
            return api_error(
                StatusCode::BAD_REQUEST,
                "invalid_request",
                &format!("Invalid JSON body: {}", rejection.body_text()),
            );
        }
    };
    let Some(object) = body.as_object() else {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "Expected a JSON object of fields to update.",
        );
    };
    let mut updates = match parse_patch(object) {
        Ok(updates) => updates,
        Err(message) => return api_error(StatusCode::BAD_REQUEST, "invalid_request", &message),
    };
    for (column, value) in &mut updates {
        if *column == "location" {
            if let FieldValue::Text(raw_location) = value {
                match canonical_book_location(&app.db, raw_location) {
                    Ok(location) => *value = FieldValue::Text(location),
                    Err(response) => return response,
                }
            }
        }
    }

    save_updates(&app, id, &updates).await
}

async fn save_updates<L: IsbnLookup>(
    app: &AppState<L>,
    id: i64,
    updates: &[(&str, FieldValue)],
) -> Response {
    match app.db.update_book(id, updates) {
        Ok(Some(book)) => {
            if updates.iter().any(|(column, _)| *column == "cover_url") {
                let current = book.cover_url.as_deref().and_then(covers::http_url);
                app.covers.prune(id, current.as_ref()).await;
                app.covers.wake();
            }
            Json(book).into_response()
        }
        Ok(None) => api_error(StatusCode::NOT_FOUND, "book_not_found", "Book not found."),
        Err(error) => database_error(error),
    }
}

#[derive(Debug, Deserialize, Default)]
struct LocationRequest {
    #[serde(default)]
    name: Option<String>,
}

async fn api_list_locations<L: IsbnLookup>(State(app): State<Arc<AppState<L>>>) -> Response {
    match app.db.list_locations() {
        Ok(locations) => Json(json!({ "locations": locations })).into_response(),
        Err(error) => database_error(error),
    }
}

async fn api_create_location<L: IsbnLookup>(
    State(app): State<Arc<AppState<L>>>,
    payload: Result<Json<LocationRequest>, JsonRejection>,
) -> Response {
    let Json(request) = match payload {
        Ok(payload) => payload,
        Err(rejection) => {
            return api_error(
                StatusCode::BAD_REQUEST,
                "invalid_request",
                &format!("Invalid JSON body: {}", rejection.body_text()),
            );
        }
    };
    let Some(raw_name) = request.name else {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_location",
            "Location name is required.",
        );
    };
    let cleaned = match clean_location_name(&raw_name) {
        Ok(name) => name,
        Err(message) => {
            return api_error(StatusCode::BAD_REQUEST, "invalid_location", &message);
        }
    };
    match app.db.create_location(&cleaned) {
        Ok(CreateLocationOutcome::Created(location)) => {
            let mut response = (StatusCode::CREATED, Json(location.clone())).into_response();
            if let Ok(path) = HeaderValue::from_str(&format!("/api/locations/{}", location.id)) {
                response.headers_mut().insert(header::LOCATION, path);
            }
            response
        }
        Ok(CreateLocationOutcome::Duplicate(existing)) => duplicate_location_error(&existing),
        Err(error) => database_error(error),
    }
}

async fn api_rename_location<L: IsbnLookup>(
    State(app): State<Arc<AppState<L>>>,
    Path(id): Path<i64>,
    payload: Result<Json<LocationRequest>, JsonRejection>,
) -> Response {
    let Json(request) = match payload {
        Ok(payload) => payload,
        Err(rejection) => {
            return api_error(
                StatusCode::BAD_REQUEST,
                "invalid_request",
                &format!("Invalid JSON body: {}", rejection.body_text()),
            );
        }
    };
    let Some(raw_name) = request.name else {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_location",
            "Location name is required.",
        );
    };
    let cleaned = match clean_location_name(&raw_name) {
        Ok(name) => name,
        Err(message) => {
            return api_error(StatusCode::BAD_REQUEST, "invalid_location", &message);
        }
    };
    match app.db.rename_location(id, &cleaned) {
        Ok(RenameLocationOutcome::Renamed(location)) => Json(location).into_response(),
        Ok(RenameLocationOutcome::Duplicate(existing)) => duplicate_location_error(&existing),
        Ok(RenameLocationOutcome::NotFound) => api_error(
            StatusCode::NOT_FOUND,
            "location_not_found",
            "Location not found.",
        ),
        Err(error) => database_error(error),
    }
}

async fn api_delete_location<L: IsbnLookup>(
    State(app): State<Arc<AppState<L>>>,
    Path(id): Path<i64>,
) -> Response {
    match app.db.delete_location(id) {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => api_error(
            StatusCode::NOT_FOUND,
            "location_not_found",
            "Location not found.",
        ),
        Err(error) => database_error(error),
    }
}

/// Resolve a book's location against the managed list, rejecting unknown values so typos and
/// case variants cannot enter the catalog through the API.
fn canonical_book_location(db: &Db, raw_location: &str) -> Result<String, Response> {
    let cleaned = clean_location_name(raw_location)
        .map_err(|message| api_error(StatusCode::BAD_REQUEST, "invalid_location", &message))?;
    match db.resolve_location_name(&cleaned) {
        Ok(Some(location)) => Ok(location),
        Ok(None) => Err(api_error(
            StatusCode::BAD_REQUEST,
            "invalid_location",
            &format!(
                "Location \"{cleaned}\" does not exist. Create it in Manage locations first or choose an existing location."
            ),
        )),
        Err(error) => Err(database_error(error)),
    }
}

fn duplicate_location_error(existing: &Location) -> Response {
    (
        StatusCode::CONFLICT,
        Json(json!({
            "error": format!("A location named \"{}\" already exists.", existing.name),
            "code": "duplicate_location",
            "location": existing,
        })),
    )
        .into_response()
}

fn parse_patch(
    object: &serde_json::Map<String, Value>,
) -> Result<Vec<(&'static str, FieldValue)>, String> {
    if object.is_empty() {
        return Err("No fields to update.".into());
    }
    let mut updates = Vec::new();
    let mut seen = HashSet::new();

    for (key, value) in object {
        let column = match key.as_str() {
            "title" => "title",
            "subtitle" => "subtitle",
            "authors" => "authors",
            "publisher" => "publisher",
            "publishedYear" | "published_year" => "published_year",
            "language" => "language",
            "pages" => "pages",
            "rating" => "rating",
            "genres" => "genres",
            "description" => "description",
            "coverUrl" | "cover_url" => "cover_url",
            "sourceUrl" | "source_url" => "source_url",
            "sourceId" | "source_id" => "source_id",
            "location" => "location",
            "isbn13" | "isbn" | "id" | "createdAt" | "created_at" => {
                return Err(format!("Field is not editable: {key}"));
            }
            _ => return Err(format!("Unknown field: {key}")),
        };
        if !seen.insert(column) {
            return Err(format!("Field supplied more than once: {key}"));
        }
        let field = match column {
            "title" => match value {
                Value::String(text) if !text.trim().is_empty() => {
                    FieldValue::Text(text.trim().to_string())
                }
                _ => return Err("title must be a non-empty string".into()),
            },
            "authors" => {
                let list = match value {
                    Value::Null => Vec::new(),
                    other => string_list::value_to_list(Some(other.clone()))?,
                };
                FieldValue::Text(serde_json::to_string(&list).unwrap_or_else(|_| "[]".into()))
            }
            "genres" => {
                let list = match value {
                    Value::Null => Vec::new(),
                    other => string_list::value_to_list(Some(other.clone()))?,
                };
                if list.is_empty() {
                    FieldValue::Null
                } else {
                    FieldValue::Text(serde_json::to_string(&list).unwrap_or_else(|_| "[]".into()))
                }
            }
            "pages" => match value {
                Value::Null => FieldValue::Null,
                Value::Number(number) => {
                    let Some(pages) = number
                        .as_u64()
                        .filter(|pages| *pages > 0 && *pages <= u32::MAX as u64)
                    else {
                        return Err("pages must be a positive integer".into());
                    };
                    FieldValue::Integer(pages as i64)
                }
                _ => return Err("pages must be a positive integer".into()),
            },
            "rating" => match value {
                Value::Null => FieldValue::Null,
                Value::Number(number) => {
                    let Some(rating) = number.as_f64().filter(|r| r.is_finite()) else {
                        return Err("rating must be a number between 0 and 5".into());
                    };
                    if !(0.0..=5.0).contains(&rating) {
                        return Err("rating must be a number between 0 and 5".into());
                    }
                    FieldValue::Real(rating)
                }
                _ => return Err("rating must be a number between 0 and 5".into()),
            },
            _ => match value {
                Value::Null => FieldValue::Null,
                Value::String(text) => {
                    let trimmed = text.trim();
                    if trimmed.is_empty() {
                        FieldValue::Null
                    } else {
                        FieldValue::Text(trimmed.to_string())
                    }
                }
                _ => return Err(format!("{key} must be a string or null")),
            },
        };
        updates.push((column, field));
    }
    Ok(updates)
}

async fn api_delete_book<L: IsbnLookup>(
    State(app): State<Arc<AppState<L>>>,
    Path(id): Path<i64>,
) -> Response {
    match app.db.delete_book(id) {
        Ok(true) => {
            app.covers.prune(id, None).await;
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(false) => api_error(StatusCode::NOT_FOUND, "book_not_found", "Book not found."),
        Err(error) => database_error(error),
    }
}

async fn api_export_csv<L: IsbnLookup>(State(app): State<Arc<AppState<L>>>) -> Response {
    match app.db.export_csv() {
        Ok(csv) => {
            let mut response = csv.into_response();
            response.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/csv; charset=utf-8"),
            );
            response.headers_mut().insert(
                header::CONTENT_DISPOSITION,
                HeaderValue::from_static("attachment; filename=\"books.csv\""),
            );
            response
        }
        Err(error) => database_error(error),
    }
}

const MAX_CSV_BYTES: usize = 20 << 20;

/// Import valid rows and report the others.
async fn api_import_csv<L: IsbnLookup>(
    State(app): State<Arc<AppState<L>>>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    // Other sites cannot send this type without permission, unlike a plain form or text post.
    let is_csv = headers
        .get(header::CONTENT_TYPE)
        .is_some_and(|value| value.as_bytes().starts_with(b"text/csv"));
    if !is_csv {
        return api_error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "invalid_request",
            "Send the file as the request body with Content-Type: text/csv.",
        );
    }
    let body = match body {
        Ok(body) => body,
        Err(rejection) if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE => {
            return api_error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "csv_too_large",
                &format!("The file is larger than {} MB.", MAX_CSV_BYTES >> 20),
            );
        }
        Err(rejection) => {
            return api_error(
                rejection.status(),
                "upload_read_error",
                "Could not read the uploaded file.",
            );
        }
    };
    let (books, errors) = match import::parse_books(&body) {
        Ok(parsed) => parsed,
        Err(CsvError::NotUtf8) => {
            return api_error(
                StatusCode::BAD_REQUEST,
                "csv_not_utf8",
                "The file is not in UTF-8. In Excel, save it as \"CSV UTF-8\".",
            );
        }
        Err(CsvError::MissingColumns) => {
            return api_error(
                StatusCode::BAD_REQUEST,
                "csv_missing_columns",
                "The first row must name the columns and include isbn13 and title.",
            );
        }
    };
    match app.db.import_books(&books) {
        Ok(imported) => {
            app.covers.wake();
            let skipped = books.len() - imported;
            Json(json!({ "imported": imported, "skipped": skipped, "errors": errors }))
                .into_response()
        }
        Err(error) => database_error(error),
    }
}

fn clean_optional(value: Option<String>) -> Option<String> {
    value
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
}

/// Every distinct ISBN in zbarimg's output. Other barcodes, such as price add-ons, are ignored.
fn decoded_isbns(output: &str) -> Vec<String> {
    clean_list(
        output
            .lines()
            .filter_map(|line| normalize_decoded_barcode(line).ok())
            .collect(),
    )
}

/// Parse a barcode decoded by zbarimg into a canonical ISBN-13 when possible.
///
/// `raw` is one line of its output, which is one barcode. We accept EAN-13 (ISBN-13), ISBN-10-like
/// digits that zbarimg may emit, UPC-A, and generic digit strings that pass the
/// ISBN checksum validation.
fn normalize_decoded_barcode(raw: &str) -> Result<String, IsbnError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(IsbnError);
    }
    // zbarimg sometimes prefixes the value with symbology info; take the last
    // whitespace-separated token if there are multiple.
    let last_token = trimmed.split_whitespace().last().unwrap_or(trimmed);
    normalize_to_isbn13(last_token)
}

const MAX_PHOTO_BYTES: u64 = 25 << 20;

fn photo_too_large() -> Response {
    api_error(
        StatusCode::PAYLOAD_TOO_LARGE,
        "file_too_large",
        &format!("File exceeds the {} MB size limit.", MAX_PHOTO_BYTES >> 20),
    )
}

async fn api_decode_barcode<L: IsbnLookup>(
    State(_app): State<Arc<AppState<L>>>,
    mut multipart: Multipart,
) -> Response {
    let mut field = match multipart.next_field().await {
        Ok(Some(field)) => field,
        Err(error) if error.status() == StatusCode::PAYLOAD_TOO_LARGE => return photo_too_large(),
        _ => {
            return api_error(
                StatusCode::BAD_REQUEST,
                "missing_file",
                "Missing file. Submit the photo as multipart/form-data field named `file`.",
            );
        }
    };

    // Only the `file` field is accepted.
    if field.name() != Some("file") {
        return api_error(
            StatusCode::BAD_REQUEST,
            "missing_file",
            "Missing file field named `file`.",
        );
    }

    let name = field
        .file_name()
        .map(|name| name.to_string())
        .unwrap_or_else(|| "barcode-upload".to_string());
    let safe_name: String = name
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
        .collect();
    let safe_name = if safe_name.is_empty() {
        "barcode-upload".to_string()
    } else {
        safe_name
    };

    let temp_path = format!(
        "/tmp/home-library-barcode-{}-{}",
        uuid::Uuid::new_v4(),
        safe_name
    );

    // Write the uploaded file to a temp file, capping at 25 MB.
    let mut written: u64 = 0;
    let mut file = match tokio::fs::File::create(&temp_path).await {
        Ok(file) => file,
        Err(error) => {
            eprintln!("[home-library] could not create temp file {temp_path}: {error}");
            return api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "temp_file_error",
                "Could not store the uploaded photo temporarily.",
            );
        }
    };

    loop {
        let chunk = match field.chunk().await {
            Ok(Some(chunk)) => chunk,
            Ok(None) => break,
            Err(error) => {
                let _ = tokio::fs::remove_file(&temp_path).await;
                if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
                    return photo_too_large();
                }
                eprintln!("[home-library] failed reading upload field: {error}");
                return api_error(
                    StatusCode::BAD_REQUEST,
                    "upload_read_error",
                    "Could not read the uploaded file.",
                );
            }
        };
        written += chunk.len() as u64;
        if written > MAX_PHOTO_BYTES {
            let _ = tokio::fs::remove_file(&temp_path).await;
            return photo_too_large();
        }
        if let Err(error) = file.write_all(&chunk).await {
            let _ = tokio::fs::remove_file(&temp_path).await;
            eprintln!("[home-library] failed writing temp file {temp_path}: {error}");
            return api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "temp_file_error",
                "Could not store the uploaded photo temporarily.",
            );
        }
    }

    // Dropping the file does not wait for its last write.
    if let Err(error) = file.flush().await {
        let _ = tokio::fs::remove_file(&temp_path).await;
        eprintln!("[home-library] failed writing temp file {temp_path}: {error}");
        return api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "temp_file_error",
            "Could not store the uploaded photo temporarily.",
        );
    }
    drop(file);

    // Run zbarimg --raw -q with a 5 second timeout.
    let result = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::process::Command::new("zbarimg")
            .args(["--raw", "-q", &temp_path])
            .output()
            .await
    })
    .await;

    // Temp file cleanup in finally-style: always remove it regardless of outcome.
    let _ = tokio::fs::remove_file(&temp_path).await;

    let output = match result {
        Ok(Ok(output)) => output,
        Ok(Err(error)) => {
            eprintln!("[home-library] zbarimg failed to run for {temp_path}: {error}");
            return api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "decode_error",
                "Barcode decoding failed to start.",
            );
        }
        Err(_) => {
            eprintln!("[home-library] zbarimg timed out for {temp_path}");
            return api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "decode_timeout",
                "Barcode decoding timed out after 5 seconds.",
            );
        }
    };

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        eprintln!("[home-library] zbarimg failed for {temp_path}: {stderr}");
        return api_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "no_barcode",
            "No barcode detected in the photo. Try closer/flatter lighting or enter the ISBN manually.",
        );
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let isbns = decoded_isbns(&stdout);
    let Some(first) = isbns.first() else {
        eprintln!("[home-library] zbarimg returned non-ISBN barcode: {stdout}");
        return api_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "no_barcode",
            "No ISBN barcode detected in the photo. Try closer/flatter lighting or enter the ISBN manually.",
        );
    };

    Json(json!({ "isbn": first, "isbns": isbns, "format": "EAN-13" })).into_response()
}

fn clean_required(value: Option<String>, message: &str) -> Result<String, String> {
    clean_optional(value).ok_or_else(|| message.to_string())
}

fn clean_list(values: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for value in values {
        let value = value.trim();
        if !value.is_empty() && !out.iter().any(|existing| existing == value) {
            out.push(value.to_string());
        }
    }
    out
}

fn api_error(status: StatusCode, code: &str, message: &str) -> Response {
    (status, Json(json!({ "error": message, "code": code }))).into_response()
}

fn rate_limit_error(retry_after_seconds: u64) -> Response {
    let mut response = api_error(
        StatusCode::TOO_MANY_REQUESTS,
        "rate_limited",
        &format!(
            "The metadata site is rate limiting requests. Please wait {retry_after_seconds} seconds and try again."
        ),
    );
    if let Ok(value) = HeaderValue::from_str(&retry_after_seconds.to_string()) {
        response.headers_mut().insert(header::RETRY_AFTER, value);
    }
    response
}

fn duplicate_error(owned: i64) -> Response {
    (
        StatusCode::CONFLICT,
        Json(json!({
            "error": format!("This ISBN is already in your library ({owned} existing cop{}). Confirm to add another copy.", if owned == 1 { "y" } else { "ies" }),
            "code": "duplicate_isbn",
            "alreadyOwnedCount": owned,
        })),
    )
        .into_response()
}

fn different_book_error(found: LookupMetadata) -> Response {
    let error = format!(
        "This number belongs to a book with a different title: {}.",
        found.title
    );
    let candidate = Candidate {
        title: found.title,
        subtitle: found.subtitle,
        authors: found.authors,
        publisher: found.publisher,
        published_year: found.published_year,
        cover_url: found.cover_url,
        source_url: found.source_url,
        source: found.source,
    };
    let body = json!({ "error": error, "code": "different_book", "candidate": candidate });
    (StatusCode::CONFLICT, Json(body)).into_response()
}

fn database_error(error: DbError) -> Response {
    eprintln!("[home-library] database error: {error}");
    api_error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "database_error",
        "The catalog database could not complete this request.",
    )
}

#[cfg(test)]
mod tests {
    use axum::body::{Body, to_bytes};
    use axum::http::Request;
    use tower::ServiceExt;

    use super::*;
    use crate::db::UNASSIGNED_FILTER;

    #[derive(Clone)]
    enum FakeResponse {
        Book(LookupMetadata),
        /// Not known by its number.
        ByTitle(LookupMetadata),
        NotFound,
        Failed,
        RateLimited,
    }

    struct FakeLookup {
        response: FakeResponse,
    }

    impl IsbnLookup for FakeLookup {
        async fn lookup_isbn(&self, _: &str) -> Result<Option<LookupMetadata>, LookupError> {
            match &self.response {
                FakeResponse::Book(book) => Ok(Some(book.clone())),
                FakeResponse::NotFound | FakeResponse::ByTitle(_) => Ok(None),
                FakeResponse::Failed => Err(LookupError::Failed("simulated upstream block".into())),
                FakeResponse::RateLimited => Err(LookupError::RateLimited {
                    retry_after_seconds: 42,
                }),
            }
        }

        async fn search_title(&self, wanted: &WantedBook) -> Result<Vec<Candidate>, LookupError> {
            let FakeResponse::ByTitle(book) = &self.response else {
                return Ok(Vec::new());
            };
            let candidate = Candidate {
                title: format!("{} {}", wanted.title, wanted.authors.join(" ")),
                source_url: book.source_url.clone(),
                ..Candidate::default()
            };
            Ok(vec![candidate])
        }

        async fn lookup_source(&self, url: &str) -> Result<Option<LookupMetadata>, LookupError> {
            Ok(match &self.response {
                FakeResponse::ByTitle(book) if book.source_url.as_deref() == Some(url) => {
                    Some(book.clone())
                }
                _ => None,
            })
        }
    }

    fn sample_metadata() -> LookupMetadata {
        LookupMetadata {
            isbn13: "9788055189376".into(),
            title: "Tajný život kníh".into(),
            subtitle: Some("Prečo knihy znamenajú viac než slová".into()),
            authors: vec!["Tom Mole".into()],
            publisher: Some("Ikar (SK)".into()),
            published_year: Some("2023".into()),
            language: Some("sk".into()),
            pages: Some(240),
            rating: Some(4.15),
            genres: vec!["Literatúra".into()],
            description: Some("Popis".into()),
            cover_url: Some("https://example.test/cover.jpg".into()),
            source_id: Some("528635".into()),
            source_url: Some("https://www.databazeknih.cz/prehled-knihy/kniha-528635".into()),
            source: "databazeknih".into(),
        }
    }

    fn routes(db: Db, lookup: FakeLookup) -> Router {
        super::routes(db, lookup, Covers::new("/nonexistent/covers".into()))
    }

    #[tokio::test]
    async fn csv_import_restores_an_export_and_can_be_repeated() {
        async fn import(app: &Router, content_type: &str, csv: Vec<u8>) -> (StatusCode, Value) {
            let request = Request::post("/api/import.csv")
                .header(header::CONTENT_TYPE, content_type)
                .body(Body::from(csv))
                .unwrap();
            let response = app.clone().oneshot(request).await.unwrap();
            let status = response.status();
            let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
            (status, json_body(&bytes))
        }
        fn app_with(db: &Db) -> Router {
            let response = FakeResponse::NotFound;
            routes(db.clone(), FakeLookup { response })
        }

        let source = Db::open_in_memory().unwrap();
        source.create_location("Kuchyňa").unwrap();
        let book = NewBook {
            isbn13: "9788055189376".into(),
            title: "Tajný \"život\", kníh".into(),
            authors: vec!["Tolkien, J. R. R.".into(), "Tom Mole".into()],
            pages: Some(240),
            rating: Some(4.15),
            genres: vec!["Literatúra".into()],
            description: Some("Prvý riadok\n\nDruhý; riadok".into()),
            location: Some("Kuchyňa".into()),
            created_at: Some("2020-01-02T03:04:05Z".into()),
            ..NewBook::default()
        };
        source.insert_book(&book).unwrap();
        source.insert_book(&book).unwrap(); // a second copy
        let (_, _, csv) = request(app_with(&source), "GET", "/api/export.csv", None).await;

        let target = Db::open_in_memory().unwrap();
        target.create_location("KUCHYŇA").unwrap();
        let app = app_with(&target);
        let (status, result) = import(&app, "text/csv", csv.clone()).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(result, json!({ "imported": 2, "skipped": 0, "errors": [] }));
        let mut expected = source.list_books(None, None).unwrap();
        for book in &mut expected {
            book.location = Some("KUCHYŇA".into());
        }
        let mut restored = target.list_books(None, None).unwrap();
        restored.sort_by_key(|book| book.id);
        expected.sort_by_key(|book| book.id);
        assert_eq!(restored, expected);

        let (_, result) = import(&app, "text/csv; charset=utf-8", csv.clone()).await;
        assert_eq!(result["imported"], 0);
        assert_eq!(result["skipped"], 2);

        let new_location = "isbn,title,location\n9780306406157,Nová,Pivnica\nzle,Zlá,\n";
        let (_, result) = import(&app, "text/csv", new_location.into()).await;
        assert_eq!(result["imported"], 1);
        assert_eq!(
            result["errors"],
            json!([{ "row": 3, "code": "invalid_isbn", "value": "zle" }])
        );
        assert_eq!(target.list_locations().unwrap().len(), 2);

        let (status, _) = import(&app, "text/plain", csv).await;
        assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
        let (status, result) = import(&app, "text/csv", b"a,b\n1,2".to_vec()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(result["code"], "csv_missing_columns");
        let (status, result) = import(&app, "text/csv", vec![b'a'; MAX_CSV_BYTES + 1]).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(result["code"], "csv_too_large");
        // Larger than the framework's default limit of 2 MB.
        let mut large = b"isbn,title,description\n9780306406157,Nov\xc3\xa1,".to_vec();
        large.resize(3 << 20, b'x');
        let (status, _) = import(&app, "text/csv", large).await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn looks_manually_entered_books_up_again() {
        let db = Db::open_in_memory().unwrap();
        let app_with = |response| routes(db.clone(), FakeLookup { response });
        let manual = |title: &str| NewBook {
            isbn13: "9788055189376".into(),
            title: title.into(),
            publisher: Some("Môj vydavateľ".into()),
            location: Some("Kuchyňa".into()),
            ..NewBook::default()
        };
        let id = db.insert_book(&manual("Tajny zivot knih")).unwrap().id;
        let matched = NewBook {
            source_url: Some("https://example.test/1".into()),
            ..manual("Nájdená")
        };
        db.insert_book(&matched).unwrap();

        let unmatched = async || {
            let app = app_with(FakeResponse::NotFound);
            let (status, _, body) = request(app, "GET", "/api/books/unmatched", None).await;
            assert_eq!(status, StatusCode::OK);
            let books = json_body(&body)["books"].take();
            let books: Vec<db::Book> = serde_json::from_value(books).unwrap();
            books.iter().map(|book| book.id).collect::<Vec<_>>()
        };
        assert_eq!(unmatched().await, [id]);

        // Nothing changes unless the book is found.
        let uri = format!("/api/books/{id}/lookup");
        let before = db.get_book(id).unwrap();
        for (response, expected) in [
            (FakeResponse::NotFound, StatusCode::NOT_FOUND),
            (FakeResponse::Failed, StatusCode::BAD_GATEWAY),
            (FakeResponse::RateLimited, StatusCode::TOO_MANY_REQUESTS),
        ] {
            let (status, _, _) = request(app_with(response), "POST", &uri, None).await;
            assert_eq!(status, expected);
        }
        assert_eq!(db.get_book(id).unwrap(), before);

        let found = LookupMetadata {
            publisher: None,
            ..sample_metadata()
        };
        let app = app_with(FakeResponse::Book(found.clone()));
        let (status, _, body) = request(app.clone(), "POST", &uri, None).await;
        assert_eq!(status, StatusCode::OK);
        let book: db::Book = serde_json::from_slice(&body).unwrap();
        assert_eq!(book.title, found.title);
        assert_eq!(book.authors, found.authors);
        assert_eq!(book.genres, found.genres);
        assert_eq!(book.pages, found.pages);
        assert_eq!(book.rating, found.rating);
        assert_eq!(book.cover_url, found.cover_url);
        assert_eq!(book.source_url, found.source_url);
        // Not known to the source, or not metadata.
        assert_eq!(book.publisher.as_deref(), Some("Môj vydavateľ"));
        assert_eq!(book.location.as_deref(), Some("Kuchyňa"));
        assert_eq!(book.created_at, before.unwrap().created_at);
        assert!(unmatched().await.is_empty());

        let (status, _, _) = request(app, "POST", "/api/books/99/lookup", None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn a_book_found_by_title_is_saved_only_when_chosen() {
        let db = Db::open_in_memory().unwrap();
        let app = routes(
            db.clone(),
            FakeLookup {
                response: FakeResponse::ByTitle(sample_metadata()),
            },
        );
        let made_up = NewBook {
            isbn13: "66-999-95".into(),
            title: "Tajny zivot".into(),
            authors: vec!["Mole".into()],
            ..NewBook::default()
        };
        let id = db.insert_book(&made_up).unwrap().id;
        let other_id = db.insert_book(&made_up).unwrap().id;
        let uri = format!("/api/books/{id}/lookup");

        let (status, _, _) = request(app.clone(), "POST", &uri, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let candidates = format!("/api/books/{id}/candidates");
        let (status, _, body) = request(app.clone(), "GET", &candidates, None).await;
        assert_eq!(status, StatusCode::OK);
        let candidate = json_body(&body)["candidates"][0].take();
        assert_eq!(candidate["title"], "Tajny zivot Mole");
        assert_eq!(db.get_book(id).unwrap().unwrap().title, "Tajny zivot");

        let wrong = json!({ "sourceUrl": "https://example.test/other" });
        let (status, _, body) = request(app.clone(), "POST", &uri, Some(wrong)).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(json_body(&body)["code"], "source_not_found");

        let keep = json!({ "sourceUrl": candidate["sourceUrl"] });
        let other = format!("/api/books/{other_id}/lookup");
        let (status, _, body) = request(app.clone(), "POST", &other, Some(keep)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json_body(&body)["isbn13"], "66-999-95");
        let replace = json!({ "sourceUrl": candidate["sourceUrl"], "replaceNumber": true });
        let (status, _, body) = request(app, "POST", &uri, Some(replace)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json_body(&body)["isbn13"], "9788055189376");
        assert_eq!(json_body(&body)["title"], "Tajný život kníh");

        // The source has no number either.
        let without_number = LookupMetadata {
            isbn13: String::new(),
            ..sample_metadata()
        };
        let response = FakeResponse::ByTitle(without_number);
        let app = routes(db.clone(), FakeLookup { response });
        for replace in [false, true] {
            let choice = json!({ "sourceUrl": candidate["sourceUrl"], "replaceNumber": replace });
            let (_, _, body) = request(app.clone(), "POST", &other, Some(choice)).await;
            let expected = if replace { "HL-0001" } else { "66-999-95" };
            assert_eq!(json_body(&body)["isbn13"], expected);
        }
    }

    #[tokio::test]
    async fn a_made_up_isbn_does_not_replace_the_book_with_another_one() {
        let db = Db::open_in_memory().unwrap();
        let app = routes(
            db.clone(),
            FakeLookup {
                response: FakeResponse::Book(sample_metadata()),
            },
        );
        let made_up = NewBook {
            isbn13: "9788055189376".into(),
            title: "Jarný receptár".into(),
            ..NewBook::default()
        };
        let book = db.insert_book(&made_up).unwrap();
        let uri = format!("/api/books/{}/lookup", book.id);
        let (status, _, body) = request(app.clone(), "POST", &uri, None).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(json_body(&body)["code"], "different_book");
        assert_eq!(json_body(&body)["candidate"]["title"], "Tajný život kníh");
        assert_eq!(db.get_book(book.id).unwrap().unwrap(), book);

        let confirm = json!({ "confirm": true });
        let (status, _, body) = request(app, "POST", &uri, Some(confirm)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json_body(&body)["title"], "Tajný život kníh");
    }

    #[tokio::test]
    async fn books_without_a_number_get_their_own() {
        let db = Db::open_in_memory().unwrap();
        let response = FakeResponse::NotFound;
        let app = routes(db.clone(), FakeLookup { response });
        let old = json!({ "isbn13": "66-999-88", "title": "Kuchárka" });
        let (_, _, body) = request(app.clone(), "POST", "/api/books", Some(old)).await;
        let id = json_body(&body)["id"].take();
        let new = json!({ "ownNumber": true, "title": "Zošit" });
        let (status, _, body) = request(app.clone(), "POST", "/api/books", Some(new)).await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(json_body(&body)["isbn13"], "HL-0001");

        let uri = "/api/books/own-numbers";
        let (status, _, body) =
            request(app.clone(), "POST", uri, Some(json!({ "ids": [id] }))).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json_body(&body)["books"][0]["isbn13"], "HL-0002");
        let (status, _, _) = request(app, "POST", uri, Some(json!({}))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn older_books_are_kept_under_their_publication_number() {
        let db = Db::open_in_memory().unwrap();
        let response = FakeResponse::NotFound;
        let app = routes(db.clone(), FakeLookup { response });
        let book = json!({ "isbn13": "7501173", "title": "Nekonečná noc" });
        let (status, _, body) = request(app.clone(), "POST", "/api/books", Some(book)).await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(json_body(&body)["isbn13"], "75-011-73");
        let copy = json!({ "isbn13": "75-011-73 05", "title": "Nekonečná noc" });
        let (status, _, _) = request(app.clone(), "POST", "/api/books", Some(copy)).await;
        assert_eq!(status, StatusCode::CONFLICT);
        for query in ["75-011-73", "7501173", "011-73"] {
            assert_eq!(
                db.list_books(Some(query), None).unwrap().len(),
                1,
                "{query}"
            );
        }

        let (_, _, csv) = request(app, "GET", "/api/export.csv", None).await;
        let (books, errors) = import::parse_books(&csv).unwrap();
        assert!(errors.is_empty());
        assert_eq!(books[0].isbn13, "75-011-73");
    }

    #[tokio::test]
    async fn serves_book_details_and_covers() {
        let dir = std::env::temp_dir().join(format!("home-library-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let app = super::routes(
            Db::open_in_memory().unwrap(),
            FakeLookup {
                response: FakeResponse::NotFound,
            },
            Covers::new(dir.clone()),
        );
        let url = "https://example.test/cover.jpg";
        let new_book =
            json!({ "isbn13": "9788055189376", "title": "Tajný život kníh", "coverUrl": url });
        let (_, _, body) = request(app.clone(), "POST", "/api/books", Some(new_book)).await;
        assert_eq!(json_body(&body)["id"], 1);

        let (status, headers, _) = request(app.clone(), "GET", "/books/1", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers[header::CONTENT_TYPE], "text/html; charset=utf-8");
        let (status, _, body) = request(app.clone(), "GET", "/api/books/1", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json_body(&body)["title"], "Tajný život kníh");
        let (status, _, body) = request(app.clone(), "GET", "/api/books/2", None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(json_body(&body)["code"], "book_not_found");

        // Not downloaded yet: the browser is sent to the original.
        let cover = "/api/books/1/cover";
        let (status, headers, _) = request(app.clone(), "GET", cover, None).await;
        assert_eq!(status, StatusCode::TEMPORARY_REDIRECT);
        assert_eq!(headers[header::LOCATION], url);

        let file = dir.join("1-3f23178710673b0f");
        std::fs::write(&file, b"\xff\xd8\xffjpeg").unwrap();
        let (status, headers, body) = request(app.clone(), "GET", cover, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers[header::CONTENT_TYPE], "image/jpeg");
        assert_eq!(body, b"\xff\xd8\xffjpeg");
        let cached = Request::builder()
            .uri(cover)
            .header(header::IF_NONE_MATCH, &headers[header::ETAG])
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(cached).await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_MODIFIED);

        // Other fields leave the file alone; removing the cover deletes it.
        let retitle = Some(json!({ "title": "Nový názov" }));
        request(app.clone(), "PATCH", "/api/books/1", retitle).await;
        assert!(file.exists());
        let clear = Some(json!({ "coverUrl": null }));
        request(app.clone(), "PATCH", "/api/books/1", clear).await;
        assert!(!file.exists());
        let (status, _, body) = request(app.clone(), "GET", cover, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(json_body(&body)["code"], "cover_not_found");

        let other_book = dir.join("11-0000000000000000");
        std::fs::write(&file, b"").unwrap();
        std::fs::write(&other_book, b"").unwrap();
        request(app, "DELETE", "/api/books/1", None).await;
        assert!(!file.exists());
        assert!(other_book.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    async fn request(
        app: Router,
        method: &str,
        uri: &str,
        body: Option<Value>,
    ) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
        let mut builder = Request::builder().method(method).uri(uri);
        let body = if let Some(body) = body {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(body.to_string())
        } else {
            Body::empty()
        };
        let response = app.oneshot(builder.body(body).unwrap()).await.unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, headers, bytes.to_vec())
    }

    fn json_body(bytes: &[u8]) -> Value {
        serde_json::from_slice(bytes).unwrap()
    }

    #[tokio::test]
    async fn serves_ui_assets_health_and_bundled_scanner_fallback() {
        let app = routes(
            Db::open_in_memory().unwrap(),
            FakeLookup {
                response: FakeResponse::NotFound,
            },
        );
        let (status, headers, body) = request(app.clone(), "GET", "/", None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            headers[header::CONTENT_TYPE]
                .to_str()
                .unwrap()
                .starts_with("text/html")
        );
        let html = String::from_utf8(body).unwrap();
        assert!(html.contains("/assets/app.js"));
        assert!(html.contains("/assets/html5-qrcode.min.js"));

        let (status, headers, body) = request(app.clone(), "GET", "/assets/app.js", None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            headers[header::CONTENT_TYPE]
                .to_str()
                .unwrap()
                .contains("javascript")
        );
        assert!(!body.is_empty());

        let (status, headers, body) =
            request(app.clone(), "GET", "/assets/html5-qrcode.min.js", None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            headers[header::CONTENT_TYPE]
                .to_str()
                .unwrap()
                .contains("javascript")
        );
        let scanner = String::from_utf8_lossy(&body);
        assert!(scanner.contains("Html5Qrcode"));
        assert!(scanner.len() > 100_000);

        let (status, headers, body) = request(app, "GET", "/healthz", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, b"ok");
        assert!(
            headers[header::CONTENT_TYPE]
                .to_str()
                .unwrap()
                .starts_with("text/plain")
        );
    }

    #[tokio::test]
    async fn lookup_validates_isbn_and_flags_existing_copies() {
        let db = Db::open_in_memory().unwrap();
        let app = routes(
            db.clone(),
            FakeLookup {
                response: FakeResponse::Book(sample_metadata()),
            },
        );

        let (status, _, _) = request(app.clone(), "GET", "/api/lookup", None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _, body) =
            request(app.clone(), "GET", "/api/lookup?isbn=not-an-isbn", None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(json_body(&body)["code"], "invalid_isbn");

        let (status, _, body) = request(
            app.clone(),
            "GET",
            "/api/lookup?isbn=978-80-551-8937-6",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let lookup = json_body(&body);
        assert_eq!(lookup["title"], "Tajný život kníh");
        assert_eq!(lookup["authors"][0], "Tom Mole");
        assert_eq!(lookup["isbn13"], "9788055189376");
        assert_eq!(lookup["alreadyOwnedCount"], 0);

        let (status, _, _) = request(
            app.clone(),
            "POST",
            "/api/books",
            Some(json!({
                "isbn13": lookup["isbn13"],
                "title": lookup["title"],
                "authors": lookup["authors"],
            })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);

        let (status, _, body) = request(app, "GET", "/api/lookup?isbn=9788055189376", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json_body(&body)["alreadyOwnedCount"], 1);
    }

    #[tokio::test]
    async fn lookup_maps_not_found_errors_and_throttling_without_empty_success() {
        let not_found = routes(
            Db::open_in_memory().unwrap(),
            FakeLookup {
                response: FakeResponse::NotFound,
            },
        );
        let (status, _, body) =
            request(not_found, "GET", "/api/lookup?isbn=9788055189376", None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(json_body(&body)["code"], "isbn_not_found");

        let failed = routes(
            Db::open_in_memory().unwrap(),
            FakeLookup {
                response: FakeResponse::Failed,
            },
        );
        let (status, _, body) =
            request(failed, "GET", "/api/lookup?isbn=9788055189376", None).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert_eq!(json_body(&body)["code"], "lookup_failed");
        assert!(
            json_body(&body)["error"]
                .as_str()
                .unwrap()
                .contains("Could not fetch")
        );

        let limited = routes(
            Db::open_in_memory().unwrap(),
            FakeLookup {
                response: FakeResponse::RateLimited,
            },
        );
        let (status, headers, body) =
            request(limited, "GET", "/api/lookup?isbn=9788055189376", None).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(headers[header::RETRY_AFTER], "42");
        assert_eq!(json_body(&body)["code"], "rate_limited");
    }

    #[tokio::test]
    async fn book_api_crud_duplicate_confirmation_location_filter_and_csv() {
        let app = routes(
            Db::open_in_memory().unwrap(),
            FakeLookup {
                response: FakeResponse::Book(sample_metadata()),
            },
        );
        for name in ["Kitchen", "Living Room", "Bedroom"] {
            let (status, _, _) = request(
                app.clone(),
                "POST",
                "/api/locations",
                Some(json!({ "name": name })),
            )
            .await;
            assert_eq!(status, StatusCode::CREATED);
        }

        let payload = json!({
            "isbn13": "978-80-551-8937-6",
            "title": "Tajný život kníh",
            "subtitle": "Prečo knihy znamenajú viac než slová",
            "authors": ["Tom Mole"],
            "publisher": "Ikar (SK)",
            "publishedYear": "2023",
            "language": "sk",
            "pages": 240,
            "rating": 4.15,
            "genres": ["Literatúra"],
            "description": "Popis \"knihy\"",
            "coverUrl": "https://example.test/cover.jpg",
            "sourceId": "528635",
            "sourceUrl": "https://www.databazeknih.cz/prehled-knihy/kniha-528635",
            "location": "Kitchen",
        });
        let (status, headers, body) =
            request(app.clone(), "POST", "/api/books", Some(payload.clone())).await;
        assert_eq!(status, StatusCode::CREATED);
        let first = json_body(&body);
        let first_id = first["id"].as_i64().unwrap();
        assert_eq!(first["isbn13"], "9788055189376");
        assert_eq!(first["location"], "Kitchen");
        assert_eq!(headers[header::LOCATION], format!("/api/books/{first_id}"));

        // Duplicate ISBN requires explicit confirmation.
        let (status, _, body) =
            request(app.clone(), "POST", "/api/books", Some(payload.clone())).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(json_body(&body)["code"], "duplicate_isbn");
        assert_eq!(json_body(&body)["alreadyOwnedCount"], 1);

        let mut second_payload = payload.clone();
        second_payload["location"] = json!(null);
        second_payload["confirmDuplicate"] = json!(true);
        let (status, _, body) =
            request(app.clone(), "POST", "/api/books", Some(second_payload)).await;
        assert_eq!(status, StatusCode::CREATED);
        let second_id = json_body(&body)["id"].as_i64().unwrap();
        assert_ne!(first_id, second_id);

        // Another book in another location and with another author.
        let other = json!({
            "isbn13": "9780140328721",
            "title": "Fantastic Mr. Fox",
            "authors": "Roald Dahl",
            "location": "Living Room",
        });
        let (status, _, body) = request(app.clone(), "POST", "/api/books", Some(other)).await;
        assert_eq!(status, StatusCode::CREATED);
        let third_id = json_body(&body)["id"].as_i64().unwrap();

        let (status, _, body) = request(app.clone(), "GET", "/api/books", None).await;
        assert_eq!(status, StatusCode::OK);
        let listed = json_body(&body);
        assert_eq!(listed["books"].as_array().unwrap().len(), 3);
        assert_eq!(listed["books"][0]["id"], third_id);
        assert_eq!(listed["locations"], json!(["Kitchen", "Living Room"]));
        assert_eq!(listed["total"], 3);

        let (status, _, body) =
            request(app.clone(), "GET", "/api/books?limit=2&offset=0", None).await;
        assert_eq!(status, StatusCode::OK);
        let page = json_body(&body);
        assert_eq!(page["total"], 3);
        assert_eq!(page["books"].as_array().unwrap().len(), 2);
        assert_eq!(page["books"][0]["id"], third_id);

        let (status, _, body) =
            request(app.clone(), "GET", "/api/books?limit=2&offset=2", None).await;
        assert_eq!(status, StatusCode::OK);
        let page = json_body(&body);
        assert_eq!(page["total"], 3);
        assert_eq!(page["books"].as_array().unwrap().len(), 1);
        assert_eq!(page["books"][0]["id"], first_id);

        let (status, _, body) = request(app.clone(), "GET", "/api/books?limit=0", None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(json_body(&body)["code"], "invalid_request");

        let (status, _, body) =
            request(app.clone(), "GET", "/api/books?sort=title&limit=1", None).await;
        assert_eq!(status, StatusCode::OK);
        let sorted = json_body(&body);
        assert_eq!(sorted["total"], 3);
        assert_eq!(sorted["books"][0]["title"], "Fantastic Mr. Fox");

        let (status, _, body) =
            request(app.clone(), "GET", "/api/books?sort=author&limit=1", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json_body(&body)["books"][0]["title"], "Fantastic Mr. Fox");

        let (status, _, body) = request(
            app.clone(),
            "GET",
            "/api/books?sort=newest&limit=1&offset=1",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json_body(&body)["books"][0]["id"], second_id);

        let (status, _, body) = request(
            app.clone(),
            "GET",
            "/api/books?author=dahl&genre=&limit=1",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let filtered = json_body(&body);
        assert_eq!(filtered["books"][0]["authors"], json!(["Roald Dahl"]));
        assert_eq!(filtered["total"], 1);
        assert_eq!(
            filtered["facets"]["authors"],
            json!([{ "name": "Tom Mole", "count": 2 }, { "name": "Roald Dahl", "count": 1 }])
        );

        let (status, _, body) = request(
            app.clone(),
            "GET",
            "/api/books?author=Tom%20Mole&authorExact=true&yearMin=2023&yearMax=2023",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json_body(&body)["total"], 2);

        let (status, _, _) = request(app.clone(), "GET", "/api/books?yearMin=abc", None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        let (status, _, body) = request(app.clone(), "GET", "/api/books?sort=sideways", None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(json_body(&body)["code"], "invalid_request");

        let (status, _, body) = request(
            app.clone(),
            "GET",
            "/api/books?q=dahl&location=Living%20Room",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let filtered = json_body(&body);
        assert_eq!(filtered["books"].as_array().unwrap().len(), 1);
        assert_eq!(filtered["books"][0]["id"], third_id);
        assert_eq!(filtered["locations"].as_array().unwrap().len(), 2);

        let (status, _, body) = request(
            app.clone(),
            "GET",
            &format!("/api/books?location={UNASSIGNED_FILTER}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let unassigned = json_body(&body);
        assert_eq!(unassigned["books"].as_array().unwrap().len(), 1);
        assert_eq!(unassigned["books"][0]["id"], second_id);

        // Inline location editing and metadata editing.
        let (status, _, body) = request(
            app.clone(),
            "PATCH",
            &format!("/api/books/{first_id}"),
            Some(json!({ "location": "Bedroom", "pages": 250 })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json_body(&body)["location"], "Bedroom");
        assert_eq!(json_body(&body)["pages"], 250);

        let (status, _, _) = request(
            app.clone(),
            "PATCH",
            &format!("/api/books/{first_id}"),
            Some(json!({ "isbn13": "9780140328721" })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _, _) = request(
            app.clone(),
            "PATCH",
            "/api/books/999999",
            Some(json!({ "location": "Kitchen" })),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _, _) = request(
            app.clone(),
            "PATCH",
            &format!("/api/books/{first_id}"),
            Some(json!({ "location": null })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (status, headers, body) = request(app.clone(), "GET", "/api/export.csv", None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            headers[header::CONTENT_TYPE]
                .to_str()
                .unwrap()
                .starts_with("text/csv")
        );
        assert!(
            headers[header::CONTENT_DISPOSITION]
                .to_str()
                .unwrap()
                .contains("books.csv")
        );
        assert!(body.starts_with(&[0xEF, 0xBB, 0xBF]));
        let csv = String::from_utf8(body[3..].to_vec()).unwrap();
        assert!(csv.starts_with("id,isbn13,source_id,title,"));
        assert!(csv.contains("Tajný život kníh"));
        assert!(csv.contains("Fantastic Mr. Fox"));
        assert!(csv.contains("\"Popis \"\"knihy\"\"\""));

        let (status, _, _) = request(
            app.clone(),
            "DELETE",
            &format!("/api/books/{third_id}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _, _) = request(
            app.clone(),
            "DELETE",
            &format!("/api/books/{third_id}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let (status, _, body) = request(app, "GET", "/api/books", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json_body(&body)["books"].as_array().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn locations_api_manages_list_and_rejects_unknown_or_duplicate_names() {
        let app = routes(
            Db::open_in_memory().unwrap(),
            FakeLookup {
                response: FakeResponse::NotFound,
            },
        );

        let (status, _, body) = request(app.clone(), "GET", "/api/locations", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json_body(&body)["locations"], json!([]));

        let (status, _, body) = request(
            app.clone(),
            "POST",
            "/api/locations",
            Some(json!({ "name": "   " })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(json_body(&body)["code"], "invalid_location");

        let long_name = "x".repeat(81);
        let (status, _, _) = request(
            app.clone(),
            "POST",
            "/api/locations",
            Some(json!({ "name": long_name })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        let (status, headers, body) = request(
            app.clone(),
            "POST",
            "/api/locations",
            Some(json!({ "name": "  Living   Room  " })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let living = json_body(&body);
        assert_eq!(living["name"], "Living Room");
        assert_eq!(living["bookCount"], 0);
        let living_id = living["id"].as_i64().unwrap();
        assert_eq!(
            headers[header::LOCATION],
            format!("/api/locations/{living_id}")
        );

        let (status, _, body) = request(
            app.clone(),
            "POST",
            "/api/locations",
            Some(json!({ "name": "living   room" })),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(json_body(&body)["code"], "duplicate_location");
        assert_eq!(json_body(&body)["location"]["id"], living_id);

        let (status, _, body) = request(
            app.clone(),
            "POST",
            "/api/locations",
            Some(json!({ "name": "Kitchen" })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let kitchen_id = json_body(&body)["id"].as_i64().unwrap();

        // Unknown or misspelled locations are rejected instead of being stored as free text.
        let no_location = "9788055189376";
        let (status, _, body) = request(
            app.clone(),
            "POST",
            "/api/books",
            Some(json!({ "isbn13": no_location, "title": "Typo", "location": "Kitchn" })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(json_body(&body)["code"], "invalid_location");
        let (status, _, body) = request(app.clone(), "GET", "/api/books", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json_body(&body)["books"], json!([]));

        // Case-insensitive input stores the canonical managed spelling.
        let (status, _, body) = request(
            app.clone(),
            "POST",
            "/api/books",
            Some(json!({ "isbn13": no_location, "title": "Book A", "location": "kitchen" })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let book_a = json_body(&body);
        assert_eq!(book_a["location"], "Kitchen");
        let book_a_id = book_a["id"].as_i64().unwrap();

        let (status, _, body) = request(
            app.clone(),
            "POST",
            "/api/books",
            Some(
                json!({ "isbn13": "9780140328721", "title": "Book B", "location": "Living Room" }),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let book_b_id = json_body(&body)["id"].as_i64().unwrap();

        let (status, _, body) = request(app.clone(), "GET", "/api/locations", None).await;
        assert_eq!(status, StatusCode::OK);
        let locations = json_body(&body);
        assert_eq!(locations["locations"][0]["name"], "Kitchen");
        assert_eq!(locations["locations"][0]["bookCount"], 1);
        assert_eq!(locations["locations"][1]["name"], "Living Room");
        assert_eq!(locations["locations"][1]["bookCount"], 1);

        // Rename moves every assigned copy to the new spelling.
        let (status, _, body) = request(
            app.clone(),
            "PATCH",
            &format!("/api/locations/{living_id}"),
            Some(json!({ "name": "Lounge" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json_body(&body)["name"], "Lounge");
        assert_eq!(json_body(&body)["bookCount"], 1);
        let (status, _, body) = request(app.clone(), "GET", "/api/books", None).await;
        assert_eq!(status, StatusCode::OK);
        let books = json_body(&body);
        let renamed = books["books"]
            .as_array()
            .unwrap()
            .iter()
            .find(|book| book["id"] == book_b_id)
            .unwrap();
        assert_eq!(renamed["location"], "Lounge");
        assert_eq!(books["locations"], json!(["Kitchen", "Lounge"]));

        let (status, _, body) = request(
            app.clone(),
            "PATCH",
            &format!("/api/locations/{kitchen_id}"),
            Some(json!({ "name": "LOUNGE" })),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(json_body(&body)["code"], "duplicate_location");

        let (status, _, body) = request(
            app.clone(),
            "PATCH",
            "/api/locations/999999",
            Some(json!({ "name": "Nowhere" })),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(json_body(&body)["code"], "location_not_found");

        let (status, _, body) = request(
            app.clone(),
            "PATCH",
            &format!("/api/books/{book_a_id}"),
            Some(json!({ "location": "Cellar" })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(json_body(&body)["code"], "invalid_location");

        // Deleting a location unassigns its books rather than leaving dangling names.
        let (status, _, _) = request(
            app.clone(),
            "DELETE",
            &format!("/api/locations/{living_id}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _, _) = request(
            app.clone(),
            "DELETE",
            &format!("/api/locations/{living_id}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _, body) = request(
            app.clone(),
            "GET",
            &format!("/api/books?location={UNASSIGNED_FILTER}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let unassigned = json_body(&body);
        assert_eq!(unassigned["books"].as_array().unwrap().len(), 1);
        assert_eq!(unassigned["books"][0]["id"], book_b_id);
        assert_eq!(unassigned["locations"], json!(["Kitchen"]));

        // Case-only rename keeps the same row and updates a filtered view cleanly.
        let (status, _, body) = request(
            app.clone(),
            "PATCH",
            &format!("/api/locations/{kitchen_id}"),
            Some(json!({ "name": "kitchen" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json_body(&body)["name"], "kitchen");
        assert_eq!(json_body(&body)["bookCount"], 1);
    }

    #[tokio::test]
    async fn create_and_patch_validation_errors_are_clean_bad_requests() {
        let app = routes(
            Db::open_in_memory().unwrap(),
            FakeLookup {
                response: FakeResponse::NotFound,
            },
        );
        let (status, _, _) = request(
            app.clone(),
            "POST",
            "/api/books",
            Some(json!({ "isbn13": "9788055189376" })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _, _) = request(
            app.clone(),
            "POST",
            "/api/books",
            Some(json!({ "isbn13": "9788055189377", "title": "Bad checksum" })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _, _) = request(
            app.clone(),
            "POST",
            "/api/books",
            Some(json!({ "isbn13": "9788055189376", "title": "x", "rating": 9 })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _, _) = request(
            app.clone(),
            "POST",
            "/api/books",
            Some(json!({ "isbn13": "9788055189376", "title": "x", "pages": 0 })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _, body) =
            request(app, "POST", "/api/books", Some(json!(["not an object"]))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(json_body(&body)["code"], "invalid_request");
    }

    #[test]
    fn patch_whitelist_rejects_unknown_and_non_editable_fields() {
        let mut object = serde_json::Map::new();
        object.insert("isbn13".into(), json!("9788055189376"));
        assert!(parse_patch(&object).is_err());

        let mut object = serde_json::Map::new();
        object.insert("bogus".into(), json!("x"));
        assert!(parse_patch(&object).is_err());

        let mut object = serde_json::Map::new();
        object.insert("location".into(), json!("  Shelf  "));
        let updates = parse_patch(&object).unwrap();
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].0, "location");
        assert!(matches!(&updates[0].1, FieldValue::Text(value) if value == "Shelf"));

        let mut object = serde_json::Map::new();
        object.insert("pages".into(), json!(0));
        assert!(parse_patch(&object).is_err());
    }

    #[tokio::test]
    async fn barcode_decode_rejects_missing_and_invalid_uploads() {
        let app = routes(
            Db::open_in_memory().unwrap(),
            FakeLookup {
                response: FakeResponse::NotFound,
            },
        );

        // A multipart body with no `file` field at all.
        let (status, _, body) = multipart_request_other_field(app.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(json_body(&body)["code"], "missing_file");
    }

    #[test]
    fn photos_can_contain_several_barcodes() {
        let output = "9788055189376\n51299\n9780306406157\n9788055189376\n";
        assert_eq!(decoded_isbns(output), ["9788055189376", "9780306406157"]);
        assert!(decoded_isbns("51299\n").is_empty());
    }

    #[test]
    fn normalize_decoded_barcode_accepts_isbn13_and_isbn10() {
        use super::normalize_decoded_barcode;

        // EAN-13 / ISBN-13 passes through.
        assert_eq!(
            normalize_decoded_barcode("9788055189376").unwrap(),
            "9788055189376"
        );
        // ISBN-10 converts to ISBN-13.
        assert_eq!(
            normalize_decoded_barcode("0-14-032872-6").unwrap(),
            "9780140328721"
        );
        // Whitespace is trimmed; trailing tokens ignored.
        assert_eq!(
            normalize_decoded_barcode("  9788055189376  ").unwrap(),
            "9788055189376"
        );
        // Non-ISBN barcodes are rejected.
        assert!(normalize_decoded_barcode("123456789012").is_err());
        assert!(normalize_decoded_barcode("").is_err());
        assert!(normalize_decoded_barcode("   ").is_err());
        assert!(normalize_decoded_barcode("ABC123").is_err());
    }

    #[tokio::test]
    async fn barcode_decode_accepts_photos_up_to_its_own_limit() {
        let app = routes(
            Db::open_in_memory().unwrap(),
            FakeLookup {
                response: FakeResponse::NotFound,
            },
        );
        let limit = MAX_PHOTO_BYTES as usize;
        for (size, expected) in [
            (4 << 20, "no_barcode"),
            (limit, "no_barcode"),
            (limit + 1, "file_too_large"),
            (limit + (5 << 20), "file_too_large"),
        ] {
            let mut body = b"--x\r\nContent-Disposition: form-data; name=\"file\"; \
                filename=\"a.jpg\"\r\n\r\n"
                .to_vec();
            body.resize(body.len() + size, b'x');
            body.extend_from_slice(b"\r\n--x--\r\n");
            let request = Request::post("/api/barcode/decode")
                .header(header::CONTENT_TYPE, "multipart/form-data; boundary=x")
                .body(Body::from(body))
                .unwrap();
            let response = app.clone().oneshot(request).await.unwrap();
            let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
            assert_eq!(json_body(&bytes)["code"], expected, "{size} bytes");
        }
    }

    #[tokio::test]
    async fn barcode_decode_returns_422_for_unreadable_photo() {
        let app = routes(
            Db::open_in_memory().unwrap(),
            FakeLookup {
                response: FakeResponse::NotFound,
            },
        );

        // Upload a small garbage file, in which zbarimg (required) finds no barcode.
        let (status, _, body) = multipart_request(app.clone(), "not-a-real-image.jpg").await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(json_body(&body)["code"], "no_barcode");
    }

    async fn multipart_request(
        app: Router,
        filename: &str,
    ) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
        let boundary = "----FormBoundaryABCDE";
        let body = format!(
            "--{boundary}\r\n\
             Content-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\n\
             Content-Type: image/jpeg\r\n\r\n\
             fake-jpeg-bytes\r\n\
             --{boundary}--\r\n"
        );
        let mut builder = Request::builder().method("POST").uri("/api/barcode/decode");
        builder = builder.header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        );
        let response = app
            .oneshot(builder.body(Body::from(body)).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, headers, bytes.to_vec())
    }

    async fn multipart_request_other_field(
        app: Router,
    ) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
        let boundary = "----FormBoundaryABCDE";
        let body = format!(
            "--{boundary}\r\n\
             Content-Disposition: form-data; name=\"other\"\r\n\r\n\
             not-a-file\r\n\
             --{boundary}--\r\n"
        );
        let mut builder = Request::builder().method("POST").uri("/api/barcode/decode");
        builder = builder.header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        );
        let response = app
            .oneshot(builder.body(Body::from(body)).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, headers, bytes.to_vec())
    }
}
