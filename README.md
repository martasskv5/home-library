# Home Library

A small self-hosted **physical book catalog** written in Rust. It runs in a Proxmox LXC container or
as a Docker image on `linux/amd64` and `linux/arm64`, and listens on `0.0.0.0:8080`. Data lives in
PostgreSQL, or in one SQLite file (`/data/books.db` by default) when no PostgreSQL is configured, and
cover images in a directory next to it. The browser UI is embedded in the binary and
works on phones and desktops — there is no separate mobile app and no CDN dependency.

## Features

- **Browser camera barcode scanner**
  - Uses the native `BarcodeDetector` API (`ean_13`, `ean_8`, `upc_a`) when the browser supports it.
  - Falls back to the bundled `html5-qrcode` library for browsers without native support (including
    iOS Safari). The library is compiled into the binary and served locally at
    `/assets/html5-qrcode.min.js`, so it works offline/on a LAN.
  - Camera access requires a secure context (`https://` or `http://localhost`). For phone use, put
    the app behind an HTTPS reverse proxy or let it serve HTTPS itself (`TLS_CERT`/`TLS_KEY`).
- **Manual ISBN entry** beside the scan button. USB/Bluetooth barcode scanners that type digits and
  send `Enter` work directly in the ISBN box.
- **Older Czech and Slovak books** without an ISBN are entered by the publication number printed in
  them, such as `75-011-73`. Hyphens are optional, and a thematic group after it (`05`, `13/34`) is
  ignored. Only databazeknih.cz can be searched by it; each edition has its own number there. For a
  book without any number, make one up in the same form, e.g. `00-001-00`.
- **Adding several books at once** into one location (header menu, or the link in *Add book*). Scan
  with a handheld scanner, type, paste, or choose several photos, each with one or more barcodes.
  Scanners that send no `Enter` work too: ISBNs run together are split by their check digits. Books
  are looked up while you scan on. Scanning an ISBN again does not add a copy; set the number of
  copies in the list instead. Books already owned start at 0 copies, and books not found need a title.
