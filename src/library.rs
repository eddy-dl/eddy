//! The Books page: every book saved, one row each however many files it
//! came as (its first file and the parts added since). A book stays after
//! its downloads are deleted, struck out, to be saved again or removed, so
//! the page keeps a list of its own (the database's library_books) with
//! what it needs to show the book and save it again.

use crate::novels::Site;
use crate::{BookRow, BookSort, DownloaderApp, Library};
use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Mutex;
use std::time::SystemTime;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Book {
    site: Site,
    id: String,
    url: String,
    title: String,
    #[serde(default)]
    author: String,
    #[serde(default)]
    chapters: usize,
    /// The last chapter ever saved, and the highest part: new chapters and
    /// parts count from them, even after those files are deleted.
    #[serde(default)]
    last: usize,
    #[serde(default)]
    parts: usize,
    /// When it was first saved (Unix seconds): the newest first on the page.
    #[serde(default)]
    added: u64,
}

fn key(site: Site, id: &str) -> String {
    format!("{}:{id}", site.key())
}

/// The books, loaded from the database the first time.
static BOOKS: Mutex<Option<Vec<Book>>> = Mutex::new(None);

fn with_books<T>(f: impl FnOnce(&mut Vec<Book>) -> T) -> T {
    let mut guard = BOOKS.lock().unwrap_or_else(|e| e.into_inner());
    let books = guard.get_or_insert_with(|| {
        crate::db::library_books().into_iter().filter_map(|(_, data)| serde_json::from_str(&data).ok()).collect()
    });
    f(books)
}

fn store(book: &Book) {
    if let Ok(data) = serde_json::to_string(book) {
        crate::db::save_library_book(&key(book.site, &book.id), &data);
    }
}

fn now() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// A book was saved (any thread): onto the page, or brought up to date.
pub fn remember(site: Site, id: &str, url: &str, title: &str, author: &str, chapters: usize) {
    remember_at(site, id, url, title, author, chapters, now());
}

/// Forgets a book's resolved cover (a new cover may have been kept):
/// the next refresh resolves it again, thumbnails included.
pub fn invalidate_cover(site: Site, id: &str) {
    if let Ok(mut cache) = COVER_PATHS.lock() {
        cache.remove(&(site, id.to_string()));
    }
}

fn remember_at(site: Site, id: &str, url: &str, title: &str, author: &str, chapters: usize, added: u64) {
    with_books(|books| {
        let book = match books.iter_mut().find(|b| b.site == site && b.id == id) {
            Some(book) => {
                book.url = url.to_string();
                book.title = title.to_string();
                if !author.is_empty() {
                    book.author = author.to_string();
                }
                book.chapters = chapters;
                book.clone()
            }
            None => {
                let book = Book {
                    site,
                    id: id.to_string(),
                    url: url.to_string(),
                    title: title.to_string(),
                    author: author.to_string(),
                    chapters,
                    last: 0,
                    parts: 0,
                    added,
                };
                books.push(book.clone());
                book
            }
        };
        store(&book);
    });
}

/// The last chapter ever saved of a book, and its highest part (0, 0 if
/// it isn't known).
pub fn saved_so_far(site: Site, id: &str) -> (usize, usize) {
    with_books(|books| books.iter().find(|b| b.site == site && b.id == id).map_or((0, 0), |b| (b.last, b.parts)))
}

thread_local! {
    static MODEL: Rc<VecModel<BookRow>> = Rc::new(VecModel::default());
    /// Covers loaded, by file and when it was written (a book saved again
    /// may bring a new one).
    static COVERS: std::cell::RefCell<HashMap<(PathBuf, SystemTime), slint::Image>> = std::cell::RefCell::new(HashMap::new());
    /// Books whose file was looked in for a cover and author (once a run).
    static TRIED: std::cell::RefCell<std::collections::HashSet<String>> = std::cell::RefCell::new(std::collections::HashSet::new());
    /// Books whose thumbnail was asked to be made (once a run).
    static TRIED_THUMB: std::cell::RefCell<std::collections::HashSet<String>> = std::cell::RefCell::new(std::collections::HashSet::new());
}

