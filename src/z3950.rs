//! Minimal Z39.50 client, the library search protocol: finds MARC 21 records by ISBN.
//!
//! Messages are BER-encoded. Only what one search needs is implemented: Init, Search and Present.

use std::fmt;
use std::str::FromStr;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// For the whole conversation, so that an unreachable library does not hold a lookup up.
const TIMEOUT: Duration = Duration::from_secs(4);
const MAX_RESPONSE_BYTES: usize = 2 << 20;
/// A union catalogue may have several records of one book.
const MAX_RECORDS: i64 = 5;
const MAX_DEPTH: usize = 32;

/// Object identifiers in BER: the Bib-1 attribute set and the MARC 21 record syntax.
const BIB1: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x13, 3, 1];
const MARC21: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x13, 5, 10];

#[derive(Debug, Clone, PartialEq)]
pub struct Server {
    host: String,
    port: u16,
    pub database: String,
}

impl FromStr for Server {
    type Err = String;

    /// `host:port/database`
    fn from_str(raw: &str) -> Result<Self, String> {
        let parse = || {
            let (address, database) = raw.trim().split_once('/')?;
            let (host, port) = address.split_once(':')?;
            let port = port.parse().ok()?;
            (!host.is_empty() && !database.is_empty()).then(|| Self {
                host: host.into(),
                port,
                database: database.into(),
            })
        };
        parse().ok_or_else(|| format!("\"{raw}\" is not host:port/database"))
    }
}

impl fmt::Display for Server {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}/{}", self.host, self.port, self.database)
    }
}

/// The raw MARC records with this ISBN.
pub async fn find_by_isbn(server: &Server, isbn13: &str) -> Result<Vec<Vec<u8>>, String> {
    tokio::time::timeout(TIMEOUT, search(server, isbn13))
        .await
        .map_err(|_| "timed out".to_string())?
}

async fn search(server: &Server, isbn13: &str) -> Result<Vec<Vec<u8>>, String> {
    let mut stream = TcpStream::connect((server.host.as_str(), server.port))
        .await
        .map_err(|error| error.to_string())?;

    let response = exchange(&mut stream, &init_request()).await?;
    if response.field(12).and_then(Element::int) == Some(0) {
        return Err("the server refused the connection".into());
    }
    let response = exchange(&mut stream, &search_request(&server.database, isbn13)).await?;
    if response.field(22).and_then(Element::int) == Some(0) {
        return Err("the server refused the search".into());
    }
    let hits = response
        .field(23)
        .and_then(Element::int)
        .ok_or("unexpected search response")?;
    if hits <= 0 {
        return Ok(Vec::new());
    }
    let response = exchange(&mut stream, &present_request(hits.min(MAX_RECORDS))).await?;
    let mut records = Vec::new();
    response.collect_marc(&mut records);
    if records.is_empty() {
        return Err("the server sent no MARC records".into());
    }
    Ok(records)
}

async fn exchange(stream: &mut TcpStream, request: &[u8]) -> Result<Element, String> {
    let failed = |error: std::io::Error| error.to_string();
    stream.write_all(request).await.map_err(failed)?;
    let mut data = Vec::new();
    loop {
        if stream.read_buf(&mut data).await.map_err(failed)? == 0 {
            return Err("the server closed the connection".into());
        }
        match read_element(&data, 0) {
            Ok((element, _)) => return Ok(element),
            Err(BerError::Incomplete) if data.len() <= MAX_RESPONSE_BYTES => {}
            Err(BerError::Incomplete) => return Err("the response is too large".into()),
            Err(BerError::Malformed) => return Err("the response is malformed".into()),
        }
    }
}

/* Requests. The tag numbers are those of the Z39.50 standard. */

fn init_request() -> Vec<u8> {
    let size = integer(1 << 20);
    let parts = [
        context(3, &[0, 0xe0]), // protocol versions 1-3
        context(4, &[0, 0xe0]), // options: search, present
        context(5, &size),      // preferred message size
        context(6, &size),      // largest record size
        context(111, b"home-library"),
        context(112, env!("CARGO_PKG_VERSION").as_bytes()),
    ];
    constructed(20, &parts)
}

fn search_request(database: &str, isbn13: &str) -> Vec<u8> {
    let use_isbn = [context(120, &integer(1)), context(121, &integer(7))];
    let attributes = constructed(44, &[tagged(0x30, &use_isbn.concat())]);
    let term = constructed(102, &[attributes, context(45, isbn13.as_bytes())]);
    let query = constructed(1, &[tagged(0x06, BIB1), constructed(0, &[term])]);
    let parts = [
        // Records are asked for separately: small set 0, large set 1, medium set 0.
        context(13, &integer(0)),
        context(14, &integer(1)),
        context(15, &integer(0)),
        context(16, &[0xff]), // replace the previous result
        context(17, b"default"),
        constructed(18, &[context(105, database.as_bytes())]),
        constructed(21, &[query]),
    ];
    constructed(22, &parts)
}

