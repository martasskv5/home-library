"use strict";

// UI texts. Keys ending in .one/.few/.other are plural forms (Intl.PluralRules), used through tn().
const TRANSLATIONS = {
    en: {
        "app.title": "Home Library",
        "app.menu": "Menu",
        "app.language": "Language",
        "app.addBook": "Add book",
        "app.importCsv": "Import CSV",
        "app.exportCsv": "Export CSV",

        "facets.filterByAuthor": "Filter by author",
        "facets.authorPlaceholder": "Author…",
        "facets.authors": "Authors",
        "facets.genres": "Genres",
        "facets.years": "Years",
        "facets.yearFrom": "Year from",
        "facets.yearTo": "Year to",
        "facets.from": "From",
        "facets.to": "To",
        "facets.reset": "Reset filters",
        "facets.showMore": "Show more",
        "facets.showLess": "Show less",

        "library.heading": "Library",
        "library.search": "Search library",
        "library.searchPlaceholder": "Search title, author or ISBN",
        "library.sort": "Sort library",
        "library.sortNewest": "Newest first",
        "library.sortTitle": "Title A–Z",
        "library.sortAuthor": "Author A–Z",
        "library.sortYear": "Year (newest)",
        "library.filterByLocation": "Filter by location",
        "library.all": "All",
        "library.pages": "Library pages",
        "library.previous": "← Previous",
        "library.next": "Next →",
        "library.pageInfo": "Page {page} of {total}",
        "library.empty": "Your library is empty. Scan a barcode or type an ISBN to add your first book.",
        "library.noMatch": "No books match your search or filter.",
        "library.loadFailed": "Could not load the library (HTTP {status}).",
        "library.locationsLoadFailed": "Could not load the locations (HTTP {status}).",
        "library.unreachable": "Could not load the library. Check your connection and try again.",

        "book.unknownAuthor": "Unknown author",
        "book.locationFor": "Location for {title}",
        "book.notInList": "{name} (not in list)",
        "book.delete": "Delete",
        "book.deleteNamed": "Delete {title}",
        "book.confirmDelete": "Delete this book copy?",
        "book.deleted": "Book deleted.",
        "book.deleteFailed": "Could not delete (HTTP {status}).",
        "book.moved": "Moved to {location}.",
        "book.unassigned": "Location cleared.",
        "book.moveFailed": "Could not update location (HTTP {status}).",
        "book.back": "← Back to library",
        "book.loading": "Loading…",
        "book.loadFailed": "Could not load the book (HTTP {status}).",
        "book.publisher": "Publisher",
        "book.published": "Published",
        "book.rating": "Rating",
        "book.pages": "Pages",
        "book.language": "Language",
        "book.added": "Added",
        "book.genres": "Genres",
        "book.description": "Description",
        "book.noDescription": "No description available.",
        "book.viewSource": "view source",
        "book.libraryCatalogue": "Library catalogue",
        "book.publicationNumber": "Publication no.",
        "book.lookUpAgain": "Look up again",
        "book.updated": "Details of “{title}” updated.",
        "book.metadataFrom": "Metadata from {source}",

        "add.heading": "Add a book",
        "add.hint": "Scan the ISBN barcode on the back of the book, or type the ISBN below. Older Czech and Slovak books have a number such as 75-011-73 instead.",
        "add.scan": "Scan barcode",
        "add.scanTitle": "Scan barcode by camera or upload a barcode image",
        "add.isbnPlaceholder": "ISBN or e.g. 75-011-73",
        "add.lookUp": "Look up",
        "add.scannerHint": "Hold the barcode inside the frame. It is read automatically.",
        "add.stopCamera": "Stop camera",
        "add.save": "Save to library",
        "add.saveManually": "Save manually",
        "add.cancel": "Cancel",
        "add.owned.one": "You already own {count} copy of this ISBN.",
        "add.owned.other": "You already own {count} copies of this ISBN.",
        "add.confirmDuplicate.one": "You already own {count} copy of this ISBN. Save anyway?",
        "add.confirmDuplicate.other": "You already own {count} copies of this ISBN. Save anyway?",
        "add.enterIsbn": "Enter or scan an ISBN first.",
        "add.enterValidIsbn": "Enter a valid ISBN first.",
        "add.lookingUp": "Looking up ISBN {isbn}…",
        "add.lookupFailed": "Lookup failed (HTTP {status}).",
        "add.metadataUnreachable": "Could not reach the metadata service.",
        "add.saveFailed": "Could not save (HTTP {status}).",
        "add.saved": "Saved “{title}”.",
        "add.savedIn": "Saved “{title}” in {location}.",
        "add.processingBarcode": "Processing barcode…",
        "add.decodeFailed": "Could not read the barcode (HTTP {status}).",
        "add.scannerMissing": "Barcode scanner library did not load. Enter the ISBN manually.",
        "add.cameraFailed": "Could not start the camera scanner. Check permissions or enter the ISBN manually.",

        "manual.heading": "Not found in the metadata sources",
        "manual.hint": "Check the ISBN, or enter the book details manually. ISBN:",
        "manual.title": "Title *",
        "manual.authors": "Author(s)",
        "manual.commaSeparated": "Comma separated",
        "manual.subtitle": "Subtitle",
        "manual.year": "Published year",
        "manual.languagePlaceholder": "sk, cs, en",
        "manual.rating": "Rating (0–5)",
        "manual.genresPlaceholder": "Comma separated, e.g. fiction, mystery",
        "manual.coverUrl": "Cover image URL",

        "locations.manage": "Manage locations",
        "locations.manageShort": "Manage",
        "locations.hint":
            "Choose from this list when adding or editing books. Renaming moves all books in that location; deleting unassigns them.",
        "locations.location": "Location",
        "locations.optional": "(optional)",
        "locations.unassigned": "Unassigned",
        "locations.existing": "Existing locations",
        "locations.newName": "New location name",
        "locations.newPlaceholder": "New location, e.g. Kitchen",
        "locations.add": "Add location",
        "locations.rename": "Rename",
        "locations.nameFor": "Location name for {name}",
        "locations.none": "No locations yet. Add one above, then choose it when saving a book.",
        "locations.books.one": "{count} book",
        "locations.books.other": "{count} books",
        "locations.enterName": "Enter a location name.",
        "locations.added": "Location “{name}” added.",
        "locations.renamed": "Location renamed to “{name}”.",
        "locations.deleted": "Location “{name}” deleted.",
        "locations.confirmDelete": "Delete location “{name}”?",
        "locations.confirmDeleteUsed.one": "Delete location “{name}”? {count} book will become unassigned.",
        "locations.confirmDeleteUsed.other": "Delete location “{name}”? {count} books will become unassigned.",
        "locations.addFailed": "Could not add the location (HTTP {status}).",
        "locations.renameFailed": "Could not rename the location (HTTP {status}).",
        "locations.deleteFailed": "Could not delete the location (HTTP {status}).",

        "bulk.heading": "Add several books",
        "bulk.open": "Adding several books at once?",
        "bulk.location": "Location for all books",
        "bulk.input": "Scan, type or paste ISBNs",
        "bulk.add": "Add to list",
        "bulk.takePhoto": "Take a photo",
        "bulk.uploadPhotos": "Upload photos",
        "bulk.photo": "Reading photo {index} of {total}…",
        "bulk.repeated": "Already in the list: {isbns}. Change the number of copies if you have more.",
        "bulk.unrecognised": "What is left in the field is not a valid ISBN. Correct or delete it.",
        "bulk.waiting": "Waiting…",
        "bulk.loading": "Looking up…",
        "bulk.missing": "Not found. Enter a title to add it anyway.",
        "bulk.copies": "Copies",
        "bulk.retry": "Retry",
        "bulk.remove": "Remove {isbn} from the list",
        "bulk.clear": "Clear list",
        "bulk.confirmClear.one": "Remove {count} book from the list without saving?",
        "bulk.confirmClear.other": "Remove {count} books from the list without saving?",
        "bulk.pending.one": "{count} lookup left",
        "bulk.pending.other": "{count} lookups left",
        "bulk.save.one": "Save {count} book",
        "bulk.save.other": "Save {count} books",
        "bulk.saving": "Saving…",
        "bulk.saved.one": "{count} book saved.",
        "bulk.saved.other": "{count} books saved.",
        "bulk.someFailed": "Some books could not be saved; they are still in the list.",

        "again.heading": "Look up incomplete books",
        "again.hint":
            "These books were typed in by hand, or found only in a library catalogue, which has no covers. Looking them up again fills in the details and cover of those found now. Found details replace what was typed in; the location stays.",
        "again.start": "Look up all",
        "again.found": "Found: {title}",
        "again.missing": "Not found.",
        "again.none": "No book needs looking up again.",
        "again.done.one": "{count} book updated.",
        "again.done.other": "{count} books updated.",

        "import.heading": "Import books from CSV",
        "import.hint":
            "Use a file exported from this app, or any CSV in UTF-8 whose first row names the columns. Only isbn13 and title are required. Separate multiple authors or genres with semicolons.",
        "import.duplicatesHint":
            "Books you already have are skipped, so importing the same file twice is safe. Missing locations are created.",
        "import.file": "CSV file",
        "import.submit": "Import",
        "import.working": "Importing…",
        "import.added.one": "{count} book added.",
        "import.added.other": "{count} books added.",
        "import.skipped.one": "{count} was already in the library.",
        "import.skipped.other": "{count} were already in the library.",
        "import.rejected.one": "{count} row could not be imported:",
        "import.rejected.other": "{count} rows could not be imported:",
        "import.rowError": "Row {row}: {reason}",
        "import.invalid_isbn": "invalid ISBN “{value}”",
        "import.missing_title": "missing title (ISBN {value})",
        "import.invalid_pages": "invalid number of pages “{value}”",
        "import.invalid_rating": "rating “{value}” is not between 0 and 5",
        "import.invalid_location": "location name “{value}” is too long",
        "import.failed": "Could not import the file (HTTP {status}).",

        "common.close": "Close",
        "common.unreachable": "Could not reach the server.",
    },
    sk: {
        "app.title": "Domáca knižnica",
        "app.menu": "Ponuka",
        "app.language": "Jazyk",
        "app.addBook": "Pridať knihu",
        "app.importCsv": "Importovať CSV",
        "app.exportCsv": "Exportovať CSV",

        "facets.filterByAuthor": "Filtrovať podľa autora",
        "facets.authorPlaceholder": "Autor…",
        "facets.authors": "Autori",
        "facets.genres": "Žánre",
        "facets.years": "Roky",
        "facets.yearFrom": "Rok od",
        "facets.yearTo": "Rok do",
        "facets.from": "Od",
        "facets.to": "Do",
        "facets.reset": "Zrušiť filtre",
        "facets.showMore": "Zobraziť viac",
        "facets.showLess": "Zobraziť menej",

        "library.heading": "Knižnica",
        "library.search": "Hľadať v knižnici",
        "library.searchPlaceholder": "Hľadať názov, autora alebo ISBN",
        "library.sort": "Zoradiť knižnicu",
        "library.sortNewest": "Naposledy pridané",
        "library.sortTitle": "Názov A – Z",
        "library.sortAuthor": "Autor A – Z",
        "library.sortYear": "Rok (od najnovších)",
        "library.filterByLocation": "Filtrovať podľa umiestnenia",
        "library.all": "Všetky",
        "library.pages": "Stránky knižnice",
        "library.previous": "← Predchádzajúca",
        "library.next": "Ďalšia →",
        "library.pageInfo": "Strana {page} z {total}",
        "library.empty": "Knižnica je prázdna. Naskenujte čiarový kód alebo zadajte ISBN a pridajte prvú knihu.",
        "library.noMatch": "Hľadaniu ani filtrom nezodpovedá žiadna kniha.",
        "library.loadFailed": "Knižnicu sa nepodarilo načítať (HTTP {status}).",
        "library.locationsLoadFailed": "Umiestnenia sa nepodarilo načítať (HTTP {status}).",
        "library.unreachable": "Knižnicu sa nepodarilo načítať. Skontrolujte pripojenie a skúste to znova.",

        "book.unknownAuthor": "Neznámy autor",
        "book.locationFor": "Umiestnenie knihy {title}",
        "book.notInList": "{name} (nie je v zozname)",
        "book.delete": "Odstrániť",
        "book.deleteNamed": "Odstrániť knihu {title}",
        "book.confirmDelete": "Odstrániť tento výtlačok knihy?",
        "book.deleted": "Kniha bola odstránená.",
        "book.deleteFailed": "Knihu sa nepodarilo odstrániť (HTTP {status}).",
        "book.moved": "Nové umiestnenie: {location}.",
        "book.unassigned": "Umiestnenie bolo zrušené.",
        "book.moveFailed": "Umiestnenie sa nepodarilo zmeniť (HTTP {status}).",
        "book.back": "← Späť do knižnice",
        "book.loading": "Načítava sa…",
        "book.loadFailed": "Knihu sa nepodarilo načítať (HTTP {status}).",
        "book.publisher": "Vydavateľstvo",
        "book.published": "Rok vydania",
        "book.rating": "Hodnotenie",
        "book.pages": "Počet strán",
        "book.language": "Jazyk",
        "book.added": "Pridané",
        "book.genres": "Žánre",
        "book.description": "Popis",
        "book.noDescription": "Popis nie je k dispozícii.",
        "book.viewSource": "zobraziť zdroj",
        "book.libraryCatalogue": "Katalóg knižníc",
        "book.publicationNumber": "Publikačné č.",
        "book.lookUpAgain": "Vyhľadať znova",
        "book.updated": "Údaje knihy „{title}“ boli doplnené.",
        "book.metadataFrom": "Zdroj údajov: {source}",

        "add.heading": "Pridať knihu",
        "add.hint": "Naskenujte čiarový kód ISBN na zadnej strane knihy alebo nižšie zadajte ISBN. Staršie české a slovenské knihy majú namiesto neho číslo ako 75-011-73.",
        "add.scan": "Skenovať kód",
        "add.scanTitle": "Naskenovať čiarový kód fotoaparátom alebo nahrať jeho fotografiu",
        "add.isbnPlaceholder": "ISBN alebo napr. 75-011-73",
        "add.lookUp": "Vyhľadať",
        "add.scannerHint": "Držte čiarový kód v rámčeku. Načíta sa automaticky.",
        "add.stopCamera": "Vypnúť kameru",
        "add.save": "Uložiť do knižnice",
        "add.saveManually": "Uložiť ručne",
        "add.cancel": "Zrušiť",
        "add.owned.one": "Knihu s týmto ISBN už máte ({count} výtlačok).",
        "add.owned.few": "Knihu s týmto ISBN už máte ({count} výtlačky).",
        "add.owned.other": "Knihu s týmto ISBN už máte ({count} výtlačkov).",
        "add.confirmDuplicate.one": "Knihu s týmto ISBN už máte ({count} výtlačok). Napriek tomu uložiť?",
        "add.confirmDuplicate.few": "Knihu s týmto ISBN už máte ({count} výtlačky). Napriek tomu uložiť?",
        "add.confirmDuplicate.other": "Knihu s týmto ISBN už máte ({count} výtlačkov). Napriek tomu uložiť?",
        "add.enterIsbn": "Najprv zadajte alebo naskenujte ISBN.",
        "add.enterValidIsbn": "Najprv zadajte platné ISBN.",
        "add.lookingUp": "Vyhľadáva sa ISBN {isbn}…",
        "add.lookupFailed": "Vyhľadávanie zlyhalo (HTTP {status}).",
        "add.metadataUnreachable": "Nepodarilo sa spojiť so službou na vyhľadávanie kníh.",
        "add.saveFailed": "Knihu sa nepodarilo uložiť (HTTP {status}).",
        "add.saved": "Kniha „{title}“ bola uložená.",
        "add.savedIn": "Kniha „{title}“ bola uložená. Umiestnenie: {location}.",
        "add.processingBarcode": "Spracúva sa čiarový kód…",
        "add.decodeFailed": "Čiarový kód sa nepodarilo prečítať (HTTP {status}).",
        "add.scannerMissing": "Skener čiarových kódov sa nenačítal. Zadajte ISBN ručne.",
        "add.cameraFailed": "Kameru sa nepodarilo spustiť. Skontrolujte povolenia alebo zadajte ISBN ručne.",

        "manual.heading": "Kniha sa v zdrojoch nenašla",
        "manual.hint": "Skontrolujte ISBN alebo zadajte údaje o knihe ručne. ISBN:",
        "manual.title": "Názov *",
        "manual.authors": "Autor (autori)",
        "manual.commaSeparated": "Oddeľte čiarkou",
        "manual.subtitle": "Podnázov",
        "manual.year": "Rok vydania",
        "manual.languagePlaceholder": "sk, cs, en",
        "manual.rating": "Hodnotenie (0 – 5)",
        "manual.genresPlaceholder": "Oddeľte čiarkou, napr. beletria, detektívka",
        "manual.coverUrl": "URL adresa obálky",

        "locations.manage": "Spravovať umiestnenia",
        "locations.manageShort": "Spravovať",
        "locations.hint":
            "Z tohto zoznamu vyberáte pri pridávaní a úprave kníh. Premenovanie sa prejaví pri všetkých knihách na danom mieste, odstránením ostanú bez umiestnenia.",
        "locations.location": "Umiestnenie",
        "locations.optional": "(nepovinné)",
        "locations.unassigned": "Bez umiestnenia",
        "locations.existing": "Existujúce umiestnenia",
        "locations.newName": "Názov nového umiestnenia",
        "locations.newPlaceholder": "Nové umiestnenie, napr. Kuchyňa",
        "locations.add": "Pridať umiestnenie",
        "locations.rename": "Premenovať",
        "locations.nameFor": "Názov umiestnenia {name}",
        "locations.none": "Zatiaľ žiadne umiestnenia. Pridajte ho vyššie a potom ho vyberte pri ukladaní knihy.",
        "locations.books.one": "{count} kniha",
        "locations.books.few": "{count} knihy",
        "locations.books.other": "{count} kníh",
        "locations.enterName": "Zadajte názov umiestnenia.",
        "locations.added": "Umiestnenie „{name}“ bolo pridané.",
        "locations.renamed": "Umiestnenie bolo premenované na „{name}“.",
        "locations.deleted": "Umiestnenie „{name}“ bolo odstránené.",
        "locations.confirmDelete": "Odstrániť umiestnenie „{name}“?",
        "locations.confirmDeleteUsed.one": "Odstrániť umiestnenie „{name}“? Bez umiestnenia ostane {count} kniha.",
        "locations.confirmDeleteUsed.few": "Odstrániť umiestnenie „{name}“? Bez umiestnenia ostanú {count} knihy.",
        "locations.confirmDeleteUsed.other": "Odstrániť umiestnenie „{name}“? Bez umiestnenia ostane {count} kníh.",
        "locations.addFailed": "Umiestnenie sa nepodarilo pridať (HTTP {status}).",
        "locations.renameFailed": "Umiestnenie sa nepodarilo premenovať (HTTP {status}).",
        "locations.deleteFailed": "Umiestnenie sa nepodarilo odstrániť (HTTP {status}).",

        "bulk.heading": "Pridať viac kníh",
        "bulk.open": "Pridávate viac kníh naraz?",
        "bulk.location": "Umiestnenie pre všetky knihy",
        "bulk.input": "Naskenujte, napíšte alebo vložte ISBN",
        "bulk.add": "Pridať do zoznamu",
        "bulk.takePhoto": "Odfotiť",
        "bulk.uploadPhotos": "Nahrať fotografie",
        "bulk.photo": "Číta sa fotografia {index} z {total}…",
        "bulk.repeated": "Už je v zozname: {isbns}. Ak máte viac výtlačkov, zmeňte ich počet.",
        "bulk.unrecognised": "To, čo ostalo v poli, nie je platné ISBN. Opravte to alebo vymažte.",
        "bulk.waiting": "Čaká…",
        "bulk.loading": "Vyhľadáva sa…",
        "bulk.missing": "Nenašla sa. Ak ju chcete aj tak pridať, zadajte názov.",
        "bulk.copies": "Výtlačky",
        "bulk.retry": "Skúsiť znova",
        "bulk.remove": "Odobrať {isbn} zo zoznamu",
        "bulk.clear": "Vyprázdniť zoznam",
        "bulk.confirmClear.one": "Odobrať zo zoznamu {count} knihu bez uloženia?",
        "bulk.confirmClear.few": "Odobrať zo zoznamu {count} knihy bez uloženia?",
        "bulk.confirmClear.other": "Odobrať zo zoznamu {count} kníh bez uloženia?",
        "bulk.pending.one": "Zostáva vyhľadať {count} knihu",
        "bulk.pending.few": "Zostáva vyhľadať {count} knihy",
        "bulk.pending.other": "Zostáva vyhľadať {count} kníh",
        "bulk.save.one": "Uložiť {count} knihu",
        "bulk.save.few": "Uložiť {count} knihy",
        "bulk.save.other": "Uložiť {count} kníh",
        "bulk.saving": "Ukladá sa…",
        "bulk.saved.one": "Uložená {count} kniha.",
        "bulk.saved.few": "Uložené {count} knihy.",
        "bulk.saved.other": "Uložených {count} kníh.",
        "bulk.someFailed": "Niektoré knihy sa nepodarilo uložiť, ostali v zozname.",

        "again.heading": "Vyhľadať neúplné knihy",
        "again.hint":
            "Tieto knihy boli zadané ručne alebo sa našli len v katalógu knižníc, ktorý nemá obálky. Novým vyhľadaním sa doplnia údaje a obálky tých, ktoré sa teraz nájdu. Nájdené údaje nahradia ručne zadané, umiestnenie ostane.",
        "again.start": "Vyhľadať všetky",
        "again.found": "Nájdená: {title}",
        "again.missing": "Nenašla sa.",
        "again.none": "Žiadnu knihu netreba znova vyhľadať.",
        "again.done.one": "Doplnená {count} kniha.",
        "again.done.few": "Doplnené {count} knihy.",
        "again.done.other": "Doplnených {count} kníh.",

        "import.heading": "Importovať knihy z CSV",
        "import.hint":
            "Použite súbor exportovaný z tejto aplikácie alebo akékoľvek CSV v kódovaní UTF-8, ktoré má v prvom riadku názvy stĺpcov. Povinné sú len isbn13 a title. Viacerých autorov alebo žánre oddeľte bodkočiarkou.",
        "import.duplicatesHint":
            "Knihy, ktoré už máte, sa preskočia, takže ten istý súbor môžete pokojne importovať znova. Chýbajúce umiestnenia sa vytvoria.",
        "import.file": "Súbor CSV",
        "import.submit": "Importovať",
        "import.working": "Importuje sa…",
        "import.added.one": "Pridaná {count} kniha.",
        "import.added.few": "Pridané {count} knihy.",
        "import.added.other": "Pridaných {count} kníh.",
        "import.skipped.one": "{count} už v knižnici bola.",
        "import.skipped.few": "{count} už v knižnici boli.",
        "import.skipped.other": "{count} už v knižnici bolo.",
        "import.rejected.one": "{count} riadok sa nepodarilo importovať:",
        "import.rejected.few": "{count} riadky sa nepodarilo importovať:",
        "import.rejected.other": "{count} riadkov sa nepodarilo importovať:",
        "import.rowError": "Riadok {row}: {reason}",
        "import.invalid_isbn": "neplatné ISBN „{value}“",
        "import.missing_title": "chýba názov (ISBN {value})",
        "import.invalid_pages": "neplatný počet strán „{value}“",
        "import.invalid_rating": "hodnotenie „{value}“ nie je v rozsahu 0 až 5",
        "import.invalid_location": "názov umiestnenia „{value}“ je príliš dlhý",
        "import.failed": "Súbor sa nepodarilo importovať (HTTP {status}).",

        "common.close": "Zavrieť",
        "common.unreachable": "Nepodarilo sa spojiť so serverom.",
    },
};

