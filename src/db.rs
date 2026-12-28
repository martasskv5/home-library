//! SQLite persistence for the physical book catalog (single file, no ORM).

use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, Row, params, params_from_iter};
use serde::{Deserialize, Serialize};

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

    fn order_by(self) -> &'static str {
        match self {
            Self::Newest => "created_at DESC, id DESC",
            Self::Title => "title COLLATE NOCASE ASC, authors COLLATE NOCASE ASC, id ASC",
            Self::Author => "authors COLLATE NOCASE ASC, title COLLATE NOCASE ASC, id ASC",
            Self::Year => {
                "(published_year IS NULL OR trim(published_year) = '') ASC,
                 CAST(published_year AS INTEGER) DESC,
                 title COLLATE NOCASE ASC, id ASC"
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

/// A validated record ready to insert. `isbn13` must already be a 13-digit ISBN.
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
}

/// Dynamic column value used by `update_book`; column names are supplied only from a fixed
/// whitelist in the HTTP layer.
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

impl FieldValue {
    fn into_sql(self) -> SqlValue {
        match self {
            FieldValue::Null => SqlValue::Null,
            FieldValue::Text(value) => SqlValue::Text(value),
            FieldValue::Integer(value) => SqlValue::Integer(value),
            FieldValue::Real(value) => SqlValue::Real(value),
        }
    }
}

#[derive(Clone)]
pub struct Db {
    conn: Arc<Mutex<Connection>>,
}

impl Db {
    pub fn open(path: &str) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        if path != ":memory:" {
            if let Some(parent) = Path::new(path).parent() {
                if !parent.as_os_str().is_empty() {
                    fs::create_dir_all(parent)?;
                }
            }
        }
        let conn = Connection::open(path)?;
        Self::from_connection(conn).map_err(Into::into)
    }

    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self, rusqlite::Error> {
        let conn = Connection::open_in_memory()?;
        Self::from_connection(conn)
    }

    fn from_connection(mut conn: Connection) -> Result<Self, rusqlite::Error> {
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.execute_batch("PRAGMA journal_mode = WAL;")?;
        migrate(&mut conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().expect("database lock poisoned")
    }

    #[cfg(test)]
    pub fn migrate(&self) -> Result<(), rusqlite::Error> {
        let mut conn = self.lock();
        migrate(&mut conn)
    }

    pub fn count_by_isbn(&self, isbn13: &str) -> rusqlite::Result<i64> {
        self.lock().query_row(
            "SELECT COUNT(*) FROM books WHERE isbn13 = ?1",
            [isbn13],
            |row| row.get(0),
        )
    }

    /// Insert a copy, returning `Duplicate(existing_count)` without inserting unless
    /// `confirm_duplicate` is true. The count and insert are serialized by the same lock.
    pub fn insert_book_checked(
        &self,
        new: &NewBook,
        confirm_duplicate: bool,
    ) -> rusqlite::Result<InsertOutcome> {
        let conn = self.lock();
        if !confirm_duplicate {
            let owned: i64 = conn.query_row(
                "SELECT COUNT(*) FROM books WHERE isbn13 = ?1",
                [&new.isbn13],
                |row| row.get(0),
            )?;
            if owned > 0 {
                return Ok(InsertOutcome::Duplicate(owned));
            }
        }
        insert_book_with(&conn, new).map(InsertOutcome::Inserted)
    }

    #[cfg(test)]
    pub fn insert_book(&self, new: &NewBook) -> rusqlite::Result<Book> {
        insert_book_with(&self.lock(), new)
    }

    #[cfg(test)]
    pub fn get_book(&self, id: i64) -> rusqlite::Result<Option<Book>> {
        get_book_with(&self.lock(), id)
    }

    /// Newest-first list, optionally filtered by full-text search over title, authors and ISBN,
    /// and/or an exact (case-insensitive) location. `location = "__unassigned__"` selects books
    /// without a location.
    pub fn list_books(
        &self,
        query: Option<&str>,
        location: Option<&str>,
    ) -> rusqlite::Result<Vec<Book>> {
        let (books, _) = self.list_books_page(query, location, BookSort::Newest, None, 0)?;
        Ok(books)
    }

    /// Same filtering as `list_books`, with ordering, optional `LIMIT`/`OFFSET` and the total
    /// number of matching rows (before pagination).
    pub fn list_books_page(
        &self,
        query: Option<&str>,
        location: Option<&str>,
        sort: BookSort,
        limit: Option<usize>,
        offset: usize,
    ) -> rusqlite::Result<(Vec<Book>, i64)> {
        let mut clauses: Vec<&str> = Vec::new();
        let mut values: Vec<SqlValue> = Vec::new();

        if let Some(query) = query.map(str::trim).filter(|value| !value.is_empty()) {
            let pattern = format!("%{}%", escape_like(query));
            clauses.push(
                "(title LIKE ? ESCAPE '\\' OR authors LIKE ? ESCAPE '\\' OR isbn13 LIKE ? ESCAPE '\\')",
            );
            values.push(SqlValue::Text(pattern.clone()));
            values.push(SqlValue::Text(pattern.clone()));
            values.push(SqlValue::Text(pattern));
        }

        if let Some(location) = location.map(str::trim).filter(|value| !value.is_empty()) {
            if location == UNASSIGNED_FILTER {
                clauses.push("(location IS NULL OR trim(location) = '')");
            } else {
                clauses.push("location = ? COLLATE NOCASE");
                values.push(SqlValue::Text(location.to_string()));
            }
        }

        let mut where_sql = String::new();
        if !clauses.is_empty() {
            where_sql.push_str(" WHERE ");
            where_sql.push_str(&clauses.join(" AND "));
        }

        let conn = self.lock();
        let count_sql = format!("SELECT COUNT(*) FROM books{where_sql}");
        let total: i64 = conn.query_row(&count_sql, params_from_iter(values.clone()), |row| {
            row.get(0)
        })?;

        let mut sql = format!(
            "SELECT id, isbn13, source_id, title, subtitle, authors, publisher, published_year,
                    language, pages, rating, genres, description, cover_url, source_url,
                    location, created_at
             FROM books{where_sql} ORDER BY {}",
            sort.order_by()
        );
        if let Some(limit) = limit {
            sql.push_str(" LIMIT ? OFFSET ?");
            values.push(SqlValue::Integer(i64::try_from(limit).unwrap_or(i64::MAX)));
            values.push(SqlValue::Integer(i64::try_from(offset).unwrap_or(i64::MAX)));
        }
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(values), book_from_row)?;
        let books = rows.collect::<Result<Vec<_>, _>>()?;
        Ok((books, total))
    }

    pub fn locations(&self) -> rusqlite::Result<Vec<String>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT DISTINCT location FROM books
             WHERE location IS NOT NULL AND trim(location) <> ''
             ORDER BY location COLLATE NOCASE ASC",
        )?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        rows.collect()
    }

    /// All managed locations with the number of physical copies currently assigned to each.
    pub fn list_locations(&self) -> rusqlite::Result<Vec<Location>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT l.id, l.name,
                    (SELECT COUNT(*) FROM books b WHERE b.location = l.name)
             FROM locations l",
        )?;
        let mut locations = stmt
            .query_map([], |row| {
                Ok(Location {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    book_count: row.get(2)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        locations.sort_by(|a, b| {
            location_key(&a.name)
                .cmp(&location_key(&b.name))
                .then_with(|| a.name.cmp(&b.name))
        });
        Ok(locations)
    }

    /// Resolve a cleaned location name to the canonical stored spelling, case-insensitively.
    pub fn resolve_location_name(&self, cleaned: &str) -> rusqlite::Result<Option<String>> {
        let key = location_key(cleaned);
        self.lock()
            .query_row(
                "SELECT name FROM locations WHERE normalized_name = ?1",
                [key],
                |row| row.get(0),
            )
            .optional()
    }

    pub fn create_location(&self, cleaned: &str) -> rusqlite::Result<CreateLocationOutcome> {
        let conn = self.lock();
        let key = location_key(cleaned);
        if let Some(existing) = location_by_key_with(&conn, &key)? {
            return Ok(CreateLocationOutcome::Duplicate(existing));
        }
        conn.execute(
            "INSERT INTO locations (name, normalized_name) VALUES (?1, ?2)",
            params![cleaned, key],
        )?;
        let id = conn.last_insert_rowid();
        let location = get_location_with(&conn, id)?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
        Ok(CreateLocationOutcome::Created(location))
    }

    pub fn rename_location(
        &self,
        id: i64,
        cleaned: &str,
    ) -> rusqlite::Result<RenameLocationOutcome> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        let Some(current) = get_location_with(&tx, id)? else {
            return Ok(RenameLocationOutcome::NotFound);
        };
        let key = location_key(cleaned);
        if let Some(existing) = location_by_key_with(&tx, &key)? {
            if existing.id != id {
                return Ok(RenameLocationOutcome::Duplicate(existing));
            }
        }
        tx.execute(
            "UPDATE locations SET name = ?1, normalized_name = ?2 WHERE id = ?3",
            params![cleaned, key, id],
        )?;
        if current.name != cleaned {
            tx.execute(
                "UPDATE books SET location = ?1 WHERE location = ?2",
                params![cleaned, current.name],
            )?;
        }
        tx.commit()?;
        let updated = get_location_with(&conn, id)?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
        Ok(RenameLocationOutcome::Renamed(updated))
    }

    /// Delete a managed location and unassign any copies that were shelved there.
    pub fn delete_location(&self, id: i64) -> rusqlite::Result<bool> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        let Some(current) = get_location_with(&tx, id)? else {
            return Ok(false);
        };
        tx.execute(
            "UPDATE books SET location = NULL WHERE location = ?1",
            [&current.name],
        )?;
        tx.execute("DELETE FROM locations WHERE id = ?1", [id])?;
        tx.commit()?;
        Ok(true)
    }

    /// Update whitelisted columns for one book. Returns `None` when the id does not exist.
    pub fn update_book(
        &self,
        id: i64,
        updates: &[(&str, FieldValue)],
    ) -> rusqlite::Result<Option<Book>> {
        let conn = self.lock();
        if get_book_with(&conn, id)?.is_none() {
            return Ok(None);
        }
        if updates.is_empty() {
            return get_book_with(&conn, id);
        }
        let assignments = updates
            .iter()
            .map(|(column, _)| format!("{column} = ?"))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!("UPDATE books SET {assignments} WHERE id = ?");
        let mut values: Vec<SqlValue> = updates
            .iter()
            .map(|(_, value)| value.clone().into_sql())
            .collect();
        values.push(SqlValue::Integer(id));
        {
            let mut stmt = conn.prepare(&sql)?;
            stmt.execute(params_from_iter(values))?;
        }
        get_book_with(&conn, id)
    }

    pub fn delete_book(&self, id: i64) -> rusqlite::Result<bool> {
        let changed = self
            .lock()
            .execute("DELETE FROM books WHERE id = ?1", [id])?;
        Ok(changed > 0)
    }

    /// Complete catalog as UTF-8 CSV with a BOM (so Excel detects UTF-8 and diacritics).
    pub fn export_csv(&self) -> rusqlite::Result<String> {
        let books = self.list_books(None, None)?;
        Ok(books_to_csv(&books))
    }
}

