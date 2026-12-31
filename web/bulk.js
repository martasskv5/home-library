"use strict";

/* -----------------------------------------------------------------
   ISBN PARSING
   ----------------------------------------------------------------- */
/** A valid ISBN-10 or ISBN-13 without separators as ISBN-13, otherwise "". */
function toIsbn13(raw) {
    if (/^97[89]\d{10}$/.test(raw)) return isbn13CheckDigit(raw) === raw[12] ? raw : "";
    if (!/^\d{9}[\dX]$/.test(raw)) return "";
    const sum = [...raw].reduce((total, ch, index) => total + (10 - index) * (ch === "X" ? 10 : Number(ch)), 0);
    if (sum % 11 !== 0) return "";
    const base = `978${raw.slice(0, 9)}`;
    return base + isbn13CheckDigit(base);
}

/** "75 011 73 05" -> "75-011-73", the number of a Czechoslovak book from before ISBNs, otherwise "". */
function toPublicationNumber(raw) {
    const hyphen = "[\\s\\-\\u2010-\\u2014\\u2212]*";
    const pattern = `^\\s*(\\d{2})${hyphen}(\\d{3})${hyphen}(\\d{2})(?:\\s+\\d{1,2}(?:/\\d{1,2})?)?\\s*$`;
    const match = raw.match(new RegExp(pattern));
    return match ? match.slice(1).join("-") : "";
}

function isbn13CheckDigit(digits) {
    let sum = 0;
    for (let index = 0; index < 12; index += 1) sum += Number(digits[index]) * (index % 2 ? 3 : 1);
    return String((10 - (sum % 10)) % 10);
}

function compactIsbn(text) {
    return text.replace(/[\s\-\u2010-\u2014\u2212]/g, "").toUpperCase();
}

/** Split a run made up entirely of ISBNs, or return null. Scanners may send no separator at all. */
function splitIsbnRun(run) {
    if (!run) return [];
    for (const length of [13, 10]) {
        const isbn = toIsbn13(run.slice(0, length));
        const rest = isbn && splitIsbnRun(run.slice(length));
        if (rest) return [isbn, ...rest];
    }
    return null;
}

/** Pick the ISBN-13s out of a run that also contains something else. */
function findIsbn13s(run) {
    const isbns = [];
    let rest = "";
    for (let index = 0; index < run.length; ) {
        const candidate = run.slice(index, index + 13);
        const isbn = candidate.length === 13 && toIsbn13(candidate);
        if (isbn) {
            isbns.push(isbn);
            rest += " ";
            index += 13;
        } else {
            rest += run[index];
            index += 1;
        }
    }
    return { isbns, rest: rest.trim().replace(/ +/g, " ") };
}

/** All ISBNs and publication numbers in scanned, typed or pasted text; `rest` is what could not be recognised. */
function parseIsbns(text) {
    const isbns = [];
    const rest = [];
    const parse = (part) => {
        const run = compactIsbn(part);
        const all = splitIsbnRun(run);
        if (all) return all;
        const number = toPublicationNumber(part);
        if (number) return [number];
        // The spaces may separate ISBNs rather than the digits of one.
        const words = part.trim().split(/\s+/);
        if (words.length > 1) return words.flatMap(parse);
        const found = findIsbn13s(run);
        if (found.rest) rest.push(found.rest);
        return found.isbns;
    };
    for (const line of text.split(/[\n\r,;]+/)) isbns.push(...parse(line));
    return { isbns, rest: rest.join("\n") };
}

/* -----------------------------------------------------------------
   BULK ADD
   ----------------------------------------------------------------- */
const MAX_COPIES = 99;

// Items: { isbn, status: waiting|loading|found|missing|failed, book, owned, copies, title, authors,
// error, conflict, el }, oldest first; shown newest first.
const bulk = {
    items: [],
    lookingUp: false,
    saving: false,
    photosBusy: false,
};

function showBulkStatus(message, kind) {
    const el = $("bulkStatus");
    el.hidden = !message;
    el.textContent = message;
    el.className = `status status-${kind || "info"}`;
}

