"use strict";

const UNASSIGNED_FILTER = "__unassigned__";
const COVER_PLACEHOLDER = '<div class="book-cover cover-placeholder" aria-hidden="true">📖</div>';

const MIN_PAGE_SIZE = 24;
const MAX_PAGE_SIZE = 100; // API limit

// How many filter values the sidebar shows before "Show more". Authors have no such button:
// the box above them finds the rest.
const AUTHORS_SHOWN = 8;
const GENRES_SHOWN = 10;
const YEARS_SHOWN = 12;

const SOURCE_NAMES = { databazeknih: "Databáze knih", martinus: "Martinus", openlibrary: "Open Library" };

/** "library+martinus" -> "Library catalogue, Martinus" */
function sourceNames(source) {
    const name = (key) => (key === "library" ? t("book.libraryCatalogue") : SOURCE_NAMES[key] || key);
    return String(source || "").split("+").map(name).join(", ");
}

const state = {
    locations: [],
    books: [],
    totalBooks: 0,
    page: 1,
    pageSize: MIN_PAGE_SIZE, // grows to fill the last row, see fitPageSize()
    sort: "newest",
    requestToken: 0,
    bookId: null, // book shown on the detail page; null in the library
    bookToken: 0,
    libraryScroll: 0,
    selectedLocation: "",
    facetAuthor: "",
    facetAuthorExact: false, // picked from the list, not typed
    facetGenre: "",
    facetYearMin: "",
    facetYearMax: "",
    facets: { authors: [], genres: [], years: [] },
    allGenres: false,
    allYears: false,
    preview: null,
    manualMode: false,
    lookupToken: 0,
    searchTimer: null,
    toastTimer: null,
    locationsBusy: false,
    scan: null,
    scanToken: 0,
    scanStarting: false,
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

/** A number this app gave to a book that has none. */
function isOwnNumber(number) {
    return String(number).startsWith("HL-");
}

/** Books from before ISBNs have a publication number, which is stored with hyphens. */
function numberLabel(number) {
    if (isOwnNumber(number)) return t("book.ownNumber");
    return String(number).includes("-") ? t("book.publicationNumber") : "ISBN";
}

function numberText(number) {
    return `${numberLabel(number)} ${number}`;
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
    const scanBtn = $("scanBtn");
    if (scanBtn) {
        scanBtn.setAttribute("aria-expanded", "false");
    }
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

async function loadBooks() {
    const requestToken = ++state.requestToken;
    const params = new URLSearchParams();
    const q = $("searchInput").value.trim();
    if (q) params.set("q", q);
    if (state.selectedLocation) params.set("location", state.selectedLocation);
    if (state.facetAuthor) {
        params.set("author", state.facetAuthor);
        if (state.facetAuthorExact) params.set("authorExact", "true");
    }
    if (state.facetGenre) params.set("genre", state.facetGenre);
    const yearMin = Number.parseInt(state.facetYearMin, 10);
    const yearMax = Number.parseInt(state.facetYearMax, 10);
    if (Number.isFinite(yearMin)) params.set("yearMin", String(yearMin));
    if (Number.isFinite(yearMax)) params.set("yearMax", String(yearMax));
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
            showLibraryStatus(apiError(booksResponse, data, "library.loadFailed"), "error");
            return;
        }
        if (!locationsResponse.ok) {
            showLibraryStatus(
                apiError(locationsResponse, locationsData, "library.locationsLoadFailed"),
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
        state.facets = data.facets || { authors: [], genres: [], years: [] };

        showLibraryStatus("");
        renderLocationControls();
        renderBulkLocations();
        renderFilterPills();
        renderFacetPills();
        renderBooks(books);
        renderPagination(total);
        $("bookCount").textContent = total ? `(${total})` : "";
        const empty = $("emptyLibrary");
        empty.hidden = books.length > 0;
        empty.textContent =
            q ||
            state.selectedLocation ||
            state.facetAuthor ||
            state.facetGenre ||
            state.facetYearMin ||
            state.facetYearMax
                ? t("library.noMatch")
                : t("library.empty");
    } catch (_) {
        if (requestToken !== state.requestToken) return;
        showLibraryStatus(t("library.unreachable"), "error");
    }
}

function renderFilterPills() {
    const container = $("filterPills");
    if (!container) return;
    const items = [
        { value: "", label: t("library.all") },
        { value: UNASSIGNED_FILTER, label: t("locations.unassigned") },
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
/** Buttons for the first `limit` values. The selected one is always there, so it can be cleared. */
function renderFacet(container, facets, limit, selected, onToggle) {
    const isSelected = (facet) => facet.name.toLowerCase() === selected.toLowerCase();
    const shown = facets.slice(0, limit);
    if (selected && !shown.some(isSelected)) {
        shown.push(facets.find(isSelected) || { name: selected, count: 0 });
    }
    container.replaceChildren(
        ...shown.map((facet) => {
            const active = isSelected(facet);
            const pill = document.createElement("button");
            pill.type = "button";
            pill.className = `pill${active ? " active" : ""}`;
            pill.setAttribute("aria-pressed", String(active));
            const count = document.createElement("span");
            count.className = "pill-count";
            count.textContent = facet.count;
            pill.append(facet.name, " ", count);
            pill.addEventListener("click", () => {
                onToggle(active ? "" : facet.name);
                filtersChanged();
            });
            return pill;
        }),
    );
}

function renderFacetToggle(button, count, limit, expanded) {
    button.hidden = count <= limit;
    button.textContent = expanded ? t("facets.showLess") : t("facets.showMore");
    button.setAttribute("aria-expanded", String(expanded));
}

function renderFacetPills() {
    const { authors, genres, years } = state.facets;

    // While a name is being typed, offer the authors it matches.
    const typed = state.facetAuthor.toLowerCase();
    const picked = state.facetAuthorExact ? state.facetAuthor : "";
    const offered = picked ? authors : authors.filter((facet) => facet.name.toLowerCase().includes(typed));
    renderFacet($("authorPills"), offered, AUTHORS_SHOWN, picked, (name) => {
        state.facetAuthor = name;
        state.facetAuthorExact = Boolean(name);
        $("facetAuthor").value = name;
    });

    renderFacet($("genrePills"), genres, state.allGenres ? Infinity : GENRES_SHOWN, state.facetGenre, (name) => {
        state.facetGenre = name;
    });
    renderFacetToggle($("moreGenresBtn"), genres.length, GENRES_SHOWN, state.allGenres);

    const year = state.facetYearMin === state.facetYearMax ? state.facetYearMin : "";
    renderFacet($("yearPills"), years, state.allYears ? Infinity : YEARS_SHOWN, year, (name) => {
        state.facetYearMin = name;
        state.facetYearMax = name;
        $("facetYearMin").value = name;
        $("facetYearMax").value = name;
    });
    renderFacetToggle($("moreYearsBtn"), years.length, YEARS_SHOWN, state.allYears);
}

function filtersChanged() {
    state.page = 1;
    loadBooks();
}

function initFacets() {
    for (const id of ["facetAuthor", "facetYearMin", "facetYearMax"]) {
        $(id).addEventListener("input", () => {
            state[id] = $(id).value.trim();
            if (id === "facetAuthor") state.facetAuthorExact = false;
            filtersChanged();
        });
    }
    $("moreGenresBtn").addEventListener("click", () => {
        state.allGenres = !state.allGenres;
        renderFacetPills();
    });
    $("moreYearsBtn").addEventListener("click", () => {
        state.allYears = !state.allYears;
        renderFacetPills();
    });
    $("resetFacetsBtn").addEventListener("click", () => {
        state.facetGenre = "";
        state.facetAuthorExact = false;
        for (const id of ["facetAuthor", "facetYearMin", "facetYearMax"]) {
            state[id] = "";
            $(id).value = "";
        }
        filtersChanged();
    });
}

/* -----------------------------------------------------------------
   LOCATION SELECT & MANAGE
   ----------------------------------------------------------------- */
function renderLocationControls() {
    const select = $("locationSelect");
    if (!select) return;
    const current = select.value;
    select.innerHTML = [
        `<option value="">${escapeHtml(t("locations.unassigned"))}</option>`,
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
function coverHtml(book) {
    // The server answers with its saved copy, or redirects to the original until it has one.
    return book.coverUrl
        ? `<img class="book-cover" src="/api/books/${book.id}/cover" alt="" loading="lazy">`
        : COVER_PLACEHOLDER;
}

function replaceBrokenCover(event) {
    if (event.target.matches("img.book-cover")) event.target.outerHTML = COVER_PLACEHOLDER;
}

function locationOptionsHtml(current) {
    const selected = (current || "").toLowerCase();
    const options = state.locations.map((loc) => ({ value: loc.name, label: loc.name }));
    if (selected && !options.some((option) => option.value.toLowerCase() === selected)) {
        options.push({ value: current, label: t("book.notInList", { name: current }) });
    }
    options.unshift({ value: "", label: t("locations.unassigned") });
    return options
        .map(
            ({ value, label }) =>
                `<option value="${escapeHtml(value)}"${value.toLowerCase() === selected ? " selected" : ""}>${escapeHtml(label)}</option>`,
        )
        .join("");
}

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
            const metaLine = [meta, numberText(book.isbn13)].filter(Boolean).join(" · ");
            return `<article class="book-item" data-book-id="${book.id}">
        <a class="book-cover-link" href="/books/${book.id}" data-book-link="${book.id}" tabindex="-1" aria-hidden="true">${coverHtml(book)}</a>
        <div class="book-main">
          <h3 class="book-title"><a href="/books/${book.id}" data-book-link="${book.id}">${escapeHtml(book.title)}</a></h3>
          ${book.subtitle ? `<p class="book-subtitle">${escapeHtml(book.subtitle)}</p>` : ""}
          <p class="book-authors">${escapeHtml(authors || t("book.unknownAuthor"))}</p>
          <p class="book-meta">${escapeHtml(metaLine)}</p>
          <div class="book-location-row">
            <label class="sr-only" for="book-location-${book.id}">${escapeHtml(t("book.locationFor", { title: book.title }))}</label>
            <select id="book-location-${book.id}" class="book-location-select" data-location-input="${book.id}">
              ${locationOptionsHtml(book.location)}
            </select>
            <button type="button" class="btn btn-small btn-danger" data-delete="${book.id}" aria-label="${escapeHtml(t("book.deleteNamed", { title: book.title }))}">${escapeHtml(t("book.delete"))}</button>
          </div>
        </div>
      </article>`;
        })
        .join("");
}

/* -----------------------------------------------------------------
   BOOK DETAIL PAGE
   ----------------------------------------------------------------- */
function navigate(path) {
    if (path === window.location.pathname) {
        window.scrollTo(0, 0);
        return;
    }
    if (state.bookId === null) state.libraryScroll = window.scrollY;
    window.history.pushState(null, "", path);
    showRoute();
}

/** Show the page the address points to: /books/{id}, or the library for anything else. */
function showRoute() {
    const match = window.location.pathname.match(/^\/books\/(\d+)$/);
    const wasOnBook = state.bookId !== null;
    state.bookId = match ? Number(match[1]) : null;
    $("bookPage").hidden = !match;
    $("libraryPage").hidden = Boolean(match);
    $("librarySidebar").hidden = Boolean(match);
    if (match) {
        $("bookDetail").innerHTML = "";
        showBookStatus(t("book.loading"), "info");
        window.scrollTo(0, 0);
        loadBookDetail();
    } else {
        state.bookToken += 1;
        document.title = t("app.title");
        if (wasOnBook) window.scrollTo(0, state.libraryScroll);
    }
}

function showBookStatus(message, kind) {
    const el = $("bookStatus");
    el.hidden = !message;
    el.textContent = message;
    el.className = `status status-${kind || "info"}`;
}

/** Report a problem on whichever page is open. */
function showPageError(message) {
    if (state.bookId === null) showLibraryStatus(message, "error");
    else showBookStatus(message, "error");
}

async function loadBookDetail() {
    const token = ++state.bookToken;
    try {
        const [response, locationsResponse] = await Promise.all([
            fetch(`/api/books/${state.bookId}`),
            fetch("/api/locations"),
        ]);
        const [book, locationsData] = await Promise.all([readJson(response), readJson(locationsResponse)]);
        if (token !== state.bookToken) return;
        if (!response.ok) {
            $("bookDetail").innerHTML = "";
            document.title = t("app.title");
            showBookStatus(apiError(response, book, "book.loadFailed"), "error");
            return;
        }
        if (Array.isArray(locationsData.locations)) state.locations = locationsData.locations;
        showBookStatus("");
        renderBookDetail(book);
    } catch (_) {
        if (token !== state.bookToken) return;
        showBookStatus(t("common.unreachable"), "error");
    }
}

function renderBookDetail(book) {
    document.title = `${book.title} – ${t("app.title")}`;
    const added = new Date(book.createdAt);
    const facts = [
        [t("book.publisher"), book.publisher],
        [t("book.published"), book.publishedYear],
        [t("book.pages"), book.pages],
        [t("book.language"), book.language && languageName(book.language)],
        [t("book.rating"), book.rating === null ? null : `${book.rating.toLocaleString(language)} / 5`],
        [numberLabel(book.isbn13), book.isbn13],
        [t("book.added"), Number.isNaN(added.getTime()) ? null : added.toLocaleDateString(language)],
    ].filter(([, value]) => value);
    const sourceUrl = safeHttpUrl(book.sourceUrl);

    $("bookDetail").innerHTML = `<article class="book-detail">
        <div class="book-detail-cover">${coverHtml(book)}</div>
        <div class="book-detail-main">
          <h2 class="book-detail-title">${escapeHtml(book.title)}</h2>
          ${book.subtitle ? `<p class="subtitle">${escapeHtml(book.subtitle)}</p>` : ""}
          <p class="authors">${escapeHtml(book.authors.join(", ") || t("book.unknownAuthor"))}</p>
          <dl class="meta-grid">
            ${facts.map(([label, value]) => `<div><dt>${escapeHtml(label)}</dt><dd>${escapeHtml(value)}</dd></div>`).join("")}
          </dl>
          ${
              book.genres.length
                  ? `<h3>${escapeHtml(t("book.genres"))}</h3>
          <ul class="genre-list">${book.genres.map((genre) => `<li>${escapeHtml(genre)}</li>`).join("")}</ul>`
                  : ""
          }
          <h3>${escapeHtml(t("book.description"))}</h3>
          <p class="book-detail-description">${escapeHtml(book.description || t("book.noDescription"))}</p>
          ${sourceUrl ? `<p class="source-line"><a href="${escapeHtml(sourceUrl)}" target="_blank" rel="noopener noreferrer">${escapeHtml(t("book.viewSource"))}</a></p>` : ""}
          <div class="book-detail-actions">
            <label class="field"><span>${escapeHtml(t("locations.location"))}</span>
              <select data-location-input="${book.id}">${locationOptionsHtml(book.location)}</select>
            </label>
            ${book.sourceUrl ? "" : `<button type="button" class="btn btn-secondary" data-look-up-again="${book.id}">${escapeHtml(t("book.lookUpAgain"))}</button>`}
            <button type="button" class="btn btn-danger" data-delete="${book.id}">${escapeHtml(t("book.delete"))}</button>
          </div>
        </div>
      </article>`;
}

/** Reload everything on screen after a change. */
async function refresh() {
    await Promise.all([loadBooks(), state.bookId === null ? null : loadBookDetail()]);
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
    $("previewLanguage").textContent = book.language ? languageName(book.language) : "—";
    $("previewIsbnLabel").textContent = numberLabel(book.isbn13);
    $("previewIsbn").textContent = book.isbn13 || "—";

    const ownedCount = Number(book.alreadyOwnedCount || 0);
    const ownedEl = $("previewOwned");
    if (ownedCount > 0) {
        ownedEl.textContent = tn("add.owned", ownedCount);
        ownedEl.hidden = false;
    } else {
        ownedEl.hidden = true;
        ownedEl.textContent = "";
    }

    $("previewDescription").textContent = book.description || t("book.noDescription");

    const sourceEl = $("previewSource");
    sourceEl.textContent = "";
    sourceEl.append(t("book.metadataFrom", { source: sourceNames(book.source) }));
    const sourceUrl = safeHttpUrl(book.sourceUrl);
    if (sourceUrl) {
        const link = document.createElement("a");
        link.href = sourceUrl;
        link.target = "_blank";
        link.rel = "noopener noreferrer";
        link.textContent = t("book.viewSource");
        sourceEl.append(" · ", link);
    }

    $("saveBtn").textContent = t("add.save");
    $("locationSelect").value = "";
    markQuickLocation();
}

/** Without a number, the book gets one of this app when it is saved. */
function showManualForm(rawIsbn) {
    state.preview = null;
    state.manualMode = true;
    $("manualForm").reset();
    $("manualIsbn").textContent = String(rawIsbn || "").trim();
    $("manualNotFound").hidden = !rawIsbn;
    $("manualNoNumber").hidden = Boolean(rawIsbn);
    $("previewContent").hidden = true;
    $("manualForm").hidden = false;
    $("addCard").hidden = false;
    $("saveBtn").textContent = t("add.saveManually");
    $("locationSelect").value = "";
    markQuickLocation();
    window.setTimeout(() => $("manualTitle").focus(), 50);
}

async function handleLookup(rawIsbn) {
    let isbn = String(rawIsbn || "").trim();
    if (!isbn) {
        showStatus(t("add.enterIsbn"), "error");
        $("isbnInput").focus();
        return;
    }
    const { isbns } = parseIsbns(isbn);
    if (new Set(isbns).size > 1) {
        await closeAddDialog();
        openBulkDialog();
        addBulkIsbns(isbns);
        return;
    }
    if (isbns.length) isbn = isbns[0]; // a scanner may have sent the same one several times
    await stopScanner();
    const token = ++state.lookupToken;
    state.preview = null;
    state.manualMode = false;
    $("addCard").hidden = true;
    $("previewContent").hidden = true;
    $("manualForm").hidden = true;
    showStatus(t("add.lookingUp", { isbn }), "info");
    try {
        const response = await fetch(`/api/lookup?isbn=${encodeURIComponent(isbn)}`);
        const data = await readJson(response);
        if (token !== state.lookupToken) return;
        if (!response.ok) {
            if (response.status === 404) {
                showManualForm(isbn);
            } else {
                showStatus(apiError(response, data, "add.lookupFailed"), "error");
            }
            return;
        }
        showStatus("");
        populatePreview(data);
    } catch (_) {
        if (token !== state.lookupToken) return;
        showStatus(t("add.metadataUnreachable"), "error");
    }
}

/** What to save of a looked-up book. */
function bookPayload(book, location) {
    return {
        isbn13: book.isbn13,
        title: book.title,
        subtitle: book.subtitle || null,
        authors: book.authors || [],
        publisher: book.publisher || null,
        publishedYear: book.publishedYear || null,
        language: book.language || null,
        pages: book.pages || null,
        rating: book.rating || null,
        genres: book.genres || [],
        description: book.description || null,
        coverUrl: book.coverUrl || null,
        sourceId: book.sourceId || null,
        sourceUrl: book.sourceUrl || null,
        location,
    };
}

async function savePreview() {
    const book = state.preview;
    if (!book) return;
    const payload = { ...bookPayload(book, $("locationSelect").value || null), confirmDuplicate: false };
    await submitBook(payload);
}

async function saveManual() {
    const isbn13 = $("manualIsbn").textContent.trim() || null;
    const payload = {
        isbn13,
        ownNumber: !isbn13,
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
                    window.confirm(tn("add.confirmDuplicate", alreadyOwned))
                ) {
                    payload.confirmDuplicate = true;
                    return submitBook(payload);
                }
                return;
            }
            showStatus(apiError(response, data, "add.saveFailed"), "error");
            return;
        }
        showToast(t(data.location ? "add.savedIn" : "add.saved", data), "success");
        await closeAddDialog();
        state.page = 1;
        await refresh();
    } catch (_) {
        showStatus(t("common.unreachable"), "error");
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
            showPageError(apiError(response, data, "book.moveFailed"));
            return;
        }
        showToast(data.location ? t("book.moved", data) : t("book.unassigned"), "success");
        await refresh();
    } catch (_) {
        showPageError(t("common.unreachable"));
    }
}

