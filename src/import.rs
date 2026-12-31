//! Reads books from CSV: files from the app's own export, also after editing them in a spreadsheet.

use std::collections::HashMap;

use serde::Serialize;

use crate::db::{NewBook, clean_location_name};
use crate::isbn::normalize_book_number;

#[derive(Debug, PartialEq)]
pub enum CsvError {
    NotUtf8,
    MissingColumns,
}

/// A row that was left out, with the reason as a stable code.
#[derive(Debug, PartialEq, Serialize)]
pub struct RowError {
    /// Row number as a spreadsheet shows it; the header is row 1.
    pub row: usize,
    pub code: &'static str,
    pub value: String,
}

pub fn parse_books(bytes: &[u8]) -> Result<(Vec<NewBook>, Vec<RowError>), CsvError> {
    let text = std::str::from_utf8(bytes).map_err(|_| CsvError::NotUtf8)?;
    let text = text.trim_start_matches('\u{feff}');
    let mut reader = csv::ReaderBuilder::new()
        .delimiter(delimiter(text))
        .flexible(true)
        .from_reader(text.as_bytes());

    let mut columns = HashMap::new();
    let headers = reader.headers().map_err(|_| CsvError::MissingColumns)?;
    for (index, header) in headers.iter().enumerate() {
        if let Some(column) = column(header) {
            columns.entry(column).or_insert(index);
        }
    }
    if !columns.contains_key("isbn13") || !columns.contains_key("title") {
        return Err(CsvError::MissingColumns);
    }

    let mut books = Vec::new();
    let mut errors = Vec::new();
    for (index, record) in reader.records().enumerate() {
        // The text is valid UTF-8 and rows may differ in length, so nothing else can go wrong.
        let Ok(record) = record else { continue };
        if record.iter().all(|field| field.trim().is_empty()) {
            continue;
        }
        let field = |column: &str| {
            let value = columns.get(column).and_then(|index| record.get(*index));
            value.map(str::trim).filter(|value| !value.is_empty())
        };
        match parse_row(field) {
            Ok(book) => books.push(book),
            Err((code, value)) => errors.push(RowError {
                row: index + 2,
                code,
                value,
            }),
        }
    }
    Ok((books, errors))
}

fn parse_row<'a>(
    field: impl Fn(&str) -> Option<&'a str>,
) -> Result<NewBook, (&'static str, String)> {
    let text = |column| field(column).map(str::to_string);
    let raw_isbn = field("isbn13").unwrap_or_default();
    let isbn13 = normalize_book_number(raw_isbn).map_err(|_| ("invalid_isbn", raw_isbn.into()))?;
    let title = text("title").ok_or_else(|| ("missing_title", isbn13.clone()))?;
    let pages = field("pages")
        .map(|raw| match raw.parse() {
            Ok(pages) if pages > 0 => Ok(pages),
            _ => Err(("invalid_pages", raw.to_string())),
        })
        .transpose()?;
    let rating = field("rating")
        // Spreadsheets in many locales, Slovak included, write a decimal comma.
        .map(|raw| match raw.replace(',', ".").parse() {
            Ok(rating) if (0.0..=5.0).contains(&rating) => Ok(rating),
            _ => Err(("invalid_rating", raw.to_string())),
        })
        .transpose()?;
    let location = field("location")
        .map(|raw| clean_location_name(raw).map_err(|_| ("invalid_location", raw.to_string())))
        .transpose()?;
    Ok(NewBook {
        isbn13,
        source_id: text("source_id"),
        title,
        subtitle: text("subtitle"),
        authors: list(field("authors")),
        publisher: text("publisher"),
        published_year: text("published_year"),
        language: text("language"),
        pages,
        rating,
        genres: list(field("genres")),
        description: text("description"),
        cover_url: text("cover_url"),
        source_url: text("source_url"),
        location,
        created_at: text("created_at").filter(|value| is_timestamp(value)),
    })
}

