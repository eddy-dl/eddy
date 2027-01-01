//! LightNovelWP hosts (see `lightnovelwp-core` for the parsing): via
//! the WASM plugin when one is usable (bundled or downloaded newer),
//! else the same core native. Either way the fetch is Eddy's own.

use super::{Book, RawChapter, Site, clean, fetch, wasm_plugin};
use scraper::Html;

/// The site a LightNovelWP book (or chapter) link is on, if it is one.
pub fn site_for(url: &str) -> Option<Site> {
    eddy_novel_cores::lightnovelwp::is_book_url(url).then_some(Site::LightNovelWp)
}

fn to_dto(out: eddy_novel_cores::lightnovelwp::BookOut) -> wasm_plugin::BookDto {
    wasm_plugin::BookDto {
        id: out.id,
        url: out.url,
        title: out.title,
        author: out.author,
        tags: out.tags,
        description: out.description,
        covers: out.covers,
        language: out.language,
        chapters: out
            .chapters
            .into_iter()
            .map(|c| wasm_plugin::ChapterDto { url: c.url, title: c.title, volume: c.volume, locked: c.locked })
            .collect(),
    }
}

pub async fn book(url: &str) -> Result<Book, String> {
    if let Some(result) = wasm_plugin::plugin_book("lightnovelwp", url) {
        match result {
            Ok(dto) => return Ok(wasm_plugin::dto_to_book(Site::LightNovelWp, dto)),
            Err(e) => log::warn!(target: "books", "LightNovelWP plugin: {e}; using the built-in extractor"),
        }
    }
    Ok(wasm_plugin::dto_to_book(Site::LightNovelWp, to_dto(eddy_novel_cores::lightnovelwp::book(&wasm_plugin::NativeCoreFetch, url)?)))
}

pub async fn chapter(url: &str) -> Result<RawChapter, String> {
    let html = fetch::text(url).await?;
    let hidden_classes = clean::hidden_classes(&Html::parse_document(&html));
    if let Some(result) = wasm_plugin::plugin_chapter("lightnovelwp", &html) {
        match result {
            Ok(body) => return Ok(RawChapter { body, notes: Vec::new(), hidden_classes }),
            Err(e) => log::warn!(target: "books", "LightNovelWP plugin: {e}; using the built-in extractor"),
        }
    }
    Ok(RawChapter { body: eddy_novel_cores::lightnovelwp::parse_chapter_text(&html)?, notes: Vec::new(), hidden_classes })
}
