//! Web novels from public reading sites, saved as EPUB books (see
//! docs/novel-extractors.md). A site says which chapters a book has and
//! where a chapter's text is; fetching, cleaning, images and packing the
//! book are shared.

pub mod clean;
pub mod epub;
pub mod fetch;
pub mod ao3;
pub mod fanfiction;
pub mod images;
pub mod lightnovelwp;
pub mod madara;
pub mod scribblehub;
pub mod novelbin;
pub mod ranobes;
pub mod royalroad;
pub mod wattpad;
pub mod wasm_plugin;
pub mod wuxiaworld;
pub mod xenforo;

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

tokio::task_local! {
    /// Where reading a long table of contents reports how far it got (the
    /// preview's "page 3 of 32"), while the book is read for one.
    static CONTENTS_PROGRESS: Box<dyn Fn(u64, u64) + Send + Sync>;
}

/// Runs `read` with its table of contents progress (pages read, pages)
/// going to `report`.
pub async fn with_contents_progress<T>(report: impl Fn(u64, u64) + Send + Sync + 'static, read: impl std::future::Future<Output = T>) -> T {
    CONTENTS_PROGRESS.scope(Box::new(report), read).await
}

/// A table of contents' pages read so far, of how many (no one may be
/// listening).
fn contents_progress(read: u64, pages: u64) {
    let _ = CONTENTS_PROGRESS.try_with(|report| report(read, pages));
}

/// The reading sites Eddy knows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Site {
    RoyalRoad,
    Ao3,
    Wattpad,
    SufficientVelocity,
    Wuxiaworld,
    SpaceBattles,
    FanFiction,
    FictionPress,
    NovelPing,
    NovelBin,
    Ranobes,
    Madara,
    LightNovelWp,
    ScribbleHub,
}

impl Site {
    pub fn label(self) -> &'static str {
        match self {
            Site::RoyalRoad => "Royal Road",
            Site::Ao3 => "AO3",
            Site::Wattpad => "Wattpad",
            Site::SufficientVelocity => "Sufficient Velocity",
            Site::Wuxiaworld => "Wuxiaworld",
            Site::SpaceBattles => "SpaceBattles",
            Site::FanFiction => "FanFiction.net",
            Site::FictionPress => "FictionPress",
            Site::NovelPing => "NovelPing",
            Site::NovelBin => "NovelBin",
            Site::Ranobes => "Ranobes",
            Site::Madara => "Madara",
            Site::LightNovelWp => "LightNovelWP",
            Site::ScribbleHub => "Scribble Hub",
        }
    }

    /// Short and stable: the chapter cache's folder name.
    pub fn key(self) -> &'static str {
        match self {
            Site::RoyalRoad => "royalroad",
            Site::Ao3 => "ao3",
            Site::Wattpad => "wattpad",
            Site::SufficientVelocity => "sufficientvelocity",
            Site::Wuxiaworld => "wuxiaworld",
            Site::SpaceBattles => "spacebattles",
            Site::FanFiction => "fanfiction",
            Site::FictionPress => "fictionpress",
            Site::NovelPing => "novelping",
            Site::NovelBin => "novelbin",
            Site::Ranobes => "ranobes",
            Site::Madara => "madara",
            Site::LightNovelWp => "lightnovelwp",
            Site::ScribbleHub => "scribblehub",
        }
    }
}

