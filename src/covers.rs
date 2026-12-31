//! Local copies of cover images, so the catalog keeps its covers when the metadata site is down or
//! removes them.
//!
//! Each cover is one file named after the book id and its cover URL. A background task downloads
//! whatever is missing, which covers new books, changed URLs and catalogs from older versions alike.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use reqwest::{StatusCode, Url};
use tokio::sync::Notify;

use crate::db::{Db, DbResult};
use crate::source::USER_AGENT;

const MAX_COVER_BYTES: usize = 10 << 20;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
/// Pause between downloads, the same pace as metadata requests.
const DOWNLOAD_INTERVAL: Duration = Duration::from_millis(1500);
const THROTTLED_PAUSE: Duration = Duration::from_secs(60);
/// How long to leave a cover alone after its download failed.
const RETRY_AFTER: Duration = Duration::from_secs(3600);

pub struct Cover {
    pub name: String,
    pub content_type: &'static str,
    pub bytes: Vec<u8>,
}

#[derive(Clone)]
pub struct Covers {
    dir: PathBuf,
    wake: Arc<Notify>,
}

impl Covers {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            wake: Arc::new(Notify::new()),
        }
    }

    /// Tell the background task that a book was added or changed.
    pub fn wake(&self) {
        self.wake.notify_one();
    }

    /// The saved cover, or `None` if it has not been downloaded.
    pub async fn load(&self, book_id: i64, url: &Url) -> Option<Cover> {
        let name = file_name(book_id, url);
        let bytes = tokio::fs::read(self.dir.join(&name)).await.ok()?;
        let content_type = image_type(&bytes)?;
        Some(Cover {
            name,
            content_type,
            bytes,
        })
    }

    /// Delete a book's saved covers, except the one for `current`.
    pub async fn prune(&self, book_id: i64, current: Option<&Url>) {
        if let Err(error) = self.try_prune(book_id, current).await {
            if error.kind() != io::ErrorKind::NotFound {
                eprintln!("[home-library] could not remove old covers of book {book_id}: {error}");
            }
        }
    }

    async fn try_prune(&self, book_id: i64, current: Option<&Url>) -> io::Result<()> {
        let prefix = format!("{book_id}-");
        let keep = current.map(|url| file_name(book_id, url));
        let mut entries = tokio::fs::read_dir(&self.dir).await?;
        while let Some(entry) = entries.next_entry().await? {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with(&prefix) && Some(name.as_ref()) != keep.as_deref() {
                tokio::fs::remove_file(entry.path()).await?;
            }
        }
        Ok(())
    }

    /// Download missing covers one at a time, forever.
    pub async fn run(self, db: Db) {
        if let Err(error) = tokio::fs::create_dir_all(&self.dir).await {
            eprintln!(
                "[home-library] covers are not saved: could not create {}: {error}",
                self.dir.display()
            );
            return;
        }
        let http = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .user_agent(USER_AGENT)
            .build()
            .expect("could not build HTTP client");
        let mut failed: HashMap<String, Instant> = HashMap::new();
        loop {
            failed.retain(|_, at| at.elapsed() < RETRY_AFTER);
            let missing = self
                .next_missing(&db, &failed)
                .await
                .unwrap_or_else(|error| {
                    eprintln!("[home-library] could not check for missing covers: {error}");
                    None
                });
            let Some((book_id, url)) = missing else {
                let _ = tokio::time::timeout(RETRY_AFTER, self.wake.notified()).await;
                continue;
            };
            if let Err(error) = self.download(&http, &db, book_id, &url).await {
                eprintln!("[home-library] could not save the cover of book {book_id}: {error}");
                failed.insert(file_name(book_id, &url), Instant::now());
            }
            tokio::time::sleep(DOWNLOAD_INTERVAL).await;
        }
    }

    async fn next_missing(
        &self,
        db: &Db,
        failed: &HashMap<String, Instant>,
    ) -> Result<Option<(i64, Url)>, Box<dyn std::error::Error + Send + Sync>> {
        let mut saved = HashSet::new();
        let mut entries = tokio::fs::read_dir(&self.dir).await?;
        while let Some(entry) = entries.next_entry().await? {
            saved.insert(entry.file_name().to_string_lossy().into_owned());
        }
        Ok(db.cover_urls()?.into_iter().find_map(|(book_id, raw)| {
            let url = http_url(&raw)?;
            let name = file_name(book_id, &url);
            (!saved.contains(&name) && !failed.contains_key(&name)).then_some((book_id, url))
        }))
    }

    async fn download(
        &self,
        http: &reqwest::Client,
        db: &Db,
        book_id: i64,
        url: &Url,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let mut response = http
            .get(url.clone())
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;
        if response.status() == StatusCode::TOO_MANY_REQUESTS {
            tokio::time::sleep(THROTTLED_PAUSE).await;
        }
        if !response.status().is_success() {
            return Err(format!("the site answered {}", response.status()).into());
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(reqwest::Error::without_url)?
        {
            if bytes.len() + chunk.len() > MAX_COVER_BYTES {
                return Err("the image is too large".into());
            }
            bytes.extend_from_slice(&chunk);
        }
        if image_type(&bytes).is_none() {
            return Err("the response is not a supported image".into());
        }

        // Rename into place, so that a crash never leaves half an image under the final name.
        let path = self.dir.join(file_name(book_id, url));
        let partial = path.with_extension("part");
        tokio::fs::write(&partial, &bytes).await?;
        tokio::fs::rename(&partial, &path).await?;

        // The book may have been deleted or given another cover during the download.
        let current = current_url(db, book_id)?;
        self.prune(book_id, current.as_ref()).await;
        Ok(())
    }
}