fn present_request(count: i64) -> Vec<u8> {
    let parts = [
        context(31, b"default"),
        context(30, &integer(1)), // from the first one
        context(29, &integer(count)),
        constructed(19, &[context(0, b"F")]), // full records
        context(104, MARC21),
    ];
    constructed(24, &parts)
}

fn context(tag: u32, content: &[u8]) -> Vec<u8> {
    element(0x80, tag, content)
}

fn constructed(tag: u32, parts: &[Vec<u8>]) -> Vec<u8> {
    element(0xa0, tag, &parts.concat())
}

fn element(class: u8, tag: u32, content: &[u8]) -> Vec<u8> {
    if tag < 31 {
        return tagged(class | tag as u8, content);
    }
    // All tags in use fit into 7 bits.
    let mut out = vec![class | 31];
    out.extend(tagged(tag as u8, content));
    out
}

fn tagged(identifier: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![identifier];
    if content.len() < 128 {
        out.push(content.len() as u8);
    } else {
        out.push(0x82);
        out.extend((content.len() as u16).to_be_bytes());
    }
    out.extend(content);
    out
}

fn integer(value: i64) -> Vec<u8> {
    let bytes = value.to_be_bytes();
    // Shortest form that still has a clear sign bit; no request has a negative number.
    let skip = bytes.iter().take_while(|byte| **byte == 0).count();
    let start = if bytes.get(skip).is_none_or(|byte| *byte >= 0x80) {
        skip - 1
    } else {
        skip
    };
    bytes[start..].to_vec()
}

/* Responses */

#[derive(Debug, PartialEq)]
enum BerError {
    Incomplete,
    Malformed,
}

struct Element {
    tag: u32,
    content: Content,
}

enum Content {
    Bytes(Vec<u8>),
    Elements(Vec<Element>),
}

impl Element {
    fn field(&self, tag: u32) -> Option<&Element> {
        match &self.content {
            Content::Elements(elements) => elements.iter().find(|element| element.tag == tag),
            Content::Bytes(_) => None,
        }
    }

    fn int(&self) -> Option<i64> {
        match &self.content {
            Content::Bytes(bytes) if (1..=8).contains(&bytes.len()) => {
                let start = if bytes[0] >= 0x80 { -1 } else { 0 };
                let value = bytes
                    .iter()
                    .fold(start, |value, byte| (value << 8) | i64::from(*byte));
                Some(value)
            }
            _ => None,
        }
    }

    /// Every string that is a MARC record, wherever the server put it.
    fn collect_marc(self, out: &mut Vec<Vec<u8>>) {
        match self.content {
            Content::Elements(elements) => {
                for element in elements {
                    element.collect_marc(out);
                }
            }
            // A record starts with its length in five digits.
            Content::Bytes(bytes) => {
                let length = bytes.get(..5).and_then(|b| std::str::from_utf8(b).ok());
                if length.and_then(|length| length.parse().ok()) == Some(bytes.len()) {
                    out.push(bytes);
                }
            }
        }
    }
}

/// The element at the start of `data` and its encoded length.
fn read_element(data: &[u8], depth: usize) -> Result<(Element, usize), BerError> {
    if depth > MAX_DEPTH {
        return Err(BerError::Malformed);
    }
    let mut position = 0;
    let mut next = || {
        let byte = data.get(position).copied().ok_or(BerError::Incomplete);
        position += 1;
        byte
    };

    let identifier = next()?;
    let mut tag = u32::from(identifier & 31);
    if tag == 31 {
        tag = 0;
        loop {
            let byte = next()?;
            if tag > u32::MAX >> 7 {
                return Err(BerError::Malformed);
            }
            tag = (tag << 7) | u32::from(byte & 127);
            if byte < 128 {
                break;
            }
        }
    }
    let is_constructed = identifier & 0x20 != 0;
    let first = next()?;
    let length = match first {
        0..128 => Some(usize::from(first)),
        128 if is_constructed => None, // ends with two zero bytes
        129..=132 => {
            let mut length = 0;
            for _ in 128..first {
                length = (length << 8) | usize::from(next()?);
            }
            Some(length)
        }
        _ => return Err(BerError::Malformed),
    };

    let start = position;
    let body = match length {
        Some(length) if length > MAX_RESPONSE_BYTES => return Err(BerError::Malformed),
        Some(length) => data
            .get(start..start + length)
            .ok_or(BerError::Incomplete)?,
        None => &data[start..],
    };
    if !is_constructed {
        let content = Content::Bytes(body.to_vec());
        return Ok((Element { tag, content }, start + body.len()));
    }
    let mut elements = Vec::new();
    let mut used = 0;
    loop {
        if length.is_some() && used == body.len() {
            break;
        }
        if length.is_none() {
            match body.get(used..used + 2) {
                Some([0, 0]) => {
                    used += 2;
                    break;
                }
                Some(_) => {}
                None => return Err(BerError::Incomplete),
            }
        }
        let (element, size) = read_element(&body[used..], depth + 1).map_err(|error| {
            // The whole body is here, so nothing more will come.
            if length.is_some() {
                BerError::Malformed
            } else {
                error
            }
        })?;
        elements.push(element);
        used += size;
    }
    let content = Content::Elements(elements);
    Ok((Element { tag, content }, start + used))
}