/// The site a book link is on, if Eddy can read it.
pub fn site_for(url: &str) -> Option<Site> {
    if royalroad::is_book_url(url) {
        Some(Site::RoyalRoad)
    } else if ao3::is_book_url(url) {
        Some(Site::Ao3)
    } else if wattpad::is_book_url(url) {
        Some(Site::Wattpad)
    } else if wuxiaworld::is_book_url(url) {
        Some(Site::Wuxiaworld)
    } else if ranobes::is_book_url(url) {
        Some(Site::Ranobes)
    } else {
        xenforo::site_for(url).or_else(|| fanfiction::site_for(url)).or_else(|| novelbin::site_for(url)).or_else(|| madara::site_for(url)).or_else(|| lightnovelwp::site_for(url)).or_else(|| scribblehub::site_for(url))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Book {
    pub site: Site,
    /// The site's id for the book (stable across title changes).
    pub id: String,
    pub url: String,
    pub title: String,
    pub author: Option<String>,
    /// Cleaned XHTML.
    pub description: Option<String>,
    /// Cover image URLs, largest first: the book takes the first one that
    /// loads, the preview's banner the last (smallest).
    pub covers: Vec<String>,
    pub language: Option<String>,
    pub tags: Vec<String>,
    pub chapters: Vec<ChapterRef>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ChapterRef {
    pub url: String,
    pub title: String,
    /// Starts a new section in the table of contents.
    pub volume: Option<String>,
    /// Paid / early access: listed, never fetched.
    pub locked: bool,
}

/// A chapter as the site has it, before cleaning.
pub struct RawChapter {
    /// The chapter's text.
    pub body: String,
    /// Author notes, apart from the text, so they can be dropped or kept.
    pub notes: Vec<String>,
    /// Class names the page's CSS hides (watermarks).
    pub hidden_classes: Vec<String>,
}

/// What a book download asks for (the preview's options; defaults from
/// Settings → Downloads → Books).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct NovelOptions {
    /// Chapters to save, 1-based and inclusive; 0 for "to the last".
    pub from: usize,
    pub to: usize,
    pub author_notes: bool,
    pub images: bool,
    /// Images inside author notes (banners, "support me" buttons).
    pub author_note_images: bool,
    /// Ask image hosts for smaller versions.
    pub small_images: bool,
    /// Chapters picked one by one (1-based), in place of `from`..`to`;
    /// empty for the range.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub chapters: Vec<usize>,
    /// The book's title in place of the site's (in the EPUB, and the file's
    /// name when it has none of its own); empty for the site's.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub title: String,
    /// New chapters (Check for new chapters) come as a part of their own,
    /// a file beside the book, rather than the book being made again: a
    /// reader that knows books by their contents keeps its place.
    pub parts: bool,
    /// Which part this is (2 on); 0 for the book itself.
    #[serde(skip_serializing_if = "is_zero")]
    pub part: usize,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

impl Default for NovelOptions {
    fn default() -> Self {
        Self { from: 1, to: 0, author_notes: true, images: true, author_note_images: false, small_images: false, chapters: Vec::new(), title: String::new(), parts: true, part: 0 }
    }
}

/// Reads a book's details and chapter list.
pub async fn book(url: &str) -> Result<Book, String> {
    match site_for(url).ok_or("Not a book link Eddy can read")? {
        Site::RoyalRoad => royalroad::book(url).await,
        Site::Ao3 => ao3::book(url).await,
        Site::Wattpad => wattpad::book(url).await,
        Site::SufficientVelocity | Site::SpaceBattles => xenforo::book(url).await,
        Site::FanFiction | Site::FictionPress => fanfiction::book(url).await,
        Site::Wuxiaworld => wuxiaworld::book(url).await,
        Site::NovelPing | Site::NovelBin => novelbin::book(url).await,
        Site::Ranobes => ranobes::book(url).await,
        Site::Madara => madara::book(url).await,
        Site::LightNovelWp => lightnovelwp::book(url).await,
        Site::ScribbleHub => scribblehub::book(url).await,
    }
}

/// A chapter's cached reading: just its fetch, so "is it there" checks
/// (the progress count) and the fetch itself agree — a file that won't
/// parse counts as not there, not as cached.
fn cached_chapter(cache: &Path) -> Option<CachedChapter> {
    let text = std::fs::read_to_string(cache).ok()?;
    match serde_json::from_str::<CachedChapter>(&text) {
        Ok(cached) => Some(cached),
        Err(e) => {
            log::warn!(target: "books", "chapter cache {} is unreadable ({e}); fetching it again", cache.display());
            None
        }
    }
}

/// A chapter, cleaned to XHTML with its images listed (cached, so an
/// interrupted download picks up where it was and updates only fetch new
/// chapters).
async fn chapter(book: &Book, chapter: &ChapterRef, options: &NovelOptions) -> Result<String, String> {
    let cache = cache_file(book, chapter);
    let raw = match read_cached_chapter(book, chapter) {
        Some(cached) => cached,
        None => {
            let raw = match book.site {
                Site::RoyalRoad => royalroad::chapter(&chapter.url).await?,
                Site::Ao3 => ao3::chapter(&chapter.url).await?,
                Site::Wattpad => wattpad::chapter(&chapter.url).await?,
                Site::SufficientVelocity | Site::SpaceBattles => xenforo::chapter(&chapter.url).await?,
                Site::FanFiction | Site::FictionPress => fanfiction::chapter(&chapter.url).await?,
                Site::Wuxiaworld => wuxiaworld::chapter(&chapter.url).await?,
                Site::NovelPing | Site::NovelBin => novelbin::chapter(&chapter.url).await?,
                Site::Ranobes => ranobes::chapter(&chapter.url).await?,
                Site::Madara => madara::chapter(&chapter.url).await?,
                Site::LightNovelWp => lightnovelwp::chapter(&chapter.url).await?,
                Site::ScribbleHub => scribblehub::chapter(&chapter.url).await?,
            };
            let cached = CachedChapter { body: raw.body, notes: raw.notes, hidden_classes: raw.hidden_classes };
            // Kept atomically (beside it, then renamed over): a write cut
            // short, or the same chapter saved by a second download of this
            // book at once, must not leave a torn file for the next run to
            // trip on. Failures are logged: silently losing the cache makes
            // the next run start over without a trace.
            if let Some(dir) = cache.parent()
                && let Err(e) = std::fs::create_dir_all(dir)
            {
                log::warn!(target: "books", "couldn't make {} for the chapter cache: {e}", dir.display());
            }
            static WRITES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let tmp = cache.with_file_name(format!(
                "{}.tmp-{}-{}",
                cache.file_name().map_or_default(|n| n.to_string_lossy().into_owned()),
                std::process::id(),
                WRITES.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            ));
            let data = serde_json::to_string(&cached).unwrap_or_default();
            if let Err(e) = std::fs::write(&tmp, &data).and_then(|_| std::fs::rename(&tmp, &cache)) {
                log::warn!(target: "books", "couldn't save the chapter cache {}: {e}", cache.display());
                let _ = std::fs::remove_file(&tmp);
            }
            cached
        }
    };
    let mut xhtml = clean::clean(&raw.body, &raw.hidden_classes, &chapter.url, options.images);
    if options.author_notes {
        for note in &raw.notes {
            let note = clean::clean(note, &raw.hidden_classes, &chapter.url, options.images && options.author_note_images);
            if !note.trim().is_empty() {
                xhtml += &format!("<aside class=\"author-note\">{note}</aside>");
            }
        }
    }
    Ok(xhtml)
}

/// The chapter cache keeps the site's HTML, not the cleaned result, so
/// changing the options doesn't mean fetching again.
#[derive(Serialize, Deserialize)]
struct CachedChapter {
    body: String,
    notes: Vec<String>,
    hidden_classes: Vec<String>,
}

/// Where a book's fetched chapters (and, in `images`, its pictures) are
/// kept.
fn cache_dir(book: &Book) -> PathBuf {
    book_dir(book.site, &book.id)
}

/// Eddy's own data folder, resolved once (the Books page asks for every
/// book's cover folder on each refresh; on Android that's a JNI call).
fn app_data_dir() -> std::path::PathBuf {
    static DIR: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    DIR.get_or_init(|| std::path::PathBuf::from(crate::platform::get_app_data_dir())).clone()
}

/// A book's own folder: its chapter cache, images and cover.
fn book_dir(site: Site, id: &str) -> PathBuf {
    app_data_dir().join("novels").join(site.key()).join(clean::safe_component(id))
}

/// Picture types a cover is kept as.
const COVER_TYPES: [&str; 5] = ["jpg", "png", "webp", "gif", "svg"];

/// The cover kept when the book was last saved (the Books page shows it).
pub fn cover_file(site: Site, id: &str) -> Option<PathBuf> {
    let dir = book_dir(site, id);
    COVER_TYPES.iter().map(|ext| dir.join(format!("cover.{ext}"))).find(|p| p.exists())
}

/// Keeps a book's cover beside its chapters, replacing the one before.
fn keep_cover(book: &Book, data: &[u8], content_type: &str) {
    let ext = match content_type {
        "image/png" => "png",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "image/svg+xml" => "svg",
        _ => "jpg",
    };
    keep_cover_as(book.site, &book.id, data, ext);
}

/// Keeps `data` as a book's cover, of type `ext` (one of COVER_TYPES).
/// A small copy is kept beside it for the Books page (see below).
pub fn keep_cover_as(site: Site, id: &str, data: &[u8], ext: &str) {
    let dir = book_dir(site, id);
    for old in COVER_TYPES {
        let _ = std::fs::remove_file(dir.join(format!("cover.{old}")));
    }
    let _ = std::fs::remove_file(dir.join("cover-thumb.jpg"));
    if let Err(e) = std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(dir.join(format!("cover.{ext}")), data)) {
        log::warn!(target: "books", "couldn't keep {id}'s cover: {e}");
    } else {
        make_cover_thumb(site, id);
    }
    // A cover kept again may be under another type (or be the first):
    // the Books page resolves it afresh.
    crate::library::invalidate_cover(site, id);
}

/// The small copy of a book's cover the Books page shows (44px wide on
/// screen): decoding and uploading the full cover for that slot, for
/// every book on the page, is the expensive part of listing them.
pub fn cover_thumb_file(site: Site, id: &str) -> PathBuf {
    book_dir(site, id).join("cover-thumb.jpg")
}

/// Makes `cover_thumb_file` from the kept cover, best effort (an SVG
/// cover, say, has no thumbnail and is shown as kept). Runs on a
/// download thread, or one the Books page spawns for older books.
pub fn make_cover_thumb(site: Site, id: &str) {
    let thumb = cover_thumb_file(site, id);
    if thumb.exists() {
        return;
    }
    let Some(full) = cover_file(site, id) else { return };
    // An SVG cover has no raster thumbnail; it's shown as kept.
    if full.extension().is_some_and(|ext| ext == "svg") {
        return;
    }
    let made = (|| -> Result<(), String> {
        let img = image::open(&full).map_err(|e| e.to_string())?;
        // 176px wide is 4x the 44px slot, for the densest screens.
        let img = img.resize(176, 176, image::imageops::FilterType::Triangle);
        img.save(&thumb).map_err(|e| e.to_string())
    })();
    if let Err(e) = made {
        log::warn!(target: "books", "couldn't make {id}'s cover thumbnail: {e}");
    }
}

/// The stable key a chapter's cache file is named for: its id where the
/// site has one (which survives a title/slug change, Royal Road's URLs
/// carry the title), else its URL.
fn chapter_key(chapter: &ChapterRef) -> String {
    if let Some((_, id)) = chapter.url.split_once("#post-") {
        return format!("post-{id}");
    }
    for marker in ["/chapter/", "/chapters/"] {
        if let Some((_, rest)) = chapter.url.split_once(marker) {
            let id = rest.split('/').next().unwrap_or_default();
            if !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) {
                return format!("chapter-{id}");
            }
        }
    }
    if let Some(stem) = chapter.url.rsplit('/').next().and_then(|s| s.strip_suffix(".html")) {
        let id = stem.rsplit('-').next().unwrap_or_default();
        if !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) {
            return format!("chapter-{id}");
        }
    }
    chapter.url.clone()
}