fn current_url(db: &Db, book_id: i64) -> DbResult<Option<Url>> {
    let book = db.get_book(book_id)?;
    Ok(book
        .and_then(|book| book.cover_url)
        .and_then(|url| http_url(&url)))
}

/// Parse a stored cover URL, accepting only `http` and `https`.
pub fn http_url(raw: &str) -> Option<Url> {
    Url::parse(raw)
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https"))
}

fn file_name(book_id: i64, url: &Url) -> String {
    // FNV-1a: the standard library's hasher may change between Rust versions.
    let hash = url.as_str().bytes().fold(0xcbf2_9ce4_8422_2325, |hash, b| {
        (hash ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("{book_id}-{hash:016x}")
}

/// Content type from the leading bytes. SVG is left out on purpose: it can contain scripts.
fn image_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\xff\xd8\xff") {
        Some("image/jpeg")
    } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(b"GIF8") {
        Some("image/gif")
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some("image/webp")
    } else if bytes.get(4..12) == Some(b"ftypavif") {
        Some("image/avif")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use axum::Router;
    use axum::routing::get;

    use super::*;
    use crate::db::{FieldValue, NewBook};

    pub const PNG: &[u8] = b"\x89PNG\r\n\x1a\nrest of the image";

    fn temp_covers() -> Covers {
        let name = format!("home-library-covers-{}", uuid::Uuid::new_v4());
        Covers::new(std::env::temp_dir().join(name))
    }

    async fn wait_for(covers: &Covers, book_id: i64, url: &Url) -> Cover {
        for _ in 0..100 {
            if let Some(cover) = covers.load(book_id, url).await {
                return cover;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("cover of book {book_id} was not saved");
    }

    #[tokio::test]
    async fn saves_existing_and_changed_covers_and_skips_non_images() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let site = Router::new()
            .route("/a.png", get(|| async { PNG }))
            .route("/b.png", get(|| async { PNG }))
            .route("/page", get(|| async { "<html>not an image</html>" }));
        tokio::spawn(async move { axum::serve(listener, site).await.unwrap() });

        let db = Db::open_in_memory().unwrap();
        let mut ids = Vec::new();
        for path in ["a.png", "page"] {
            let book = NewBook {
                isbn13: "9788055189376".into(),
                title: "Kniha".into(),
                cover_url: Some(format!("{base}/{path}")),
                ..NewBook::default()
            };
            ids.push(db.insert_book(&book).unwrap().id);
        }

        let covers = temp_covers();
        let task = tokio::spawn(covers.clone().run(db.clone()));
        let first = http_url(&format!("{base}/a.png")).unwrap();
        let cover = wait_for(&covers, ids[0], &first).await;
        assert_eq!(cover.content_type, "image/png");
        assert_eq!(cover.bytes, PNG);
        let page = http_url(&format!("{base}/page")).unwrap();
        assert!(covers.load(ids[1], &page).await.is_none());

        let second = http_url(&format!("{base}/b.png")).unwrap();
        let update = [("cover_url", FieldValue::Text(second.to_string()))];
        db.update_book(ids[0], &update).unwrap();
        covers.wake();
        wait_for(&covers, ids[0], &second).await;
        // The replaced file is pruned right after the new one appears.
        for _ in 0..100 {
            if covers.load(ids[0], &first).await.is_none() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(covers.load(ids[0], &first).await.is_none());

        task.abort();
        std::fs::remove_dir_all(&covers.dir).unwrap();
    }

    #[test]
    fn accepts_only_web_urls_and_raster_images() {
        assert!(http_url("https://example.test/a.jpg").is_some());
        assert!(http_url("file:///etc/passwd").is_none());
        assert!(http_url("cover.jpg").is_none());
        assert_eq!(image_type(b"\xff\xd8\xff\xe0"), Some("image/jpeg"));
        assert_eq!(image_type(b"RIFF\0\0\0\0WEBPVP8 "), Some("image/webp"));
        assert_eq!(image_type(b"<svg onload=alert(1)>"), None);
        assert_eq!(image_type(b""), None);
    }
}