function openBulkDialog() {
    showBulkStatus("");
    renderBulkLocations();
    $("bulkList").replaceChildren();
    bulk.items.forEach(showBulkItem);
    updateBulkSummary();
    if (!$("bulkDialog").open) $("bulkDialog").showModal();
    $("bulkInput").focus();
}

function renderBulkLocations() {
    const select = $("bulkLocation");
    const current = select.value;
    select.innerHTML = locationOptionsHtml("");
    select.value = state.locations.some((loc) => loc.name === current) ? current : "";
}

function addBulkIsbns(isbns) {
    const repeated = new Set();
    for (const isbn of isbns) {
        if (bulk.items.some((item) => item.isbn === isbn)) {
            repeated.add(isbn);
            continue;
        }
        const item = { isbn, status: "waiting", owned: 0, copies: 1, title: "", authors: "", error: "" };
        bulk.items.push(item);
        showBulkItem(item);
    }
    showBulkStatus(repeated.size ? t("bulk.repeated", { isbns: [...repeated].join(", ") }) : "", "info");
    updateBulkSummary();
    runBulkLookups();
}

/** Move complete ISBN-13s from the field to the list as they are scanned or typed. */
function takeScannedIsbns() {
    const input = $("bulkInput");
    const { isbns, rest } = findIsbn13s(compactIsbn(input.value));
    if (!isbns.length) return;
    input.value = rest;
    addBulkIsbns(isbns);
}

/** Take everything in the field, ISBN-10s included, and report what is not an ISBN. */
function submitBulkInput() {
    const input = $("bulkInput");
    const { isbns, rest } = parseIsbns(input.value);
    input.value = rest;
    addBulkIsbns(isbns);
    if (rest) showBulkStatus(t("bulk.unrecognised"), "error");
    input.focus();
}

async function runBulkLookups() {
    if (bulk.lookingUp) return;
    bulk.lookingUp = true;
    try {
        for (;;) {
            const item = bulk.items.find(({ status }) => status === "waiting");
            if (!item) break;
            const pause = await lookUpBulkItem(item);
            updateBulkSummary();
            if (pause) await new Promise((resolve) => window.setTimeout(resolve, pause * 1000));
        }
    } finally {
        bulk.lookingUp = false;
    }
}

/** Returns the seconds to wait before the next lookup. */
async function lookUpBulkItem(item) {
    item.status = "loading";
    item.error = "";
    renderBulkItem(item);
    let pause = 0;
    try {
        const response = await fetch(`/api/lookup?isbn=${item.isbn}`);
        const data = await readJson(response);
        if (response.ok) {
            item.status = "found";
            item.book = data;
            item.owned = Number(data.alreadyOwnedCount || 0);
            // Another copy of an owned book is added only when asked for.
            if (item.owned) item.copies = 0;
        } else if (response.status === 404) {
            item.status = "missing";
        } else if (response.status === 429) {
            item.status = "waiting";
            item.error = apiError(response, data, "add.lookupFailed");
            pause = Math.min(Number(response.headers.get("Retry-After")) || 60, 300);
        } else {
            item.status = "failed";
            item.error = apiError(response, data, "add.lookupFailed");
        }
    } catch (_) {
        item.status = "failed";
        item.error = t("add.metadataUnreachable");
    }
    renderBulkItem(item);
    return pause;
}

/** Copies that saving would add now. */
function bulkCopies(item) {
    const ready = item.status === "found" || (item.status === "missing" && item.title.trim() !== "");
    return ready ? item.copies : 0;
}

function updateBulkSummary() {
    const copies = bulk.items.reduce((total, item) => total + bulkCopies(item), 0);
    const pending = bulk.items.filter(({ status }) => status === "waiting" || status === "loading").length;
    $("bulkSaveBtn").textContent = tn("bulk.save", copies);
    $("bulkSaveBtn").disabled = bulk.saving || copies === 0;
    $("bulkClearBtn").disabled = bulk.saving || bulk.items.length === 0;
    $("bulkPending").textContent = pending ? tn("bulk.pending", pending) : "";
}