fn cache_name(key: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    key.hash(&mut hasher);
    format!("{:016x}.json", hasher.finish())
}

fn cache_file(book: &Book, chapter: &ChapterRef) -> PathBuf {
    cache_dir(book).join(cache_name(&chapter_key(chapter)))
}

/// The file a chapter was cached under before stable chapter ids: named
/// for its whole URL.
fn legacy_cache_file(book: &Book, chapter: &ChapterRef) -> PathBuf {
    cache_dir(book).join(cache_name(&chapter.url))
}

/// A chapter's cached reading, adopting a pre-stable-id cache file the
/// first time it's seen: copied to the stable name, so a later title
/// change (a new slug in the URL) still finds it.
fn read_cached_chapter(book: &Book, chapter: &ChapterRef) -> Option<CachedChapter> {
    let cache = cache_file(book, chapter);
    if let Some(cached) = cached_chapter(&cache) {
        return Some(cached);
    }
    let legacy = legacy_cache_file(book, chapter);
    if legacy == cache {
        return None;
    }
    let cached = cached_chapter(&legacy)?;
    promote_legacy_cache(&legacy, &cache);
    Some(cached)
}

fn promote_legacy_cache(legacy: &Path, cache: &Path) {
    let Some(dir) = cache.parent() else { return };
    static COPIES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let tmp = cache.with_extension(format!(
        "tmp-{}-{}",
        std::process::id(),
        COPIES.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
    ));
    if let Err(e) = std::fs::create_dir_all(dir)
        .and_then(|_| std::fs::copy(legacy, &tmp).map(|_| ()))
        .and_then(|_| std::fs::rename(&tmp, cache))
    {
        log::warn!(target: "books", "couldn't adopt the chapter cache {} as {}: {e}", legacy.display(), cache.display());
        let _ = std::fs::remove_file(&tmp);
    }
}