/// Resolved cover files by book (`None` for a book with none kept), so a
/// coverless book costs no filesystem stats on every refresh. Forgotten
/// when a cover is kept again (`invalidate_cover`, from `keep_cover_as`).
static COVER_PATHS: std::sync::LazyLock<Mutex<HashMap<(Site, String), Option<PathBuf>>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

fn cover_path(site: Site, id: &str) -> Option<PathBuf> {
    let key = (site, id.to_string());
    let mut cache = COVER_PATHS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(path) = cache.get(&key) {
        return match path {
            Some(path) if path.exists() => Some(path.clone()),
            // Kept again under another type, or taken away: resolve anew.
            _ => {
                let resolved = crate::novels::cover_file(site, id);
                cache.insert(key, resolved.clone());
                resolved
            }
        };
    }
    let resolved = crate::novels::cover_file(site, id);
    cache.insert(key, resolved.clone());
    resolved
}

/// A book saved before its cover and author were kept: both from its EPUB
/// (Eddy's own: OEBPS/images/cover.<ext>, dc:creator in content.opf). The
/// page shows them at its next refresh.
fn from_epub(site: Site, id: &str, path: &std::path::Path) {
    let Ok(file) = std::fs::File::open(path) else { return };
    let Ok(mut zip) = zip::ZipArchive::new(file) else { return };
    let read = |zip: &mut zip::ZipArchive<std::fs::File>, name: &str| -> Option<Vec<u8>> {
        let mut entry = zip.by_name(name).ok()?;
        let mut data = Vec::new();
        std::io::Read::read_to_end(&mut entry, &mut data).ok()?;
        Some(data)
    };
    if crate::novels::cover_file(site, id).is_none() {
        for ext in ["jpg", "png", "webp", "gif", "svg"] {
            if let Some(data) = read(&mut zip, &format!("OEBPS/images/cover.{ext}")) {
                crate::novels::keep_cover_as(site, id, &data, ext);
                break;
            }
        }
    }
    let author = read(&mut zip, "OEBPS/content.opf").and_then(|opf| {
        let opf = String::from_utf8_lossy(&opf);
        let start = opf.find("<dc:creator")?;
        let start = start + opf[start..].find('>')? + 1;
        let end = start + opf[start..].find("</dc:creator>")?;
        Some(unescape(opf[start..end].trim()))
    });
    if let Some(author) = author.filter(|a| !a.is_empty()) {
        with_books(|books| {
            if let Some(book) = books.iter_mut().find(|b| b.site == site && b.id == id && b.author.is_empty()) {
                book.author = author;
                store(book);
            }
        });
    }
}

/// XML's escapes, as clean::escape writes them.
fn unescape(text: &str) -> String {
    text.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

/// A book's full-size cover (for the preview its thumbnail opens), not
/// the thumbnail the page lists with.
fn full_cover(site: Site, id: &str) -> slint::Image {
    let Some(path) = cover_path(site, id) else {
        return slint::Image::default();
    };
    let written = std::fs::metadata(&path).and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH);
    COVERS.with(|covers| {
        covers
            .borrow_mut()
            .entry((path.clone(), written))
            .or_insert_with(|| slint::Image::load_from_path(&path).unwrap_or_default())
            .clone()
    })
}

fn cover(site: Site, id: &str) -> slint::Image {
    let Some(path) = cover_path(site, id) else {
        return slint::Image::default();
    };
    // The thumbnail written beside the cover (see novels::make_cover_thumb)
    // is what's shown: decoding and uploading the full cover for a 44px
    // slot costs memory for every book on the page. Books saved before
    // thumbnails existed get one made in the background, once.
    let thumb = crate::novels::cover_thumb_file(site, id);
    let path = if thumb.exists() {
        thumb
    } else {
        if TRIED_THUMB.with(|t| t.borrow_mut().insert(key(site, id))) {
            let id = id.to_string();
            std::thread::spawn(move || crate::novels::make_cover_thumb(site, &id));
        }
        path
    };
    let written = std::fs::metadata(&path).and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH);
    COVERS.with(|covers| {
        covers
            .borrow_mut()
            .entry((path.clone(), written))
            .or_insert_with(|| slint::Image::load_from_path(&path).unwrap_or_default())
            .clone()
    })
}