// The API answers in English with a stable `code`; other languages translate the code.
const API_ERRORS = {
    sk: {
        invalid_isbn: "Neplatné ISBN. Skontrolujte číslice a skúste to znova (ISBN-10, ISBN-13 alebo číslo staršej knihy ako 75-011-73).",
        lookup_failed: "Údaje o knihe sa nepodarilo získať z Databázy knih, Martinusu ani z Open Library. Skúste to znova.",
        isbn_not_found: "Kniha s týmto ISBN sa v zdrojoch nenašla.",
        rate_limited: "Zdroj údajov dočasne obmedzil počet požiadaviek. Chvíľu počkajte a skúste to znova.",
        invalid_location: "Také umiestnenie nie je v zozname alebo má neplatný názov.",
        duplicate_location: "Umiestnenie s týmto názvom už existuje.",
        location_not_found: "Umiestnenie sa nenašlo.",
        book_not_found: "Kniha sa nenašla.",
        missing_file: "Chýba súbor s fotografiou.",
        file_too_large: "Fotografia je príliš veľká (najviac 25 MB).",
        no_barcode: "Na fotografii sa nenašiel čiarový kód ISBN. Skúste to zblízka a s lepším svetlom alebo zadajte ISBN ručne.",
        csv_not_utf8: "Súbor nie je v kódovaní UTF-8. V Exceli ho uložte ako „CSV UTF-8“.",
        csv_missing_columns: "Prvý riadok musí obsahovať názvy stĺpcov vrátane isbn13 a title.",
        csv_too_large: "Súbor je príliš veľký (najviac 20 MB).",
        decode_timeout: "Čítanie čiarového kódu trvalo príliš dlho.",
        database_error: "Databáza nedokázala spracovať požiadavku.",
    },
};

