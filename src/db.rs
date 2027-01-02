//! Persistence for the physical book catalog (no ORM).
//!
//! PostgreSQL is used when `DATABASE_URL` is set; otherwise a single SQLite file, which needs no
//! setup and is what local development and the tests use. Queries are written once with `?1`-style
//! placeholders against the common SQL subset; only the schema and year sorting differ.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use postgres::types::{IsNull, ToSql, Type, private::BytesMut, to_sql_checked};
use rusqlite::params_from_iter;
use rusqlite::types::Value as SqlValue;
use serde::{Deserialize, Serialize};

use crate::isbn::{normalize_book_number, own_number, parse_own_number};

pub const UNASSIGNED_FILTER: &str = "__unassigned__";
pub const MAX_LOCATION_NAME_LEN: usize = 80;

/// Ordering for library listings. Values are parsed from the API's `sort` query parameter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BookSort {
    #[default]
    Newest,
    Title,
    Author,
    Year,
}

impl BookSort {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "newest" => Some(Self::Newest),
            "title" => Some(Self::Title),
            "author" => Some(Self::Author),
            "year" => Some(Self::Year),
            _ => None,
        }
    }

    fn order_by(self, dialect: Dialect) -> &'static str {
        match (self, dialect) {
            (Self::Newest, _) => "created_at DESC, id DESC",
            (Self::Title, _) => "lower(title) ASC, lower(authors) ASC, id ASC",
            (Self::Author, _) => "lower(authors) ASC, lower(title) ASC, id ASC",
            (Self::Year, Dialect::Sqlite) => {
                "(published_year IS NULL OR trim(published_year) = '') ASC,
                 CAST(published_year AS INTEGER) DESC,
                 lower(title) ASC, id ASC"
            }
            // PostgreSQL casts are strict, so take the leading digits like SQLite's CAST does.
            (Self::Year, Dialect::Postgres) => {
                "(published_year IS NULL OR trim(published_year) = '') ASC,
                 COALESCE(CAST(substring(published_year from '^\\s*([0-9]{1,9})') AS INTEGER), 0) DESC,
                 lower(title) ASC, id ASC"
            }
        }
    }
}

/// A managed shelf/room location. Books may only be assigned to one of these.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Location {
    pub id: i64,
    pub name: String,
    pub book_count: i64,
}

#[derive(Debug, Clone)]
pub enum CreateLocationOutcome {
    Created(Location),
    Duplicate(Location),
}

#[derive(Debug, Clone)]
pub enum RenameLocationOutcome {
    Renamed(Location),
    Duplicate(Location),
    NotFound,
}

/// Trim and collapse internal whitespace, then validate a user-supplied location name.
pub fn clean_location_name(raw: &str) -> Result<String, String> {
    let name = collapse_whitespace(raw);
    if name.is_empty() {
        return Err("Location name is required.".into());
    }
    if name.chars().count() > MAX_LOCATION_NAME_LEN {
        return Err(format!(
            "Location name must be {MAX_LOCATION_NAME_LEN} characters or fewer."
        ));
    }
    Ok(name)
}