const SORT_PREF: &str = "books_sort";

/// Hooks the page up. Call once, after creating the UI.
pub fn install(ui: &DownloaderApp) {
    let library = ui.global::<Library>();
    MODEL.with(|model| library.set_books(ModelRc::from(model.clone())));
    library.on_save_again(|wanted| {
        let url = with_books(|books| books.iter().find(|b| key(b.site, &b.id) == wanted.as_str()).map(|b| b.url.clone()));
        if let Some(url) = url {
            crate::links::add_links_from_text(&url);
        }
    });
    // The order chosen last time ("<sort>,<ascending>").
    if let Ok(saved) = crate::platform::get_pref(SORT_PREF, "") {
        if let Some((sort, ascending)) = saved.split_once(',') {
            library.set_sort(match sort {
                "1" => BookSort::Title,
                "2" => BookSort::Author,
                "3" => BookSort::Size,
                "4" => BookSort::Chapters,
                _ => BookSort::Date,
            });
            library.set_ascending(ascending == "1");
        }
    }
    let ui_weak = ui.as_weak();
    library.on_sort_changed(move || {
        let Some(ui) = ui_weak.upgrade() else { return };
        let library = ui.global::<Library>();
        let sort = match library.get_sort() {
            BookSort::Title => 1,
            BookSort::Author => 2,
            BookSort::Size => 3,
            BookSort::Chapters => 4,
            _ => 0,
        };
        if let Err(e) = crate::platform::save_pref(SORT_PREF, &format!("{sort},{}", library.get_ascending() as u8)) {
            log::warn!("couldn't save the Books page's order: {e}");
        }
        refresh(&ui);
    });
    let ui_weak = ui.as_weak();
    library.on_remove(move |wanted| {
        let wanted = wanted.to_string();
        with_books(|books| books.retain(|b| key(b.site, &b.id) != wanted));
        crate::db::delete_library_book(&wanted);
        if let Some(ui) = ui_weak.upgrade() {
            refresh(&ui);
        }
    });
    let ui_weak = ui.as_weak();
    library.on_search_changed(move || {
        if let Some(ui) = ui_weak.upgrade() {
            refresh(&ui);
        }
    });
    library.on_update_all(|| crate::downloads::update_all_books());
    library.on_cancel_update_all(|| crate::downloads::cancel_update_all());
    let ui_weak = ui.as_weak();
    library.on_cover_tapped(move |wanted| {
        let wanted = wanted.to_string();
        let found = with_books(|books| {
            books
                .iter()
                .find(|b| key(b.site, &b.id) == wanted)
                .map(|b| (b.site, b.id.clone(), b.title.clone()))
        });
        let Some((site, id, title)) = found else { return };
        let image = full_cover(site, &id);
        if image.size().width == 0 {
            return;
        }
        if let Some(ui) = ui_weak.upgrade() {
            let library = ui.global::<Library>();
            library.set_preview_title(title.into());
            library.set_preview_cover(image);
            library.set_preview_open(true);
        }
    });
    refresh(ui);
}

/// The search's words, lower case, as typed.
fn search_words(ui: &DownloaderApp) -> Vec<String> {
    ui.global::<Library>()
        .get_search()
        .to_lowercase()
        .split_whitespace()
        .map(str::to_string)
        .collect()
}

/// Whether a book's title, author or site has every word of the search.
fn matches_search(book: &Book, words: &[String]) -> bool {
    words.iter().all(|w| {
        book.title.to_lowercase().contains(w.as_str())
            || book.author.to_lowercase().contains(w.as_str())
            || book.site.label().to_lowercase().contains(w.as_str())
    })
}

