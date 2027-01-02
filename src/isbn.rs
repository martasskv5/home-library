//! ISBN-10 / ISBN-13 cleaning, validation and conversion, and the numbers of older books.

use std::sync::LazyLock;

use regex::Regex;

/// Czechoslovak publication number, e.g. "75-011-73", sometimes followed by a thematic group such as
/// "05" or "13/34".
static PUBLICATION_NUMBER: LazyLock<Regex> = LazyLock::new(|| {
    let hyphen = r"[\s\-\u{2010}-\u{2014}\u{2212}]*";
    let group = r"(?:\s+[0-9]{1,2}(?:/[0-9]{1,2})?)?";
    Regex::new(&format!(
        r"^\s*([0-9]{{2}}){hyphen}([0-9]{{3}}){hyphen}([0-9]{{2}}){group}\s*$"
    ))
    .unwrap()
});

/// Number given by this app to a book that has none, e.g. "HL-0001".
static OWN_NUMBER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*(?i:HL)[\s\-\u{2010}-\u{2014}\u{2212}]*([0-9]{1,9})\s*$").unwrap()
});

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IsbnError;

/// Strip hyphens and whitespace, validate an ISBN-10 or ISBN-13, and always return an ISBN-13.
///
/// The returned value contains digits only (13 characters) and is safe to store and index.
pub fn normalize_to_isbn13(raw: &str) -> Result<String, IsbnError> {
    let mut cleaned = String::new();
    for ch in raw.chars() {
        if ch.is_whitespace() || is_hyphen(ch) {
            continue;
        }
        if ch.is_ascii_digit() {
            cleaned.push(ch);
        } else if ch == 'X' || ch == 'x' {
            cleaned.push('X');
        } else {
            return Err(IsbnError);
        }
    }

    match cleaned.len() {
        10 if is_valid_isbn10(&cleaned) => isbn10_to_13(&cleaned).ok_or(IsbnError),
        13 if is_valid_isbn13(&cleaned) => Ok(cleaned),
        _ => Err(IsbnError),
    }
}

/// An ISBN given by a metadata source as an ISBN-13. Some sources shorten an ISBN-13 to ten digits by just
/// dropping the 978, which leaves an ISBN-10 with a wrong check digit.
pub fn isbn13_from_source(raw: &str) -> Option<String> {
    normalize_to_isbn13(raw).ok().or_else(|| {
        let digits: String = raw.chars().filter(char::is_ascii_digit).collect();
        let isbn13 = format!("978{digits}");
        (digits.len() == 10 && is_valid_isbn13(&isbn13)).then_some(isbn13)
    })
}

/// Whether an ISBN given by a metadata source is this one.
pub fn is_same_isbn(raw: &str, isbn13: &str) -> bool {
    isbn13_from_source(raw).as_deref() == Some(isbn13)
}

/// Canonical form (`75-011-73`) of the number Czechoslovak publishers printed in books before they used
/// ISBNs: publisher, serial number and year. It has no check digit.
pub fn normalize_publication_number(raw: &str) -> Option<String> {
    let parts = PUBLICATION_NUMBER.captures(raw)?;
    Some(format!("{}-{}-{}", &parts[1], &parts[2], &parts[3]))
}

/// The serial number of a number made by `own_number`, however it is written.
pub fn parse_own_number(raw: &str) -> Option<u32> {
    let serial = OWN_NUMBER.captures(raw)?[1].parse().ok()?;
    (serial > 0).then_some(serial)
}

/// A number for a book that has none. Its letters keep it apart from ISBNs and publication numbers.
pub fn own_number(serial: u32) -> String {
    format!("HL-{serial:04}")
}

/// What identifies a book in the catalog: an ISBN-13, the publication number of an older book, or this
/// app's own number.
pub fn normalize_book_number(raw: &str) -> Result<String, IsbnError> {
    normalize_to_isbn13(raw).or_else(|error| {
        normalize_publication_number(raw)
            .or_else(|| parse_own_number(raw).map(own_number))
            .ok_or(error)
    })
}

fn is_hyphen(ch: char) -> bool {
    matches!(
        ch,
        '-' | '\u{2010}' | '\u{2011}' | '\u{2012}' | '\u{2013}' | '\u{2014}' | '\u{2212}'
    )
}

pub fn is_valid_isbn10(value: &str) -> bool {
    if value.len() != 10 {
        return false;
    }
    let mut sum = 0u32;
    for (index, ch) in value.chars().enumerate() {
        let digit = match ch {
            '0'..='9' => ch as u32 - '0' as u32,
            'X' if index == 9 => 10,
            _ => return false,
        };
        sum += (10 - index as u32) * digit;
    }
    sum % 11 == 0
}