/// Only semicolons separate entries: names like "Tolkien, J. R. R." contain commas.
fn list(value: Option<&str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for part in value.unwrap_or_default().split(';').map(str::trim) {
        if !part.is_empty() && !out.iter().any(|existing| existing == part) {
            out.push(part.to_string());
        }
    }
    out
}

/// Spreadsheets save with a semicolon in locales that use a decimal comma.
fn delimiter(text: &str) -> u8 {
    let header = text.lines().next().unwrap_or_default();
    let count = |delimiter: &u8| header.bytes().filter(|byte| byte == delimiter).count();
    [b'\t', b';', b',']
        .into_iter()
        .max_by_key(count)
        .unwrap_or(b',')
}

fn column(header: &str) -> Option<&'static str> {
    let key: String = header
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect();
    Some(match key.as_str() {
        "isbn13" | "isbn" => "isbn13",
        "sourceid" => "source_id",
        "title" => "title",
        "subtitle" => "subtitle",
        "authors" | "author" => "authors",
        "publisher" => "publisher",
        "publishedyear" | "year" => "published_year",
        "language" => "language",
        "pages" => "pages",
        "rating" => "rating",
        "genres" | "genre" => "genres",
        "description" => "description",
        "coverurl" => "cover_url",
        "sourceurl" => "source_url",
        "location" => "location",
        "createdat" => "created_at",
        _ => return None,
    })
}

/// Exactly the stored form, `2026-12-28T13:00:00Z`, because books are sorted by it as text.
fn is_timestamp(value: &str) -> bool {
    value.len() == 20
        && value
            .bytes()
            .zip(b"0000-00-00T00:00:00Z")
            .all(|(byte, shape)| match shape {
                b'0' => byte.is_ascii_digit(),
                _ => byte == *shape,
            })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_semicolon_files_with_decimal_commas_and_reports_bad_rows() {
        let csv = "\u{feff}ISBN;Title;Author;Rating;Pages;Location;created_at;whatever\r\n\
            978-80-551-8937-6;\"Tajný; \"\"život\"\"\nkníh\";Tolkien, J. R. R.; 4,15 ;240;  Obývacia   izba ;yesterday;x\r\n\
            9,78806E+12;Pokazené;;;;;;\r\n\
            ;;;;;;;\r\n\
            9788055189376;;;;;;;\r\n\
            9788055189376;Hodnotenie;;8;;;;\r\n\
            9788055189376;Strany;;;0;;;\r\n\
            9788055189376;Krátky\r\n";
        let (books, errors) = parse_books(csv.as_bytes()).unwrap();
        assert_eq!(books.len(), 2);
        assert_eq!(books[0].isbn13, "9788055189376");
        assert_eq!(books[0].title, "Tajný; \"život\"\nkníh");
        assert_eq!(books[0].authors, ["Tolkien, J. R. R."]);
        assert_eq!(books[0].rating, Some(4.15));
        assert_eq!(books[0].location.as_deref(), Some("Obývacia izba"));
        assert_eq!(books[0].created_at, None);
        assert_eq!(books[1].title, "Krátky");
        let reported: Vec<_> = errors.iter().map(|error| (error.row, error.code)).collect();
        assert_eq!(
            reported,
            [
                (3, "invalid_isbn"),
                (5, "missing_title"),
                (6, "invalid_rating"),
                (7, "invalid_pages")
            ]
        );
    }

    #[test]
    fn rejects_other_encodings_and_files_without_the_required_columns() {
        let windows_1250 = b"isbn13,title\n9788055189376,Tajn\xfd";
        assert_eq!(parse_books(windows_1250).unwrap_err(), CsvError::NotUtf8);
        for text in ["", "title,authors\nKniha,Autor", "<html></html>"] {
            let error = parse_books(text.as_bytes()).unwrap_err();
            assert_eq!(error, CsvError::MissingColumns);
        }
    }
}