/// The chapters `options` picks (one by one, else its range), locked ones
/// left out.
pub fn wanted<'a>(book: &'a Book, options: &NovelOptions) -> Vec<&'a ChapterRef> {
    let last = if options.to == 0 { book.chapters.len() } else { options.to.min(book.chapters.len()) };
    let first = options.from.max(1);
    let picked = |n: usize| if options.chapters.is_empty() { n >= first && n <= last } else { options.chapters.contains(&n) };
    book.chapters.iter().enumerate().filter(|(i, c)| picked(*i + 1) && !c.locked).map(|(_, c)| c).collect()
}

/// A saved book, for the library: which book it is, and how many chapters
/// it had then (new ones are counted from it).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedBook {
    pub site: Site,
    pub id: String,
    pub chapters: usize,
    /// Its title on the site (the book may have been given another).
    #[serde(default)]
    pub title: String,
    /// The last chapter saved (1-based; 0 from before it was kept): new
    /// ones are those after it.
    #[serde(default)]
    pub last: usize,
    /// Its author ("" if the site gives none, or from before it was kept).
    #[serde(default)]
    pub author: String,
}

/// Saves the book as `<dir>/<name>.epub`, reporting (chapters done, total).
/// `named` gets the file's name as soon as the book's details are in.
/// Returns the file's path and the book.
pub async fn download(
    url: &str,
    options: &NovelOptions,
    dir: &Path,
    name: Option<&str>,
    named: impl FnOnce(&str),
    progress: impl Fn(usize, usize),
) -> Result<(PathBuf, SavedBook), String> {
    let mut book = book(url).await?;
    let site_title = book.title.clone();
    if !options.title.trim().is_empty() {
        book.title = options.title.trim().to_string();
    }
    let file_name = format!("{}.epub", clean::safe_file_name(name.unwrap_or(&default_name(&book))));
    named(&file_name);
    let chapters = wanted(&book, options);
    if chapters.is_empty() {
        return Err("No chapters to save".to_string());
    }
    let last = book.chapters.iter().rposition(|c| chapters.iter().any(|w| std::ptr::eq(*w, c))).map_or(0, |i| i + 1);
    let total = chapters.len();
    // Chapters saved before (in the cache) count from the start, so a book
    // carried on with shows what it has straight away.
    let mut done = chapters.iter().filter(|c| read_cached_chapter(&book, c).is_some()).count();
    progress(done, total);
    let mut texts = Vec::with_capacity(total);
    for c in &chapters {
        let cached = read_cached_chapter(&book, c).is_some();
        texts.push((*c, chapter(&book, c, options).await?));
        if !cached {
            done += 1;
            progress(done, total);
        }
    }

    // Images: each once, smaller or as a still where asked; kept, so the
    // book made again has the ones it had.
    let mut collected = images::Collector::new(options.small_images, cache_dir(&book).join("images"));
    let mut packed = Vec::with_capacity(texts.len());
    for (c, xhtml) in texts {
        let xhtml = if options.images { collected.rewrite(&xhtml).await } else { xhtml };
        packed.push(epub::Chapter { title: c.title.clone(), volume: c.volume.clone(), xhtml });
    }

    // The cover here, not first: a book that has one is never saved without
    // it, but fetching it before the chapters would throw a run's fetching
    // away entirely when the cover's host is unreachable (the chapters stay
    // cached, so a retry only has to come back for the cover).
    let cover = cover(&book).await?;
    if let Some((data, content_type)) = &cover {
        keep_cover(&book, data, content_type);
    }

    let path = dir.join(file_name);
    let series = options.parts.then_some(options.part.max(1));
    let bytes = epub::pack(&book, &packed, cover, collected.into_images(), series)?;
    tokio::fs::write(&path, bytes).await.map_err(|e| e.to_string())?;
    Ok((path, SavedBook {
        site: book.site,
        id: book.id.clone(),
        chapters: book.chapters.len(),
        title: site_title,
        last,
        author: book.author.clone().unwrap_or_default(),
    }))
}

/// The book's cover (the first of its covers that comes, each tried a few
/// times); None only when it has none. Err when it has one that won't come.
async fn cover(book: &Book) -> Result<Option<(Vec<u8>, String)>, String> {
    if book.covers.is_empty() {
        return Ok(None);
    }
    let mut last = String::new();
    for url in &book.covers {
        for attempt in 0..3u64 {
            match images::fetch(url).await {
                Ok(image) => return Ok(Some(image)),
                Err(e) => {
                    log::warn!(target: "books", "cover {url}: {e}");
                    last = e;
                }
            }
            if attempt < 2 {
                tokio::time::sleep(std::time::Duration::from_secs(2 << attempt)).await;
            }
        }
    }
    Err(format!("Couldn't fetch the book's cover: {last}"))
}

/// "<title> - <author>".
pub fn default_name(book: &Book) -> String {
    match &book.author {
        Some(author) => format!("{} - {author}", book.title),
        None => book.title.clone(),
    }
}