function showBulkItem(item) {
    item.el = document.createElement("li");
    item.el.className = "bulk-item";
    item.el.dataset.isbn = item.isbn;
    renderBulkItem(item);
    $("bulkList").prepend(item.el);
}

// Rows are drawn one by one, so that a finished lookup never disturbs typing in another row.
function renderBulkItem(item) {
    const book = item.book || {};
    const coverUrl = safeHttpUrl(book.coverUrl);
    const notes = [];
    if (item.status === "waiting") notes.push(t("bulk.waiting"));
    if (item.status === "loading") notes.push(t("bulk.loading"));
    if (item.status === "missing") notes.push(t("bulk.missing"));
    if (item.owned) notes.push(tn("add.owned", item.owned));
    if (item.error) notes.push(item.error);
    const details = [(book.authors || []).join(", "), book.publishedYear, numberText(item.isbn)].filter(Boolean);
    const field = (name, label) =>
        `<input type="text" data-bulk-field="${name}" value="${escapeHtml(item[name])}" placeholder="${escapeHtml(label)}" aria-label="${escapeHtml(label)}" autocomplete="off">`;

    item.el.innerHTML = `<div class="bulk-cover">${
        coverUrl ? `<img class="book-cover" src="${escapeHtml(coverUrl)}" alt="" loading="lazy">` : COVER_PLACEHOLDER
    }</div>
      <div class="bulk-main">
        ${book.title ? `<p class="bulk-title">${escapeHtml(book.title)}</p>` : ""}
        <p class="bulk-details">${escapeHtml(details.join(" · "))}</p>
        ${notes.length ? `<p class="bulk-note${item.error ? " bulk-note-error" : ""}">${escapeHtml(notes.join(" "))}</p>` : ""}
        ${item.status === "missing" ? `<div class="bulk-manual">${field("title", t("manual.title"))}${field("authors", t("manual.authors"))}</div>` : ""}
      </div>
      <div class="bulk-actions">
        ${item.status === "failed" ? `<button type="button" class="btn btn-small btn-secondary" data-bulk-retry>${escapeHtml(t("bulk.retry"))}</button>` : ""}
        ${
            item.status === "found" || item.status === "missing"
                ? `<label class="bulk-copies">${escapeHtml(t("bulk.copies"))}
          <input type="number" min="0" max="${MAX_COPIES}" inputmode="numeric" data-bulk-field="copies" value="${item.copies}"></label>`
                : ""
        }
        <button type="button" class="btn btn-small btn-secondary" data-bulk-remove aria-label="${escapeHtml(t("bulk.remove", item))}">✕</button>
      </div>`;
}

function removeBulkItem(item) {
    bulk.items = bulk.items.filter((other) => other !== item);
    item.el.remove();
}

async function saveBulk() {
    if (bulk.saving) return;
    bulk.saving = true;
    updateBulkSummary();
    showBulkStatus(t("bulk.saving"), "info");
    const location = $("bulkLocation").value || null;
    let saved = 0;
    let problem = "";
    try {
        for (const item of bulk.items.filter(({ status }) => status === "found" || status === "missing")) {
            if (item.status === "missing" && !item.title.trim()) continue;
            item.error = "";
            item.conflict = false;
            while (bulkCopies(item) > 0 && bulk.items.includes(item)) {
                const book = item.book || { isbn13: item.isbn, title: item.title.trim(), authors: item.authors };
                const response = await fetch("/api/books", {
                    method: "POST",
                    headers: { "Content-Type": "application/json" },
                    body: JSON.stringify({ ...bookPayload(book, location), confirmDuplicate: item.owned > 0 }),
                });
                const data = await readJson(response);
                if (response.status === 409) {
                    // Someone else added it since the lookup: let the user decide again.
                    item.owned = Number(data.alreadyOwnedCount || 1);
                    item.copies = 0;
                    item.conflict = true;
                } else if (!response.ok) {
                    item.error = apiError(response, data, "add.saveFailed");
                    problem = t("bulk.someFailed");
                    break;
                } else {
                    saved += 1;
                    item.owned += 1;
                    item.copies -= 1;
                }
            }
            if (item.error || item.conflict) renderBulkItem(item);
            else removeBulkItem(item);
        }
    } catch (_) {
        problem = t("common.unreachable");
    }
    bulk.saving = false;
    updateBulkSummary();
    showBulkStatus([saved ? tn("bulk.saved", saved) : "", problem].filter(Boolean).join(" "), problem ? "error" : "success");
    if (saved) {
        state.page = 1;
        await refresh();
    }
    $("bulkInput").focus();
}

