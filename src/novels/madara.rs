//! Madara hosts (see `madara-core` for the parsing): via the WASM
//! plugin when one is usable (bundled or downloaded newer), else the
//! same core native. Either way the fetch is Eddy's own.

use super::{Book, ChapterRef, RawChapter, Site, clean, fetch, wasm_plugin};
use scraper::Html;

/// The site a Madara book (or chapter) link is on, if it is one.
pub fn site_for(url: &str) -> Option<Site> {
    eddy_novel_cores::madara::is_book_url(url).then_some(Site::Madara)
}

/// The core's synchronous fetches, over Eddy's async ones (each on its
/// own thread, joined: see wasm_plugin::block_on).
struct NativeFetch;

impl eddy_novel_cores::madara::Fetch for NativeFetch {
    fn text(&self, url: &str) -> Result<String, String> {
        let url = url.to_string();
        wasm_plugin::block_on(async move { fetch::text(&url).await })
    }
    fn post(&self, url: &str, content_type: &str, body: &[u8], referer: Option<&str>) -> Result<Vec<u8>, String> {
        let url = url.to_string();
        let content_type = content_type.to_string();
        let body = body.to_vec();
        let referer = referer.map(|referer| referer.to_string());
        wasm_plugin::block_on(async move {
            let extra: Vec<(&str, &str)> = referer.as_deref().map(|referer| vec![("Referer", referer)]).unwrap_or_default();
            fetch::post(&url, &content_type, &extra, body).await
        })
    }
}

fn map_book(out: eddy_novel_cores::madara::BookOut) -> Book {
    let description = out
        .description
        .map(|d| clean::clean(&d, &[], &out.url, false))
        .filter(|d| !d.trim().is_empty());
    Book {
        site: Site::Madara,
        id: out.id,
        url: out.url,
        title: out.title,
        author: out.author,
        description,
        covers: out.covers,
        language: out.language,
        tags: out.tags,
        chapters: out
            .chapters
            .into_iter()
            .map(|c| ChapterRef { url: c.url, title: c.title, volume: c.volume, locked: c.locked })
            .collect(),
    }
}

pub async fn book(url: &str) -> Result<Book, String> {
    if let Some(result) = wasm_plugin::madara_book(url) {
        match result {
            Ok(out) => return Ok(map_book(out)),
            Err(e) => log::warn!(target: "books", "Madara plugin: {e}; using the built-in extractor"),
        }
    }
    Ok(map_book(eddy_novel_cores::madara::book(&NativeFetch, url)?))
}

pub async fn chapter(url: &str) -> Result<RawChapter, String> {
    let html = fetch::text(url).await?;
    let hidden_classes = clean::hidden_classes(&Html::parse_document(&html));
    if let Some(result) = wasm_plugin::madara_chapter(&html) {
        match result {
            Ok(body) => return Ok(RawChapter { body, notes: Vec::new(), hidden_classes }),
            Err(e) => log::warn!(target: "books", "Madara plugin: {e}; using the built-in extractor"),
        }
    }
    Ok(RawChapter { body: eddy_novel_cores::madara::parse_chapter_text(&html)?, notes: Vec::new(), hidden_classes })
}