/// Whether the page's model is out of date, without rebuilding the rows:
/// the once-a-second lists refresh uses this to skip the Books page while
/// it's hidden (its rows are rebuilt when it's shown, when a book is
/// added or taken away, and when the search changes).
pub fn stale(ui: &DownloaderApp) -> bool {
    let words = search_words(ui);
    let count = with_books(|books| books.iter().filter(|b| matches_search(b, &words)).count());
    MODEL.with(|model| model.row_count() != count)
}

/// Two rows are the same when every field matches — except the cover,
/// where two empty covers are the same too. (Slint's `Image` equality
/// never reports two default images equal, so a coverless book made
/// every row compare unequal and the whole page was rebuilt every
/// second.)
fn same_row(a: &BookRow, b: &BookRow) -> bool {
    let same_cover = a.cover == b.cover
        || (a.cover.size().width == 0 && b.cover.size().width == 0);
    a.key == b.key
        && a.title == b.title
        && a.author == b.author
        && a.size == b.size
        && a.site == b.site
        && a.chapters == b.chapters
        && same_cover
        && a.deleted == b.deleted
        && a.download_id == b.download_id
        && a.checking == b.checking
        && a.missing_parts == b.missing_parts
        && a.missing_count == b.missing_count
}

/// The page's rows, from the books and their downloads as they are now
/// (with the lists, every second — or on demand while the page is shown).
pub fn refresh(ui: &DownloaderApp) {
    let downloads = crate::downloads::book_downloads();
    // This book's downloads, by index into `downloads`, built once.
    let mut by_book: HashMap<(Site, String), Vec<usize>> = HashMap::new();
    for (i, d) in downloads.iter().enumerate() {
        by_book.entry((d.site, d.book_id.clone())).or_default().push(i);
    }
    // Saved before the page kept its own list.
    let known: std::collections::HashSet<(Site, String)> =
        with_books(|books| books.iter().map(|b| (b.site, b.id.clone())).collect());
    for d in &downloads {
        if !known.contains(&(d.site, d.book_id.clone())) {
            let title = if d.named.is_empty() { &d.title } else { &d.named };
            remember_at(d.site, &d.book_id, &d.url, title, &d.author, d.chapters, d.ended);
        }
    }
    // Saved before covers and authors were kept: both from the book's file.
    // Once per book (parts share one), and the once-a-run guard is checked
    // before any filesystem work, so tried books cost nothing.
    let mut looked: std::collections::HashSet<(Site, String)> = std::collections::HashSet::new();
    for d in &downloads {
        let Some(path) = &d.path else { continue };
        if path.starts_with("content://") || !looked.insert((d.site, d.book_id.clone())) {
            continue;
        }
        let wanted = key(d.site, &d.book_id);
        if TRIED.with(|t| t.borrow().contains(&wanted)) {
            continue;
        }
        let author_missing =
            with_books(|books| books.iter().any(|b| b.site == d.site && b.id == d.book_id && b.author.is_empty()));
        if (cover_path(d.site, &d.book_id).is_none() || author_missing)
            && TRIED.with(|t| t.borrow_mut().insert(wanted))
        {
            let (site, id, path) = (d.site, d.book_id.clone(), PathBuf::from(path));
            std::thread::spawn(move || from_epub(site, &id, &path));
        }
    }
    // How far each got, kept for when its files are gone. The database
    // writes happen after the list lock is let go.
    let changed: Vec<Book> = with_books(|books| {
        let mut changed = Vec::new();
        for book in books.iter_mut() {
            let mine = by_book.get(&(book.site, book.id.clone()));
            let (last, parts) = match mine {
                Some(indices) => indices.iter().fold((book.last, book.parts), |(l, p), &i| {
                    let d = &downloads[i];
                    (l.max(d.last), p.max(d.part))
                }),
                None => (book.last, book.parts),
            };
            if (last, parts) != (book.last, book.parts) {
                (book.last, book.parts) = (last, parts);
                changed.push(book.clone());
            }
        }
        changed
    });
    for book in &changed {
        store(book);
    }
    let books = with_books(|books| books.clone());
    let library = ui.global::<Library>();
    let sort = library.get_sort();
    let ascending = library.get_ascending();
    let words = search_words(ui);
    // Each row with its size in bytes, when it was first saved (to sort
    // by), and its title/author lowered once for the comparisons.
    struct Row {
        row: BookRow,
        size: u64,
        added: u64,
        title: String,
        author: String,
    }
    let mut rows: Vec<Row> = books
        .iter()
        .filter(|book| matches_search(book, &words))
        .map(|book| {
            let mine: Vec<&crate::downloads::BookDownload> = by_book
                .get(&(book.site, book.id.clone()))
                .map(|indices| indices.iter().map(|&i| &downloads[i]).collect())
                .unwrap_or_default();
            // The buttons act on its first file (the latest, if saved twice).
            let target = mine.iter().filter(|d| d.first).max_by_key(|d| d.ended).or_else(|| mine.iter().max_by_key(|d| d.ended));
            let size = mine.iter().map(|d| d.size).sum::<u64>();
            // Parts whose files were deleted (while some are left), once.
            let (missing_parts, missing_count) = if mine.is_empty() {
                (String::new(), 0)
            } else {
                let present: std::collections::HashSet<usize> = mine.iter().map(|d| d.part).collect();
                let missing: Vec<usize> = (1..=book.parts).filter(|p| !present.contains(p)).collect();
                (missing.iter().map(|p| p.to_string()).collect::<Vec<_>>().join(", "), missing.len() as i32)
            };
            Row {
                title: book.title.to_lowercase(),
                author: book.author.to_lowercase(),
                size,
                added: book.added,
                row: BookRow {
                    key: key(book.site, &book.id).into(),
                    title: book.title.as_str().into(),
                    author: book.author.as_str().into(),
                    size: if size == 0 { "".into() } else { crate::links::format_size(size).into() },
                    site: book.site.label().into(),
                    chapters: mine.iter().map(|d| d.chapters).max().unwrap_or(book.chapters) as i32,
                    cover: cover(book.site, &book.id),
                    deleted: mine.is_empty(),
                    missing_parts: missing_parts.into(),
                    missing_count,
                    download_id: target.map_or(-1, |d| d.id as i32),
                    checking: mine.iter().any(|d| d.checking),
                },
            }
        })
        .collect();
    rows.sort_by(|a, b| {
        let order = match sort {
            BookSort::Title => a.title.cmp(&b.title),
            // Those with no author known last either way.
            BookSort::Author if a.author.is_empty() != b.author.is_empty() => {
                return a.author.is_empty().cmp(&b.author.is_empty());
            }
            BookSort::Author => a.author.cmp(&b.author),
            BookSort::Size => a.size.cmp(&b.size),
            BookSort::Chapters => a.row.chapters.cmp(&b.row.chapters),
            _ => a.added.cmp(&b.added),
        }
        // Ties by title, A first.
        .then_with(|| if ascending { a.title.cmp(&b.title) } else { b.title.cmp(&a.title) });
        if ascending { order } else { order.reverse() }
    });
    let rows: Vec<BookRow> = rows.into_iter().map(|r| r.row).collect();
    MODEL.with(|model| {
        // Same books in the same order: change only the rows that differ,
        // so one book's change doesn't recreate every book's card.
        let same_books = model.row_count() == rows.len()
            && model.iter().zip(&rows).all(|(a, b)| a.key == b.key);
        if !same_books {
            model.set_vec(rows);
            return;
        }
        for (i, row) in rows.into_iter().enumerate() {
            if model.row_data(i).is_none_or(|current| !same_row(&current, &row)) {
                model.set_row_data(i, row);
            }
        }
    });
}