#[cfg(test)]
pub mod tests {
    use super::*;

    const INIT: &[u8] = include_bytes!("../testdata/z3950-init.ber");
    pub const NO_HITS: &[u8] = include_bytes!("../testdata/z3950-no-hits.ber");
    pub const HITS: &[u8] = include_bytes!("../testdata/z3950-search.ber");
    const PRESENT: &[u8] = include_bytes!("../testdata/z3950-present.ber");

    /// Answers with recorded responses of the Czech union catalogue, in small pieces.
    pub async fn fake_server(search: &'static [u8]) -> Server {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                for response in [INIT, search, PRESENT] {
                    let mut request = [0; 1024];
                    if stream.read(&mut request).await.unwrap_or(0) == 0 {
                        break;
                    }
                    for piece in response.chunks(3000) {
                        stream.write_all(piece).await.unwrap();
                        tokio::task::yield_now().await;
                    }
                }
            }
        });
        format!("127.0.0.1:{port}/SKC-UTF").parse().unwrap()
    }

    #[tokio::test]
    async fn finds_records() {
        let server = fake_server(HITS).await;
        let records = find_by_isbn(&server, "9788085927481").await.unwrap();
        assert_eq!(records.len(), 2);
        let server = fake_server(NO_HITS).await;
        assert!(
            find_by_isbn(&server, "9788055147079")
                .await
                .unwrap()
                .is_empty()
        );
        let closed = "127.0.0.1:1/X".parse().unwrap();
        assert!(find_by_isbn(&closed, "9788055147079").await.is_err());
    }

    #[test]
    fn encodes_requests() {
        assert_eq!(integer(0), [0]);
        assert_eq!(integer(127), [127]);
        assert_eq!(integer(128), [0, 128]);
        assert_eq!(integer(1 << 20), [0x10, 0, 0]);
        assert_eq!(context(105, b"ab"), [0x9f, 105, 2, b'a', b'b']);
        let (request, size) = read_element(&search_request("DB", "9788085927481"), 0)
            .map_err(|_| ())
            .unwrap();
        assert_eq!(request.tag, 22);
        assert_eq!(size, search_request("DB", "9788085927481").len());
        assert!(request.field(21).is_some());
    }

    #[test]
    fn reads_indefinite_lengths_and_rejects_bad_data() {
        let nested = [0xb8, 0x80, 0x97, 1, 5, 0, 0, 99];
        let (element, size) = read_element(&nested, 0).map_err(|_| ()).unwrap();
        assert_eq!(size, 7);
        assert_eq!(element.field(23).and_then(Element::int), Some(5));

        let error = |data: &[u8]| read_element(data, 0).err();
        for end in 0..7 {
            assert_eq!(error(&nested[..end]), Some(BerError::Incomplete));
        }
        assert_eq!(error(&[0xb8, 2, 0x97, 5]), Some(BerError::Malformed));
        assert_eq!(
            error(&[0x97, 0x84, 255, 255, 255, 255]),
            Some(BerError::Malformed)
        );
        assert_eq!(error(&[0xb8, 0x80].repeat(100)), Some(BerError::Malformed));
    }

    #[test]
    fn parses_server_addresses() {
        let server: Server = " z3950.example.test:1111/Default".parse().unwrap();
        assert_eq!(server.to_string(), "z3950.example.test:1111/Default");
        for bad in [
            "",
            "host",
            "host:1",
            "host/DB",
            "host:x/DB",
            ":1/DB",
            "host:1/",
        ] {
            assert!(bad.parse::<Server>().is_err(), "{bad}");
        }
    }
}