fn migrate(conn: &mut Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS books (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            isbn13 TEXT NOT NULL,
            source_id TEXT,
            title TEXT NOT NULL,
            subtitle TEXT,
            authors TEXT NOT NULL DEFAULT '[]',
            publisher TEXT,
            published_year TEXT,
            language TEXT,
            pages INTEGER,
            rating REAL,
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
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            name TEXT NOT NULL,
            normalized_name TEXT NOT NULL UNIQUE
        );",
    )?;
    seed_locations_from_books(conn)
}

/// Move existing free-text book locations into the managed locations table and merge
/// case/whitespace variants onto one canonical spelling.
fn seed_locations_from_books(conn: &mut Connection) -> rusqlite::Result<()> {
    let tx = conn.transaction()?;
    let existing = {
        let mut stmt = tx.prepare("SELECT normalized_name, name FROM locations")?;
        stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?
    };
    let mut canonical_by_key: HashMap<String, String> = existing.into_iter().collect();

    let raw_locations = {
        let mut stmt = tx.prepare(
            "SELECT DISTINCT location FROM books
             WHERE location IS NOT NULL AND trim(location) <> ''
             ORDER BY location COLLATE NOCASE ASC, location ASC",
        )?;
        stmt.query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?
    };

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
                params![candidate, key],
            )?;
            canonical_by_key.insert(key, candidate.clone());
            candidate
        };
        for raw in raw_values {
            if raw != canonical {
                tx.execute(
                    "UPDATE books SET location = ?1 WHERE location = ?2",
                    params![canonical, raw],
                )?;
            }
        }
    }
    tx.commit()
}