fn collapse_whitespace(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn location_key(name: &str) -> String {
    name.to_lowercase()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Book {
    pub id: i64,
    pub isbn13: String,
    pub source_id: Option<String>,
    pub title: String,
    pub subtitle: Option<String>,
    pub authors: Vec<String>,
    pub publisher: Option<String>,
    pub published_year: Option<String>,
    pub language: Option<String>,
    pub pages: Option<u32>,
    pub rating: Option<f64>,
    pub genres: Vec<String>,
    pub description: Option<String>,
    pub cover_url: Option<String>,
    pub source_url: Option<String>,
    pub location: Option<String>,
    pub created_at: String,
}

/// A validated record ready to insert. `isbn13` must come from `normalize_book_number`.
#[derive(Debug, Clone, Default)]
pub struct NewBook {
    pub isbn13: String,
    pub source_id: Option<String>,
    pub title: String,
    pub subtitle: Option<String>,
    pub authors: Vec<String>,
    pub publisher: Option<String>,
    pub published_year: Option<String>,
    pub language: Option<String>,
    pub pages: Option<u32>,
    pub rating: Option<f64>,
    pub genres: Vec<String>,
    pub description: Option<String>,
    pub cover_url: Option<String>,
    pub source_url: Option<String>,
    pub location: Option<String>,
    /// Kept when importing; `None` means now.
    pub created_at: Option<String>,
}

/// Dynamic column value, used for query parameters, result columns and `update_book` (whose column
/// names are supplied only from a fixed whitelist in the HTTP layer).
#[derive(Debug, Clone)]
pub enum FieldValue {
    Null,
    Text(String),
    Integer(i64),
    Real(f64),
}

/// Result of a duplicate-checked insert. The check and insert happen under one database lock.
#[derive(Debug, Clone)]
pub enum InsertOutcome {
    Inserted(Book),
    Duplicate(i64),
}

impl From<&str> for FieldValue {
    fn from(value: &str) -> Self {
        Self::Text(value.to_string())
    }
}

impl From<i64> for FieldValue {
    fn from(value: i64) -> Self {
        Self::Integer(value)
    }
}

impl From<Option<&str>> for FieldValue {
    fn from(value: Option<&str>) -> Self {
        value.map_or(Self::Null, Self::from)
    }
}

impl From<&FieldValue> for SqlValue {
    fn from(value: &FieldValue) -> Self {
        match value {
            FieldValue::Null => Self::Null,
            FieldValue::Text(value) => Self::Text(value.clone()),
            FieldValue::Integer(value) => Self::Integer(*value),
            FieldValue::Real(value) => Self::Real(*value),
        }
    }
}

impl ToSql for FieldValue {
    fn to_sql(
        &self,
        ty: &Type,
        out: &mut BytesMut,
    ) -> Result<IsNull, Box<dyn std::error::Error + Sync + Send>> {
        match self {
            Self::Null => Ok(IsNull::Yes),
            Self::Text(value) => value.to_sql_checked(ty, out),
            Self::Integer(value) => value.to_sql_checked(ty, out),
            Self::Real(value) => value.to_sql_checked(ty, out),
        }
    }

    // The server infers each parameter's type; `to_sql` checks it against the actual variant.
    fn accepts(_: &Type) -> bool {
        true
    }

    to_sql_checked!();
}

#[derive(Debug)]
pub enum DbError {
    Sqlite(rusqlite::Error),
    Postgres(postgres::Error),
    /// A row or column did not have the expected shape.
    Unexpected(&'static str),
}

pub type DbResult<T> = Result<T, DbError>;

impl fmt::Display for DbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Sqlite(error) => error.fmt(f),
            // postgres::Error's own Display is just "db error"; the detail is in the source.
            Self::Postgres(error) => match std::error::Error::source(error) {
                Some(source) => write!(f, "{error}: {source}"),
                None => error.fmt(f),
            },
            Self::Unexpected(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for DbError {}

impl From<rusqlite::Error> for DbError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

impl From<postgres::Error> for DbError {
    fn from(error: postgres::Error) -> Self {
        Self::Postgres(error)
    }
}

#[derive(Debug, Clone, Copy)]
enum Dialect {
    Sqlite,
    Postgres,
}

/// One open transaction on either backend.
enum Tx<'a> {
    Sqlite(rusqlite::Transaction<'a>),
    Postgres(postgres::Transaction<'a>),
}

impl Tx<'_> {
    fn dialect(&self) -> Dialect {
        match self {
            Self::Sqlite(_) => Dialect::Sqlite,
            Self::Postgres(_) => Dialect::Postgres,
        }
    }

    fn batch(&mut self, sql: &str) -> DbResult<()> {
        match self {
            Self::Sqlite(tx) => tx.execute_batch(sql)?,
            Self::Postgres(tx) => tx.batch_execute(sql)?,
        }
        Ok(())
    }

    fn execute(&mut self, sql: &str, values: &[FieldValue]) -> DbResult<u64> {
        match self {
            Self::Sqlite(tx) => {
                Ok(tx.execute(sql, params_from_iter(values.iter().map(SqlValue::from)))? as u64)
            }
            Self::Postgres(tx) => {
                Ok(tx.execute(&postgres_placeholders(sql), &postgres_params(values))?)
            }
        }
    }

    fn query(&mut self, sql: &str, values: &[FieldValue]) -> DbResult<Vec<Row>> {
        match self {
            Self::Sqlite(tx) => {
                let mut stmt = tx.prepare(sql)?;
                let columns = stmt.column_count();
                let mut rows = stmt.query(params_from_iter(values.iter().map(SqlValue::from)))?;
                let mut out = Vec::new();
                while let Some(row) = rows.next()? {
                    let mut cells = Vec::with_capacity(columns);
                    for index in 0..columns {
                        cells.push(match row.get(index)? {
                            SqlValue::Null => FieldValue::Null,
                            SqlValue::Text(value) => FieldValue::Text(value),
                            SqlValue::Integer(value) => FieldValue::Integer(value),
                            SqlValue::Real(value) => FieldValue::Real(value),
                            SqlValue::Blob(_) => {
                                return Err(DbError::Unexpected("unexpected blob column"));
                            }
                        });
                    }
                    out.push(Row(cells));
                }
                Ok(out)
            }
            Self::Postgres(tx) => tx
                .query(&postgres_placeholders(sql), &postgres_params(values))?
                .iter()
                .map(row_from_postgres)
                .collect(),
        }
    }

    fn query_opt(&mut self, sql: &str, values: &[FieldValue]) -> DbResult<Option<Row>> {
        Ok(self.query(sql, values)?.into_iter().next())
    }

    /// Single integer result, e.g. `COUNT(*)` or `RETURNING id`.
    fn query_int(&mut self, sql: &str, values: &[FieldValue]) -> DbResult<i64> {
        self.query_opt(sql, values)?
            .ok_or(DbError::Unexpected("query returned no rows"))?
            .int(0)
    }

    fn commit(self) -> DbResult<()> {
        match self {
            Self::Sqlite(tx) => tx.commit()?,
            Self::Postgres(tx) => tx.commit()?,
        }
        Ok(())
    }
}

/// `?1` -> `$1`. None of the queries contain a literal question mark.
fn postgres_placeholders(sql: &str) -> String {
    sql.replace('?', "$")
}

fn postgres_params(values: &[FieldValue]) -> Vec<&(dyn ToSql + Sync)> {
    values
        .iter()
        .map(|value| value as &(dyn ToSql + Sync))
        .collect()
}

fn row_from_postgres(row: &postgres::Row) -> DbResult<Row> {
    let mut cells = Vec::with_capacity(row.len());
    for (index, column) in row.columns().iter().enumerate() {
        let cell = match *column.type_() {
            Type::INT8 => row
                .try_get::<_, Option<i64>>(index)?
                .map(FieldValue::Integer),
            Type::FLOAT8 => row.try_get::<_, Option<f64>>(index)?.map(FieldValue::Real),
            _ => row
                .try_get::<_, Option<String>>(index)?
                .map(FieldValue::Text),
        };
        cells.push(cell.unwrap_or(FieldValue::Null));
    }
    Ok(Row(cells))
}

struct Row(Vec<FieldValue>);

impl Row {
    fn opt_text(&self, index: usize) -> DbResult<Option<String>> {
        match &self.0[index] {
            FieldValue::Null => Ok(None),
            FieldValue::Text(value) => Ok(Some(value.clone())),
            _ => Err(DbError::Unexpected("expected a text column")),
        }
    }

    fn text(&self, index: usize) -> DbResult<String> {
        self.opt_text(index)?
            .ok_or(DbError::Unexpected("unexpected NULL text column"))
    }

    fn opt_int(&self, index: usize) -> DbResult<Option<i64>> {
        match self.0[index] {
            FieldValue::Null => Ok(None),
            FieldValue::Integer(value) => Ok(Some(value)),
            _ => Err(DbError::Unexpected("expected an integer column")),
        }
    }

    fn int(&self, index: usize) -> DbResult<i64> {
        self.opt_int(index)?
            .ok_or(DbError::Unexpected("unexpected NULL integer column"))
    }

    fn opt_real(&self, index: usize) -> DbResult<Option<f64>> {
        match self.0[index] {
            FieldValue::Null => Ok(None),
            FieldValue::Real(value) => Ok(Some(value)),
            FieldValue::Integer(value) => Ok(Some(value as f64)),
            FieldValue::Text(_) => Err(DbError::Unexpected("expected a numeric column")),
        }
    }
}

struct PostgresBackend {
    client: postgres::Client,
    config: postgres::Config,
}

impl PostgresBackend {
    fn connect(url: &str) -> DbResult<Self> {
        let config: postgres::Config = url.parse()?;
        let client = config.connect(postgres::NoTls)?;
        Ok(Self { client, config })
    }

    /// Replace the connection if PostgreSQL was restarted since the last query.
    fn ensure_connected(&mut self) -> DbResult<()> {
        if self.client.is_valid(Duration::from_secs(5)).is_err() {
            self.client = self.config.connect(postgres::NoTls)?;
        }
        Ok(())
    }
}

/// The blocking `postgres` client drives its own runtime, which Tokio only allows on a worker
/// thread that has been marked as blocking.
fn blocking<R>(f: impl FnOnce() -> R) -> R {
    tokio::task::block_in_place(f)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().expect("database lock poisoned")
}

#[derive(Clone)]
enum Backend {
    Sqlite(Arc<Mutex<rusqlite::Connection>>),
    Postgres(Arc<Mutex<PostgresBackend>>),
}

#[derive(Clone)]
pub struct Db {
    backend: Backend,
}

impl Db {
    pub fn open_sqlite(path: &str) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        if let Some(parent) = Path::new(path).parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        Self::from_sqlite(rusqlite::Connection::open(path)?).map_err(Into::into)
    }

    /// Connect to PostgreSQL. The connection is unencrypted, so use a Unix socket or trusted host.
    pub fn open_postgres(url: &str) -> DbResult<Self> {
        let backend = blocking(|| PostgresBackend::connect(url))?;
        let db = Self {
            backend: Backend::Postgres(Arc::new(Mutex::new(backend))),
        };
        db.migrate()?;
        Ok(db)
    }

    #[cfg(test)]
    pub fn open_in_memory() -> DbResult<Self> {
        Self::from_sqlite(rusqlite::Connection::open_in_memory()?)
    }

    fn from_sqlite(conn: rusqlite::Connection) -> DbResult<Self> {
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.execute_batch("PRAGMA journal_mode = WAL;")?;
        let db = Self {
            backend: Backend::Sqlite(Arc::new(Mutex::new(conn))),
        };
        db.migrate()?;
        Ok(db)
    }

    /// Run `f` in a transaction while holding the connection lock; commits only on `Ok`.
    fn with_tx<R>(&self, f: impl FnOnce(&mut Tx<'_>) -> DbResult<R>) -> DbResult<R> {
        fn run<R>(mut tx: Tx<'_>, f: impl FnOnce(&mut Tx<'_>) -> DbResult<R>) -> DbResult<R> {
            let result = f(&mut tx)?;
            tx.commit()?;
            Ok(result)
        }
        match &self.backend {
            Backend::Sqlite(conn) => run(Tx::Sqlite(lock(conn).transaction()?), f),
            Backend::Postgres(backend) => blocking(|| {
                let mut backend = lock(backend);
                backend.ensure_connected()?;
                run(Tx::Postgres(backend.client.transaction()?), f)
            }),
        }
    }

    pub fn migrate(&self) -> DbResult<()> {
        self.with_tx(migrate)
    }

    pub fn count_by_isbn(&self, isbn13: &str) -> DbResult<i64> {
        self.with_tx(|tx| count_by_isbn_with(tx, isbn13))
    }

    /// Insert a copy, returning `Duplicate(existing_count)` without inserting unless
    /// `confirm_duplicate` is true. The count and insert are serialized by the same lock.
    pub fn insert_book_checked(
        &self,
        new: &NewBook,
        confirm_duplicate: bool,
    ) -> DbResult<InsertOutcome> {
        self.with_tx(|tx| {
            if !confirm_duplicate {
                let owned = count_by_isbn_with(tx, &new.isbn13)?;
                if owned > 0 {
                    return Ok(InsertOutcome::Duplicate(owned));
                }
            }
            insert_book_with(tx, new).map(InsertOutcome::Inserted)
        })
    }

    /// Insert a book that has no number of its own, under the next free own number.
    pub fn insert_book_with_own_number(&self, new: &NewBook) -> DbResult<Book> {
        self.with_tx(|tx| {
            let isbn13 = own_number(next_own_number_with(tx)?);
            insert_book_with(
                tx,
                &NewBook {
                    isbn13,
                    ..new.clone()
                },
            )
        })
    }

    /// Replace the numbers of these books with own ones, in the given order. Copies of one book keep
    /// sharing a number. Unknown ids and books that already have an own number are left out.
    pub fn give_own_numbers(&self, ids: &[i64]) -> DbResult<Vec<Book>> {
        self.with_tx(|tx| {
            let mut next = next_own_number_with(tx)?;
            let mut given: HashMap<String, String> = HashMap::new();
            let mut changed = Vec::new();
            for &id in ids {
                let Some(mut book) = get_book_with(tx, id)? else {
                    continue;
                };
                if parse_own_number(&book.isbn13).is_some() {
                    continue;
                }
                let number = given.entry(book.isbn13).or_insert_with(|| {
                    next += 1;
                    own_number(next - 1)
                });
                book.isbn13 = number.clone();
                tx.execute(
                    "UPDATE books SET isbn13 = ?1 WHERE id = ?2",
                    &[book.isbn13.as_str().into(), id.into()],
                )?;
                changed.push(book);
            }
            Ok(changed)
        })
    }

    /// Insert books from a file, creating locations that do not exist yet. The library ends up
    /// with at least as many copies of each ISBN as the file lists, so importing a file twice
    /// changes nothing. Returns how many were inserted; the rest were already there.
    pub fn import_books(&self, books: &[NewBook]) -> DbResult<usize> {
        self.with_tx(|tx| {
            let mut already_owned: HashMap<&str, i64> = HashMap::new();
            let mut inserted = 0;
            for book in books {
                if !already_owned.contains_key(book.isbn13.as_str()) {
                    let owned = count_by_isbn_with(tx, &book.isbn13)?;
                    already_owned.insert(&book.isbn13, owned);
                }
                let owned = already_owned.entry(&book.isbn13).or_default();
                if *owned > 0 {
                    *owned -= 1;
                    continue;
                }
                let mut book = book.clone();
                if let Some(name) = book.location.take() {
                    let existing = location_by_key_with(tx, &location_key(&name))?;
                    if existing.is_none() {
                        insert_location_with(tx, &name)?;
                    }
                    book.location = Some(existing.map_or(name, |location| location.name));
                }
                insert_book_with(tx, &book)?;
                inserted += 1;
            }
            Ok(inserted)
        })
    }

    #[cfg(test)]
    pub fn insert_book(&self, new: &NewBook) -> DbResult<Book> {
        self.with_tx(|tx| insert_book_with(tx, new))
    }

    pub fn get_book(&self, id: i64) -> DbResult<Option<Book>> {
        self.with_tx(|tx| get_book_with(tx, id))
    }

    /// Id and cover URL of every book that has one, newest first.
    pub fn cover_urls(&self) -> DbResult<Vec<(i64, String)>> {
        self.with_tx(|tx| {
            tx.query(
                "SELECT id, cover_url FROM books WHERE cover_url IS NOT NULL ORDER BY id DESC",
                &[],
            )?
            .iter()
            .map(|row| Ok((row.int(0)?, row.text(1)?)))
            .collect()
        })
    }

    /// Books not found on any book site, newest first: entered by hand, or with library data only,
    /// which has no cover.
    pub fn unmatched_books(&self) -> DbResult<Vec<Book>> {
        self.with_tx(|tx| {
            tx.query(
                &format!(
                    "SELECT {BOOK_COLUMNS} FROM books
                     WHERE source_url IS NULL
                     ORDER BY {}",
                    BookSort::Newest.order_by(tx.dialect())
                ),
                &[],
            )?
            .iter()
            .map(book_from_row)
            .collect()
        })
    }

    /// Newest-first list, optionally filtered by full-text search over title, authors and ISBN,
    /// and/or an exact (case-insensitive) location. `location = "__unassigned__"` selects books
    /// without a location.
    pub fn list_books(&self, query: Option<&str>, location: Option<&str>) -> DbResult<Vec<Book>> {
        let (where_sql, values) = search_clause(query, location);
        self.with_tx(|tx| {
            tx.query(
                &format!(
                    "SELECT {BOOK_COLUMNS} FROM books{where_sql} ORDER BY {}",
                    BookSort::Newest.order_by(tx.dialect())
                ),
                &values,
            )?
            .iter()
            .map(book_from_row)
            .collect()
        })
    }

    /// One page of the books matching all `filters`, with the number of matching books and the
    /// authors, genres and years to filter by, counted over the whole library.
    pub fn list_books_page(
        &self,
        filters: &BookFilters,
        sort: BookSort,
        limit: Option<usize>,
        offset: usize,
    ) -> DbResult<BookPage> {
        let (where_sql, values) = search_clause(filters.query, filters.location);
        self.with_tx(|tx| {
            // Authors and genres are stored as JSON lists, so they are matched here, not in SQL.
            let rows = tx.query(
                &format!(
                    "SELECT id, authors, genres, published_year FROM books{where_sql} ORDER BY {}",
                    sort.order_by(tx.dialect())
                ),
                &values,
            )?;
            let mut ids = Vec::new();
            let mut authors = FacetCounter::default();
            let mut genres = FacetCounter::default();
            let mut years: BTreeMap<i64, usize> = BTreeMap::new();
            for row in &rows {
                let book_authors = decode_list(&row.text(1)?);
                let book_genres = row
                    .opt_text(2)?
                    .map(|raw| decode_list(&raw))
                    .unwrap_or_default();
                let year = row.opt_text(3)?.as_deref().and_then(leading_year);

                let author_ok = filters.matches_author(&book_authors);
                let genre_ok = filters.matches_genre(&book_genres);
                let year_ok = filters.matches_year(year);
                if author_ok && genre_ok && year_ok {
                    ids.push(row.int(0)?);
                }
                // A filter does not narrow its own choices, so another one can be picked.
                if genre_ok && year_ok {
                    authors.add(&book_authors);
                }
                if author_ok && year_ok {
                    genres.add(&book_genres);
                }
                if author_ok
                    && genre_ok
                    && let Some(year) = year
                {
                    *years.entry(year).or_default() += 1;
                }
            }

            let total = ids.len();
            let page: Vec<i64> = ids
                .into_iter()
                .skip(offset)
                .take(limit.unwrap_or(usize::MAX))
                .collect();
            let mut found: HashMap<i64, Book> = HashMap::new();
            for chunk in page.chunks(500) {
                let list = chunk
                    .iter()
                    .map(i64::to_string)
                    .collect::<Vec<_>>()
                    .join(",");
                for row in tx.query(
                    &format!("SELECT {BOOK_COLUMNS} FROM books WHERE id IN ({list})"),
                    &[],
                )? {
                    let book = book_from_row(&row)?;
                    found.insert(book.id, book);
                }
            }
            Ok(BookPage {
                books: page.iter().filter_map(|id| found.remove(id)).collect(),
                total,
                facets: Facets {
                    authors: authors.into_facets(),
                    genres: genres.into_facets(),
                    years: years
                        .into_iter()
                        .rev()
                        .map(|(year, count)| Facet {
                            name: year.to_string(),
                            count,
                        })
                        .collect(),
                },
            })
        })
    }

    pub fn locations(&self) -> DbResult<Vec<String>> {
        self.with_tx(|tx| {
            tx.query(
                "SELECT location FROM books
                 WHERE location IS NOT NULL AND trim(location) <> ''
                 GROUP BY location
                 ORDER BY lower(location) ASC",
                &[],
            )?
            .iter()
            .map(|row| row.text(0))
            .collect()
        })
    }

    /// All managed locations with the number of physical copies currently assigned to each.
    pub fn list_locations(&self) -> DbResult<Vec<Location>> {
        let mut locations = self.with_tx(|tx| {
            tx.query(LOCATION_SELECT, &[])?
                .iter()
                .map(location_from_row)
                .collect::<DbResult<Vec<_>>>()
        })?;
        locations.sort_by(|a, b| {
            location_key(&a.name)
                .cmp(&location_key(&b.name))
                .then_with(|| a.name.cmp(&b.name))
        });
        Ok(locations)
    }

    /// Resolve a cleaned location name to the canonical stored spelling, case-insensitively.
    pub fn resolve_location_name(&self, cleaned: &str) -> DbResult<Option<String>> {
        let location = self.with_tx(|tx| location_by_key_with(tx, &location_key(cleaned)))?;
        Ok(location.map(|location| location.name))
    }

    pub fn create_location(&self, cleaned: &str) -> DbResult<CreateLocationOutcome> {
        self.with_tx(|tx| {
            let key = location_key(cleaned);
            if let Some(existing) = location_by_key_with(tx, &key)? {
                return Ok(CreateLocationOutcome::Duplicate(existing));
            }
            let id = insert_location_with(tx, cleaned)?;
            let location = get_location_with(tx, id)?
                .ok_or(DbError::Unexpected("created location is missing"))?;
            Ok(CreateLocationOutcome::Created(location))
        })
    }

    pub fn rename_location(&self, id: i64, cleaned: &str) -> DbResult<RenameLocationOutcome> {
        self.with_tx(|tx| {
            let Some(current) = get_location_with(tx, id)? else {
                return Ok(RenameLocationOutcome::NotFound);
            };
            let key = location_key(cleaned);
            if let Some(existing) = location_by_key_with(tx, &key)? {
                if existing.id != id {
                    return Ok(RenameLocationOutcome::Duplicate(existing));
                }
            }
            tx.execute(
                "UPDATE locations SET name = ?1, normalized_name = ?2 WHERE id = ?3",
                &[cleaned.into(), key.as_str().into(), id.into()],
            )?;
            if current.name != cleaned {
                move_books_with(tx, &current.name, Some(cleaned))?;
            }
            let updated = get_location_with(tx, id)?
                .ok_or(DbError::Unexpected("renamed location is missing"))?;
            Ok(RenameLocationOutcome::Renamed(updated))
        })
    }

    /// Delete a managed location and unassign any copies that were shelved there.
    pub fn delete_location(&self, id: i64) -> DbResult<bool> {
        self.with_tx(|tx| {
            let Some(current) = get_location_with(tx, id)? else {
                return Ok(false);
            };
            move_books_with(tx, &current.name, None)?;
            tx.execute("DELETE FROM locations WHERE id = ?1", &[id.into()])?;
            Ok(true)
        })
    }

    /// Update whitelisted columns for one book. Returns `None` when the id does not exist.
    pub fn update_book(&self, id: i64, updates: &[(&str, FieldValue)]) -> DbResult<Option<Book>> {
        self.with_tx(|tx| {
            if !updates.is_empty() {
                let assignments = updates
                    .iter()
                    .enumerate()
                    .map(|(index, (column, _))| format!("{column} = ?{}", index + 1))
                    .collect::<Vec<_>>()
                    .join(", ");
                let mut values: Vec<FieldValue> =
                    updates.iter().map(|(_, value)| value.clone()).collect();
                values.push(id.into());
                tx.execute(
                    &format!(
                        "UPDATE books SET {assignments} WHERE id = ?{}",
                        values.len()
                    ),
                    &values,
                )?;
            }
            get_book_with(tx, id)
        })
    }

    pub fn delete_book(&self, id: i64) -> DbResult<bool> {
        self.with_tx(|tx| Ok(tx.execute("DELETE FROM books WHERE id = ?1", &[id.into()])? > 0))
    }

    /// Complete catalog as UTF-8 CSV with a BOM (so Excel detects UTF-8 and diacritics).
    pub fn export_csv(&self) -> DbResult<String> {
        let books = self.list_books(None, None)?;
        Ok(books_to_csv(&books))
    }
}

const BOOK_COLUMNS: &str =
    "id, isbn13, source_id, title, subtitle, authors, publisher, published_year,
     language, pages, rating, genres, description, cover_url, source_url, location, created_at";

const LOCATION_SELECT: &str = "SELECT l.id, l.name,
            (SELECT COUNT(*) FROM books b WHERE b.location = l.name)
     FROM locations l";

fn migrate(tx: &mut Tx<'_>) -> DbResult<()> {
    let (id, real) = match tx.dialect() {
        Dialect::Sqlite => ("INTEGER PRIMARY KEY AUTOINCREMENT", "REAL"),
        Dialect::Postgres => (
            "BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY",
            "DOUBLE PRECISION",
        ),
    };
    // SQLite treats BIGINT as INTEGER, so existing database files are unaffected.
    tx.batch(&format!(
        "CREATE TABLE IF NOT EXISTS books (
            id {id},
            isbn13 TEXT NOT NULL,
            source_id TEXT,
            title TEXT NOT NULL,
            subtitle TEXT,
            authors TEXT NOT NULL DEFAULT '[]',
            publisher TEXT,
            published_year TEXT,
            language TEXT,
            pages BIGINT,
            rating {real},
            genres TEXT,
            description TEXT,
            cover_url TEXT,
            source_url TEXT,
            location TEXT,
            created_at TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_books_isbn13 ON books(isbn13);
        CREATE INDEX IF NOT EXISTS idx_books_created_at ON books(created_at DESC, id DESC);
        CREATE INDEX IF NOT EXISTS idx_books_location ON books(location);
        CREATE TABLE IF NOT EXISTS locations (
            id {id},
            name TEXT NOT NULL,
            normalized_name TEXT NOT NULL UNIQUE
        );",
    ))?;
    seed_locations_from_books(tx)
}

/// Move existing free-text book locations into the managed locations table and merge
/// case/whitespace variants onto one canonical spelling.
fn seed_locations_from_books(tx: &mut Tx<'_>) -> DbResult<()> {
    let mut canonical_by_key = HashMap::new();
    for row in tx.query("SELECT normalized_name, name FROM locations", &[])? {
        canonical_by_key.insert(row.text(0)?, row.text(1)?);
    }

    let mut raw_locations = tx
        .query(
            "SELECT DISTINCT location FROM books
             WHERE location IS NOT NULL AND trim(location) <> ''",
            &[],
        )?
        .iter()
        .map(|row| row.text(0))
        .collect::<DbResult<Vec<_>>>()?;
    // The first spelling of each name becomes canonical; don't depend on database collation.
    raw_locations.sort();

    let mut raw_by_key: HashMap<String, Vec<String>> = HashMap::new();
    let mut candidate_by_key: HashMap<String, String> = HashMap::new();
    for raw in raw_locations {
        let cleaned = collapse_whitespace(&raw);
        if cleaned.is_empty() {
            continue;
        }
        let key = location_key(&cleaned);
        candidate_by_key
            .entry(key.clone())
            .or_insert_with(|| cleaned.clone());
        raw_by_key.entry(key).or_default().push(raw);
    }

    for (key, raw_values) in raw_by_key {
        let canonical = if let Some(existing) = canonical_by_key.get(&key) {
            existing.clone()
        } else {
            let candidate = candidate_by_key.remove(&key).unwrap_or_else(|| key.clone());
            tx.execute(
                "INSERT INTO locations (name, normalized_name) VALUES (?1, ?2)",
                &[candidate.as_str().into(), key.as_str().into()],
            )?;
            canonical_by_key.insert(key, candidate.clone());
            candidate
        };
        for raw in raw_values {
            if raw != canonical {
                move_books_with(tx, &raw, Some(&canonical))?;
            }
        }
    }
    Ok(())
}

fn count_by_isbn_with(tx: &mut Tx<'_>, isbn13: &str) -> DbResult<i64> {
    tx.query_int(
        "SELECT COUNT(*) FROM books WHERE isbn13 = ?1",
        &[isbn13.into()],
    )
}

/// Reassign every book in location `from`; `None` leaves them unassigned.
fn move_books_with(tx: &mut Tx<'_>, from: &str, to: Option<&str>) -> DbResult<u64> {
    tx.execute(
        "UPDATE books SET location = ?1 WHERE location = ?2",
        &[to.into(), from.into()],
    )
}

fn location_from_row(row: &Row) -> DbResult<Location> {
    Ok(Location {
        id: row.int(0)?,
        name: row.text(1)?,
        book_count: row.int(2)?,
    })
}

fn get_location_with(tx: &mut Tx<'_>, id: i64) -> DbResult<Option<Location>> {
    tx.query_opt(&format!("{LOCATION_SELECT} WHERE l.id = ?1"), &[id.into()])?
        .as_ref()
        .map(location_from_row)
        .transpose()
}

fn location_by_key_with(tx: &mut Tx<'_>, key: &str) -> DbResult<Option<Location>> {
    tx.query_opt(
        &format!("{LOCATION_SELECT} WHERE l.normalized_name = ?1"),
        &[key.into()],
    )?
    .as_ref()
    .map(location_from_row)
    .transpose()
}

fn insert_location_with(tx: &mut Tx<'_>, cleaned: &str) -> DbResult<i64> {
    tx.query_int(
        "INSERT INTO locations (name, normalized_name) VALUES (?1, ?2) RETURNING id",
        &[cleaned.into(), location_key(cleaned).as_str().into()],
    )
}

fn next_own_number_with(tx: &mut Tx<'_>) -> DbResult<u32> {
    let mut highest = 0;
    for row in &tx.query("SELECT isbn13 FROM books WHERE isbn13 LIKE 'HL-%'", &[])? {
        highest = highest.max(parse_own_number(&row.text(0)?).unwrap_or(0));
    }
    Ok(highest + 1)
}

fn insert_book_with(tx: &mut Tx<'_>, new: &NewBook) -> DbResult<Book> {
    let authors = encode_list(&new.authors);
    let genres = encode_optional_list(&new.genres);
    let created_at = new.created_at.clone().unwrap_or_else(now_iso8601);
    let id = tx.query_int(
        "INSERT INTO books (
            isbn13, source_id, title, subtitle, authors, publisher, published_year,
            language, pages, rating, genres, description, cover_url, source_url,
            location, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
         RETURNING id",
        &[
            new.isbn13.as_str().into(),
            new.source_id.as_deref().into(),
            new.title.as_str().into(),
            new.subtitle.as_deref().into(),
            authors.as_str().into(),
            new.publisher.as_deref().into(),
            new.published_year.as_deref().into(),
            new.language.as_deref().into(),
            new.pages
                .map_or(FieldValue::Null, |pages| i64::from(pages).into()),
            new.rating.map_or(FieldValue::Null, FieldValue::Real),
            genres.as_deref().into(),
            new.description.as_deref().into(),
            new.cover_url.as_deref().into(),
            new.source_url.as_deref().into(),
            new.location.as_deref().into(),
            created_at.as_str().into(),
        ],
    )?;
    get_book_with(tx, id)?.ok_or(DbError::Unexpected("inserted book is missing"))
}

fn get_book_with(tx: &mut Tx<'_>, id: i64) -> DbResult<Option<Book>> {
    tx.query_opt(
        &format!("SELECT {BOOK_COLUMNS} FROM books WHERE id = ?1"),
        &[id.into()],
    )?
    .as_ref()
    .map(book_from_row)
    .transpose()
}

/// What the library view is narrowed to. The default matches every book.
#[derive(Debug, Clone, Copy, Default)]
pub struct BookFilters<'a> {
    /// Part of the title, an author or the ISBN.
    pub query: Option<&'a str>,
    /// Location name, or `UNASSIGNED_FILTER`.
    pub location: Option<&'a str>,
    /// Part of an author's name, or the whole name with `author_exact`.
    pub author: Option<&'a str>,
    pub author_exact: bool,
    /// Whole genre name.
    pub genre: Option<&'a str>,
    pub year_min: Option<i64>,
    pub year_max: Option<i64>,
}

impl BookFilters<'_> {
    fn matches_author(&self, authors: &[String]) -> bool {
        self.author.is_none_or(|wanted| {
            let wanted = wanted.to_lowercase();
            authors.iter().any(|author| {
                let author = author.to_lowercase();
                if self.author_exact {
                    author == wanted
                } else {
                    author.contains(&wanted)
                }
            })
        })
    }

    fn matches_genre(&self, genres: &[String]) -> bool {
        self.genre.is_none_or(|wanted| {
            let wanted = wanted.to_lowercase();
            genres.iter().any(|genre| genre.to_lowercase() == wanted)
        })
    }

    fn matches_year(&self, year: Option<i64>) -> bool {
        self.year_min
            .is_none_or(|min| year.is_some_and(|year| year >= min))
            && self
                .year_max
                .is_none_or(|max| year.is_some_and(|year| year <= max))
    }
}

#[derive(Debug)]
pub struct BookPage {
    pub books: Vec<Book>,
    /// Matching books on all pages.
    pub total: usize,
    pub facets: Facets,
}

/// Values to filter by: authors and genres by number of books, years from the newest.
#[derive(Debug, Serialize)]
pub struct Facets {
    pub authors: Vec<Facet>,
    pub genres: Vec<Facet>,
    pub years: Vec<Facet>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Facet {
    pub name: String,
    pub count: usize,
}

/// Counts books per name, ignoring case.
#[derive(Default)]
struct FacetCounter(HashMap<String, Facet>);

impl FacetCounter {
    fn add(&mut self, names: &[String]) {
        let mut seen = HashSet::new();
        for name in names {
            let key = name.to_lowercase();
            if seen.insert(key.clone()) {
                self.0
                    .entry(key)
                    .or_insert_with(|| Facet {
                        name: name.clone(),
                        count: 0,
                    })
                    .count += 1;
            }
        }
    }

    fn into_facets(self) -> Vec<Facet> {
        let mut facets: Vec<_> = self.0.into_iter().collect();
        facets.sort_by(|(key_a, a), (key_b, b)| b.count.cmp(&a.count).then(key_a.cmp(key_b)));
        facets.into_iter().map(|(_, facet)| facet).collect()
    }
}

/// "1984", also when something follows the year.
fn leading_year(raw: &str) -> Option<i64> {
    let raw = raw.trim();
    let end = raw.find(|c: char| !c.is_ascii_digit()).unwrap_or(raw.len());
    raw[..end].parse().ok()
}

/// The `WHERE` part, possibly empty, for a search text and a location.
fn search_clause(query: Option<&str>, location: Option<&str>) -> (String, Vec<FieldValue>) {
    let mut clauses: Vec<String> = Vec::new();
    let mut values: Vec<FieldValue> = Vec::new();

    if let Some(query) = query.map(str::trim).filter(|value| !value.is_empty()) {
        // Find a complete number however it is written.
        let number = normalize_book_number(query);
        let query = number.as_deref().unwrap_or(query);
        values.push(FieldValue::Text(format!("%{}%", escape_like(query))));
        let n = values.len();
        clauses.push(format!(
            "(lower(title) LIKE lower(?{n}) ESCAPE '\\'
              OR lower(authors) LIKE lower(?{n}) ESCAPE '\\'
              OR isbn13 LIKE ?{n} ESCAPE '\\')"
        ));
    }

    if let Some(location) = location.map(str::trim).filter(|value| !value.is_empty()) {
        if location == UNASSIGNED_FILTER {
            clauses.push("(location IS NULL OR trim(location) = '')".into());
        } else {
            values.push(location.into());
            clauses.push(format!("lower(location) = lower(?{})", values.len()));
        }
    }

    if clauses.is_empty() {
        return (String::new(), values);
    }
    (format!(" WHERE {}", clauses.join(" AND ")), values)
}

fn book_from_row(row: &Row) -> DbResult<Book> {
    let authors_raw = row.text(5)?;
    let genres_raw = row.opt_text(11)?;
    let pages = row.opt_int(9)?;
    Ok(Book {
        id: row.int(0)?,
        isbn13: row.text(1)?,
        source_id: row.opt_text(2)?,
        title: row.text(3)?,
        subtitle: row.opt_text(4)?,
        authors: decode_list(&authors_raw),
        publisher: row.opt_text(6)?,
        published_year: row.opt_text(7)?,
        language: row.opt_text(8)?,
        pages: pages.and_then(|value| u32::try_from(value).ok()),
        rating: row.opt_real(10)?,
        genres: genres_raw.map(|raw| decode_list(&raw)).unwrap_or_default(),
        description: row.opt_text(12)?,
        cover_url: row.opt_text(13)?,
        source_url: row.opt_text(14)?,
        location: row.opt_text(15)?,
        created_at: row.text(16)?,
    })
}

fn encode_list(values: &[String]) -> String {
    let cleaned: Vec<&str> = values
        .iter()
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .collect();
    serde_json::to_string(&cleaned).unwrap_or_else(|_| "[]".into())
}

fn encode_optional_list(values: &[String]) -> Option<String> {
    let cleaned: Vec<&str> = values
        .iter()
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .collect();
    (!cleaned.is_empty()).then(|| serde_json::to_string(&cleaned).unwrap_or_else(|_| "[]".into()))
}

fn decode_list(raw: &str) -> Vec<String> {
    if let Ok(values) = serde_json::from_str::<Vec<String>>(raw) {
        return values
            .into_iter()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .collect();
    }
    raw.split(',')
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .collect()
}

fn escape_like(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

pub fn books_to_csv(books: &[Book]) -> String {
    const HEADER: &[&str] = &[
        "id",
        "isbn13",
        "source_id",
        "title",
        "subtitle",
        "authors",
        "publisher",
        "published_year",
        "language",
        "pages",
        "rating",
        "genres",
        "description",
        "cover_url",
        "source_url",
        "location",
        "created_at",
    ];

    let mut out = String::from('\u{feff}');
    out.push_str(&csv_row(
        &HEADER.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
    ));
    for book in books {
        let row = vec![
            book.id.to_string(),
            book.isbn13.clone(),
            book.source_id.clone().unwrap_or_default(),
            book.title.clone(),
            book.subtitle.clone().unwrap_or_default(),
            book.authors.join("; "),
            book.publisher.clone().unwrap_or_default(),
            book.published_year.clone().unwrap_or_default(),
            book.language.clone().unwrap_or_default(),
            book.pages
                .map(|pages| pages.to_string())
                .unwrap_or_default(),
            book.rating.map(format_rating).unwrap_or_default(),
            book.genres.join("; "),
            book.description.clone().unwrap_or_default(),
            book.cover_url.clone().unwrap_or_default(),
            book.source_url.clone().unwrap_or_default(),
            book.location.clone().unwrap_or_default(),
            book.created_at.clone(),
        ];
        out.push_str(&csv_row(&row));
    }
    out
}

fn format_rating(value: f64) -> String {
    let mut text = format!("{value:.2}");
    while text.ends_with('0') {
        text.pop();
    }
    if text.ends_with('.') {
        text.pop();
    }
    text
}

fn csv_row(fields: &[String]) -> String {
    let mut line = String::new();
    for (index, field) in fields.iter().enumerate() {
        if index > 0 {
            line.push(',');
        }
        line.push_str(&csv_field(field));
    }
    line.push_str("\r\n");
    line
}

fn csv_field(field: &str) -> String {
    let needs_quotes = field.contains([',', '"', '\n', '\r'])
        || field.starts_with(' ')
        || field.ends_with(' ')
        || field.starts_with('\t');
    if needs_quotes {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field.to_string()
    }
}

pub fn now_iso8601() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or_default();
    format_iso8601(seconds)
}

pub fn format_iso8601(seconds: u64) -> String {
    let days = (seconds / 86_400) as i64;
    let remainder = seconds % 86_400;
    let hour = remainder / 3_600;
    let minute = (remainder % 3_600) / 60;
    let second = remainder % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Gregorian calendar date from days since 1970-01-01 (Howard Hinnant's algorithm).
fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = year + if month <= 2 { 1 } else { 0 };
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// In-memory SQLite, or a fresh schema on `TEST_DATABASE_URL` to cover PostgreSQL.
    fn test_db() -> Db {
        let Ok(url) = std::env::var("TEST_DATABASE_URL") else {
            return Db::open_in_memory().unwrap();
        };
        let schema = format!("test_{}", uuid::Uuid::new_v4().simple());
        let mut admin = PostgresBackend::connect(&url).unwrap();
        admin
            .client
            .batch_execute(&format!("CREATE SCHEMA {schema}"))
            .unwrap();
        let separator = if url.contains('?') { '&' } else { '?' };
        Db::open_postgres(&format!(
            "{url}{separator}options=-c%20search_path%3D{schema}"
        ))
        .unwrap()
    }

    fn page(
        db: &Db,
        query: Option<&str>,
        sort: BookSort,
        limit: Option<usize>,
        offset: usize,
    ) -> (Vec<Book>, usize) {
        let filters = BookFilters {
            query,
            ..Default::default()
        };
        let page = db.list_books_page(&filters, sort, limit, offset).unwrap();
        (page.books, page.total)
    }

    #[test]
    fn own_numbers_are_never_used_twice() {
        let db = test_db();
        let add = |number: &str| db.insert_book(&sample_new(number, number)).unwrap().id;
        let (a, b, a_again, real) = (
            add("66-999-95"),
            add("66-999-96"),
            add("66-999-95"),
            add("9788055189376"),
        );
        let first = db
            .insert_book_with_own_number(&sample_new("", "Bez čísla"))
            .unwrap();
        assert_eq!(first.isbn13, "HL-0001");
        add("HL-0007");

        let changed = db
            .give_own_numbers(&[b, a, a_again, first.id, 999])
            .unwrap();
        let numbers: Vec<_> = changed
            .iter()
            .map(|book| (book.id, book.isbn13.as_str()))
            .collect();
        assert_eq!(
            numbers,
            [(b, "HL-0008"), (a, "HL-0009"), (a_again, "HL-0009")]
        );
        for book in &changed {
            assert_eq!(db.get_book(book.id).unwrap().as_ref(), Some(book));
        }
        assert_eq!(db.get_book(real).unwrap().unwrap().isbn13, "9788055189376");
        assert_eq!(db.list_books(Some("hl 8"), None).unwrap()[0].id, b);
        let next = db
            .insert_book_with_own_number(&sample_new("", "Ďalšia"))
            .unwrap();
        assert_eq!(next.isbn13, "HL-0010");
    }

    #[test]
    fn facets_count_the_whole_library_and_filter_every_page() {
        let db = test_db();
        for (title, authors, genres, year) in [
            ("A", vec!["Roald Dahl"], vec!["Pro děti", "Romány"], "1970"),
            ("B", vec!["Roald Dahl"], vec!["pro děti"], "1982"),
            (
                "C",
                vec!["Tom Mole", "Roald Dahl"],
                vec!["Historie"],
                "2019",
            ),
            (
                "D",
                vec!["Tom Mole"],
                vec!["Historie", "Historie"],
                "2019 (2.)",
            ),
            ("E", vec!["Anna Nová"], vec![], ""),
        ] {
            let mut book = sample_new("9780804429573", title);
            book.authors = authors.into_iter().map(String::from).collect();
            book.genres = genres.into_iter().map(String::from).collect();
            book.published_year = Some(year.to_string()).filter(|year| !year.is_empty());
            db.insert_book(&book).unwrap();
        }
        let list = |filters: BookFilters, limit, offset| {
            let page = db
                .list_books_page(&filters, BookSort::Title, limit, offset)
                .unwrap();
            let titles: String = page.books.iter().map(|book| book.title.as_str()).collect();
            (titles, page.total, page.facets)
        };
        let names = |facets: &[Facet]| {
            facets
                .iter()
                .map(|facet| format!("{} {}", facet.name, facet.count))
                .collect::<Vec<_>>()
        };

        // Counts do not depend on the page.
        let (titles, total, facets) = list(BookFilters::default(), Some(1), 4);
        assert_eq!((titles.as_str(), total), ("E", 5));
        assert_eq!(
            names(&facets.authors),
            ["Roald Dahl 3", "Tom Mole 2", "Anna Nová 1"]
        );
        assert_eq!(facets.genres.len(), 3);
        assert_eq!(facets.genres[0].count, 2);
        assert_eq!(facets.genres[2].name, "Romány");
        assert_eq!(names(&facets.years), ["2019 2", "1982 1", "1970 1"]);

        // The author narrows the genres and years, but not the authors.
        let by_author = BookFilters {
            author: Some("dahl"),
            ..Default::default()
        };
        let (titles, total, facets) = list(by_author, Some(2), 2);
        assert_eq!((titles.as_str(), total), ("C", 3));
        assert_eq!(facets.authors.len(), 3);
        assert_eq!(names(&facets.years), ["2019 1", "1982 1", "1970 1"]);

        // A whole name does not match longer ones, such as Novák and Nováková.
        for (author, author_exact, expected) in [
            ("tom mol", false, 2),
            ("tom mol", true, 0),
            ("TOM MOLE", true, 2),
        ] {
            let filters = BookFilters {
                author: Some(author),
                author_exact,
                ..Default::default()
            };
            assert_eq!(list(filters, None, 0).1, expected, "{author}");
        }

        let by_genre = BookFilters {
            genre: Some("PRO DĚTI"),
            ..Default::default()
        };
        assert_eq!(list(by_genre, None, 0).0, "AB");
        let by_year = BookFilters {
            year_min: Some(1982),
            year_max: Some(2019),
            ..Default::default()
        };
        assert_eq!(list(by_year, None, 0).0, "BCD");
        assert_eq!(list(by_year, None, 9).0, "");
    }

    fn sample_new(isbn: &str, title: &str) -> NewBook {
        NewBook {
            isbn13: isbn.into(),
            source_id: Some("528635".into()),
            title: title.into(),
            subtitle: Some("Podtitul".into()),
            authors: vec!["Tom Mole".into()],
            publisher: Some("Ikar".into()),
            published_year: Some("2023".into()),
            language: Some("sk".into()),
            pages: Some(240),
            rating: Some(4.15),
            genres: vec!["Literatúra".into(), "Knihy".into()],
            description: Some("Popis knihy".into()),
            cover_url: Some("https://example.test/cover.jpg".into()),
            source_url: Some("https://www.databazeknih.cz/prehled-knihy/kniha-528635".into()),
            location: None,
            created_at: None,
        }
    }

    #[test]
    fn creates_schema_and_migrates_idempotently() {
        let db = test_db();
        db.migrate().unwrap();
        db.migrate().unwrap();
        assert_eq!(db.list_books(None, None).unwrap().len(), 0);
        assert_eq!(db.locations().unwrap().len(), 0);
    }

    #[test]
    fn migration_seeds_and_merges_existing_free_text_locations() {
        let db = test_db();
        let mut first = sample_new("9788055189376", "Book 1");
        first.location = Some("kitchen".into());
        let mut second = sample_new("9780140328721", "Book 2");
        second.location = Some("Kitchen".into());
        let mut third = sample_new("9780804429573", "Book 3");
        third.location = Some("  Living   Room  ".into());
        db.insert_book(&first).unwrap();
        db.insert_book(&second).unwrap();
        db.insert_book(&third).unwrap();

        db.migrate().unwrap();
        let locations = db.list_locations().unwrap();
        assert_eq!(locations.len(), 2);
        assert_eq!(locations[0].name, "Kitchen");
        assert_eq!(locations[0].book_count, 2);
        assert_eq!(locations[1].name, "Living Room");
        assert_eq!(locations[1].book_count, 1);
        let books = db.list_books(None, None).unwrap();
        assert!(
            books
                .iter()
                .filter(|book| book.title.starts_with("Book 1") || book.title.starts_with("Book 2"))
                .all(|book| book.location.as_deref() == Some("Kitchen"))
        );
        assert!(
            books
                .iter()
                .any(|book| book.location.as_deref() == Some("Living Room"))
        );

        // Seeding is idempotent and creation rejects case-insensitive duplicates.
        db.migrate().unwrap();
        assert_eq!(db.list_locations().unwrap().len(), 2);
        match db.create_location("attic").unwrap() {
            CreateLocationOutcome::Created(location) => assert_eq!(location.book_count, 0),
            CreateLocationOutcome::Duplicate(_) => panic!("fresh location reported as duplicate"),
        }
        match db.create_location("ATTIC").unwrap() {
            CreateLocationOutcome::Duplicate(existing) => assert_eq!(existing.name, "attic"),
            CreateLocationOutcome::Created(_) => panic!("duplicate location was created"),
        }
    }

    #[test]
    fn crud_roundtrip_for_a_book() {
        let db = test_db();
        let created = db
            .insert_book(&sample_new("9788055189376", "Tajný život kníh"))
            .unwrap();
        assert!(created.id > 0);
        assert_eq!(created.title, "Tajný život kníh");
        assert_eq!(created.subtitle.as_deref(), Some("Podtitul"));
        assert_eq!(created.authors, ["Tom Mole"]);
        assert_eq!(created.genres, ["Literatúra", "Knihy"]);
        assert_eq!(created.pages, Some(240));
        assert_eq!(created.rating, Some(4.15));
        assert!(created.created_at.ends_with('Z'));

        let loaded = db.get_book(created.id).unwrap().unwrap();
        assert_eq!(loaded, created);

        let updated = db
            .update_book(
                created.id,
                &[
                    ("location", FieldValue::Text("Living Room".into())),
                    ("title", FieldValue::Text("Nový názov".into())),
                ],
            )
            .unwrap()
            .unwrap();
        assert_eq!(updated.location.as_deref(), Some("Living Room"));
        assert_eq!(updated.title, "Nový názov");
        assert_eq!(updated.isbn13, "9788055189376");

        let cleared = db
            .update_book(created.id, &[("location", FieldValue::Null)])
            .unwrap()
            .unwrap();
        assert_eq!(cleared.location, None);

        assert!(db.delete_book(created.id).unwrap());
        assert!(!db.delete_book(created.id).unwrap());
        assert!(db.get_book(created.id).unwrap().is_none());
        assert!(
            db.update_book(created.id, &[("location", FieldValue::Null)])
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn same_isbn_can_be_stored_as_multiple_copies() {
        let db = test_db();
        let first = db
            .insert_book(&sample_new("9788055189376", "Kópia 1"))
            .unwrap();
        let second = db
            .insert_book(&sample_new("9788055189376", "Kópia 2"))
            .unwrap();
        assert_ne!(first.id, second.id);
        assert_eq!(db.count_by_isbn("9788055189376").unwrap(), 2);
        assert_eq!(db.list_books(None, None).unwrap().len(), 2);
    }

    #[test]
    fn checked_insert_requires_confirmation_for_duplicates() {
        let db = test_db();
        let new = sample_new("9788055189376", "Kópia 1");
        assert!(matches!(
            db.insert_book_checked(&new, false).unwrap(),
            InsertOutcome::Inserted(_)
        ));
        match db.insert_book_checked(&new, false).unwrap() {
            InsertOutcome::Duplicate(count) => assert_eq!(count, 1),
            InsertOutcome::Inserted(_) => panic!("duplicate inserted without confirmation"),
        }
        assert!(matches!(
            db.insert_book_checked(&new, true).unwrap(),
            InsertOutcome::Inserted(_)
        ));
        assert_eq!(db.count_by_isbn("9788055189376").unwrap(), 2);
    }

    #[test]
    fn lists_newest_first_and_filters_by_text_and_location() {
        let db = test_db();

        let mut kitchen = sample_new("9788055189376", "Tajný život kníh");
        kitchen.authors = vec!["Tom Mole".into()];
        kitchen.location = Some("Kitchen".into());
        let a = db.insert_book(&kitchen).unwrap();

        let mut living = sample_new("9780140328721", "Fantastic Mr. Fox");
        living.authors = vec!["Roald Dahl".into()];
        living.location = Some("Living Room".into());
        let b = db.insert_book(&living).unwrap();

        let unassigned = sample_new("9780804429573", "No Shelf");
        let c = db.insert_book(&unassigned).unwrap();

        // Give deterministic timestamps so newest-first ordering is unambiguous.
        db.update_book(
            a.id,
            &[(
                "created_at",
                FieldValue::Text("2024-01-01T00:00:00Z".into()),
            )],
        )
        .unwrap();
        db.update_book(
            b.id,
            &[(
                "created_at",
                FieldValue::Text("2024-01-03T00:00:00Z".into()),
            )],
        )
        .unwrap();
        db.update_book(
            c.id,
            &[(
                "created_at",
                FieldValue::Text("2024-01-02T00:00:00Z".into()),
            )],
        )
        .unwrap();

        let all = db.list_books(None, None).unwrap();
        let ids: Vec<i64> = all.iter().map(|book| book.id).collect();
        assert_eq!(ids, [b.id, c.id, a.id]);

        let (first_page, total) = page(&db, None, BookSort::Newest, Some(2), 0);
        assert_eq!(total, 3);
        assert_eq!(
            first_page.iter().map(|book| book.id).collect::<Vec<_>>(),
            [b.id, c.id]
        );
        let (second_page, total) = page(&db, None, BookSort::Newest, Some(2), 2);
        assert_eq!(total, 3);
        assert_eq!(
            second_page.iter().map(|book| book.id).collect::<Vec<_>>(),
            [a.id]
        );
        let (filtered_page, filtered_total) = page(&db, Some("fox"), BookSort::Newest, Some(1), 0);
        assert_eq!(filtered_total, 1);
        assert_eq!(filtered_page[0].id, b.id);

        // Sorting works independently of filtering and pagination.
        let (by_title, total) = page(&db, None, BookSort::Title, None, 0);
        assert_eq!(total, 3);
        assert_eq!(
            by_title
                .iter()
                .map(|book| book.title.as_str())
                .collect::<Vec<_>>(),
            ["Fantastic Mr. Fox", "No Shelf", "Tajný život kníh"]
        );
        let (by_author, _) = page(&db, None, BookSort::Author, None, 0);
        assert_eq!(
            by_author
                .iter()
                .map(|book| book.authors[0].as_str())
                .collect::<Vec<_>>(),
            ["Roald Dahl", "Tom Mole", "Tom Mole"]
        );
        assert_eq!(by_author[1].title, "No Shelf");
        let mut older = sample_new("9780804429573", "Old Classic");
        older.published_year = Some("1945".into());
        let mut newer = sample_new("9780140328721", "New Classic");
        newer.published_year = Some("2001".into());
        let mut undated = sample_new("9788055189376", "Undated");
        undated.published_year = None;
        db.insert_book(&older).unwrap();
        db.insert_book(&newer).unwrap();
        db.insert_book(&undated).unwrap();
        let (by_year, _) = page(&db, None, BookSort::Year, None, 0);
        assert_eq!(
            by_year
                .iter()
                .map(|book| book.title.as_str())
                .collect::<Vec<_>>(),
            [
                "Fantastic Mr. Fox",
                "No Shelf",
                "Tajný život kníh",
                "New Classic",
                "Old Classic",
                "Undated"
            ]
        );
        assert_eq!(BookSort::parse("title"), Some(BookSort::Title));
        assert_eq!(BookSort::parse("unknown"), None);

        let by_title = db.list_books(Some("tajný"), None).unwrap();
        assert_eq!(by_title.len(), 1);
        assert_eq!(by_title[0].id, a.id);

        let by_author = db.list_books(Some("DAHL"), None).unwrap();
        assert_eq!(by_author.len(), 1);
        assert_eq!(by_author[0].id, b.id);

        let by_isbn = db.list_books(Some("9780804429573"), None).unwrap();
        assert_eq!(by_isbn.len(), 2);
        assert!(by_isbn.iter().any(|book| book.id == c.id));

        let by_location = db.list_books(None, Some("kitchen")).unwrap();
        assert_eq!(by_location.len(), 1);
        assert_eq!(by_location[0].id, a.id);

        let unassigned_books = db.list_books(None, Some(UNASSIGNED_FILTER)).unwrap();
        assert_eq!(unassigned_books.len(), 4);
        assert!(unassigned_books.iter().all(|book| book.location.is_none()));

        let combined = db.list_books(Some("fox"), Some("Living Room")).unwrap();
        assert_eq!(combined.len(), 1);
        assert_eq!(combined[0].id, b.id);

        let mut locs = db.locations().unwrap();
        locs.sort();
        assert_eq!(locs, ["Kitchen", "Living Room"]);
    }

    #[test]
    fn csv_export_has_bom_headers_escaping_and_diacritics() {
        let db = test_db();
        let mut book = sample_new("9788055189376", "Tajný život kníh, \"špeciál\"");
        book.authors = vec!["Tom Mole".into(), "Ján Novák".into()];
        book.location = Some("Obývačka".into());
        book.description = Some("Prvý riadok\nDruhý riadok".into());
        db.insert_book(&book).unwrap();

        let csv = db.export_csv().unwrap();
        assert!(csv.starts_with('\u{feff}'));
        assert!(csv.starts_with("\u{feff}id,isbn13,source_id,title,"));
        assert!(csv.contains("\"Tajný život kníh, \"\"špeciál\"\"\""));
        assert!(csv.contains("Tom Mole; Ján Novák"));
        assert!(csv.contains("Obývačka"));
        assert!(csv.contains("\"Prvý riadok\nDruhý riadok\""));
        assert!(csv.contains("\r\n"));
        // Three lines from the header + record, with the embedded newline inside quotes.
        assert_eq!(csv.matches("\r\n").count(), 2);
    }

    #[test]
    fn formats_utc_timestamps() {
        assert_eq!(format_iso8601(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_iso8601(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(format_iso8601(1_700_000_000), "2023-11-14T22:13:20Z");
        assert!(now_iso8601().ends_with('Z'));
    }
}