- **Library catalogues** over Z39.50, one query per ISBN: by default the
  [union catalogue of Czech libraries](https://www.caslin.cz). Title, authors, publisher, year, language
  and pages come from there when it has the book. Catalogues have no covers, and few recent Slovak
  books, so the sites below are always asked too, for the rest or for everything. A server that fails
  is skipped for 10 minutes and never blocks a lookup. More servers can be added, see
  [Library servers](#library-servers).
- **Book sites**, first [databazeknih.cz](https://www.databazeknih.cz) with the existing scraper:
  clean browser headers (only the single `state=Czech%20Republic` cookie), `maxConcurrency: 1`,
  `>= 1500 ms` spacing between outbound requests, HTTP and `<meta http-equiv="refresh">` redirect
  handling, and strict ISBN matching (the site sometimes redirects an unknown ISBN to an unrelated
  book).
- **Martinus fallback**: when databazeknih.cz has a real no-match, [martinus.sk](https://www.martinus.sk)
  is searched and its first result opened. It is used only if that page carries exactly the requested
  ISBN. Requests are spaced by 1500 ms here too.
- **Open Library fallback** when neither has a non-Czech/Slovak ISBN (not in the `978-80` group).
  Network failures, timeouts, throttling and blocked HTML are never treated as "not found" — they
  answer `502`/`429` with a clear error message in the UI.
- **Preview, duplicate check and one-tap save.** The preview shows cover, title, subtitle, authors,
  publisher, year, rating, pages, language, description and ISBN, and reports how many copies of
  that ISBN are already owned.
- **Looking up incomplete books again.** *Look up incomplete books* in the header menu goes through all
  books entered by hand or found only in a library catalogue (so without a cover), and the page of
  such a book has a button for just that one. Found details replace the typed ones; the location and
  details the sources lack stay.
- **Managed locations** so shelves/rooms are chosen from a list instead of typed freely. Add,
  rename, and delete locations in **Manage locations**; book forms and inline editors use a
  dropdown of existing locations. Renaming updates every assigned book, deleting unassigns them.
  Existing free-text book locations are imported automatically on startup, merging case and
  whitespace variants.
- **Library view** as a cover-forward responsive card grid with pagination (at least 24 books per
  page, rounded up to fill the last row),
  text search over title/authors/ISBN, sorting (newest, title, author, year), location filter pills
  (`All`, `Unassigned`, and each managed location), inline location editing, delete, and UTF-8 CSV
  export with BOM for Excel. On wide screens a sidebar filters the whole library by its most
  represented authors, genres and years.
- **CSV import** of such an export, also after editing it in a spreadsheet, or of any UTF-8 CSV that
  has at least `isbn13` and `title` columns. Books already in the library are skipped, missing
  locations are created, and rows that cannot be read are listed. Import and export are in the
  header menu.
- **Incomplete books** (entered by hand, or known to libraries only) can be looked up again from the
  menu: by number, then by title. Title matches are only suggested; you choose the right one.
- **Own numbers** such as `HL-0001` for books that have none. They cannot clash with ISBNs or
  publication numbers, and can replace numbers made up earlier.
- **Book detail page** at `/books/{id}` with the full description, genres and all other metadata.
  Click a cover or title in the library to open it.
- **Saved covers.** Cover images are downloaded in the background and served from the server's own
  disk, so they survive the metadata site removing them. Books added by older versions are caught up
  on startup, one cover every 1.5 seconds. Until a cover is saved, the browser loads the original;
  failed downloads are retried hourly.
- **English and Slovak UI.** The browser's language decides at first; the selector in the header
  overrides it for that browser. Texts are in `web/i18n.js`.
- **PostgreSQL** for deployments (`DATABASE_URL`), **SQLite** for development and simple setups (via
  `rusqlite` with the `bundled` feature). Schema migrations run automatically on startup. No external
  C libraries are needed for cross-compilation.

## Running

### Proxmox LXC (no Docker)

Run this on the Proxmox VE host. It creates an unprivileged Debian 13 or Alpine container, installs
the newest [release](https://github.com/martasskv5/home-library/releases) in it, and sets up PostgreSQL
and a service:

```bash
bash -c "$(curl -fsSL https://raw.githubusercontent.com/martasskv5/home-library/main/proxmox/home-library.sh)"
```

It asks whether an HTTPS reverse proxy will sit in front. If not, it creates a self-signed certificate
and listens on `https://<ip>:8443`, so that phone browsers allow the camera; accept the certificate
warning once per device. With a proxy it listens on `http://<ip>:8080`.

Unattended install (all `var_*` options are at the top of the script):

```bash
curl -fsSL https://raw.githubusercontent.com/martasskv5/home-library/main/proxmox/home-library.sh -o home-library.sh
mode=default var_os=alpine var_https=yes bash home-library.sh
```

Inside the container (`pct enter <id>`):

| | |
|---|---|
| Update to the newest release | `update` (restores the previous version if the new one does not start) |
| Configuration | `/etc/home-library/env`, then restart the service |
| Restart | Debian: `systemctl restart home-library`, Alpine: `rc-service home-library restart` |
| Logs | Debian: `journalctl -u home-library`, Alpine: `/var/log/home-library.log` |
| Database backup | `su postgres -s /bin/sh -c "pg_dump homelibrary" > backup.sql` |
| Saved covers | `/var/lib/home-library/covers` (back it up together with the database) |

To use your own certificate, replace `server.crt` and `server.key` in `/etc/home-library/tls` (the key
must be readable by the group `homelibrary`). The self-signed one is renewed by `update` when it has
less than 60 days left. In an existing Debian or Alpine container, download `proxmox/install.sh` and
run `HTTPS=yes bash install.sh`.

If the repository has no release yet, the app is compiled in the container instead. `var_build=yes`
(install) and `BUILD=yes update` do that on purpose, to run the newest commit of `main`.

#### Publishing a release

Push a version tag. GitHub Actions then tests the code, builds static `x86_64` and `aarch64` binaries
and publishes them as a release:

```bash
git tag v0.1.0
git push origin v0.1.0
```

### Docker

The Dockerfile builds on the host architecture and cross-compiles a static musl binary for the
requested target with `cargo-zigbuild` + Zig.

```bash
# Single architecture
docker buildx build --platform linux/arm64 -t home-library:latest --load .

# Multi-architecture image
docker buildx build --platform linux/amd64,linux/arm64 \
  -t home-library:latest --push .
```

Run with a persistent `/data` volume, which holds the SQLite database and the covers (`/data/covers`).
Keep the volume when using PostgreSQL too:

```bash
docker run -d --name home-library \
  -p 8080:8080 \
  -v home-library-data:/data \
  home-library:latest
```

Serve it over HTTPS so the phone browser grants camera access: either with a reverse proxy in front of
the container (e.g. Caddy/Traefik/nginx) or by mounting a certificate and setting `TLS_CERT` and
`TLS_KEY`.

### Local development

```bash
cargo test
DATABASE_PATH=./books.db cargo run --release
# open http://localhost:8080
```

Environment variables:

| Variable | Default | Purpose |
|---|---|---|
| `PORT` | `8080` | Listen port; binds `0.0.0.0` |
| `DATABASE_URL` | unset | PostgreSQL URL, e.g. `postgresql://user:password@host/db`. The connection is not encrypted: use a local socket or trusted network |
| `DATABASE_PATH` | `/data/books.db` | SQLite database file, used when `DATABASE_URL` is unset; parent directories are created |
| `COVERS_DIR` | `covers` beside `DATABASE_PATH`, so `/data/covers` | Directory for saved cover images; created if missing |
| `TLS_CERT`, `TLS_KEY` | unset | PEM certificate and private key; when both are set the app serves HTTPS instead of HTTP |
| `Z3950_SERVERS` | `aleph.nkp.cz:9991/SKC-UTF` | Library servers as `host:port/database`, comma-separated, asked in this order; `none` turns them off |
| `DATABAZEKNIH_SITE` | `https://www.databazeknih.cz` | Override for tests/local fixtures |
| `MARTINUS_SITE` | `https://www.martinus.sk` | Override for tests/local fixtures |
| `OPENLIBRARY_SITE` | `https://openlibrary.org` | Override for tests/local fixtures |

### Library servers

A server must be able to send MARC 21 records in UTF-8. The Slovak National Library, which would cover
Slovak books best, had its services switched off at the end of 2026. Its address used to be
`z3950.snk.sk`, port `1111`, database `Default`; this is **not verified**. To try it once it is back, put
it first:

```bash
Z3950_SERVERS=z3950.snk.sk:1111/Default,aleph.nkp.cz:9991/SKC-UTF
```

If the log says that the server failed, or Slovak books still show no *Library catalogue* among their
sources, the address, database or encoding has changed.

## JSON API

All request/response JSON fields use `camelCase`.

| Endpoint | Description |
|---|---|
| `GET /api/lookup?isbn=<isbn>` | Strips hyphens/spaces, validates ISBN-10/ISBN-13, converts ISBN-10 to ISBN-13 (or takes a publication number such as `75-011-73`; it is then used wherever the API has `isbn13`), fetches metadata without saving. Own numbers (`HL-0001`) are accepted everywhere too, but never looked up. Returns parsed metadata plus `alreadyOwnedCount`. |
| `GET /api/books?q=<text>&location=<location>&author=<text>&genre=<genre>&yearMin=<year>&yearMax=<year>&sort=<order>&limit=<n>&offset=<n>` | Saved books, default newest first. `q` matches title, authors or ISBN. `location` filters exact (case-insensitive); `location=__unassigned__` selects books without a location. `author` matches part of a name (the whole name with `authorExact=true`), `genre` a whole genre. Optional `sort` is `newest`, `title`, `author`, or `year`. Optional `limit` (`1–100`) and `offset` paginate results; response includes `total` matching books and distinct assigned `locations` for filter chips, and `facets`: `authors`, `genres` and `years` with their book counts, each ignoring its own filter. |
| `POST /api/books` | Saves a physical copy and returns `201`. `location` must match an existing managed location (case-insensitively; the canonical spelling is stored) or be `null`/omitted. Unknown locations return `400` with `code: "invalid_location"`. A duplicate `isbn13` returns `409` with `code: "duplicate_isbn"` and `alreadyOwnedCount` unless `confirmDuplicate: true` (body) or `?confirmDuplicate=true` (query) is supplied. With `ownNumber: true` instead of `isbn13`, the book gets the next own number. |
| `GET /api/books/{id}` | One saved book; unknown ids return `404`. |
| `GET /api/books/unmatched` | `{"books": […]}`: saved books without a `sourceUrl`, i.e. entered by hand, imported without a source, or found only in a library catalogue. |
| `POST /api/books/{id}/lookup` | Looks the book's ISBN up again, saves what was found and returns the updated book. Fields the source lacks and `location` are kept. Errors are those of `/api/lookup`; the book is then unchanged. If the title found is quite different, returns `409` with `code: "different_book"` and the `candidate`; repeat with `{"confirm": true}` to accept it. With `{"sourceUrl": "…"}` of a candidate, takes the details from that page instead, and with `"replaceNumber": true` its number as well, or the next own number if it has none. |
| `GET /api/books/{id}/candidates` | `{"candidates": […]}`: books with a similar title on Databáze knih and Martinus, the best match first, going by the saved title, authors, year and publisher. Nothing is saved. |
| `POST /api/books/own-numbers` | Replaces the numbers of the books in `{"ids": […]}` with the next own numbers. Copies with the same number keep sharing one. Returns the changed `books`. |
| `GET /api/books/{id}/cover` | The saved cover image. Redirects (`307`) to `coverUrl` while it is not saved yet; `404` with `code: "cover_not_found"` if the book has none. |
| `PATCH /api/books/{id}` | Updates `location` (existing managed location name or `null` to clear) and/or editable metadata: `title`, `subtitle`, `authors`, `publisher`, `publishedYear`, `language`, `pages`, `rating`, `genres`, `description`, `coverUrl`, `sourceId`, `sourceUrl`. Returns the updated book. |
| `DELETE /api/books/{id}` | Deletes a copy (`204`); unknown ids return `404`. |
| `GET /api/locations` | Lists managed locations with `id`, `name`, and `bookCount`, sorted case-insensitively. |
| `POST /api/locations` | Creates a location from `{"name":"Kitchen"}` (`201`). Names are trimmed and whitespace-collapsed; duplicates differing only by case return `409` with `code: "duplicate_location"`. |
| `PATCH /api/locations/{id}` | Renames a location (`{"name":"New name"}`) and updates all books assigned to it. Duplicate names return `409 duplicate_location`; unknown ids return `404 location_not_found`. |
| `DELETE /api/locations/{id}` | Deletes a location (`204`) and sets its books to unassigned; unknown ids return `404 location_not_found`. |
| `GET /api/export.csv` | Full catalog as UTF-8 CSV with BOM, quoted fields, CRLF line endings and `Content-Disposition: attachment`. |
| `POST /api/import.csv` | Adds books from a CSV request body (`Content-Type: text/csv`, UTF-8, at most 20 MB) and returns `{"imported": 2, "skipped": 1, "errors": [{"row": 5, "code": "invalid_isbn", "value": "123"}]}`. The first row names the columns as in the export; unknown ones are ignored. Commas, semicolons and tabs work as delimiters; multiple authors or genres are separated by `;`. For each ISBN, only copies beyond those already owned are added, so repeating an import changes nothing. |
| `GET /healthz` | `200` with body `ok`. |
| `GET /`, `GET /books/{id}` | Embedded browser UI. Static assets live under `/assets/`. |

### Lookup response

```json
{
  "isbn13": "9788055189376",
  "title": "Tajný život kníh",
  "subtitle": "Prečo knihy znamenajú viac než slová",
  "authors": ["Tom Mole"],
  "publisher": "Ikar (SK)",
  "publishedYear": "2023",
  "language": "sk",
  "pages": 240,
  "rating": 4.15,
  "genres": ["Literatúra"],
  "description": "…",
  "coverUrl": "https://www.databazeknih.cz/…",
  "sourceId": "528635",
  "sourceUrl": "https://www.databazeknih.cz/prehled-knihy/…-528635",
  "source": "library+databazeknih",
  "alreadyOwnedCount": 0
}
```

Error semantics:

- `400` — invalid ISBN or request body, invalid pagination limit or sort value, invalid location
  name, or assignment to a location that has not been created (`code: "invalid_location"`).
- `404` — all metadata sources asked returned a real no-match (`code: "isbn_not_found"`). Only this case
  enables the UI's manual-save fallback.
- `409` — duplicate ISBN needs confirmation (`duplicate_isbn`), the number belongs to a book with a
  different title (`different_book`), or a location name already exists
  (`duplicate_location`).
- `429` with `Retry-After` — upstream metadata site is throttling.
- `502` — network failure, timeout, unexpected/blocked HTML, or invalid JSON from a metadata source.
  The UI shows the error and does **not** offer manual save as if the book did not exist.

### POST /api/books example

Create the location first (or use the UI's **Manage locations** dialog):

```bash
curl -X POST http://localhost:8080/api/locations \
  -H 'Content-Type: application/json' \
  -d '{"name":"Kitchen"}'
```

Then save the book:

```bash
curl -X POST http://localhost:8080/api/books \
  -H 'Content-Type: application/json' \
  -d '{
    "isbn13": "9788055189376",
    "title": "Tajný život kníh",
    "subtitle": "Prečo knihy znamenajú viac než slová",
    "authors": ["Tom Mole"],
    "publisher": "Ikar (SK)",
    "publishedYear": "2023",
    "language": "sk",
    "pages": 240,
    "rating": 4.15,
    "genres": ["Literatúra"],
    "description": "Popis",
    "coverUrl": "https://example.test/cover.jpg",
    "sourceId": "528635",
    "sourceUrl": "https://www.databazeknih.cz/prehled-knihy/kniha-528635",
    "location": "Kitchen"
  }'
```

To add a second physical copy, repeat with `"confirmDuplicate": true`.

`authors` and `genres` on input may be JSON arrays or comma/semicolon-separated strings; they are
stored as JSON text in the database and returned as arrays.

### POST /api/barcode/decode

Decode an ISBN barcode from an uploaded photo server-side using `zbarimg`.

```bash
curl -X POST http://localhost:8080/api/barcode/decode \
  -F "file=@barcode-photo.jpg"
```

Request body: `multipart/form-data` field named `file`, image max 25 MB.

Responses:

- `200 { "isbn": "9788055189376", "isbns": ["9788055189376"], "format": "EAN-13" }` — barcodes decoded and
  normalized to ISBN-13. `isbns` lists all of them, `isbn` is the first.
- `400 missing_file` — no `file` field in the multipart upload.
- `413 file_too_large` — file exceeds 25 MB.
- `422 no_barcode` — no barcode detected, or the barcode is not an ISBN/EAN-13/UPC that normalizes to ISBN-13.
- `500` — temp file, timeout, or decode-startup failure.

## Database schema

Types are SQLite's; PostgreSQL uses `BIGINT` identity columns and `DOUBLE PRECISION`.

The `books` table stores one row per physical copy:

| Column | Type | Notes |
|---|---|---|
| `id` | `INTEGER PRIMARY KEY AUTOINCREMENT` | |
| `isbn13` | `TEXT NOT NULL` | 13 digits, or a publication number like `75-011-73`; indexed but not unique (copies allowed after confirmation) |
| `source_id` | `TEXT` | e.g. `528635` from Databáze knih |
| `title` | `TEXT NOT NULL` | |
| `subtitle` | `TEXT` | |
| `authors` | `TEXT NOT NULL` | JSON array |
| `publisher` | `TEXT` | |
| `published_year` | `TEXT` | |
| `language` | `TEXT` | |
| `pages` | `BIGINT` | |
| `rating` | `REAL` | `0–5` scale |
| `genres` | `TEXT` | JSON array or `NULL` |
| `description` | `TEXT` | Plain text |
| `cover_url` | `TEXT` | |
| `source_url` | `TEXT` | |
| `location` | `TEXT` | Optional managed location name, e.g. `Kitchen` or `Living Room`; `NULL` means unassigned |
| `created_at` | `TEXT NOT NULL` | ISO-8601 UTC, e.g. `2026-12-28T13:00:00Z` |

The `locations` table stores the managed list:

| Column | Type | Notes |
|---|---|---|
| `id` | `INTEGER PRIMARY KEY AUTOINCREMENT` | |
| `name` | `TEXT NOT NULL` | Display spelling, e.g. `Kitchen` |
| `normalized_name` | `TEXT NOT NULL UNIQUE` | Lowercased name used to prevent case-insensitive duplicates |

## Development and tests

```bash
cargo fmt --check
cargo test --locked
cargo +1.90.0 check --locked --all-targets
```

The test suite covers:

- HTML parsing with saved real fixtures (`testdata/meta_refresh.html`,
  `testdata/book-528635.html`): meta-refresh target for `9788055189376`, the canonical
  `/prehled-knihy/tajny-zivot-knih-preco-knihy-znamenaju-viac-nez-slova-528635` page, metadata
  extraction and false-positive rejection.
- HTTP/meta-refresh redirects, request pacing, upstream `429`/`403` handling, exact-ISBN matching
  and the order and gating of the Martinus and Open Library fallbacks.
- Z39.50 encoding and MARC records with recorded responses (`testdata/z3950-*.ber`).
- Martinus search results and book pages from trimmed real ones (`testdata/martinus-*.html`).
- Database CRUD, duplicate ISBN copies, text/location/unassigned filtering, sorting, pagination
  totals and slices, CSV export with BOM and escaping, ISBN validation/conversion, and all JSON
  API error/status mappings.
- Managed location CRUD, case-insensitive duplicate rejection, unknown-location rejection,
  rename propagation, delete-unassign behavior, and migration/merging of existing free-text
  locations.
- Cover downloads, replacement and cleanup, and that every UI text exists in both languages.
- Embedded UI assets and bundled scanner fallback presence.

The database tests use in-memory SQLite. To run them against PostgreSQL instead (each test creates its
own `test_*` schema, so use a throwaway database):

```bash
TEST_DATABASE_URL=postgresql://user:password@localhost/scratch cargo test --locked db::
```

### Manual verification

```bash
# health and UI
curl -i http://localhost:8080/healthz
curl -i http://localhost:8080/ | head

# lookup (no save), locations, save, duplicate confirmation, edit, export
curl -s 'http://localhost:8080/api/lookup?isbn=978-80-551-8937-6' | jq
curl -s -X POST http://localhost:8080/api/locations \
  -H 'Content-Type: application/json' -d '{"name":"Kitchen"}' | jq
curl -s -X POST http://localhost:8080/api/locations \
  -H 'Content-Type: application/json' -d '{"name":"Living Room"}' | jq
curl -s -X POST http://localhost:8080/api/books \
  -H 'Content-Type: application/json' \
  -d '{"isbn13":"9788055189376","title":"Tajný život kníh","authors":["Tom Mole"],"location":"Kitchen"}' | jq
curl -s -X POST http://localhost:8080/api/books \
  -H 'Content-Type: application/json' \
  -d '{"isbn13":"9788055189376","title":"Tajný život kníh","authors":["Tom Mole"],"confirmDuplicate":true}' | jq
curl -s 'http://localhost:8080/api/books?location=Kitchen' | jq
curl -s -X PATCH http://localhost:8080/api/books/1 \
  -H 'Content-Type: application/json' -d '{"location":"Living Room"}' | jq
curl -s -D - 'http://localhost:8080/api/export.csv' | head
```

## Third-party browser asset

`web/html5-qrcode.min.js` is [html5-qrcode](https://github.com/mebjas/html5-qrcode) 2.3.8,
licensed under Apache-2.0 (see `web/HTML5-QRCODE-LICENSE.txt`). It is embedded in the binary via
`include_str!` and served locally; no external CDN is used.
