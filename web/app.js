"use strict";

const UNASSIGNED_FILTER = "__unassigned__";

const state = {
    locations: [],
    books: [],
    totalBooks: 0,
    page: 1,
    pageSize: 24,
    sort: "newest",
    requestToken: 0,
    selectedLocation: "",
    facetAuthor: "",
    facetGenre: "",
    facetYearMin: "",
    facetYearMax: "",
    preview: null,
    manualMode: false,
    lookupToken: 0,
    searchTimer: null,
    toastTimer: null,
    locationsBusy: false,
    scan: null,
    scanToken: 0,
    scanStarting: false,
    scanCleanup: Promise.resolve(),
};

function $(id) {
    return document.getElementById(id);
}

function escapeHtml(value) {
    return String(value == null ? "" : value).replace(
        /[&<>"']/g,
        (ch) =>
            ({
                "&": "&amp;",
                "<": "&lt;",
                ">": "&gt;",
                '"': "&quot;",
                "'": "&#39;",
            })[ch],
    );
}

function safeHttpUrl(raw) {
    if (!raw) return "";
    try {
        const url = new URL(String(raw), window.location.origin);
        if (url.protocol === "http:" || url.protocol === "https:") return url.href;
    } catch (_) {
        // Invalid URL; ignore it.
    }
    return "";
}

async function readJson(response) {
    try {
        return await response.json();
    } catch (_) {
        return {};
    }
}

function showStatus(message, kind) {
    const el = $("statusBanner");
    if (!message) {
        el.hidden = true;
        el.textContent = "";
        el.className = "status";
        return;
    }
    el.hidden = false;
    el.textContent = message;
    el.className = `status status-${kind || "info"}`;
}

function showLibraryStatus(message, kind) {
    const el = $("libraryStatus");
    if (!message) {
        el.hidden = true;
        el.textContent = "";
        el.className = "status";
        return;
    }
    el.hidden = false;
    el.textContent = message;
    el.className = `status status-${kind || "info"}`;
}

function showToast(message, kind) {
    const el = $("toast");
    el.textContent = message;
    el.className = `toast${kind === "error" ? " toast-error" : ""}`;
    el.hidden = false;
    window.clearTimeout(state.toastTimer);
    state.toastTimer = window.setTimeout(() => {
        el.hidden = true;
    }, 3400);
}

function resetAddCardState() {
    state.preview = null;
    state.manualMode = false;
    $("addCard").hidden = true;
    $("previewContent").hidden = true;
    $("manualForm").hidden = true;
    $("manualForm").reset();
    $("scanBtnLabel").textContent = "Scan barcode";
    $("scanBtn").setAttribute("aria-expanded", "false");
    $("scanBtn").classList.remove("btn-secondary");
    $("scanBtn").classList.add("btn-primary");
    showStatus("");
    showLibraryStatus("");
}

async function openAddDialog() {
    resetAddCardState();
    $("locationSelect").value = "";
    markQuickLocation();
    showLocationPills();
    const dialog = $("addBookDialog");
    if (typeof dialog.showModal === "function") {
        if (!dialog.open) dialog.showModal();
    } else {
        dialog.setAttribute("open", "");
    }
    $("isbnInput").value = "";
    window.setTimeout(() => $("isbnInput").focus(), 50);
}

async function closeAddDialog() {
    const dialog = $("addBookDialog");
    if (typeof dialog.close === "function" && dialog.open) {
        dialog.close();
    } else {
        dialog.removeAttribute("open");
    }
    await stopScanner();
    resetAddCardState();
}

function matchesFacets(book) {
    if (state.facetAuthor) {
        const target = state.facetAuthor.toLowerCase();
        const authors = Array.isArray(book.authors) ? book.authors : [];
        if (!authors.some((a) => String(a).toLowerCase().includes(target))) {
            return false;
        }
    }
    if (state.facetGenre) {
        const target = state.facetGenre.toLowerCase();
        const genres = Array.isArray(book.genres) ? book.genres : [];
        if (!genres.some((g) => String(g).toLowerCase() === target)) {
            return false;
        }
    }
    const yearNum = Number.parseInt(String(book.publishedYear || ""), 10);
    if (state.facetYearMin) {
        const minNum = Number.parseInt(state.facetYearMin, 10);
        if (Number.isFinite(minNum) && (!Number.isFinite(yearNum) || yearNum < minNum)) {
            return false;
        }
    }
    if (state.facetYearMax) {
        const maxNum = Number.parseInt(state.facetYearMax, 10);
        if (Number.isFinite(maxNum) && (!Number.isFinite(yearNum) || yearNum > maxNum)) {
            return false;
        }
    }
    return true;
}

async function loadBooks() {
    const requestToken = ++state.requestToken;
    const params = new URLSearchParams();
    const q = $("searchInput").value.trim();
    if (q) params.set("q", q);
    if (state.selectedLocation) params.set("location", state.selectedLocation);
    params.set("sort", state.sort);
    params.set("limit", String(state.pageSize));
    params.set("offset", String((state.page - 1) * state.pageSize));

    try {
        const query = params.toString();
        const [booksResponse, locationsResponse] = await Promise.all([
            fetch(`/api/books${query ? `?${query}` : ""}`),
            fetch("/api/locations"),
        ]);
        const [data, locationsData] = await Promise.all([readJson(booksResponse), readJson(locationsResponse)]);
        if (requestToken !== state.requestToken) return;
        if (!booksResponse.ok) {
            showLibraryStatus(data.error || `Could not load the library (HTTP ${booksResponse.status}).`, "error");
            return;
        }
        if (!locationsResponse.ok) {
            showLibraryStatus(
                locationsData.error || `Could not load the locations (HTTP ${locationsResponse.status}).`,
                "error",
            );
            return;
        }

        const locations = Array.isArray(locationsData.locations) ? locationsData.locations : [];
        state.locations = locations;

        const books = Array.isArray(data.books) ? data.books : [];
        const total = Number.isFinite(data.total) ? data.total : books.length + (state.page - 1) * state.pageSize;
        if ((books.length === 0 && total > 0) || (total === 0 && state.page > 1)) {
            state.page = Math.max(1, Math.ceil(total / state.pageSize));
            if (total === 0) state.page = 1;
            return loadBooks();
        }

        state.books = books;
        state.totalBooks = total;
        const filteredBooks = books.filter(matchesFacets);

        showLibraryStatus("");
        renderLocationControls();
        renderFilterPills();
        renderFacetPills();
        renderBooks(filteredBooks);
        renderPagination(total);
        $("bookCount").textContent = total
            ? `(${filteredBooks.length === total ? total : `${filteredBooks.length}/${total}`})`
            : "";
        const empty = $("emptyLibrary");
        empty.hidden = filteredBooks.length > 0;
        empty.textContent =
            q ||
            state.selectedLocation ||
            state.facetAuthor ||
            state.facetGenre ||
            state.facetYearMin ||
            state.facetYearMax
                ? "No books match your search or filter."
                : "Your library is empty. Scan a barcode or type an ISBN above to add your first book.";
    } catch (_) {
        if (requestToken !== state.requestToken) return;
        showLibraryStatus("Could not load the library. Check your connection and try again.", "error");
    }
}

function renderFilterPills() {
    const container = $("filterPills");
    if (!container) return;
    const items = [
        { value: "", label: "All" },
        { value: UNASSIGNED_FILTER, label: "Unassigned" },
        ...state.locations.map((loc) => ({ value: loc.name, label: loc.name })),
    ];
    container.innerHTML = items
        .map((item) => {
            const active = state.selectedLocation.toLowerCase() === item.value.toLowerCase();
            return `<button type="button" class="pill${active ? " active" : ""}" data-filter-location="${escapeHtml(item.value)}" aria-pressed="${active ? "true" : "false"}">${escapeHtml(item.label)}</button>`;
        })
        .join("");
    container.querySelectorAll("[data-filter-location]").forEach((button) => {
        button.addEventListener("click", () => {
            state.selectedLocation = button.dataset.filterLocation;
            state.page = 1;
            loadBooks();
        });
    });
}

/* -----------------------------------------------------------------
   FACET RENDERING
   ----------------------------------------------------------------- */
function renderFacetPills() {
    const authorSet = new Set();
    const genreSet = new Set();
    const yearSet = new Set();

    state.books.forEach((b) => {
        if (Array.isArray(b.authors)) {
            b.authors.forEach((a) => {
                const clean = String(a).trim();
                if (clean) authorSet.add(clean);
            });
        }
        if (Array.isArray(b.genres)) {
            b.genres.forEach((g) => {
                const clean = String(g).trim();
                if (clean) genreSet.add(clean);
            });
        }
        if (b.publishedYear) {
            yearSet.add(String(b.publishedYear).trim());
        }
    });

    const authorPillsEl = $("authorPills");
    if (authorPillsEl) {
        authorPillsEl.innerHTML = "";
        Array.from(authorSet)
            .sort()
            .forEach((name) => {
                const pill = document.createElement("button");
                pill.type = "button";
                pill.className = `pill${state.facetAuthor === name ? " active" : ""}`;
                pill.textContent = name;
                pill.addEventListener("click", () => {
                    state.facetAuthor = state.facetAuthor === name ? "" : name;
                    if ($("facetAuthor")) $("facetAuthor").value = state.facetAuthor;
                    loadBooks();
                });
                authorPillsEl.appendChild(pill);
            });
    }

    const genrePillsEl = $("genrePills");
    if (genrePillsEl) {
        genrePillsEl.innerHTML = "";
        Array.from(genreSet)
            .sort()
            .forEach((name) => {
                const pill = document.createElement("button");
                pill.type = "button";
                pill.className = `pill${state.facetGenre === name ? " active" : ""}`;
                pill.textContent = name;
                pill.addEventListener("click", () => {
                    state.facetGenre = state.facetGenre === name ? "" : name;
                    loadBooks();
                });
                genrePillsEl.appendChild(pill);
            });
    }

    const years = Array.from(yearSet).sort((a, b) => Number(b) - Number(a));
    const yearPillsEl = $("yearPills");
    if (yearPillsEl) {
        yearPillsEl.innerHTML = "";
        years.forEach((y) => {
            const pill = document.createElement("button");
            pill.type = "button";
            const active = state.facetYearMin === y && state.facetYearMax === y;
            pill.className = `pill${active ? " active" : ""}`;
            pill.textContent = y;
            pill.addEventListener("click", () => {
                if (active) {
                    state.facetYearMin = "";
                    state.facetYearMax = "";
                } else {
                    state.facetYearMin = y;
                    state.facetYearMax = y;
                }
                if ($("facetYearMin")) $("facetYearMin").value = state.facetYearMin;
                if ($("facetYearMax")) $("facetYearMax").value = state.facetYearMax;
                loadBooks();
            });
            yearPillsEl.appendChild(pill);
        });
    }
}

function initFacets() {
    if ($("facetAuthor")) {
        $("facetAuthor").addEventListener("input", () => {
            state.facetAuthor = $("facetAuthor").value.trim();
            loadBooks();
        });
    }
    if ($("facetYearMin")) {
        $("facetYearMin").addEventListener("input", () => {
            state.facetYearMin = $("facetYearMin").value.trim();
            loadBooks();
        });
    }
    if ($("facetYearMax")) {
        $("facetYearMax").addEventListener("input", () => {
            state.facetYearMax = $("facetYearMax").value.trim();
            loadBooks();
        });
    }
    if ($("resetFacetsBtn")) {
        $("resetFacetsBtn").addEventListener("click", () => {
            state.facetAuthor = "";
            state.facetGenre = "";
            state.facetYearMin = "";
            state.facetYearMax = "";
            if ($("facetAuthor")) $("facetAuthor").value = "";
            if ($("facetYearMin")) $("facetYearMin").value = "";
            if ($("facetYearMax")) $("facetYearMax").value = "";
            loadBooks();
        });
    }
}

/* -----------------------------------------------------------------
   LOCATION SELECT & MANAGE
   ----------------------------------------------------------------- */
function renderLocationControls() {
    const select = $("locationSelect");
    if (!select) return;
    const current = select.value;
    select.innerHTML = [
        '<option value="">Unassigned</option>',
        ...state.locations.map((loc) => `<option value="${escapeHtml(loc.name)}">${escapeHtml(loc.name)}</option>`),
    ].join("");
    select.value = state.locations.some((loc) => loc.name === current) ? current : "";

    const quick = $("quickLocationPills");
    if (!quick) return;
    quick.hidden = state.locations.length === 0;
    quick.innerHTML = state.locations
        .map(
            (loc) =>
                `<button type="button" class="pill" data-quick-location="${escapeHtml(loc.name)}">${escapeHtml(loc.name)}</button>`,
        )
        .join("");
    quick.querySelectorAll("[data-quick-location]").forEach((button) => {
        button.addEventListener("click", () => {
            select.value = button.dataset.quickLocation;
            markQuickLocation();
            select.focus();
        });
    });
    markQuickLocation();
}

function markQuickLocation() {
    const select = $("locationSelect");
    if (!select || !$("quickLocationPills")) return;
    const current = select.value.trim().toLowerCase();
    $("quickLocationPills")
        .querySelectorAll("[data-quick-location]")
        .forEach((button) => {
            const active = current !== "" && button.dataset.quickLocation.toLowerCase() === current;
            button.classList.toggle("active", active);
            button.setAttribute("aria-pressed", active ? "true" : "false");
        });
}

function showLocationPills() {
    renderLocationControls();
}

/* -----------------------------------------------------------------
   BOOK RENDERING
   ----------------------------------------------------------------- */
function renderBooks(books) {
    const list = $("bookList");
    if (!books.length) {
        list.innerHTML = "";
        return;
    }
    list.innerHTML = books
        .map((book) => {
            const authors = Array.isArray(book.authors) ? book.authors.join(", ") : String(book.authors || "");
            const meta = [book.publishedYear, book.publisher].filter(Boolean).join(" · ");
            const metaLine = [meta, `ISBN ${book.isbn13}`].filter(Boolean).join(" · ");
            const coverUrl = safeHttpUrl(book.coverUrl);
            const cover = coverUrl
                ? `<img class="book-cover" src="${escapeHtml(coverUrl)}" alt="" loading="lazy">`
                : '<div class="book-cover cover-placeholder" aria-hidden="true">📖</div>';
            const currentLocation = book.location || "";
            const locationExists =
                currentLocation &&
                state.locations.some((loc) => loc.name.toLowerCase() === currentLocation.toLowerCase());
            const locationOptions = [
                `<option value=""${currentLocation ? "" : " selected"}>Unassigned</option>`,
                ...state.locations.map(
                    (loc) =>
                        `<option value="${escapeHtml(loc.name)}"${
                            currentLocation && loc.name.toLowerCase() === currentLocation.toLowerCase()
                                ? " selected"
                                : ""
                        }>${escapeHtml(loc.name)}</option>`,
                ),
            ];
            if (currentLocation && !locationExists) {
                locationOptions.push(
                    `<option value="${escapeHtml(currentLocation)}" selected>${escapeHtml(currentLocation)} (not in list)</option>`,
                );
            }
            return `<article class="book-item" data-book-id="${book.id}">
        ${cover}
        <div class="book-main">
          <h3 class="book-title">${escapeHtml(book.title)}</h3>
          ${book.subtitle ? `<p class="book-subtitle">${escapeHtml(book.subtitle)}</p>` : ""}
          <p class="book-authors">${escapeHtml(authors || "Unknown author")}</p>
          <p class="book-meta">${escapeHtml(metaLine)}</p>
          <div class="book-location-row">
            <label class="sr-only" for="book-location-${book.id}">Location for ${escapeHtml(book.title)}</label>
            <select id="book-location-${book.id}" class="book-location-select" data-location-input="${book.id}">
              ${locationOptions.join("")}
            </select>
            <button type="button" class="btn btn-small btn-danger" data-delete="${book.id}" aria-label="Delete ${escapeHtml(book.title)}">Delete</button>
          </div>
        </div>
      </article>`;
        })
        .join("");
}

/* -----------------------------------------------------------------
   PREVIEW / MANUAL / LOOKUP
   ----------------------------------------------------------------- */
function populatePreview(book) {
    state.preview = book;
    state.manualMode = false;
    $("addCard").hidden = false;
    $("previewContent").hidden = false;
    $("manualForm").hidden = true;

    const coverUrl = safeHttpUrl(book.coverUrl);
    const coverEl = $("previewCover");
    const placeholderEl = $("previewCoverPlaceholder");
    if (coverUrl) {
        coverEl.src = coverUrl;
        coverEl.hidden = false;
        placeholderEl.hidden = true;
    } else {
        coverEl.hidden = true;
        placeholderEl.hidden = false;
    }

    $("previewTitle").textContent = book.title || "";
    const subEl = $("previewSubtitle");
    if (book.subtitle) {
        subEl.textContent = book.subtitle;
        subEl.hidden = false;
    } else {
        subEl.hidden = true;
    }
    const authors = Array.isArray(book.authors) ? book.authors.join(", ") : String(book.authors || "");
    $("previewAuthors").textContent = authors;

    $("previewPublisher").textContent = book.publisher || "—";
    $("previewYear").textContent = book.publishedYear || "—";
    $("previewRating").textContent = book.rating !== undefined && book.rating !== null ? book.rating : "—";
    $("previewPages").textContent = book.pages !== undefined && book.pages !== null ? book.pages : "—";
    $("previewLanguage").textContent = book.language || "—";
    $("previewIsbn").textContent = book.isbn13 || "—";

    const ownedCount = Number(book.alreadyOwnedCount || 0);
    const ownedEl = $("previewOwned");
    if (ownedCount > 0) {
        ownedEl.textContent = `You already own ${ownedCount} copy${ownedCount === 1 ? "" : "s"} of this ISBN.`;
        ownedEl.hidden = false;
    } else {
        ownedEl.hidden = true;
        ownedEl.textContent = "";
    }

    $("previewDescription").textContent = book.description || "No description available.";

    const sourceEl = $("previewSource");
    sourceEl.textContent = "";
    const sourceName = book.source === "openlibrary" ? "Open Library" : "Databáze knih";
    sourceEl.append(`Metadata from ${sourceName}`);
    const sourceUrl = safeHttpUrl(book.sourceUrl);
    if (sourceUrl) {
        const link = document.createElement("a");
        link.href = sourceUrl;
        link.target = "_blank";
        link.rel = "noopener noreferrer";
        link.textContent = "view source";
        sourceEl.append(" · ", link);
    }

    $("saveBtn").textContent = "Save to library";
    $("locationSelect").value = "";
    markQuickLocation();
}

function showManualForm(rawIsbn) {
    state.preview = null;
    state.manualMode = true;
    $("manualForm").reset();
    $("manualIsbn").textContent = String(rawIsbn || "").trim();
    $("previewContent").hidden = true;
    $("manualForm").hidden = false;
    $("addCard").hidden = false;
    $("saveBtn").textContent = "Save manually";
    $("locationSelect").value = "";
    markQuickLocation();
    window.setTimeout(() => $("manualTitle").focus(), 50);
}

async function handleLookup(rawIsbn) {
    const isbn = String(rawIsbn || "").trim();
    if (!isbn) {
        showStatus("Enter or scan an ISBN first.", "error");
        $("isbnInput").focus();
        return;
    }
    await stopScanner();
    const token = ++state.lookupToken;
    state.preview = null;
    state.manualMode = false;
    $("addCard").hidden = true;
    $("previewContent").hidden = true;
    $("manualForm").hidden = true;
    showStatus(`Looking up ISBN ${isbn}…`, "info");
    try {
        const response = await fetch(`/api/lookup?isbn=${encodeURIComponent(isbn)}`);
        const data = await readJson(response);
        if (token !== state.lookupToken) return;
        if (!response.ok) {
            if (response.status === 404) {
                showManualForm(isbn);
            } else {
                showStatus(data.error || `Lookup failed (HTTP ${response.status}).`, "error");
            }
            return;
        }
        showStatus("");
        populatePreview(data);
    } catch (_) {
        if (token !== state.lookupToken) return;
        showStatus("Could not reach the metadata service.", "error");
    }
}

async function savePreview() {
    const book = state.preview;
    if (!book) return;
    const payload = {
        isbn13: book.isbn13,
        title: book.title,
        subtitle: book.subtitle || null,
        authors: Array.isArray(book.authors) ? book.authors : [book.authors],
        publisher: book.publisher || null,
        publishedYear: book.publishedYear || null,
        language: book.language || null,
        pages: book.pages || null,
        rating: book.rating || null,
        genres: Array.isArray(book.genres) ? book.genres : [],
        description: book.description || null,
        coverUrl: book.coverUrl || null,
        sourceId: book.sourceId || null,
        sourceUrl: book.sourceUrl || null,
        location: $("locationSelect").value || null,
        confirmDuplicate: false,
    };
    await submitBook(payload);
}

async function saveManual() {
    const isbnRaw = $("manualIsbn").textContent.trim();
    const isbn13 = isbnRaw
        ? String(isbnRaw)
              .replace(/[^0-9X]/gi, "")
              .toUpperCase()
        : null;
    if (!isbn13) {
        showStatus("Enter a valid ISBN first.", "error");
        return;
    }
    const payload = {
        isbn13,
        title: $("manualTitle").value.trim(),
        subtitle: $("manualSubtitle").value.trim() || null,
        authors: $("manualAuthors").value.trim()
            ? $("manualAuthors")
                  .value.trim()
                  .split(/\s*,\s*/)
            : [],
        publisher: $("manualPublisher").value.trim() || null,
        publishedYear: $("manualYear").value.trim() || null,
        language: $("manualLanguage").value.trim() || null,
        pages: Number($("manualPages").value) || null,
        rating: Number($("manualRating").value) || null,
        genres: $("manualGenres").value.trim()
            ? $("manualGenres")
                  .value.trim()
                  .split(/\s*,\s*/)
            : [],
        description: $("manualDescription").value.trim() || null,
        coverUrl: $("manualCoverUrl").value.trim() || null,
        sourceId: null,
        sourceUrl: null,
        location: $("locationSelect").value || null,
        confirmDuplicate: false,
    };
    await submitBook(payload);
}

async function submitBook(payload) {
    const url = new URL(`${window.location.origin}/api/books`);
    if (payload.confirmDuplicate) url.searchParams.set("confirmDuplicate", "true");
    try {
        const response = await fetch(url, {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify(payload),
        });
        const data = await readJson(response);
        if (!response.ok) {
            if (response.status === 409) {
                const alreadyOwned = Number(data.alreadyOwnedCount || 0);
                if (
                    !payload.confirmDuplicate &&
                    window.confirm(
                        `You already own ${alreadyOwned} copy${alreadyOwned === 1 ? "" : "s"} of this ISBN. Save anyway?`,
                    )
                ) {
                    payload.confirmDuplicate = true;
                    return submitBook(payload);
                }
                return;
            }
            if (response.status === 400 && data.code === "invalid_location") {
                showStatus(
                    "Location not found in the managed list. Choose from the dropdown or add it in Manage locations.",
                    "error",
                );
                return;
            }
            showStatus(data.error || `Could not save (HTTP ${response.status}).`, "error");
            return;
        }
        showToast(`Saved "${data.title}"${data.location ? ` in ${data.location}` : ""}.`, "success");
        await closeAddDialog();
        state.page = 1;
        await loadBooks();
    } catch (_) {
        showStatus("Could not reach the server.", "error");
    }
}

async function updateBookLocation(id, location) {
    try {
        const response = await fetch(`/api/books/${id}`, {
            method: "PATCH",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify({ location: location || null }),
        });
        const data = await readJson(response);
        if (!response.ok) {
            if (response.status === 400 && data.code === "invalid_location") {
                showLibraryStatus("Location not found in the managed list.", "error");
            } else {
                showLibraryStatus(data.error || `Could not update location (HTTP ${response.status}).`, "error");
            }
            return;
        }
        showToast(`Moved to ${data.location || "Unassigned"}.`, "success");
        await loadBooks();
    } catch (_) {
        showLibraryStatus("Could not reach the server.", "error");
    }
}

async function deleteBook(id) {
    try {
        const response = await fetch(`/api/books/${id}`, { method: "DELETE" });
        if (!response.ok) {
            const data = await readJson(response);
            showLibraryStatus(data.error || `Could not delete (HTTP ${response.status}).`, "error");
            return;
        }
        await loadBooks();
    } catch (_) {
        showLibraryStatus("Could not reach the server.", "error");
    }
}

/* -----------------------------------------------------------------
   SCANNER
   ----------------------------------------------------------------- */
function stopStreamTracks(stream) {
    if (!stream || typeof stream.getTracks !== "function") return;
    for (const track of stream.getTracks()) {
        try {
            track.stop();
        } catch (_) {}
    }
}

// In `state`: remove `scanCleanup: Promise.resolve(),`

async function startNativeScannerIfAvailable(token) {
    if (!("BarcodeDetector" in window) || !navigator.mediaDevices?.getUserMedia) {
        return "unsupported";
    }
    const video = $("nativeVideo");
    const readerDiv = $("html5Reader");
    if (!video || !readerDiv) return "unsupported";
    video.hidden = false;
    readerDiv.hidden = true;
    let stream = null;
    try {
        stream = await navigator.mediaDevices.getUserMedia({
            video: {
                facingMode: { ideal: "environment" },
                width: { ideal: 1280 },
                height: { ideal: 720 },
            },
            audio: false,
        });
        if (token !== state.scanToken) {
            stopStreamTracks(stream);
            return "cancelled";
        }
        video.srcObject = stream;
        await video.play();

        let detector;
        try {
            detector = new BarcodeDetector({
                formats: ["ean_13", "ean_8", "upc_a", "upc_e"],
            });
        } catch (_) {
            detector = new BarcodeDetector();
        }

        const scanState = { stream, active: true };
        state.scan = scanState;

        async function detect() {
            if (!scanState.active || token !== state.scanToken) return;
            try {
                const barcodes = await detector.detect(video);
                if (barcodes && barcodes.length) {
                    scanState.active = false;
                    await handleScannedIsbn(barcodes[0].rawValue);
                    return;
                }
            } catch (_) {}
            if (scanState.active && token === state.scanToken) {
                window.requestAnimationFrame(detect);
            }
        }
        window.requestAnimationFrame(detect);
        return "native";
    } catch (_) {
        stopStreamTracks(stream);
        video.hidden = true;
        video.srcObject = null;
        return "unsupported";
    }
}

async function startHtml5Scanner(token) {
    const readerDiv = $("html5Reader");
    const video = $("nativeVideo");
    if (!readerDiv || !video) return;

    if (typeof Html5Qrcode === "undefined") {
        await stopScanner();
        showStatus("Barcode scanner library did not load. Enter the ISBN manually.", "error");
        return;
    }

    video.hidden = true;
    readerDiv.hidden = false;
    showStatus("");

    const config = { fps: 10, qrbox: { width: 300, height: 150 } };
    if (typeof Html5QrcodeSupportedFormats !== "undefined") {
        config.formatsToSupport = [
            Html5QrcodeSupportedFormats.EAN_13,
            Html5QrcodeSupportedFormats.EAN_8,
            Html5QrcodeSupportedFormats.UPC_A,
            Html5QrcodeSupportedFormats.UPC_E,
            Html5QrcodeSupportedFormats.CODE_128,
        ];
    }

    try {
        // eslint-disable-next-line no-undef
        const scanner = new Html5Qrcode("html5Reader");
        const scanState = { html5: scanner, active: true };
        state.scan = scanState;
        await scanner.start(
            { facingMode: "environment" },
            config,
            async (decodedText) => {
                if (!scanState.active || token !== state.scanToken) return;
                scanState.active = false;
                await handleScannedIsbn(decodedText);
            },
            () => {},
        );
    } catch (err) {
        await stopScanner();
        const detail = err && err.message ? ` (${err.message})` : "";
        showStatus(
            `Could not start the camera scanner${detail}. Check permissions or enter the ISBN manually.`,
            "error",
        );
    }
}

async function handleScannedIsbn(isbn) {
    const input = $("isbnInput");
    if (input) {
        input.value = isbn;
        input.dispatchEvent(new Event("input", { bubbles: true }));
    }
    await stopScanner();
    await handleLookup(isbn);
}

async function startScanner() {
    await stopScanner();
    const token = ++state.scanToken;
    state.scanStarting = true;
    const panel = $("scannerPanel");
    const readerDiv = $("html5Reader");
    const video = $("nativeVideo");
    panel.hidden = false;
    readerDiv.hidden = true;
    readerDiv.innerHTML = "";
    video.hidden = true;
    $("scanBtnLabel").textContent = "Stop camera";
    $("scanBtn").setAttribute("aria-expanded", "true");
    $("scanBtn").classList.remove("btn-primary");
    $("scanBtn").classList.add("btn-secondary");

    try {
        const nativeResult = await startNativeScannerIfAvailable(token);
        if (token !== state.scanToken) return;
        if (nativeResult === "unsupported") {
            await startHtml5Scanner(token);
        }
    } finally {
        state.scanStarting = false;
    }
}

async function stopScanner() {
    state.scanToken += 1;
    const current = state.scan;
    state.scan = null;
    if (current) {
        current.active = false;
        if (current.stream) {
            stopStreamTracks(current.stream);
        }
        if (current.html5) {
            try {
                if (current.html5.isScanning) {
                    await current.html5.stop();
                }
            } catch (_) {}
            try {
                await current.html5.clear();
            } catch (_) {}
        }
    }
    const video = $("nativeVideo");
    if (video) {
        video.hidden = true;
        video.srcObject = null;
    }
    const readerDiv = $("html5Reader");
    if (readerDiv) {
        readerDiv.innerHTML = "";
        readerDiv.hidden = true;
    }
    const panel = $("scannerPanel");
    if (panel) panel.hidden = true;
    if ($("scanBtnLabel")) $("scanBtnLabel").textContent = "Scan barcode";
    if ($("scanBtn")) {
        $("scanBtn").setAttribute("aria-expanded", "false");
        $("scanBtn").classList.remove("btn-secondary");
        $("scanBtn").classList.add("btn-primary");
    }
}

async function decodeImageFile(file) {
    // 1. Try native BarcodeDetector on an ImageBitmap if supported
    if ("BarcodeDetector" in window && typeof createImageBitmap === "function") {
        try {
            const bitmap = await createImageBitmap(file);
            let detector;
            try {
                detector = new BarcodeDetector({
                    formats: ["ean_13", "ean_8", "upc_a", "upc_e", "code_128"],
                });
            } catch (_) {
                detector = new BarcodeDetector();
            }
            const codes = await detector.detect(bitmap);
            if (typeof bitmap.close === "function") bitmap.close();
            if (codes && codes.length && codes[0].rawValue) {
                return String(codes[0].rawValue).trim();
            }
        } catch (_) {}
    }

    // 2. Fallback to html5-qrcode file scanner if loaded
    if (typeof Html5Qrcode !== "undefined") {
        const tempId = "html5FileReader";
        let host = document.getElementById(tempId);
        if (!host) {
            host = document.createElement("div");
            host.id = tempId;
            host.hidden = true;
            document.body.appendChild(host);
        }
        // eslint-disable-next-line no-undef
        const fileScanner = new Html5Qrcode(tempId, /* verbose= */ false);
        try {
            const decoded = await fileScanner.scanFile(file, /* showImage= */ false);
            return String(decoded || "").trim();
        } finally {
            try {
                await fileScanner.clear();
            } catch (_) {}
        }
    }

    return "";
}

async function handleBarcodeFile(file) {
    if (!file) return;
    await stopScanner();
    showStatus("Reading barcode from image…", "info");
    try {
        const code = await decodeImageFile(file);
        if (!code) {
            showStatus(
                "Could not read a barcode from that photo. Try closer/flatter lighting or enter the ISBN manually.",
                "error",
            );
            return;
        }
        await handleScannedIsbn(code);
    } catch (_) {
        showStatus("Barcode decoding failed for this image. Enter the ISBN manually to continue.", "error");
    }
}

/* -----------------------------------------------------------------
   LOCATIONS MANAGER
   ----------------------------------------------------------------- */
function showLocationsStatus(message, kind) {
    const el = $("locationsStatus");
    if (!message) {
        el.hidden = true;
        el.textContent = "";
        el.className = "status";
        return;
    }
    el.hidden = false;
    el.textContent = message;
    el.className = `status status-${kind || "info"}`;
}

function renderLocationsManager() {
    const list = $("locationsManagerList");
    if (!state.locations.length) {
        list.innerHTML =
            '<p class="location-manage-empty">No locations yet. Add one above, then choose it when saving a book.</p>';
        return;
    }
    list.innerHTML = state.locations
        .map(
            (loc) => `<div class="location-manage-row" data-location-row="${loc.id}">
        <label class="sr-only" for="manage-location-${loc.id}">Location name for ${escapeHtml(loc.name)}</label>
        <input id="manage-location-${loc.id}" class="location-name-input" data-location-name="${loc.id}" value="${escapeHtml(loc.name)}" maxlength="80" autocomplete="off">
        <span class="location-count">${loc.bookCount} ${loc.bookCount === 1 ? "book" : "books"}</span>
        <div class="location-manage-actions">
          <button type="button" class="btn btn-small btn-secondary" data-rename-location="${loc.id}">Rename</button>
          <button type="button" class="btn btn-small btn-danger" data-delete-location="${loc.id}">Delete</button>
        </div>
      </div>`,
        )
        .join("");
}

function openLocationsDialog() {
    showLocationsStatus("");
    $("newLocationInput").value = "";
    renderLocationsManager();
    const dialog = $("locationsDialog");
    if (typeof dialog.showModal === "function") {
        if (!dialog.open) dialog.showModal();
    } else {
        dialog.setAttribute("open", "");
    }
    window.setTimeout(() => $("newLocationInput").focus(), 50);
}

function closeLocationsDialog() {
    const dialog = $("locationsDialog");
    if (typeof dialog.close === "function" && dialog.open) {
        dialog.close();
    } else {
        dialog.removeAttribute("open");
    }
}

async function addLocation(rawName) {
    if (state.locationsBusy) return;
    const name = String(rawName || "").trim();
    if (!name) {
        showLocationsStatus("Enter a location name.", "error");
        $("newLocationInput").focus();
        return;
    }
    state.locationsBusy = true;
    $("addLocationBtn").disabled = true;
    try {
        const response = await fetch("/api/locations", {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify({ name }),
        });
        const data = await readJson(response);
        if (!response.ok) {
            showLocationsStatus(data.error || `Could not add the location (HTTP ${response.status}).`, "error");
            return;
        }
        showLocationsStatus("");
        $("newLocationInput").value = "";
        await loadBooks();
        renderLocationsManager();
        showToast(`Location "${data.name}" added.`, "success");
        $("newLocationInput").focus();
    } catch (_) {
        showLocationsStatus("Could not reach the server to add the location.", "error");
    } finally {
        state.locationsBusy = false;
        $("addLocationBtn").disabled = false;
    }
}

async function renameLocation(id, rawName) {
    if (state.locationsBusy) return;
    const existing = state.locations.find((loc) => loc.id === id);
    if (!existing) return;
    const name = String(rawName || "").trim();
    if (!name) {
        showLocationsStatus("Enter a location name.", "error");
        return;
    }
    if (name === existing.name) {
        showLocationsStatus("");
        return;
    }
    state.locationsBusy = true;
    try {
        const response = await fetch(`/api/locations/${id}`, {
            method: "PATCH",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify({ name }),
        });
        const data = await readJson(response);
        if (!response.ok) {
            showLocationsStatus(data.error || `Could not rename the location (HTTP ${response.status}).`, "error");
            return;
        }
        if (state.selectedLocation && state.selectedLocation.toLowerCase() === existing.name.toLowerCase()) {
            state.selectedLocation = data.name;
        }
        showLocationsStatus("");
        await loadBooks();
        renderLocationsManager();
        showToast(`Location renamed to "${data.name}".`, "success");
    } catch (_) {
        showLocationsStatus("Could not reach the server to rename the location.", "error");
    } finally {
        state.locationsBusy = false;
    }
}

async function deleteLocation(id) {
    if (state.locationsBusy) return;
    const existing = state.locations.find((loc) => loc.id === id);
    if (!existing) return;
    const count = Number(existing.bookCount || 0);
    const message =
        count > 0
            ? `Delete location "${existing.name}"? ${count} ${count === 1 ? "book" : "books"} will become Unassigned.`
            : `Delete location "${existing.name}"?`;
    if (!window.confirm(message)) return;
    state.locationsBusy = true;
    try {
        const response = await fetch(`/api/locations/${id}`, { method: "DELETE" });
        if (!response.ok && response.status !== 404) {
            const data = await readJson(response);
            showLocationsStatus(data.error || `Could not delete the location (HTTP ${response.status}).`, "error");
            return;
        }
        if (state.selectedLocation && state.selectedLocation.toLowerCase() === existing.name.toLowerCase()) {
            state.selectedLocation = "";
        }
        showLocationsStatus("");
        await loadBooks();
        renderLocationsManager();
        const suffix = count > 0 ? `; ${count} ${count === 1 ? "book is" : "books are"} now unassigned` : "";
        showToast(`Location "${existing.name}" deleted${suffix}.`, "success");
    } catch (_) {
        showLocationsStatus("Could not reach the server to delete the location.", "error");
    } finally {
        state.locationsBusy = false;
    }
}

/* -----------------------------------------------------------------
   PAGINATION
   ----------------------------------------------------------------- */
function renderPagination(total) {
    const nav = $("pagination");
    const totalPages = Math.max(1, Math.ceil(total / state.pageSize));
    if (totalPages <= 1) {
        nav.hidden = true;
        $("pageInfo").textContent = "";
        $("prevPageBtn").disabled = true;
        $("nextPageBtn").disabled = true;
        return;
    }
    nav.hidden = false;
    $("pageInfo").textContent = `Page ${state.page} of ${totalPages}`;
    $("prevPageBtn").disabled = state.page <= 1;
    $("nextPageBtn").disabled = state.page >= totalPages;
}

function goToPage(page) {
    const totalPages = Math.max(1, Math.ceil(state.totalBooks / state.pageSize));
    const nextPage = Math.min(Math.max(1, page), totalPages);
    if (nextPage === state.page) return;
    state.page = nextPage;
    loadBooks().then(() => {
        const heading = $("library-heading");
        if (heading && heading.getBoundingClientRect().top < 0) {
            const top = heading.getBoundingClientRect().top + window.scrollY - 76;
            window.scrollTo({ top: Math.max(0, top), behavior: "smooth" });
        }
    });
}

/* -----------------------------------------------------------------
   INITIALISATION
   ----------------------------------------------------------------- */
function init() {
    const addBookBtn = $("addBookBtn");
    if (addBookBtn) addBookBtn.addEventListener("click", openAddDialog);

    const closeAddBookBtn = $("closeAddBookBtn");
    if (closeAddBookBtn) closeAddBookBtn.addEventListener("click", closeAddDialog);

    const addBookDialog = $("addBookDialog");
    if (addBookDialog) {
        addBookDialog.addEventListener("click", (event) => {
            if (event.target === addBookDialog) closeAddDialog();
        });
    }

    const closeLocationsBtn = $("closeLocationsBtn");
    if (closeLocationsBtn) closeLocationsBtn.addEventListener("click", closeLocationsDialog);

    const locationsDialog = $("locationsDialog");
    if (locationsDialog) {
        locationsDialog.addEventListener("click", (event) => {
            if (event.target === locationsDialog) closeLocationsDialog();
        });
    }

    const barcodePhotoInput = $("barcodePhotoInput");
    if (barcodePhotoInput) {
        barcodePhotoInput.addEventListener("change", async (event) => {
            const input = event.currentTarget;
            const file = input.files && input.files[0];
            input.value = ""; // allow re-selecting the same photo
            await handleBarcodeFile(file);
        });
    }

    const scanBtn = $("scanBtn");
    if (scanBtn) {
        scanBtn.addEventListener("click", () => {
            if (state.scan || state.scanStarting) stopScanner();
            else startScanner();
        });
    }
    const stopScanBtn = $("stopScanBtn");
    if (stopScanBtn) stopScanBtn.addEventListener("click", () => stopScanner());

    const isbnForm = $("isbnForm");
    if (isbnForm) {
        isbnForm.addEventListener("submit", (event) => {
            event.preventDefault();
            handleLookup($("isbnInput").value);
        });
    }

    const saveBtn = $("saveBtn");
    if (saveBtn) {
        saveBtn.addEventListener("click", () => {
            if (state.manualMode) saveManual();
            else savePreview();
        });
    }

    const cancelAddBtn = $("cancelAddBtn");
    if (cancelAddBtn) cancelAddBtn.addEventListener("click", closeAddDialog);

    const manualForm = $("manualForm");
    if (manualForm) {
        manualForm.addEventListener("keydown", (event) => {
            if (event.key === "Enter" && event.target.tagName !== "TEXTAREA") {
                event.preventDefault();
                saveManual();
            }
        });
    }

    const locationSelect = $("locationSelect");
    if (locationSelect) locationSelect.addEventListener("change", markQuickLocation);

    const searchInput = $("searchInput");
    if (searchInput) {
        searchInput.addEventListener("input", () => {
            window.clearTimeout(state.searchTimer);
            state.searchTimer = window.setTimeout(() => {
                state.page = 1;
                loadBooks();
            }, 250);
        });
    }

    const sortSelect = $("sortSelect");
    if (sortSelect) {
        sortSelect.addEventListener("change", () => {
            state.sort = sortSelect.value;
            state.page = 1;
            loadBooks();
        });
    }

    const prevPageBtn = $("prevPageBtn");
    if (prevPageBtn) prevPageBtn.addEventListener("click", () => goToPage(state.page - 1));
    const nextPageBtn = $("nextPageBtn");
    if (nextPageBtn) nextPageBtn.addEventListener("click", () => goToPage(state.page + 1));

    const locationAddForm = $("locationAddForm");
    if (locationAddForm) {
        locationAddForm.addEventListener("submit", (event) => {
            event.preventDefault();
            addLocation($("newLocationInput").value);
        });
    }

    const locationsManagerList = $("locationsManagerList");
    if (locationsManagerList) {
        locationsManagerList.addEventListener("click", (event) => {
            const renameButton = event.target.closest("[data-rename-location]");
            if (renameButton) {
                const id = Number(renameButton.dataset.renameLocation);
                const input = document.querySelector(`[data-location-name="${id}"]`);
                if (input) renameLocation(id, input.value);
                return;
            }
            const deleteButton = event.target.closest("[data-delete-location]");
            if (deleteButton) {
                deleteLocation(Number(deleteButton.dataset.deleteLocation));
            }
        });
        locationsManagerList.addEventListener("keydown", (event) => {
            if (event.key === "Enter" && event.target.matches("[data-location-name]")) {
                event.preventDefault();
                const id = Number(event.target.dataset.locationName);
                renameLocation(id, event.target.value);
            }
        });
    }

    document.querySelectorAll("[data-manage-locations]").forEach((button) => {
        button.addEventListener("click", openLocationsDialog);
    });

    const bookList = $("bookList");
    if (bookList) {
        bookList.addEventListener("change", (event) => {
            const input = event.target.closest("[data-location-input]");
            if (!input) return;
            const id = Number(input.dataset.locationInput);
            const book = state.books.find((item) => item.id === id);
            const original = book && book.location ? book.location : "";
            if (input.value.trim() === original.trim()) return;
            updateBookLocation(id, input.value);
        });

        bookList.addEventListener("click", (event) => {
            const deleteButton = event.target.closest("[data-delete]");
            if (!deleteButton) return;
            const id = Number(deleteButton.dataset.delete);
            if (!window.confirm("Delete this book copy?")) return;
            deleteBook(id);
        });
    }

    initFacets();
    loadBooks();
}

if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", init);
} else {
    init();
}