fn get_location_with(conn: &Connection, id: i64) -> rusqlite::Result<Option<Location>> {
    conn.query_row(
        "SELECT l.id, l.name,
                (SELECT COUNT(*) FROM books b WHERE b.location = l.name)
         FROM locations l WHERE l.id = ?1",
        [id],
        |row| {
            Ok(Location {
                id: row.get(0)?,
                name: row.get(1)?,
                book_count: row.get(2)?,
            })
        },
    )
    .optional()
}

fn location_by_key_with(conn: &Connection, key: &str) -> rusqlite::Result<Option<Location>> {
    conn.query_row(
        "SELECT l.id, l.name,
                (SELECT COUNT(*) FROM books b WHERE b.location = l.name)
         FROM locations l WHERE l.normalized_name = ?1",
        [key],
        |row| {
            Ok(Location {
                id: row.get(0)?,
                name: row.get(1)?,
                book_count: row.get(2)?,
            })
        },
    )
    .optional()
}

fn insert_book_with(conn: &Connection, new: &NewBook) -> rusqlite::Result<Book> {
    let authors = encode_list(&new.authors);
    let genres = encode_optional_list(&new.genres);
    let created_at = now_iso8601();
    conn.execute(
        "INSERT INTO books (
            isbn13, source_id, title, subtitle, authors, publisher, published_year,
            language, pages, rating, genres, description, cover_url, source_url,
            location, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
        params![
            new.isbn13,
            new.source_id,
            new.title,
            new.subtitle,
            authors,
            new.publisher,
            new.published_year,
            new.language,
            new.pages.map(i64::from),
            new.rating,
            genres,
            new.description,
            new.cover_url,
            new.source_url,
            new.location,
            created_at,
        ],
    )?;
    let id = conn.last_insert_rowid();
    get_book_with(conn, id)?.ok_or(rusqlite::Error::QueryReturnedNoRows)
}