async function addBulkPhotos(files) {
    if (!files.length || bulk.photosBusy) return;
    bulk.photosBusy = true;
    $("bulkCameraInput").disabled = true;
    $("bulkPhotosInput").disabled = true;
    const isbns = [];
    const failed = [];
    for (const [index, file] of files.entries()) {
        showBulkStatus(t("bulk.photo", { index: index + 1, total: files.length }), "info");
        try {
            const { response, data } = await decodeBarcodePhoto(file);
            if (response.ok) isbns.push(...data.isbns);
            else failed.push(`${file.name}: ${apiError(response, data, "add.decodeFailed")}`);
        } catch (_) {
            failed.push(`${file.name}: ${t("common.unreachable")}`);
        }
    }
    bulk.photosBusy = false;
    $("bulkCameraInput").disabled = false;
    $("bulkPhotosInput").disabled = false;
    addBulkIsbns(isbns);
    if (failed.length) showBulkStatus(failed.join("\n"), "error");
}

function initBulk() {
    const input = $("bulkInput");
    $("openBulkBtn").addEventListener("click", async () => {
        await closeAddDialog();
        openBulkDialog();
    });
    $("bulkMenuBtn").addEventListener("click", openBulkDialog);
    // Closing keeps the list, and its lookups go on.
    $("closeBulkBtn").addEventListener("click", () => $("bulkDialog").close());
    window.addEventListener("beforeunload", (event) => {
        if (bulk.items.length) event.preventDefault();
    });

    input.addEventListener("input", (event) => {
        if (event.inputType === "insertFromPaste") submitBulkInput();
        else takeScannedIsbns();
    });
    input.addEventListener("keydown", (event) => {
        if (event.key !== "Enter" || event.shiftKey) return;
        event.preventDefault();
        if (input.value.trim()) submitBulkInput();
    });
    $("bulkForm").addEventListener("submit", (event) => {
        event.preventDefault();
        submitBulkInput();
    });
    for (const picker of [$("bulkCameraInput"), $("bulkPhotosInput")]) {
        picker.addEventListener("change", () => {
            const files = [...picker.files];
            picker.value = ""; // allow choosing the same photo again
            addBulkPhotos(files);
        });
    }

    const list = $("bulkList");
    const itemOf = (el) => bulk.items.find((item) => item.el === el.closest(".bulk-item"));
    list.addEventListener("input", (event) => {
        const item = itemOf(event.target);
        if (!item) return;
        const { value, dataset } = event.target;
        item[dataset.bulkField] =
            dataset.bulkField === "copies"
                ? Math.min(Math.max(Math.trunc(Number(value)) || 0, 0), MAX_COPIES)
                : value;
        updateBulkSummary();
    });
    list.addEventListener("click", (event) => {
        const item = itemOf(event.target);
        if (!item) return;
        if (event.target.closest("[data-bulk-remove]")) {
            removeBulkItem(item);
            input.focus();
        } else if (event.target.closest("[data-bulk-retry]")) {
            item.status = "waiting";
            item.error = "";
            renderBulkItem(item);
            runBulkLookups();
        }
        updateBulkSummary();
    });
    list.addEventListener("error", replaceBrokenCover, true);

    $("bulkSaveBtn").addEventListener("click", saveBulk);
    $("bulkClearBtn").addEventListener("click", () => {
        if (!window.confirm(tn("bulk.confirmClear", bulk.items.length))) return;
        [...bulk.items].forEach(removeBulkItem);
        showBulkStatus("");
        updateBulkSummary();
        input.focus();
    });
}