async function deleteBook(id) {
    try {
        const response = await fetch(`/api/books/${id}`, { method: "DELETE" });
        if (!response.ok) {
            const data = await readJson(response);
            showPageError(apiError(response, data, "book.deleteFailed"));
            return;
        }
        showToast(t("book.deleted"), "success");
        if (state.bookId === id) {
            // Replace, so that going back does not lead to the deleted book.
            window.history.replaceState(null, "", "/");
            showRoute();
        }
        await refresh();
    } catch (_) {
        showPageError(t("common.unreachable"));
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
        showStatus(t("add.scannerMissing"), "error");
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
        console.error(err);
        showStatus(t("add.cameraFailed"), "error");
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
    const scanBtn = $("scanBtn");
    if (scanBtn) {
        scanBtn.setAttribute("aria-expanded", "false");
    }
}

async function decodeBarcodePhoto(file) {
    const formData = new FormData();
    formData.append("file", file);
    const response = await fetch("/api/barcode/decode", { method: "POST", body: formData });
    return { response, data: await readJson(response) };
}

async function handleBarcodeFile(file) {
    if (!file) return;
    await stopScanner();
    showStatus(t("add.processingBarcode"), "info");
    try {
        const { response, data } = await decodeBarcodePhoto(file);
        if (!response.ok) {
            showStatus(apiError(response, data, "add.decodeFailed"), "error");
            $("isbnInput").focus();
            return;
        }
        await handleScannedIsbn(data.isbns.join(" "));
    } catch (_) {
        showStatus(t("common.unreachable"), "error");
        $("isbnInput").focus();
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
        list.innerHTML = `<p class="location-manage-empty">${escapeHtml(t("locations.none"))}</p>`;
        return;
    }
    list.innerHTML = state.locations
        .map(
            (loc) => `<div class="location-manage-row" data-location-row="${loc.id}">
        <label class="sr-only" for="manage-location-${loc.id}">${escapeHtml(t("locations.nameFor", loc))}</label>
        <input id="manage-location-${loc.id}" class="location-name-input" data-location-name="${loc.id}" value="${escapeHtml(loc.name)}" maxlength="80" autocomplete="off">
        <span class="location-count">${escapeHtml(tn("locations.books", loc.bookCount))}</span>
        <div class="location-manage-actions">
          <button type="button" class="btn btn-small btn-secondary" data-rename-location="${loc.id}">${escapeHtml(t("locations.rename"))}</button>
          <button type="button" class="btn btn-small btn-danger" data-delete-location="${loc.id}">${escapeHtml(t("book.delete"))}</button>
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
        showLocationsStatus(t("locations.enterName"), "error");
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
            showLocationsStatus(apiError(response, data, "locations.addFailed"), "error");
            return;
        }
        showLocationsStatus("");
        $("newLocationInput").value = "";
        await refresh();
        renderLocationsManager();
        showToast(t("locations.added", data), "success");
        $("newLocationInput").focus();
    } catch (_) {
        showLocationsStatus(t("common.unreachable"), "error");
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
        showLocationsStatus(t("locations.enterName"), "error");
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
            showLocationsStatus(apiError(response, data, "locations.renameFailed"), "error");
            return;
        }
        if (state.selectedLocation && state.selectedLocation.toLowerCase() === existing.name.toLowerCase()) {
            state.selectedLocation = data.name;
        }
        showLocationsStatus("");
        await refresh();
        renderLocationsManager();
        showToast(t("locations.renamed", data), "success");
    } catch (_) {
        showLocationsStatus(t("common.unreachable"), "error");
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
            ? tn("locations.confirmDeleteUsed", count, existing)
            : t("locations.confirmDelete", existing);
    if (!window.confirm(message)) return;
    state.locationsBusy = true;
    try {
        const response = await fetch(`/api/locations/${id}`, { method: "DELETE" });
        if (!response.ok && response.status !== 404) {
            const data = await readJson(response);
            showLocationsStatus(apiError(response, data, "locations.deleteFailed"), "error");
            return;
        }
        if (state.selectedLocation && state.selectedLocation.toLowerCase() === existing.name.toLowerCase()) {
            state.selectedLocation = "";
        }
        showLocationsStatus("");
        await refresh();
        renderLocationsManager();
        showToast(t("locations.deleted", existing), "success");
    } catch (_) {
        showLocationsStatus(t("common.unreachable"), "error");
    } finally {
        state.locationsBusy = false;
    }
}

/* -----------------------------------------------------------------
   LOOKING UP MANUAL ENTRIES AGAIN
   ----------------------------------------------------------------- */
// Items: { book, status: waiting|loading|found|choose|missing|failed, note, candidates, replaceNumber, giveOwn }
// "choose" means that the title search suggested `candidates`. `replaceNumber` is whether the number
// is not real and the chosen one's should replace it, `giveOwn` whether the book is ticked to get a number of this app.
const again = { items: [], running: false, updated: 0 };

/** Publication numbers with the serial number 999 are hardly ever real. */
function isMadeUpNumber(number) {
    return isOwnNumber(number) || /^\d{2}-999-\d{2}$/.test(number);
}

function newAgainItem(book) {
    const madeUp = isMadeUpNumber(book.isbn13);
    return {
        book,
        status: "waiting",
        note: "",
        candidates: [],
        replaceNumber: madeUp,
        giveOwn: madeUp && !isOwnNumber(book.isbn13),
    };
}

/** Look up a saved book again; the server saves what it finds. */
async function lookUpSavedBook(id, options = {}) {
    const response = await fetch(`/api/books/${id}/lookup`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(options),
    });
    return { response, data: await readJson(response) };
}

async function lookUpOpenBook(button) {
    button.disabled = true;
    try {
        const response = await fetch(`/api/books/${state.bookId}`);
        const book = await readJson(response);
        if (!response.ok) {
            showBookStatus(apiError(response, book, "book.loadFailed"), "error");
            return;
        }
        $("againDialog").showModal();
        if (again.running) return;
        again.items = [newAgainItem(book)];
        runAgain();
    } catch (_) {
        showBookStatus(t("common.unreachable"), "error");
    } finally {
        button.disabled = false;
    }
}

function showAgainStatus(message, kind) {
    const el = $("againStatus");
    el.hidden = !message;
    el.textContent = message;
    el.className = `status bulk-status status-${kind || "info"}`;
}

function candidateHtml(candidate, itemIndex, index) {
    const cover = safeHttpUrl(candidate.coverUrl);
    const url = safeHttpUrl(candidate.sourceUrl);
    const title = escapeHtml([candidate.title, candidate.subtitle].filter(Boolean).join(": "));
    const details = [
        (candidate.authors || []).join(", "),
        candidate.publisher,
        candidate.publishedYear,
        sourceNames(candidate.source),
    ].filter(Boolean);
    return `<li class="candidate">
        ${cover ? `<img src="${escapeHtml(cover)}" alt="" loading="lazy" referrerpolicy="no-referrer" />` : '<span class="candidate-no-cover" aria-hidden="true">📖</span>'}
        <div class="candidate-info">
          <p class="bulk-title">${url ? `<a href="${escapeHtml(url)}" target="_blank" rel="noopener noreferrer">${title}</a>` : title}</p>
          <p class="bulk-details">${escapeHtml(details.join(" · "))}</p>
          ${candidate.byNumber ? `<p class="bulk-note">${escapeHtml(t("again.sameNumber"))}</p>` : ""}
        </div>
        <button type="button" class="btn btn-small btn-secondary" data-choose="${itemIndex}:${index}">${escapeHtml(t("again.choose"))}</button>
      </li>`;
}

function againItemHtml(item, itemIndex) {
    const { book, status, note } = item;
    const details = [book.authors.join(", "), numberText(book.isbn13)].filter(Boolean).join(" · ");
    const noteClass = { found: " bulk-note-success", failed: " bulk-note-error" }[status] || "";
    const checkbox = (name, label) =>
        `<label class="again-check"><input type="checkbox" data-again-check="${itemIndex}:${name}"${item[name] ? " checked" : ""} /> <span>${escapeHtml(label)}</span></label>`;
    const choosing = status === "choose";
    return `<li class="again-item">
        <p class="bulk-title">${escapeHtml(book.title)}</p>
        <p class="bulk-details">${escapeHtml(details)}</p>
        ${note ? `<p class="bulk-note${noteClass}">${escapeHtml(note)}</p>` : ""}
        ${
            choosing
                ? `<ul class="candidate-list">${item.candidates.map((candidate, index) => candidateHtml(candidate, itemIndex, index)).join("")}</ul>
        ${checkbox("replaceNumber", t("again.replaceNumber", { number: book.isbn13 }))}`
                : ""
        }
        ${status === "found" || isOwnNumber(book.isbn13) ? "" : checkbox("giveOwn", t("again.giveOwn"))}
      </li>`;
}

function renderAgain() {
    $("againList").innerHTML = again.items.map(againItemHtml).join("");
    const left = again.items.filter(({ status }) => status === "waiting" || status === "loading").length;
    $("againPending").textContent = again.running && left ? tn("bulk.pending", left) : "";
    const done = ({ status }) => status === "found" || status === "choose";
    $("againStartBtn").disabled = again.running || again.items.every(done);
    renderOwnNumbersButton();
}

function booksForOwnNumbers() {
    return again.items.filter((item) => item.giveOwn && item.status !== "found").map(({ book }) => book);
}

function renderOwnNumbersButton() {
    const count = booksForOwnNumbers().length;
    const button = $("ownNumbersBtn");
    button.hidden = count === 0;
    button.disabled = again.running || again.items.some(({ status }) => status === "loading");
    button.textContent = tn("again.giveOwnTo", count);
}

async function openAgainDialog() {
    $("againDialog").showModal();
    if (again.running) return; // closing the dialog does not stop the lookups
    again.items = [];
    renderAgain();
    showAgainStatus(t("book.loading"), "info");
    try {
        const response = await fetch("/api/books/unmatched");
        const data = await readJson(response);
        if (!response.ok) {
            showAgainStatus(apiError(response, data, "library.loadFailed"), "error");
            return;
        }
        again.items = data.books.map(newAgainItem);
        showAgainStatus(again.items.length ? "" : t("again.none"), "success");
        renderAgain();
    } catch (_) {
        showAgainStatus(t("common.unreachable"), "error");
    }
}

async function runAgain() {
    if (again.running) return;
    again.running = true;
    again.updated = 0;
    showAgainStatus("");
    for (const item of again.items) {
        if (item.status !== "found" && item.status !== "choose") Object.assign(item, { status: "waiting", note: "" });
    }
    for (;;) {
        const item = again.items.find(({ status }) => status === "waiting");
        if (!item) break;
        const pause = await lookUpAgainItem(item);
        renderAgain();
        if (pause) await new Promise((resolve) => window.setTimeout(resolve, pause * 1000));
    }
    again.running = false;
    renderAgain();
    const choices = again.items.filter(({ status }) => status === "choose").length;
    const summary = [tn("again.done", again.updated), choices ? tn("again.toChoose", choices) : ""];
    showAgainStatus(summary.filter(Boolean).join(" "), again.updated ? "success" : "info");
    if (again.updated) await refresh();
}

/** By number, then by title. Returns the seconds to wait before the next lookup. */
async function lookUpAgainItem(item) {
    Object.assign(item, { status: "loading", note: t("bulk.loading"), candidates: [] });
    renderAgain();
    try {
        const { response, data } = await lookUpSavedBook(item.book.id);
        if (response.ok) {
            again.updated += 1;
            Object.assign(item, { status: "found", note: t("again.found", data) });
            return 0;
        }
        if (data.code !== "isbn_not_found" && data.code !== "different_book") {
            return againItemFailed(item, response, data);
        }
        if (data.candidate) {
            item.candidates.push({ ...data.candidate, byNumber: true });
            item.replaceNumber = true; // unless it is this candidate, the number is another book's
        }

        const titleResponse = await fetch(`/api/books/${item.book.id}/candidates`);
        const titleData = await readJson(titleResponse);
        if (titleResponse.ok) item.candidates.push(...titleData.candidates);
        else if (!item.candidates.length) return againItemFailed(item, titleResponse, titleData);
        if (item.candidates.length) Object.assign(item, { status: "choose", note: t("again.isItOneOfThese") });
        else Object.assign(item, { status: "missing", note: t("again.missing") });
    } catch (_) {
        Object.assign(item, { status: "failed", note: t("common.unreachable") });
    }
    return 0;
}

function againItemFailed(item, response, data) {
    const throttled = response.status === 429;
    const note = apiError(response, data, "add.lookupFailed");
    Object.assign(item, { status: throttled ? "waiting" : "failed", note });
    return throttled ? Math.min(Number(response.headers.get("Retry-After")) || 60, 300) : 0;
}

async function chooseCandidate(item, candidate) {
    Object.assign(item, { status: "loading", note: t("bulk.loading") });
    renderAgain();
    let problem = "";
    try {
        const options = candidate.byNumber
            ? { confirm: true }
            : { sourceUrl: candidate.sourceUrl, replaceNumber: item.replaceNumber };
        const { response, data } = await lookUpSavedBook(item.book.id, options);
        if (response.ok) {
            Object.assign(item, { status: "found", book: data, note: t("again.found", data) });
        } else {
            problem = apiError(response, data, "add.lookupFailed");
        }
    } catch (_) {
        problem = t("common.unreachable");
    }
    if (problem) Object.assign(item, { status: "choose", note: problem });
    renderAgain();
    if (!problem) await refresh();
}

async function giveOwnNumbers() {
    const books = booksForOwnNumbers();
    if (!books.length || !window.confirm(tn("again.confirmOwn", books.length))) return;
    $("ownNumbersBtn").disabled = true;
    try {
        const response = await fetch("/api/books/own-numbers", {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify({ ids: books.map(({ id }) => id) }),
        });
        const data = await readJson(response);
        if (!response.ok) {
            showAgainStatus(apiError(response, data, "add.saveFailed"), "error");
            return;
        }
        const changed = new Map(data.books.map((book) => [book.id, book]));
        for (const item of again.items) {
            const book = changed.get(item.book.id);
            if (!book) continue;
            const candidates = item.candidates.filter(({ byNumber }) => !byNumber);
            Object.assign(item, { book, giveOwn: false, replaceNumber: true, candidates });
            if (item.status === "choose" && !candidates.length) {
                Object.assign(item, { status: "missing", note: t("again.missing") });
            }
        }
        showAgainStatus(tn("again.ownGiven", changed.size), "success");
        await refresh();
    } catch (_) {
        showAgainStatus(t("common.unreachable"), "error");
    } finally {
        renderAgain();
    }
}

function initAgain() {
    $("againStartBtn").addEventListener("click", runAgain);
    $("ownNumbersBtn").addEventListener("click", giveOwnNumbers);
    $("againList").addEventListener("click", (event) => {
        const button = event.target.closest("[data-choose]");
        if (!button) return;
        const [itemIndex, index] = button.dataset.choose.split(":").map(Number);
        const item = again.items[itemIndex];
        chooseCandidate(item, item.candidates[index]);
    });
    $("againList").addEventListener("change", (event) => {
        const input = event.target.closest("[data-again-check]");
        if (!input) return;
        const [itemIndex, name] = input.dataset.againCheck.split(":");
        again.items[Number(itemIndex)][name] = input.checked;
        renderOwnNumbersButton();
    });
}

/* -----------------------------------------------------------------
   CSV IMPORT
   ----------------------------------------------------------------- */
function showImportStatus(message, kind) {
    const el = $("importStatus");
    el.hidden = !message;
    el.textContent = message;
    el.className = `status status-${kind || "info"}`;
    $("importErrors").hidden = true;
}

function openImportDialog() {
    $("importForm").reset();
    showImportStatus("");
    $("importDialog").showModal();
}

async function importCsv(file) {
    $("importSubmitBtn").disabled = true;
    showImportStatus(t("import.working"), "info");
    try {
        const response = await fetch("/api/import.csv", {
            method: "POST",
            headers: { "Content-Type": "text/csv" },
            body: file,
        });
        const data = await readJson(response);
        if (!response.ok) {
            showImportStatus(apiError(response, data, "import.failed"), "error");
            return;
        }
        const summary = [tn("import.added", data.imported)];
        if (data.skipped) summary.push(tn("import.skipped", data.skipped));
        if (data.errors.length) summary.push(tn("import.rejected", data.errors.length));
        showImportStatus(summary.join(" "), data.errors.length ? "warn" : "success");
        $("importErrors").hidden = !data.errors.length;
        $("importErrors").innerHTML = data.errors
            .map(({ row, code, value }) => {
                const reason = t(`import.${code}`, { value });
                return `<li>${escapeHtml(t("import.rowError", { row, reason }))}</li>`;
            })
            .join("");
        $("importForm").reset();
        state.page = 1;
        await refresh();
    } catch (_) {
        showImportStatus(t("common.unreachable"), "error");
    } finally {
        $("importSubmitBtn").disabled = false;
    }
}

/* -----------------------------------------------------------------
   PAGINATION
   ----------------------------------------------------------------- */
/**
 * Make a page fill whole rows: the smallest multiple of the current number of columns that is at
 * least MIN_PAGE_SIZE. Stays near the books shown so far. Returns whether the size changed.
 */
function fitPageSize() {
    const list = $("bookList");
    if (!list.clientWidth) return false; // hidden behind a book page
    const columns = getComputedStyle(list).gridTemplateColumns.split(" ").length;
    const size = Math.min(MAX_PAGE_SIZE, Math.ceil(MIN_PAGE_SIZE / columns) * columns);
    if (size === state.pageSize) return false;
    const firstBook = (state.page - 1) * state.pageSize;
    state.pageSize = size;
    state.page = Math.floor(firstBook / size) + 1;
    return true;
}

function initPageSize() {
    fitPageSize();
    // Also runs when the library is shown again after a book page.
    new ResizeObserver(() => {
        if (fitPageSize()) loadBooks();
    }).observe($("bookList"));
}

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
    $("pageInfo").textContent = t("library.pageInfo", { page: state.page, total: totalPages });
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
    if (scanBtn && barcodePhotoInput) {
        scanBtn.addEventListener("click", () => {
            barcodePhotoInput.click();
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

    $("noNumberBtn").addEventListener("click", async () => {
        await stopScanner();
        state.lookupToken += 1; // forget a lookup that is still running
        showStatus("");
        showManualForm("");
    });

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

    for (const container of [$("bookList"), $("bookDetail")]) {
        container.addEventListener("change", (event) => {
            const input = event.target.closest("[data-location-input]");
            if (input) updateBookLocation(Number(input.dataset.locationInput), input.value);
        });
        container.addEventListener("click", (event) => {
            const againButton = event.target.closest("[data-look-up-again]");
            if (againButton) lookUpOpenBook(againButton);
            const deleteButton = event.target.closest("[data-delete]");
            if (!deleteButton || !window.confirm(t("book.confirmDelete"))) return;
            deleteBook(Number(deleteButton.dataset.delete));
        });
        // Image errors do not bubble, so catch them on the way down.
        container.addEventListener("error", replaceBrokenCover, true);
    }

    document.addEventListener("click", (event) => {
        const link = event.target.closest("[data-book-link], [data-library-link]");
        // Leave opening in a new tab or window to the browser.
        if (!link || event.ctrlKey || event.metaKey || event.shiftKey || event.altKey) return;
        event.preventDefault();
        navigate(link.getAttribute("href"));
    });
    window.addEventListener("popstate", showRoute);

    const menu = $("topbarMenu");
    document.addEventListener("click", (event) => {
        // Close after choosing an item or clicking elsewhere, but not while picking a language.
        if (!menu.contains(event.target) || event.target.closest(".menu-item")) menu.open = false;
    });
    menu.addEventListener("keydown", (event) => {
        if (event.key !== "Escape" || !menu.open) return;
        menu.open = false;
        menu.querySelector("summary").focus();
    });

    $("lookUpAgainBtn").addEventListener("click", openAgainDialog);
    initAgain();
    $("closeAgainBtn").addEventListener("click", () => $("againDialog").close());
    $("againDialog").addEventListener("click", (event) => {
        if (event.target === $("againDialog")) $("againDialog").close();
    });

    $("importBtn").addEventListener("click", openImportDialog);
    $("closeImportBtn").addEventListener("click", () => $("importDialog").close());
    $("importDialog").addEventListener("click", (event) => {
        if (event.target === $("importDialog")) $("importDialog").close();
    });
    $("importForm").addEventListener("submit", (event) => {
        event.preventDefault();
        importCsv($("importFile").files[0]);
    });

    const languageSelect = $("languageSelect");
    languageSelect.value = language;
    languageSelect.addEventListener("change", () => {
        setLanguage(languageSelect.value);
        if (state.bookId === null) document.title = t("app.title");
        refresh();
    });

    translatePage();
    showRoute();
    initFacets();
    initPageSize();
    initBulk();
    loadBooks();
}

if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", init);
} else {
    init();
}