const LANGUAGE_KEY = "home-library-language";

let language = initialLanguage();

function initialLanguage() {
    try {
        const saved = window.localStorage.getItem(LANGUAGE_KEY);
        if (Object.hasOwn(TRANSLATIONS, saved)) return saved;
    } catch (_) {
        // Storage can be blocked; use the browser's language.
    }
    const preferred = (navigator.languages || []).map((tag) => tag.toLowerCase().split("-")[0]);
    return preferred.find((tag) => Object.hasOwn(TRANSLATIONS, tag)) || "en";
}

function setLanguage(next) {
    language = next;
    try {
        window.localStorage.setItem(LANGUAGE_KEY, next);
    } catch (_) {
        // The choice then lasts only until the page is closed.
    }
    translatePage();
}

function t(key, params = {}) {
    return TRANSLATIONS[language][key].replace(/\{(\w+)\}/g, (_, name) => String(params[name] ?? ""));
}

function tn(key, count, params = {}) {
    const form = `${key}.${new Intl.PluralRules(language).select(count)}`;
    const known = Object.hasOwn(TRANSLATIONS[language], form);
    return t(known ? form : `${key}.other`, { ...params, count });
}

/** Message for a failed API response; `fallbackKey` is used when the API gave no usable text. */
function apiError(response, data, fallbackKey) {
    const message = language === "en" ? data.error : API_ERRORS[language][data.code];
    return message || t(fallbackKey, { status: response.status });
}

/** "sk" -> "slovenčina"; anything that is not a language code is returned as it is. */
function languageName(code) {
    try {
        return new Intl.DisplayNames([language], { type: "language" }).of(code);
    } catch (_) {
        return code;
    }
}

/** Fill in the texts of index.html, which is marked with data-i18n (content) and data-i18n-<attribute>. */
function translatePage() {
    document.documentElement.lang = language;
    document.querySelectorAll("[data-i18n]").forEach((el) => {
        el.textContent = t(el.dataset.i18n);
    });
    for (const attribute of ["placeholder", "aria-label", "title"]) {
        document.querySelectorAll(`[data-i18n-${attribute}]`).forEach((el) => {
            el.setAttribute(attribute, t(el.getAttribute(`data-i18n-${attribute}`)));
        });
    }
}