pub fn is_valid_isbn13(value: &str) -> bool {
    if value.len() != 13 || !value.chars().all(|ch| ch.is_ascii_digit()) {
        return false;
    }
    if !(value.starts_with("978") || value.starts_with("979")) {
        return false;
    }
    isbn13_check_digit(&value[..12]).is_some_and(|check| value.as_bytes()[12] == b'0' + check)
}

/// Convert a valid ISBN-10 to its canonical 978-prefixed ISBN-13.
pub fn isbn10_to_13(value: &str) -> Option<String> {
    if !is_valid_isbn10(value) {
        return None;
    }
    let mut base = String::from("978");
    base.push_str(&value[..9]);
    let check = isbn13_check_digit(&base)?;
    base.push(char::from(b'0' + check));
    Some(base)
}

fn isbn13_check_digit(first_twelve: &str) -> Option<u8> {
    if first_twelve.len() != 12 || !first_twelve.chars().all(|ch| ch.is_ascii_digit()) {
        return None;
    }
    let sum: u32 = first_twelve
        .bytes()
        .enumerate()
        .map(|(index, byte)| {
            let digit = u32::from(byte - b'0');
            if index % 2 == 0 { digit } else { digit * 3 }
        })
        .sum();
    Some(((10 - (sum % 10)) % 10) as u8)
}

/// Czech and Slovak publishers share the ISBN registration group 80 (978-80-...).
/// Other ISBNs are eligible for the Open Library fallback when databazeknih.cz has no match.
pub fn is_czech_slovak(isbn13: &str) -> bool {
    isbn13.starts_with("97880")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_hyphens_and_spaces_and_keeps_isbn13() {
        assert_eq!(
            normalize_to_isbn13(" 978-80-551-8937-6 ").unwrap(),
            "9788055189376"
        );
        assert_eq!(
            normalize_to_isbn13("978\u{2013}80\u{2014}551 8937 6").unwrap(),
            "9788055189376"
        );
    }

    #[test]
    fn converts_isbn10_to_isbn13() {
        assert_eq!(
            normalize_to_isbn13("0-14-032872-6").unwrap(),
            "9780140328721"
        );
        assert_eq!(
            normalize_to_isbn13("0-8044-2957-X").unwrap(),
            "9780804429573"
        );
    }

    #[test]
    fn rejects_bad_checksums_lengths_and_characters() {
        assert_eq!(normalize_to_isbn13(""), Err(IsbnError));
        assert_eq!(normalize_to_isbn13("9788055189377"), Err(IsbnError));
        assert_eq!(normalize_to_isbn13("978805518937"), Err(IsbnError));
        assert_eq!(normalize_to_isbn13("978805518937A"), Err(IsbnError));
        assert_eq!(normalize_to_isbn13("0-8044-2957-9"), Err(IsbnError));
        assert_eq!(normalize_to_isbn13("1234567890123"), Err(IsbnError));
    }

    #[test]
    fn accepts_publication_numbers_of_older_books() {
        for raw in [
            "75-011-73",
            "7501173",
            " 75 011 73 ",
            "75\u{2013}011\u{2013}73 05",
            "75-011-73 13/34",
        ] {
            assert_eq!(normalize_book_number(raw).unwrap(), "75-011-73", "{raw}");
        }
        assert_eq!(
            normalize_book_number("80-85927-48-9").unwrap(),
            "9788085927481"
        );
        for raw in [
            "",
            "75-011-7",
            "75-011-731",
            "750-11-73",
            "75-011-73 1234",
            "80-85927-48-8",
            "x75-011-73",
        ] {
            assert!(normalize_book_number(raw).is_err(), "{raw}");
        }
        assert!(normalize_to_isbn13("75-011-73").is_err());
    }

    #[test]
    fn own_numbers_have_one_form() {
        for raw in ["HL-0012", "hl 12", " HL12 ", "HL\u{2013}00012"] {
            assert_eq!(normalize_book_number(raw).unwrap(), "HL-0012", "{raw}");
        }
        assert_eq!(normalize_book_number("HL-12345").unwrap(), "HL-12345");
        for raw in ["HL", "HL-0", "HL-1a", "XHL-1", "HL-1234567890"] {
            assert!(normalize_book_number(raw).is_err(), "{raw}");
        }
    }

    #[test]
    fn recognises_an_isbn_in_the_forms_that_sources_use() {
        let isbn = "9788055113616";
        for same in [isbn, "978-80-551-1361-6", "80-551-1361-0", "8055113616"] {
            assert!(is_same_isbn(same, isbn), "{same}");
        }
        for other in [
            "",
            "8055113753",
            "8055113617",
            "9788055113753",
            "80-85927-48-9",
        ] {
            assert!(!is_same_isbn(other, isbn), "{other}");
        }
    }

    #[test]
    fn identifies_czech_and_slovak_isbns() {
        assert!(is_czech_slovak("9788055189376"));
        assert!(is_czech_slovak("9788072030000"));
        assert!(!is_czech_slovak("9780140328721"));
    }
}