fn get_book_with(conn: &Connection, id: i64) -> rusqlite::Result<Option<Book>> {
    conn.query_row(
        "SELECT id, isbn13, source_id, title, subtitle, authors, publisher, published_year,
                language, pages, rating, genres, description, cover_url, source_url,
                location, created_at
         FROM books WHERE id = ?1",
        [id],
        book_from_row,
    )
    .optional()
}

fn book_from_row(row: &Row<'_>) -> rusqlite::Result<Book> {
    let authors_raw: String = row.get(5)?;
    let genres_raw: Option<String> = row.get(11)?;
    let pages: Option<i64> = row.get(9)?;
    Ok(Book {
        id: row.get(0)?,
        isbn13: row.get(1)?,
        source_id: row.get(2)?,
        title: row.get(3)?,
        subtitle: row.get(4)?,
        authors: decode_list(&authors_raw),
        publisher: row.get(6)?,
        published_year: row.get(7)?,
        language: row.get(8)?,
        pages: pages.and_then(|value| u32::try_from(value).ok()),
        rating: row.get(10)?,
        genres: genres_raw.map(|raw| decode_list(&raw)).unwrap_or_default(),
        description: row.get(12)?,
        cover_url: row.get(13)?,
        source_url: row.get(14)?,
        location: row.get(15)?,
        created_at: row.get(16)?,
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
        }
    }

    #[test]
    fn creates_schema_and_migrates_idempotently() {
        let db = Db::open_in_memory().unwrap();
        db.migrate().unwrap();
        db.migrate().unwrap();
        assert_eq!(db.list_books(None, None).unwrap().len(), 0);
        assert_eq!(db.locations().unwrap().len(), 0);
    }

    #[test]
    fn migration_seeds_and_merges_existing_free_text_locations() {
        let db = Db::open_in_memory().unwrap();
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
        let db = Db::open_in_memory().unwrap();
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
        let db = Db::open_in_memory().unwrap();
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
        let db = Db::open_in_memory().unwrap();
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
        let db = Db::open_in_memory().unwrap();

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

        let (first_page, total) = db
            .list_books_page(None, None, BookSort::Newest, Some(2), 0)
            .unwrap();
        assert_eq!(total, 3);
        assert_eq!(
            first_page.iter().map(|book| book.id).collect::<Vec<_>>(),
            [b.id, c.id]
        );
        let (second_page, total) = db
            .list_books_page(None, None, BookSort::Newest, Some(2), 2)
            .unwrap();
        assert_eq!(total, 3);
        assert_eq!(
            second_page.iter().map(|book| book.id).collect::<Vec<_>>(),
            [a.id]
        );
        let (filtered_page, filtered_total) = db
            .list_books_page(Some("fox"), None, BookSort::Newest, Some(1), 0)
            .unwrap();
        assert_eq!(filtered_total, 1);
        assert_eq!(filtered_page[0].id, b.id);

        // Sorting works independently of filtering and pagination.
        let (by_title, total) = db
            .list_books_page(None, None, BookSort::Title, None, 0)
            .unwrap();
        assert_eq!(total, 3);
        assert_eq!(
            by_title
                .iter()
                .map(|book| book.title.as_str())
                .collect::<Vec<_>>(),
            ["Fantastic Mr. Fox", "No Shelf", "Tajný život kníh"]
        );
        let (by_author, _) = db
            .list_books_page(None, None, BookSort::Author, None, 0)
            .unwrap();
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
        let (by_year, _) = db
            .list_books_page(None, None, BookSort::Year, None, 0)
            .unwrap();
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
        assert_eq!(by_isbn.len(), 1);
        assert_eq!(by_isbn[0].id, c.id);

        let by_location = db.list_books(None, Some("kitchen")).unwrap();
        assert_eq!(by_location.len(), 1);
        assert_eq!(by_location[0].id, a.id);

        let unassigned_books = db.list_books(None, Some(UNASSIGNED_FILTER)).unwrap();
        assert_eq!(unassigned_books.len(), 1);
        assert_eq!(unassigned_books[0].id, c.id);

        let combined = db.list_books(Some("fox"), Some("Living Room")).unwrap();
        assert_eq!(combined.len(), 1);
        assert_eq!(combined[0].id, b.id);

        let mut locs = db.locations().unwrap();
        locs.sort();
        assert_eq!(locs, ["Kitchen", "Living Room"]);
    }

    #[test]
    fn csv_export_has_bom_headers_escaping_and_diacritics() {
        let db = Db::open_in_memory().unwrap();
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
