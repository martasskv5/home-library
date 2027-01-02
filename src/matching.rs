//! Finding a saved book among search results by its title. The result is only ever a suggestion: the
//! user decides whether it is the book.

use serde::Serialize;

/// Titles less alike than this are not suggested.
const MIN_SIMILARITY: f64 = 0.7;
/// Titles less alike than this are taken for different books, even if their ISBN is the same.
const SAME_BOOK_SIMILARITY: f64 = 0.5;
const MAX_CANDIDATES: usize = 6;

/// What the user entered about a book.
#[derive(Debug, Clone, Default)]
pub struct WantedBook {
    pub title: String,
    pub authors: Vec<String>,
    pub publisher: Option<String>,
    pub published_year: Option<String>,
}

/// A book in the search results of a site. Its page has the rest.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Candidate {
    pub title: String,
    pub subtitle: Option<String>,
    pub authors: Vec<String>,
    pub publisher: Option<String>,
    pub published_year: Option<String>,
    pub cover_url: Option<String>,
    pub source_url: Option<String>,
    pub source: String,
}

impl WantedBook {
    /// What to search for, the most specific first.
    pub fn search_terms(&self) -> Vec<&str> {
        let title = self.title.trim();
        let main = main_title(title);
        let mut terms = vec![title];
        if main != title {
            terms.push(main);
        }
        terms.retain(|term| !term.is_empty());
        terms
    }

    fn score(&self, candidate: &Candidate) -> f64 {
        let mut score = title_similarity(
            &self.title,
            &candidate.title,
            candidate.subtitle.as_deref().unwrap_or_default(),
        );
        if !self.authors.is_empty() && !candidate.authors.is_empty() {
            let same = self.authors.iter().any(|a| {
                let surname = words(a).pop();
                candidate.authors.iter().any(|b| {
                    matches!((&surname, words(b).pop()), (Some(a), Some(b)) if same_word(a, &b))
                })
            });
            score += if same { 0.2 } else { -0.2 };
        }
        if let (Some(a), Some(b)) = (&self.published_year, &candidate.published_year) {
            score += if a.trim() == b.trim() { 0.1 } else { 0.0 };
        }
        if let (Some(a), Some(b)) = (&self.publisher, &candidate.publisher) {
            score += if similarity(a, b) >= MIN_SIMILARITY {
                0.05
            } else {
                0.0
            };
        }
        score
    }
}

/// The results with a similar title, the best first. Author, year and publisher decide the order.
pub fn best_candidates(wanted: &WantedBook, results: Vec<Candidate>) -> Vec<Candidate> {
    let mut scored: Vec<_> = results
        .into_iter()
        .filter(|book| {
            let subtitle = book.subtitle.as_deref().unwrap_or_default();
            title_similarity(&wanted.title, &book.title, subtitle) >= MIN_SIMILARITY
        })
        .map(|book| (wanted.score(&book), book))
        .collect();
    scored.sort_by(|(a, _), (b, _)| b.total_cmp(a));
    scored.truncate(MAX_CANDIDATES);
    scored.into_iter().map(|(_, book)| book).collect()
}

pub fn could_be_same_book(saved_title: &str, title: &str, subtitle: Option<&str>) -> bool {
    title_similarity(saved_title, title, subtitle.unwrap_or_default()) >= SAME_BOOK_SIMILARITY
}

/// From 0 to 1. Subtitles are often left out or written differently, so the main titles count too.
fn title_similarity(wanted: &str, title: &str, subtitle: &str) -> f64 {
    let whole = similarity(wanted, title).max(similarity(wanted, &format!("{title} {subtitle}")));
    whole.max(0.9 * similarity(main_title(wanted), main_title(title)))
}

/// "Duna: Spasitel" -> "Duna"
fn main_title(title: &str) -> &str {
    let end = [" - ", " \u{2013} ", ": ", " / ", " ("]
        .iter()
        .filter_map(|separator| title.find(separator))
        .min()
        .unwrap_or(title.len());
    title[..end].trim()
}

/// How much of both texts are the same words, weighted by their length.
fn similarity(a: &str, b: &str) -> f64 {
    let (a, b) = (words(a), words(b));
    let common = |from: &[String], to: &[String]| {
        let len = |word: &String| word.chars().count() as f64;
        let total: f64 = from.iter().map(len).sum();
        let found: f64 = from
            .iter()
            .filter(|word| to.iter().any(|other| same_word(word, other)))
            .map(len)
            .sum();
        if total > 0.0 { found / total } else { 0.0 }
    };
    let (in_b, in_a) = (common(&a, &b), common(&b, &a));
    if in_a + in_b > 0.0 {
        2.0 * in_a * in_b / (in_a + in_b)
    } else {
        0.0
    }
}

/// Allows for typing mistakes and the differences between Czech and Slovak ("kuchyně", "kuchyňa").
fn same_word(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    if a.chars().chain(b.chars()).any(|ch| ch.is_ascii_digit()) {
        return false;
    }
    let longer = a.chars().count().max(b.chars().count());
    edit_distance(a, b) * 10 <= longer * 3
}

fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ch) in a.chars().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, other) in b.iter().enumerate() {
            let substituted = diagonal + usize::from(ch != *other);
            diagonal = row[j + 1];
            row[j + 1] = substituted.min(diagonal + 1).min(row[j] + 1);
        }
    }
    row[b.len()]
}

/// Lowercase words without diacritics and punctuation.
fn words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(|word| word.chars().map(without_diacritics).collect())
        .collect()
}

fn without_diacritics(ch: char) -> char {
    match ch {
        'á' | 'ä' | 'à' | 'â' | 'ă' | 'ą' => 'a',
        'č' | 'ç' | 'ć' => 'c',
        'ď' => 'd',
        'é' | 'ě' | 'è' | 'ê' | 'ë' | 'ę' => 'e',
        'í' | 'î' | 'ï' => 'i',
        'ĺ' | 'ľ' | 'ł' => 'l',
        'ň' | 'ñ' | 'ń' => 'n',
        'ó' | 'ô' | 'ö' | 'ő' => 'o',
        'ŕ' | 'ř' => 'r',
        'š' | 'ś' => 's',
        'ť' => 't',
        'ú' | 'ů' | 'ü' | 'ű' => 'u',
        'ý' => 'y',
        'ž' | 'ź' | 'ż' => 'z',
        _ => ch,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(wanted: &WantedBook, titles: &[&str]) -> Vec<String> {
        let results = titles
            .iter()
            .map(|title| Candidate {
                title: title.to_string(),
                ..Candidate::default()
            })
            .collect();
        best_candidates(wanted, results)
            .into_iter()
            .map(|book| book.title)
            .collect()
    }

    fn titled(title: &str) -> WantedBook {
        WantedBook {
            title: title.into(),
            ..WantedBook::default()
        }
    }

    /// Titles and results as the sites gave them.
    #[test]
    fn suggests_similar_titles_only() {
        assert_eq!(
            found(
                &titled("Paulus vs Ihnačák"),
                &[
                    "Paulus: Trauma od Stalingradu",
                    "Paulus vs. Ihnačák / Ihnačák vs. Paulus",
                    "Sladkost života",
                ]
            ),
            ["Paulus vs. Ihnačák / Ihnačák vs. Paulus"]
        );
        assert_eq!(
            found(
                &titled("Čínská domácí kuchyně - obrazová kuchařka"),
                &[
                    "Čínská kočka a jiné pohádky",
                    "Čínská domácí kuchyně: Polévky, maso, zelenina",
                ]
            ),
            ["Čínská domácí kuchyně: Polévky, maso, zelenina"]
        );
        // Typing mistakes, missing diacritics and the other language.
        for typed in ["Tradicna a moderná kuchzňa", "Tradiční a moderní kuchyně"] {
            assert_eq!(
                found(&titled(typed), &["Tradičná a moderná kuchyňa"]).len(),
                1
            );
        }
        for (typed, other) in [
            ("Jarný receptár", "Lulus - Receptár"),
            ("Lidl cukráreň", "Cukráreň v Paríži"),
            ("Mrazene maskrty", "Mrazení"),
            ("Recepty 36", "Recepty zo života 37"),
            ("Jarný receptár", ""),
            ("...", "Čokoľvek"),
        ] {
            assert!(found(&titled(typed), &[other]).is_empty(), "{typed}");
        }
    }

    #[test]
    fn what_the_user_entered_decides_between_similar_titles() {
        let wanted = WantedBook {
            authors: vec!["Novák Ján".into(), "Jozef Kováč".into()],
            published_year: Some("1988".into()),
            ..titled("Kuchárka")
        };
        let book = |author: &str, year: &str| Candidate {
            title: "Kuchárka".into(),
            authors: vec![author.into()],
            published_year: Some(year.into()),
            ..Candidate::default()
        };
        let results = vec![
            book("Eva Malá", "1988"),
            book("Jozef Kovac", "1990"),
            book("Jozef Kováč", "1988"),
        ];
        let order = best_candidates(&wanted, results.clone());
        assert_eq!(
            order,
            [results[2].clone(), results[1].clone(), results[0].clone()]
        );
    }

    #[test]
    fn searches_for_the_main_title_too() {
        let wanted = titled(" Najlepšie recepty sveta - kurča na panvici ");
        assert_eq!(
            wanted.search_terms(),
            [
                "Najlepšie recepty sveta - kurča na panvici",
                "Najlepšie recepty sveta"
            ]
        );
        assert_eq!(titled("Duna").search_terms(), ["Duna"]);
    }

    #[test]
    fn tells_a_different_book_under_the_same_number() {
        assert!(could_be_same_book(
            "Tajny zivot knih",
            "Tajný život kníh",
            None
        ));
        assert!(could_be_same_book("Duna", "Duna", Some("Spasitel")));
        assert!(!could_be_same_book("Jarný receptár", "Vojna a mier", None));
    }
}
