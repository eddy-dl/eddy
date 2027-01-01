//! Add links: picks the links out of pasted text (or a .txt file), checks each
//! one in the background (name, size, type, and whether yt-dlp can extract
//! it) and keeps the pending list the UI previews them from, one at a time.
//! A picked .torrent file goes straight onto the list.
//!
//! Pending links are also kept in the database, which the main app and the
//! share popup (a separate process on Android) both read and write.

use crate::downloader::{Backend, DownloadRequest};
use crate::extractors::{self, MediaInfo, MediaKind, MediaRequest, Service};
use crate::{
    DownloaderApp, FileType, LinkBackend, LinkFormat, Links, PendingLink, ProbeState, QuickBackend,
    TorrentFile,
};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::Duration;

thread_local! {
    // Lives on the UI thread; probes report back through invoke_from_event_loop.
    static PENDING: Rc<VecModel<PendingLink>> = Rc::new(VecModel::default());
    static NEXT_ID: Cell<i32> = const { Cell::new(1) };
    // Media links' extractor details, by link id (needed again to download).
    static MEDIA: RefCell<HashMap<i32, MediaMeta>> = RefCell::new(HashMap::new());
    // Drive folders' files, by link id, in the preview's order.
    static DRIVE: RefCell<HashMap<i32, Vec<extractors::gdrive::Entry>>> = RefCell::new(HashMap::new());
    // MEGA folders' files (with their keys), by link id, in the preview's order.
    static MEGA: RefCell<HashMap<i32, Vec<extractors::mega::Entry>>> = RefCell::new(HashMap::new());
    // How many files gallery-dl found, by link id.
    static GALLERY: RefCell<HashMap<i32, usize>> = RefCell::new(HashMap::new());
    // Files caught in the browser for a pending link (by its id): the file's
    // link, what came with it, and the browser's user agent.
    static CAUGHT: RefCell<HashMap<i32, (String, crate::downloader::BrowserPass, String)>> = RefCell::new(HashMap::new());
    // Run when the last pending link is dealt with (the share popup closes).
    static ON_EMPTY: RefCell<Option<Box<dyn Fn()>>> = const { RefCell::new(None) };
}

/// Hooks a UI's Links global up to this module: the main app's, or the share
/// popup's. Call once per UI, after creating it.
pub fn install<T>(ui: &T)
where
    T: ComponentHandle,
    for<'a> Links<'a>: slint::Global<'a, T>,
{
    let links = ui.global::<Links>();
    links.set_pending(PENDING.with(|m| ModelRc::from(m.clone())));
    links.set_ytdlp_available(crate::platform::ytdlp_ready());

    links.on_process_text(|text, spaces| {
        let urls = extract_links_with(&text, spaces);
        if urls.is_empty() {
            log::warn!("no links found in pasted text");
            crate::platform::show_toast("No links found");
            return;
        }
        urls.iter().for_each(|url| {
            add_url(url, true);
        });
    });

    links.on_skip(|id| {
        if let Some(link) = take_pending(id) {
            crate::db::remove_pending(&link.url);
        }
    });

    links.on_start(|id, backend, format, filename, options| {
        let backend = match backend {
            LinkBackend::Torrent => Backend::Torrent,
            LinkBackend::Media => Backend::Media,
            LinkBackend::Book => Backend::Book,
            LinkBackend::Drive => Backend::Drive,
            LinkBackend::Mega => Backend::Mega,
            LinkBackend::Gallery => Backend::Gallery,
            _ => Backend::Direct,
        };
        start_link(id, backend, format.to_string(), filename.to_string(), &options);
    });

    // A page whose file comes from its download button: opened in Eddy's
    // browser, and the download clicked there starts (named `filename`, or
    // as the site names it).
    links.on_open_browser(|id, filename, options| {
        let Some(page) = PENDING.with(|m| m.iter().find(|l| l.id == id).map(|l| l.url.to_string())) else {
            return;
        };
        crate::downloader::runtime().spawn(async move {
            let result = crate::browser::catch(&page).await;
            let _ = slint::invoke_from_event_loop(move || match result {
                Ok(caught) => {
                    log::info!("caught {} in the browser on {page}", caught.url);
                    let name = if filename.trim().is_empty() { caught.filename.clone() } else { filename.to_string() };
                    CAUGHT.with(|c| c.borrow_mut().insert(id, (caught.url.clone(), caught.pass(&page), caught.user_agent.clone())));
                    start_link(id, Backend::Direct, String::new(), name, &options);
                }
                Err(e) => crate::platform::show_toast(&e),
            });
        });
    });

    links.on_pick_folder(|id| {
        crate::platform::pick_download_folder(move |raw, display| {
            let (raw, display) = (raw.clone(), display.clone());
            // Android reports the pick on its own UI thread.
            let _ = slint::invoke_from_event_loop(move || {
                PENDING.with(|m| {
                    let Some(index) = m.iter().position(|l| l.id == id) else {
                        return;
                    };
                    let mut link = m.row_data(index).unwrap();
                    link.folder = display.into();
                    link.folder_uri = raw.into();
                    m.set_row_data(index, link);
                });
            });
        });
    });

    // A book's locked chapters stay unpicked.
    links.on_toggle_file(|id, index| {
        update_files(id, |file| {
            if file.index == index && file.kind != 4 {
                file.selected = !file.selected;
            }
        })
    });
    links.on_select_all_files(|id, selected| update_files(id, |file| file.selected = selected && file.kind != 4));
    links.on_select_range(|id, first, last| {
        let row = std::cell::Cell::new(0);
        update_files(id, |file| {
            let at = row.replace(row.get() + 1);
            file.selected = (first..=last).contains(&at) && file.kind != 4;
        })
    });
    links.on_select_group(|id, group, selected| {
        update_files(id, |file| {
            if file.group == group {
                file.selected = selected && file.kind != 4;
            }
        })
    });
    // A video item as audio or not (images and audio stay as they are).
    links.on_toggle_audio(|id, index| {
        update_files(id, |file| {
            if file.index == index && file.kind == 1 {
                file.as_audio = !file.as_audio;
                file.quality = SharedString::new();
            }
        })
    });
    links.on_set_all_audio(|id, audio| {
        update_files(id, |file| {
            let audio = audio && file.kind == 1;
            if file.as_audio != audio {
                // Its own quality was a video's (or an audio's) one.
                file.quality = SharedString::new();
            }
            file.as_audio = audio;
        })
    });
    // The preview's quality and bitrate: the items' sizes follow them.
    links.on_choose_quality(|id, video, audio| {
        MEDIA.with(|m| {
            if let Some(meta) = m.borrow_mut().get_mut(&id) {
                meta.video_choice = video.to_string();
                meta.audio_choice = audio.to_string();
            }
        });
        update_files(id, |_| {});
    });
    // One item's own quality ("" to follow the preview's again).
    links.on_set_item_quality(|id, index, quality| {
        update_files(id, |file| {
            if file.index == index {
                file.quality = quality.clone();
            }
        })
    });

    // "Download now": everything is handed over at once, without waiting for
    // the checks. Torrents stay torrents; for the rest, Auto lets the
    // downloader check the link itself and pick (see downloader::start).
    links.on_quick_download(|choice| {
        let links: Vec<PendingLink> = PENDING.with(|m| m.iter().collect());
        for link in links {
            let torrent = link.backends.row_data(0) == Some(LinkBackend::Torrent);
            let book = link.backends.row_data(0) == Some(LinkBackend::Book);
            let drive = link.backends.row_data(0) == Some(LinkBackend::Drive);
            let mega = link.backends.row_data(0) == Some(LinkBackend::Mega);
            let gallery = link.backends.row_data(0) == Some(LinkBackend::Gallery);
            let backend = match choice {
                _ if torrent => Backend::Torrent,
                // Books stay books, with the Books defaults.
                _ if book => Backend::Book,
                // Drive links have no other way; a folder unchecked yet
                // downloads all its files.
                _ if drive => Backend::Drive,
                _ if mega => Backend::Mega,
                // Only gallery-dl found something: everything it found.
                _ if gallery => Backend::Gallery,
                QuickBackend::Direct => Backend::Direct,
                QuickBackend::Media => Backend::Media,
                _ => Backend::Auto,
            };
            // Names are only known once the check is done; otherwise the
            // backend names the file.
            let filename = if link.state == ProbeState::Ready { link.filename.to_string() } else { String::new() };
            start_link(link.id, backend, String::new(), filename, &crate::preferences::link_option_defaults());
        }
    });
}

/// The main app's extras: "Add from file", and the database sync that picks
/// up links the share popup added.
pub fn install_main(ui: &DownloaderApp) {
    install(ui);

    ui.on_add_from_txt_clicked(|| {
        crate::platform::pick_link_file(|path, name| {
            // Android reports the pick on its own UI thread.
            let _ = slint::invoke_from_event_loop(move || {
                add_file(&path, &name);
            });
        });
    });

    ui.global::<Links>().on_sync(sync_from_db);
    sync_from_db();
}

/// Calls `f` once nothing is pending any more (the share popup uses this to
/// close itself).
pub fn on_empty(f: impl Fn() + 'static) {
    ON_EMPTY.with(|e| *e.borrow_mut() = Some(Box::new(f)));
}

fn next_id() -> i32 {
    NEXT_ID.with(|n| {
        let id = n.get();
        n.set(id + 1);
        id
    })
}

fn is_pending(url: &str) -> bool {
    PENDING.with(|m| m.iter().any(|l| l.url.as_str() == url))
}

/// Adds a link to the pending list and starts checking it. `remember` also
/// saves it in the database (false when it came from there).
fn add_url(url: &str, remember: bool) -> Option<i32> {
    if is_pending(url) {
        return None;
    }
    if remember {
        crate::db::add_pending(url);
    }
    let id = next_id();
    PENDING.with(|m| m.push(initial_link(id, url)));

    let url = url.to_string();
    crate::downloader::runtime().spawn(async move {
        // A Spotify short link: where it leads (a track, a playlist…).
        let url = if extractors::spotify::is_short_link(&url) {
            match extractors::spotify::expand(&url).await {
                Ok(landed) if landed != url => {
                    let (old, new) = (url, landed.clone());
                    let _ = slint::invoke_from_event_loop(move || retarget(id, &old, &new));
                    landed
                }
                _ => url,
            }
        } else {
            url
        };
        // A Spotify track: the same song on YouTube Music, which is what's
        // checked, kept and downloaded from here on.
        let url = if extractors::spotify::is_track_link(&url) {
            match extractors::spotify::youtube_music_link(&url).await {
                Ok(found) => {
                    let (old, new) = (url, found.clone());
                    let _ = slint::invoke_from_event_loop(move || {
                        retarget(id, &old, &new);
                        mark_from_spotify(id);
                    });
                    found
                }
                Err(e) => {
                    let _ = slint::invoke_from_event_loop(move || apply_probe(id, Err(e)));
                    return;
                }
            }
        } else {
            url
        };
        // A book with a long table of contents (Ranobes): how far reading it got.
        let report = move |read, pages| {
            let _ = slint::invoke_from_event_loop(move || contents_progress(id, read, pages));
        };
        let result = crate::novels::with_contents_progress(report, probe(&url)).await;
        let _ = slint::invoke_from_event_loop(move || apply_probe(id, result));
    });
    Some(id)
}

/// A pending book's table of contents: `read` of `pages` pages so far.
fn contents_progress(id: i32, read: u64, pages: u64) {
    PENDING.with(|m| {
        if let Some(index) = m.iter().position(|l| l.id == id) {
            let mut link = m.row_data(index).unwrap();
            if link.state == ProbeState::Probing {
                link.book_pages_read = read as i32;
                link.book_pages = pages as i32;
                m.set_row_data(index, link);
            }
        }
    });
}

/// A pending link becomes another (a Spotify track, the song found for it):
/// the new one is what's kept and shown. Dropped if that one's pending
/// already; nothing happens if it was skipped meanwhile.
fn retarget(id: i32, old: &str, new: &str) {
    if !PENDING.with(|m| m.iter().any(|l| l.id == id)) {
        return;
    }
    crate::db::remove_pending(old);
    if is_pending(new) {
        take_pending(id);
        return;
    }
    crate::db::add_pending(new);
    PENDING.with(|m| {
        if let Some(index) = m.iter().position(|l| l.id == id) {
            let mut link = m.row_data(index).unwrap();
            link.url = new.into();
            link.source = host_of(new).into();
            m.set_row_data(index, link);
        }
    });
}

/// A pending link found from a Spotify one: its preview says the songs
/// come from YouTube Music.
fn mark_from_spotify(id: i32) {
    PENDING.with(|m| {
        if let Some(index) = m.iter().position(|l| l.id == id) {
            let mut link = m.row_data(index).unwrap();
            link.from_spotify = true;
            m.set_row_data(index, link);
        }
    });
}

/// Adds every link in `text` to the pending list; returns the new links' ids.
pub fn add_links_from_text(text: &str) -> Vec<i32> {
    extract_links(text).iter().filter_map(|url| add_url(url, true)).collect()
}

/// A download handed over by the browser extension (see native_host), as
/// the browser would have made it: shown ready with the browser's name and
/// size (checked again without the browser's cookies, it may well be
/// refused), and downloaded with its cookies, page and user agent. Returns
/// its id.
pub fn add_caught(caught: &crate::browser::Caught) -> Option<i32> {
    let url = caught.url.trim();
    if url.is_empty() {
        return None;
    }
    let pass = crate::downloader::BrowserPass { page: caught.referer.clone(), cookies: caught.cookies.clone(), referer: caught.referer.clone() };
    let id = match PENDING.with(|m| m.iter().find(|l| l.url.as_str() == url).map(|l| l.id)) {
        Some(id) => id,
        None => {
            crate::db::add_pending(url);
            let id = next_id();
            let filename = Some(clean_name(&caught.filename)).filter(|n| !n.is_empty()).or_else(|| name_from_url(url)).unwrap_or_default();
            let mut link = initial_link(id, url);
            link.state = ProbeState::Ready;
            link.file_type = file_type_for(&filename, Some(caught.mime.as_str()).filter(|m| !m.is_empty()));
            link.filename = filename.into();
            if caught.size > 0 {
                link.size = format_size(caught.size).into();
            }
            link.category = link_category(&link, false).into();
            PENDING.with(|m| m.push(link));
            id
        }
    };
    CAUGHT.with(|c| c.borrow_mut().insert(id, (url.to_string(), pass, caught.user_agent.clone())));
    Some(id)
}

/// A file from "Add from file" or a share: a .torrent is added as a pending
/// torrent; anything else is read as text and its links are added.
pub fn add_file(path: &str, name: &str) -> Vec<i32> {
    let data = match std::fs::read(path) {
        Ok(data) => data,
        Err(e) => {
            crate::platform::show_toast(&format!("Couldn't read {name}: {e}"));
            return Vec::new();
        }
    };
    // On Android every path we get is our own copy in the cache.
    #[cfg(target_os = "android")]
    let _ = std::fs::remove_file(path);

    // Checked by content too: Android pickers don't always keep the extension.
    let torrent = aria2_protocol::bittorrent::torrent::parser::TorrentMeta::parse(&data);
    match torrent {
        Ok(meta) => add_torrent_file(&meta, &data, name).into_iter().collect(),
        Err(_) if name.to_ascii_lowercase().ends_with(".torrent") => {
            crate::platform::show_toast(&format!("{name} isn't a valid torrent"));
            Vec::new()
        }
        Err(_) => add_links_from_text(&String::from_utf8_lossy(&data)),
    }
}

type TorrentMeta = aria2_protocol::bittorrent::torrent::parser::TorrentMeta;

fn add_torrent_file(meta: &TorrentMeta, data: &[u8], name: &str) -> Option<i32> {
    let url = save_torrent(meta, data, name)?;
    if is_pending(&url) {
        return None;
    }
    crate::db::add_pending(&url);
    Some(push_torrent(&url, meta, name))
}

/// Keeps a .torrent in the app's data dir and returns its path: the picked
/// or shared copy (Android's cache) doesn't last, but the download needs the
/// file later.
fn save_torrent(meta: &TorrentMeta, data: &[u8], name: &str) -> Option<String> {
    let dir = PathBuf::from(crate::platform::get_app_data_dir()).join("torrents");
    let path = dir.join(format!("{}.torrent", meta.info_hash.as_hex()));
    if let Err(e) = std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&path, data)) {
        crate::platform::show_toast(&format!("Couldn't save {name}: {e}"));
        return None;
    }
    Some(path.to_string_lossy().into_owned())
}

/// Saves the links in `text` as pending without showing them ("Add to
/// Eddy" from the share sheet); the app picks them up from the database.
/// Returns how many there were.
pub fn remember_text(text: &str) -> usize {
    let links = extract_links(text);
    for url in &links {
        crate::db::add_pending(url);
    }
    links.len()
}

/// Like `remember_text`, for a shared file: a .torrent or a text file.
pub fn remember_file(path: &str, name: &str) -> usize {
    let Ok(data) = std::fs::read(path) else {
        return 0;
    };
    #[cfg(target_os = "android")]
    let _ = std::fs::remove_file(path);
    match TorrentMeta::parse(&data) {
        Ok(meta) => match save_torrent(&meta, &data, name) {
            Some(url) => {
                crate::db::add_pending(&url);
                1
            }
            None => 0,
        },
        Err(_) if name.to_ascii_lowercase().ends_with(".torrent") => 0,
        Err(_) => remember_text(&String::from_utf8_lossy(&data)),
    }
}

/// A saved .torrent file (its path is the pending link's url).
fn is_saved_torrent(url: &str) -> bool {
    url.starts_with('/') && url.ends_with(".torrent")
}

fn push_torrent(url: &str, meta: &TorrentMeta, name: &str) -> i32 {
    let id = next_id();
    let files = torrent_files(meta);
    let filename = clean_name(&meta.info.name);
    let file_type = torrent_type(&files, &filename);
    PENDING.with(|m| {
        m.push(PendingLink {
            id,
            url: url.into(),
            state: ProbeState::Ready,
            error: SharedString::new(),
            filename: if filename.is_empty() { name.into() } else { filename.into() },
            file_type,
            size: match meta.total_size() {
                0 => SharedString::new(),
                size => format_size(size).into(),
            },
            source: "Torrent file".into(),
            backends: backends_model(&[LinkBackend::Torrent]),
            formats: ModelRc::new(VecModel::default()),
            files_selected: files.len() as i32,
            files_first: 0,
            files_last: files.len() as i32 - 1,
            files: files_model(&files, &[]),
            folder: usual_folder_display().into(),
            folder_uri: SharedString::new(),
            service: SharedString::new(),
            thumbnail: slint::Image::default(),
            media_kind: 0,
            audio_formats: ModelRc::new(VecModel::default()),
            ..Default::default()
        })
    });
    id
}

/// Makes the pending list match the database: links the share popup added
/// appear, and ones it started or skipped go away.
fn sync_from_db() {
    let saved = crate::db::pending_links();
    let gone: Vec<i32> = PENDING.with(|m| {
        m.iter().filter(|l| !saved.iter().any(|u| u == l.url.as_str())).map(|l| l.id).collect()
    });
    for id in gone {
        take_pending(id);
    }
    for url in saved {
        if is_pending(&url) {
            continue;
        }
        if is_saved_torrent(&url) {
            let meta = std::fs::read(&url).ok().and_then(|data| TorrentMeta::parse(&data).ok());
            match meta {
                Some(meta) => {
                    push_torrent(&url, &meta, "");
                }
                // The saved file went missing; nothing left to download.
                None => crate::db::remove_pending(&url),
            }
        } else {
            add_url(&url, false);
        }
    }
}

/// Moves the given links to the front of the pending list, so the preview
/// shows them first.
pub fn bring_to_front(ids: &[i32]) {
    PENDING.with(|m| {
        for (target, &id) in ids.iter().enumerate() {
            if let Some(index) = m.iter().position(|l| l.id == id) {
                let link = m.remove(index);
                m.insert(target.min(m.row_count()), link);
            }
        }
    });
}

/// Hands a pending link to the downloader and drops it from the list.
fn start_link(id: i32, backend: Backend, format: String, filename: String, options: &crate::LinkOptions) {
    let Some(link) = PENDING.with(|m| m.iter().find(|l| l.id == id)) else {
        return;
    };
    // Only the torrent's chosen files, unless that's all of them.
    let select_files = if backend == Backend::Torrent && link.files_selected < link.files.row_count() as i32 {
        let chosen: Vec<String> = link.files.iter().filter(|f| f.selected).map(|f| f.index.to_string()).collect();
        if chosen.is_empty() {
            crate::platform::show_toast("Pick at least one file to download");
            return;
        }
        chosen.join(",")
    } else {
        String::new()
    };
    // Saving a video as its audio ("audio|<kbps>|<codec>").
    let audio = backend == Backend::Media && format.starts_with("audio|");
    // Media downloads hand the extractor's details over as JSON; books their
    // options.
    let format = match backend {
        Backend::Media => serde_json::to_string(&media_request(id, &link, &format)).unwrap_or_default(),
        Backend::Book => {
            let mut options = book_options(&format);
            // The site's title is no title of its own.
            if options.title.trim() == link.book_title.trim() {
                options.title.clear();
            }
            // Some chapters picked: those; all of them: the whole range
            // (so an update takes the new ones too).
            if link.files.iter().any(|f| f.kind != 4 && !f.selected) {
                options.chapters = link.files.iter().filter(|f| f.selected).map(|f| f.index as usize).collect();
                if options.chapters.is_empty() {
                    crate::platform::show_toast("Pick at least one chapter to save");
                    return;
                }
            }
            serde_json::to_string(&options).unwrap_or_default()
        }
        // A Drive folder's picked files.
        Backend::Drive => match DRIVE.with(|d| d.borrow().get(&id).cloned()) {
            Some(entries) => {
                let picked: std::collections::HashSet<i32> = link.files.iter().filter(|f| f.selected).map(|f| f.index).collect();
                if picked.is_empty() {
                    crate::platform::show_toast("Pick at least one file to download");
                    return;
                }
                let files = entries.into_iter().enumerate().filter(|(i, _)| picked.contains(&(*i as i32 + 1))).map(|(_, e)| e).collect();
                serde_json::to_string(&extractors::gdrive::DriveRequest { files }).unwrap_or_default()
            }
            None => String::new(),
        },
        // A MEGA folder's picked files (a link to one file in a folder has
        // no list to pick from: that file).
        Backend::Mega => match MEGA.with(|d| d.borrow().get(&id).cloned()) {
            Some(entries) if link.files.row_count() == 0 => serde_json::to_string(&extractors::mega::MegaRequest { files: entries }).unwrap_or_default(),
            Some(entries) => {
                let picked: std::collections::HashSet<i32> = link.files.iter().filter(|f| f.selected).map(|f| f.index).collect();
                if picked.is_empty() {
                    crate::platform::show_toast("Pick at least one file to download");
                    return;
                }
                let files = entries.into_iter().enumerate().filter(|(i, _)| picked.contains(&(*i as i32 + 1))).map(|(_, e)| e).collect();
                serde_json::to_string(&extractors::mega::MegaRequest { files }).unwrap_or_default()
            }
            None => String::new(),
        },
        // A gallery's picked files, when the list is gallery-dl's (next to
        // yt-dlp it's yt-dlp's, and gallery-dl saves everything).
        Backend::Gallery => {
            let count = GALLERY.with(|g| g.borrow().get(&id).copied()).unwrap_or(0);
            let own_list = link.backends.row_data(0) == Some(LinkBackend::Gallery) && link.files.row_count() > 1;
            let items: Vec<usize> = if own_list && link.files.iter().any(|f| !f.selected) {
                link.files.iter().filter(|f| f.selected).map(|f| f.index as usize).collect()
            } else {
                Vec::new()
            };
            if own_list && items.is_empty() && link.files.iter().all(|f| !f.selected) {
                crate::platform::show_toast("Pick at least one file to download");
                return;
            }
            serde_json::to_string(&crate::gallerydl::GalleryRequest { items, count }).unwrap_or_default()
        }
        _ => format,
    };
    // The torrent's other files, kept out of its folder.
    let unpicked = if backend == Backend::Torrent && !select_files.is_empty() {
        link.files.iter().filter(|f| !f.selected).map(|f| f.index as usize).collect()
    } else {
        Vec::new()
    };
    // A torrent's files and a yt-dlp playlist's items, to pick again later.
    let ytdlp = MEDIA.with(|m| m.borrow().get(&id).is_some_and(|m| matches!(m.service, Service::YtDlp | Service::Spotify)));
    let choices = if link.files.row_count() > 1 && (matches!(backend, Backend::Torrent | Backend::Book) || (backend == Backend::Media && ytdlp)) {
        link.files
            .iter()
            .map(|f| crate::downloader::Choice {
                index: f.index as usize,
                path: f.path.to_string(),
                size: f.size.to_string(),
                group: f.group.to_string(),
                locked: f.kind == 4,
            })
            .collect()
    } else {
        Vec::new()
    };
    // Caught in the browser: that file, as the browser asked for it.
    let caught = CAUGHT.with(|c| c.borrow_mut().remove(&id));
    let mut settings = download_settings(options, &link, audio);
    if let Some((_, _, user_agent)) = caught.as_ref().filter(|c| !c.2.is_empty()) {
        settings.user_agent = user_agent.clone();
    }
    let request = DownloadRequest {
        url: caught.as_ref().map_or_else(|| link.url.to_string(), |c| c.0.clone()),
        backend,
        format,
        filename,
        select_files,
        folder: link.folder_uri.to_string(),
        settings,
        // A book saved before is updated in place of a second copy.
        id: if backend == Backend::Book { link.book_saved_id as i64 } else { 0 },
        resume: false,
        unpicked,
        choices,
        browser: caught.map(|c| c.1),
    };
    match crate::platform::start_download(&request) {
        Ok(()) => {
            take_pending(id);
            crate::db::remove_pending(&request.url);
        }
        Err(e) => crate::platform::show_toast(&format!("Couldn't start the download: {e}")),
    }
}

/// The preview's options as the downloader's settings.
/// `audio`: a video saved as its audio (it's music then, for its folder).
fn download_settings(options: &crate::LinkOptions, link: &PendingLink, audio: bool) -> crate::downloader::DownloadSettings {
    crate::downloader::DownloadSettings {
        max_speed: options.speed_kbps.max(0) as u64 * 1024,
        connections: options.connections.clamp(1, 16) as u16,
        user_agent: match options.ua_mode {
            1 => crate::extractors::http::UA_DESKTOP.to_string(),
            2 => options.ua_custom.trim().to_string(),
            _ => String::new(),
        },
        subfolder: if options.category { link_category(link, audio).to_string() } else { String::new() },
        replace_existing: crate::preferences::replace_existing(),
    }
}

/// The category folder a link's download goes in (with "Category folders"
/// on); `audio`: saved as its audio.
fn link_category(link: &PendingLink, audio: bool) -> &'static str {
    match link.backends.row_data(0) {
        Some(LinkBackend::Book) => "Books",
        _ if audio => category_folder(FileType::Audio),
        // yt-dlp's: what it found (the link itself is just a page).
        Some(LinkBackend::Media) => match link.media_kind {
            2 => category_folder(FileType::Audio),
            3 => category_folder(FileType::Image),
            _ => category_folder(FileType::Video),
        },
        // A Drive or MEGA folder's files aren't a torrent's.
        Some(LinkBackend::Drive | LinkBackend::Mega) if link.file_type == FileType::Folder => category_folder(FileType::Other),
        // A page of galleries (a user's): pictures, mostly.
        Some(LinkBackend::Gallery) if link.file_type == FileType::Folder => category_folder(FileType::Image),
        _ => category_folder(link.file_type),
    }
}

/// The folder a category's downloads go in, with "Category folders" on.
pub fn category_folder(file_type: FileType) -> &'static str {
    match file_type {
        FileType::Video => "Video",
        FileType::Audio => "Music",
        FileType::Image => "Pictures",
        FileType::Document => "Documents",
        FileType::Book => "Books",
        FileType::Archive => "Compressed",
        FileType::DiskImage | FileType::Program | FileType::Apk => "Programs",
        // Only torrents are a folder before they're downloaded.
        FileType::Folder => "Torrents",
        _ => "Other",
    }
}

/// Applies `change` to each of a pending torrent's files, then recounts the
/// selected ones.
fn update_files(id: i32, change: impl Fn(&mut TorrentFile)) {
    PENDING.with(|m| {
        let Some(index) = m.iter().position(|l| l.id == id) else {
            return;
        };
        let mut link = m.row_data(index).unwrap();
        for row in 0..link.files.row_count() {
            let mut file = link.files.row_data(row).unwrap();
            change(&mut file);
            link.files.set_row_data(row, file);
        }
        set_group_states(&link.files);
        count_selected(&mut link);
        link.files_audio = link.files.iter().filter(|f| f.selected && f.as_audio).count() as i32;
        // Media items: each one's size at its quality, and the total.
        let sized = MEDIA.with(|media| {
            let media = media.borrow();
            let meta = media.get(&id).filter(|m| !m.items.is_empty())?;
            let mut total = 0;
            for row in 0..link.files.row_count() {
                let mut file = link.files.row_data(row)?;
                let item = meta.items.get(row)?;
                let own = !file.quality.is_empty();
                let choice = if own { file.quality.to_string() } else if file.as_audio { meta.audio_choice.clone() } else { meta.video_choice.clone() };
                let (size, label) = item_size(item, file.as_audio, &choice);
                file.size = match (own, size) {
                    (true, 0) => label.into(),
                    (true, _) => format!("{} · {label}", approx(size)).into(),
                    (false, _) => approx(size).into(),
                };
                if file.selected {
                    total += size;
                }
                link.files.set_row_data(row, file);
            }
            Some(total)
        });
        if let Some(total) = sized {
            link.size = approx(total).into();
        }
        m.set_row_data(index, link);
    });
}

fn take_pending(id: i32) -> Option<PendingLink> {
    let link = PENDING.with(|m| {
        let index = m.iter().position(|l| l.id == id)?;
        Some(m.remove(index))
    })?;
    MEDIA.with(|m| m.borrow_mut().remove(&id));
    DRIVE.with(|d| d.borrow_mut().remove(&id));
    MEGA.with(|d| d.borrow_mut().remove(&id));
    GALLERY.with(|g| g.borrow_mut().remove(&id));
    if PENDING.with(|m| m.row_count() == 0) {
        // Nothing left to show a check's result to.
        crate::children::stop_checks();
        ON_EMPTY.with(|e| {
            if let Some(f) = e.borrow().as_ref() {
                f();
            }
        });
    }
    Some(link)
}

// --- Finding links ---

/// Every link in `text`, in order, without duplicates (Settings → "Links
/// with spaces" says how far one runs).
pub fn extract_links(text: &str) -> Vec<String> {
    extract_links_with(text, crate::preferences::links_with_spaces())
}

/// `extract_links`. Magnets are found word by word (see below); anything
/// else that looks like a web address counts too, with https:// assumed
/// when the scheme is missing. With `spaces`, a link runs on through spaces
/// (kept as %20) until a word starts another (a protocol, or www.) or the
/// line ends.
pub fn extract_links_with(text: &str, spaces: bool) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let mut rest = String::with_capacity(text.len());
    let trim = |w: &'_ str| -> String { w.trim_matches(|c| matches!(c, '<' | '>' | '"' | '\'' | '(' | ')' | ',')).to_string() };
    let is_magnet = |w: &str| w.len() > 8 && w[..7].eq_ignore_ascii_case("magnet:");
    let starts_link = |w: &str| {
        let w = w.trim_start_matches(|c| matches!(c, '<' | '"' | '\'' | '('));
        is_magnet(w) || w.starts_with("http://") || w.starts_with("https://")
    };

    for line in text.lines() {
        if spaces {
            let line = line.trim();
            let starts = link_starts(line);
            // What's before the first one goes to the usual finder.
            rest.push_str(&line[..starts.first().copied().unwrap_or(line.len())]);
            rest.push('\n');
            for (k, &start) in starts.iter().enumerate() {
                let end = starts.get(k + 1).copied().unwrap_or(line.len());
                let link = trim(line[start..end].trim()).trim_end_matches(|c| matches!(c, '.' | ';' | ':' | '!' | '?')).to_string();
                let link = link.split_whitespace().collect::<Vec<_>>().join("%20");
                found.push(if link.contains(':') { link } else { format!("https://{link}") });
            }
            continue;
        }
        let words: Vec<&str> = line.split_whitespace().collect();
        let mut i = 0;
        while i < words.len() {
            let word = trim(words[i]);
            if !is_magnet(&word) {
                // Kept apart from magnets so their tracker URLs aren't picked up.
                rest.push_str(&word);
                rest.push(' ');
                i += 1;
                continue;
            }
            // A name pasted with its spaces in (dn=Some Name) splits the
            // magnet into words: it carries on, on the same line and before
            // the next link, through the last word still holding one of its
            // parameters; the spaces become %20.
            let end = (i + 1..words.len())
                .take_while(|&j| !starts_link(words[j]))
                .filter(|&j| MAGNET_PARAMS.iter().any(|p| words[j].contains(p)))
                .last();
            match end {
                Some(end) => {
                    found.push(trim(&words[i..=end].join("%20")));
                    i = end + 1;
                }
                None => {
                    found.push(word);
                    i += 1;
                }
            }
        }
        rest.push('\n');
    }

    let mut finder = linkify::LinkFinder::new();
    finder.kinds(&[linkify::LinkKind::Url]);
    finder.url_must_have_scheme(false);
    for link in finder.links(&rest) {
        let link = link.as_str();
        if link.contains("://") {
            found.push(link.to_string());
        } else {
            found.push(format!("https://{link}"));
        }
    }

    let mut unique = Vec::with_capacity(found.len());
    for link in found {
        if !unique.contains(&link) {
            unique.push(link);
        }
    }
    // A highlight shared from Chrome comes with a link back to its page
    // (…#:~:text=…): with a link in the highlight, that one is what's wanted.
    let highlight = |link: &String| link.contains("#:~:text=");
    if unique.iter().any(|l| !highlight(l)) {
        unique.retain(|l| !highlight(l));
    }
    unique
}

/// Where links start in `line`: a protocol, or www., at the start of a
/// word (a tracker's http:// inside a magnet isn't one), past an opening
/// bracket or quote.
fn link_starts(line: &str) -> Vec<usize> {
    let lower = line.to_ascii_lowercase();
    let mut starts = Vec::new();
    for scheme in ["magnet:", "http://", "https://", "ftp://", "www."] {
        for (at, _) in lower.match_indices(scheme) {
            let before = line[..at].chars().next_back();
            if before.is_none_or(|c| c.is_whitespace() || matches!(c, '<' | '"' | '\'' | '(')) {
                starts.push(at);
            }
        }
    }
    starts.sort_unstable();
    starts
}

/// A magnet's parameters past its first: the words of a name with spaces
/// end before the next of these.
const MAGNET_PARAMS: [&str; 11] = ["&xt=", "&dn=", "&tr=", "&xl=", "&ws=", "&as=", "&xs=", "&kt=", "&mt=", "&so=", "&x.pe="];

// --- What the UI shows before and after the check ---

fn initial_link(id: i32, url: &str) -> PendingLink {
    let magnet = is_magnet(url);
    let drive = extractors::gdrive::parse_link(url);
    let mega = extractors::mega::parse_link(url);
    // A Drive or MEGA link's path says nothing of the file ("view", a handle).
    let filename = if magnet { magnet_name(url) } else if drive.is_some() || mega.is_some() { None } else { name_from_url(url) }.unwrap_or_default();
    PendingLink {
        id,
        url: url.into(),
        state: ProbeState::Probing,
        error: SharedString::new(),
        file_type: match &drive {
            Some(extractors::gdrive::Link::Folder(_)) => FileType::Folder,
            _ if matches!(mega, Some(extractors::mega::Link::Folder { node: None, .. })) => FileType::Folder,
            _ if magnet => torrent_type(&[], &filename),
            _ => file_type_for(&filename, None),
        },
        filename: filename.into(),
        size: SharedString::new(),
        source: if magnet { "BitTorrent".into() } else { host_of(url).into() },
        backends: backends_model(&[if magnet {
            LinkBackend::Torrent
        } else if drive.is_some() {
            LinkBackend::Drive
        } else if mega.is_some() {
            LinkBackend::Mega
        } else {
            LinkBackend::Direct
        }]),
        formats: ModelRc::new(VecModel::default()),
        files: ModelRc::new(VecModel::default()),
        files_selected: 0,
        files_first: -1,
        files_last: -1,
        folder: usual_folder_display().into(),
        folder_uri: SharedString::new(),
        service: SharedString::new(),
        thumbnail: slint::Image::default(),
        media_kind: 0,
        audio_formats: ModelRc::new(VecModel::default()),
        ..Default::default()
    }
}

/// How the folder downloads usually go to is shown: the one picked in
/// settings, or the default.
pub fn usual_folder_display() -> String {
    crate::platform::get_pref(crate::preferences::DOWNLOAD_DIR_DISPLAY, "")
        .ok()
        .filter(|d| !d.is_empty())
        .unwrap_or_else(crate::storage::default_display)
}

fn backends_model(backends: &[LinkBackend]) -> ModelRc<LinkBackend> {
    ModelRc::new(VecModel::from(backends.to_vec()))
}

/// What a check found out. Plain data so it can cross from the runtime threads.
struct Probe {
    filename: String,
    file_type: FileType,
    size: String,
    backends: Vec<LinkBackend>,
    formats: Vec<Format>,
    /// A torrent's files, or a post's / playlist's items (1-based index,
    /// name, length); empty otherwise.
    files: Vec<(usize, String, u64)>,
    /// For media items, next to `files`: what each is, and its thumbnail.
    items: Vec<ItemMeta>,
    /// What an extractor found, for media links.
    media: Option<MediaMeta>,
    /// A web novel's chapter counts, for book links.
    book: Option<BookMeta>,
    /// A Drive folder's files, next to `files` (their ids, to download).
    drive: Option<Vec<extractors::gdrive::Entry>>,
    /// A MEGA folder's files, next to `files` (their handles and keys).
    mega: Option<Vec<extractors::mega::Entry>>,
    /// How many files gallery-dl found, when it offers to download them.
    gallery: Option<usize>,
}

#[derive(Clone, Debug)]
struct BookMeta {
    site: crate::novels::Site,
    /// The site's id for it (the library knows books by it).
    id: String,
    chapters: usize,
    locked: usize,
    cover: Option<PathBuf>,
    /// Each chapter's title, the volume it starts (if any), and whether
    /// it's locked.
    rows: Vec<(String, Option<String>, bool)>,
    /// Its title on the site.
    title: String,
}

/// A media link's extras: who found it, what it is, and what's needed to
/// download it later.
/// A post's or playlist's item, for its row in the preview: what it is,
/// its thumbnail, and its own qualities (best first, with sizes) and length,
/// so its size follows the quality chosen for it.
#[derive(Clone, Debug, Default)]
struct ItemMeta {
    /// 1 video, 2 audio, 3 image.
    kind: i32,
    thumbnail: Option<PathBuf>,
    qualities: Vec<extractors::Quality>,
    duration: Option<f64>,
}

#[derive(Clone, Debug)]
struct MediaMeta {
    service: Service,
    kind: MediaKind,
    /// A yt-dlp playlist, and how many entries it had.
    playlist: bool,
    entries: usize,
    /// The items that came through, by their place in the playlist (with
    /// gaps where yt-dlp couldn't read one).
    available: Vec<usize>,
    /// Its items (several), and the preview's choice for them: a video
    /// quality and an audio bitrate ("128"), which items follow unless
    /// they've been given their own.
    items: Vec<ItemMeta>,
    video_choice: String,
    audio_choice: String,
    /// Items whose thumbnail is a padded square cover (music tracks).
    square_covers: Vec<usize>,
    /// Bitrates for converting to audio.
    audio_formats: Vec<(String, String, String)>,
    thumbnail: Option<PathBuf>,
    info_json: Option<PathBuf>,
    /// A Spotify list's tracks' YouTube Music searches (MediaRequest's).
    searches: Vec<String>,
}

struct Format {
    selector: String,
    label: String,
    detail: String,
}

fn apply_probe(id: i32, result: Result<Probe, String>) {
    PENDING.with(|m| {
        let Some(index) = m.iter().position(|l| l.id == id) else {
            return; // skipped or started while it was being checked
        };
        let mut link = m.row_data(index).unwrap();
        match result {
            Ok(probe) => {
                crate::platform::trigger_haptic(crate::platform::Haptic::LinkChecked);
                link.state = ProbeState::Ready;
                if !probe.filename.is_empty() {
                    link.filename = probe.filename.into();
                }
                link.file_type = probe.file_type;
                link.size = probe.size.into();
                link.backends = backends_model(&probe.backends);
                link.formats = ModelRc::new(VecModel::from(
                    probe
                        .formats
                        .into_iter()
                        .map(|f| LinkFormat {
                            selector: f.selector.into(),
                            label: f.label.into(),
                            detail: f.detail.into(),
                        })
                        .collect::<Vec<_>>(),
                ));
                link.files = files_model(&probe.files, &probe.items);
                count_selected(&mut link);
                link.files_audio = 0;
                if let Some(entries) = probe.drive {
                    DRIVE.with(|d| d.borrow_mut().insert(id, entries));
                }
                if let Some(entries) = probe.mega {
                    MEGA.with(|d| d.borrow_mut().insert(id, entries));
                }
                if let Some(count) = probe.gallery {
                    GALLERY.with(|g| g.borrow_mut().insert(id, count));
                }
                if let Some(media) = probe.media {
                    link.service = media.service.label().into();
                    // Spotify's songs: what the chip and the note say they
                    // come from, a track's (its YouTube Music link's) too.
                    link.from_spotify |= media.service == Service::Spotify;
                    if link.from_spotify {
                        link.service = Service::Spotify.label().into();
                    }
                    link.media_kind = match media.kind {
                        MediaKind::Video => 1,
                        MediaKind::Audio => 2,
                        MediaKind::Image => 3,
                    };
                    link.audio_formats = ModelRc::new(VecModel::from(
                        media
                            .audio_formats
                            .iter()
                            .map(|(selector, label, detail)| LinkFormat {
                                selector: selector.into(),
                                label: label.into(),
                                detail: detail.into(),
                            })
                            .collect::<Vec<_>>(),
                    ));
                    if let Some(thumb) = media.thumbnail.as_deref().and_then(|p| slint::Image::load_from_path(p).ok()) {
                        link.thumbnail = thumb;
                    }
                    MEDIA.with(|m| m.borrow_mut().insert(id, media));
                }
                if let Some(book) = probe.book {
                    let defaults = crate::preferences::novel_defaults();
                    link.service = book.site.label().into();
                    link.book_chapters = book.chapters as i32;
                    link.book_locked = book.locked as i32;
                    link.book_title = book.title.as_str().into();
                    // Its chapters, picked like a torrent's files.
                    link.files = chapters_model(&book.rows);
                    count_selected(&mut link);
                    link.book_notes = defaults.author_notes;
                    link.book_images = defaults.images;
                    link.book_note_images = defaults.author_note_images;
                    link.book_small_images = defaults.small_images;
                    link.book_parts = defaults.parts;
                    if let Some(thumb) = book.cover.as_deref().and_then(|p| slint::Image::load_from_path(p).ok()) {
                        link.thumbnail = thumb;
                    }
                    // Saved before: downloading updates that one, under its name.
                    if let Some((saved_id, chapters, name)) = crate::downloads::saved_book(book.site, &book.id) {
                        link.book_saved_id = saved_id as i32;
                        link.book_new = book.chapters.saturating_sub(chapters) as i32;
                        link.filename = name.into();
                    }
                }
                // Once it's known what it is (yt-dlp's kind included).
                link.category = link_category(&link, false).into();
            }
            Err(error) => {
                log::warn!("couldn't check {}: {error}", link.url);
                link.state = ProbeState::Failed;
                link.error = error.into();
            }
        }
        m.set_row_data(index, link);
    });
}

// --- Checking a link ---

/// The best way to download `url`, for "Download now" with Auto: the same
/// check the preview runs, then its first backend and best quality.
pub async fn pick_backend(url: &str) -> (Backend, String) {
    match probe(url).await {
        Ok(probe) => {
            let backend = match probe.backends.first() {
                Some(LinkBackend::Torrent) => Backend::Torrent,
                Some(LinkBackend::Media) => Backend::Media,
                Some(LinkBackend::Book) => Backend::Book,
                Some(LinkBackend::Drive) => Backend::Drive,
                Some(LinkBackend::Mega) => Backend::Mega,
                Some(LinkBackend::Gallery) => Backend::Gallery,
                _ => Backend::Direct,
            };
            // Best quality; music stays audio.
            let format = match (backend, &probe.media) {
                // Every chapter, with the Books defaults.
                (Backend::Book, _) => serde_json::to_string(&crate::preferences::novel_defaults()).unwrap_or_default(),
                (Backend::Media, Some(media)) => serde_json::to_string(&MediaRequest {
                    service: Some(media.service),
                    playlist: media.playlist,
                    entries: media.entries,
                    items: whole_playlist(media),
                    square_covers: media.square_covers.clone(),
                    info_json: media.info_json.clone(),
                    image: media.kind == MediaKind::Image,
                    quality: "best".to_string(),
                    audio_codec: if media.kind == MediaKind::Audio { "m4a".to_string() } else { String::new() },
                    ..Default::default()
                })
                .unwrap_or_default(),
                _ => String::new(),
            };
            (backend, format)
        }
        // Let the download itself report what's wrong.
        Err(_) => (Backend::Direct, String::new()),
    }
}

/// One link is checked at a time: sites (and yt-dlp) turn away a burst of
/// requests, which made most of a batch of shared links fail. The others
/// wait their turn, in the order they were added.
static PROBING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn probe(url: &str) -> Result<Probe, String> {
    let _turn = PROBING.lock().await;
    probe_now(url).await
}

async fn probe_now(url: &str) -> Result<Probe, String> {
    if is_magnet(url) {
        // aria2 fetches the torrent's metadata from peers, which can take up
        // to a minute.
        let (size, files) = crate::downloader::engine().check_files(url, crate::downloader::aria2::PROBE_TIMEOUT).await?;
        let files: Vec<_> = files.into_iter().map(|f| (f.index, f.path, f.length)).collect();
        let filename = magnet_name(url).unwrap_or_default();
        return Ok(Probe {
            file_type: torrent_type(&files, &filename),
            filename,
            size: format_size(size),
            backends: vec![LinkBackend::Torrent],
            formats: Vec::new(),
            files,
            items: Vec::new(),
            media: None,
            book: None,
            drive: None,
            mega: None,
            gallery: None,
        });
    }

    // A web novel on a reading site Eddy knows: saved as a book.
    if crate::novels::site_for(url).is_some() {
        let book = crate::novels::book(url).await?;
        let locked = book.chapters.iter().filter(|c| c.locked).count();
        // The largest cover: tapping the banner shows all of it.
        let cover = match book.covers.first() {
            // As the book's pages are fetched: a site behind a bot check
            // wants the check's pass with it.
            Some(cover) => match crate::novels::fetch::bytes(cover, None).await {
                Ok((data, _)) => save_thumbnail(cover, &data).or_else(|| {
                    log::warn!("book cover {cover}: not a picture the preview shows ({} bytes)", data.len());
                    None
                }),
                Err(e) => {
                    log::warn!("couldn't fetch book cover {cover}: {e}");
                    None
                }
            },
            None => None,
        };
        return Ok(Probe {
            filename: crate::novels::default_name(&book),
            file_type: FileType::Book,
            size: String::new(),
            backends: vec![LinkBackend::Book],
            formats: Vec::new(),
            files: Vec::new(),
            items: Vec::new(),
            media: None,
            book: Some(BookMeta {
                site: book.site,
                id: book.id.clone(),
                chapters: book.chapters.len(),
                locked,
                cover,
                rows: book.chapters.iter().map(|c| (c.title.clone(), c.volume.clone(), c.locked)).collect(),
                title: book.title.clone(),
            }),
            drive: None,
            mega: None,
            gallery: None,
        });
    }

    // MEGA: a file's name and size (decrypted with the link's key), or a
    // folder's files.
    if let Some(link) = extractors::mega::parse_link(url) {
        return mega_probe(link).await;
    }

    // Google Drive: a shared file's real name and size, or a shared
    // folder's files.
    if let Some(link) = extractors::gdrive::identify(url).await {
        return drive_probe(link).await;
    }

    // A Spotify playlist or album: its tracks, each found on YouTube Music.
    if extractors::spotify::is_collection_link(url) {
        return Ok(media_probe(extractors::spotify::collection(url).await?).await);
    }

    // TikTok, Instagram, Pinterest: their own extractors (yt-dlp if those
    // fail), with gallery-dl's alongside if it finds something.
    if extractors::native_service(url).is_some() {
        let (info, gallery) = tokio::join!(extractors::probe(url), gallery_check(url));
        return match (info, gallery) {
            (Ok(info), gallery) => Ok(with_gallery(media_probe(info).await, gallery)),
            (Err(_), Some(gallery)) => Ok(gallery_probe(gallery)),
            (Err(e), None) => Err(e),
        };
    }

    let scheme = url.split("://").next().unwrap_or("").to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        if scheme == "ftp" || scheme == "sftp" {
            let filename = name_from_url(url).unwrap_or_default();
            return Ok(Probe {
                file_type: file_type_for(&filename, None),
                filename,
                size: String::new(),
                backends: vec![LinkBackend::Direct],
                formats: Vec::new(),
                files: Vec::new(),
                items: Vec::new(),
                media: None,
                book: None,
                drive: None,
                mega: None,
                gallery: None,
            });
        }
        return Err(format!("Unsupported link type ({scheme})"));
    }

    let head = http_head(url).await;
    let page_or_error = match &head {
        Ok(info) => info.status >= 400 || info.is_page(),
        Err(_) => true,
    };

    // A web page (or a server that turns us away, as some media sites do with
    // plain requests): see whether yt-dlp can get something out of it.
    let is_page = matches!(&head, Ok(info) if info.status < 400 && info.is_page());
    // gallery-dl looks at the same time, for a gallery's files.
    if page_or_error {
        let ytdlp = async {
            if crate::platform::ytdlp_available() { Some(extractors::ytdlp::get_info(url).await) } else { None }
        };
        let (ytdlp, gallery) = tokio::join!(ytdlp, gallery_check(url));
        match ytdlp {
            Some(Ok(info)) if !info.items.is_empty() => return Ok(with_gallery(media_probe(info).await, gallery)),
            Some(Ok(_)) => {}
            // Just a page, no media: it can still be saved as it is.
            Some(Err(e)) if e.contains("Unsupported URL") => {}
            // A media page yt-dlp couldn't read: say why, rather than offer
            // the page itself (unless gallery-dl could).
            Some(Err(e)) if is_page && gallery.is_none() => return Err(format!("yt-dlp: {e}")),
            Some(Err(e)) => log::warn!(target: "ytdlp", "{url}: {e}"),
            None if is_page && gallery.is_none() && !crate::gallerydl::available() => {
                return Err("A web page: Eddy needs the external packages (Settings → Downloads) to get its media".to_string());
            }
            None => {}
        }
        if let Some(gallery) = gallery {
            return Ok(gallery_probe(gallery));
        }
    }

    // The quick check couldn't tell (refused, error status, or no size):
    // ask aria2, which makes the real request with its own redirect and
    // retry handling.
    let quick = head.as_ref().ok().filter(|info| info.status < 400 && info.length.is_some());
    if quick.is_none() {
        let checked = crate::downloader::engine().check_files(url, DIRECT_ARIA2_TIMEOUT).await;
        if let Ok((size, files)) = checked {
            let filename = head
                .as_ref()
                .ok()
                .and_then(|info| info.disposition_name.clone())
                .or_else(|| files.first().and_then(|f| f.path.rsplit('/').next().map(str::to_string)))
                .filter(|n| !n.is_empty())
                .or_else(|| name_from_url(url))
                .map(|n| clean_name(&n))
                .unwrap_or_default();
            let is_torrent = filename.to_ascii_lowercase().ends_with(".torrent");
            if is_torrent {
                return probe_torrent_link(url, &filename).await;
            }
            return Ok(Probe {
                file_type: file_type_for(&filename, None),
                filename,
                size: format_size(size),
                backends: vec![LinkBackend::Direct],
                formats: Vec::new(),
                files: Vec::new(),
                items: Vec::new(),
                media: None,
                book: None,
                drive: None,
                mega: None,
                gallery: None,
            });
        }
    }

    let info = head?;
    if info.status >= 400 {
        return Err(info.status_text());
    }
    let filename = info
        .disposition_name
        .clone()
        .or_else(|| name_from_url(&info.final_url))
        .unwrap_or_default();
    let is_torrent = info.content_type.as_deref() == Some("application/x-bittorrent")
        || filename.to_ascii_lowercase().ends_with(".torrent");
    if is_torrent {
        return probe_torrent_link(url, &filename).await;
    }
    let size = info.length;
    Ok(Probe {
        file_type: file_type_for(&filename, info.content_type.as_deref()),
        filename,
        size: size.map(format_size).unwrap_or_default(),
        backends: if is_torrent {
            vec![LinkBackend::Torrent, LinkBackend::Direct]
        } else {
            vec![LinkBackend::Direct]
        },
        formats: Vec::new(),
        files: Vec::new(),
        items: Vec::new(),
        media: None,
        book: None,
        drive: None,
        mega: None,
        gallery: None,
    })
}

/// A link to a .torrent: fetched and read here (it's small), so the torrent's
/// name, size and files are known straight away. Falls back to aria2 if the
/// file can't be read.
async fn probe_torrent_link(url: &str, filename: &str) -> Result<Probe, String> {
    const MAX_TORRENT_BYTES: usize = 16 * 1024 * 1024;
    let fetched = async {
        let response = http_client().get(url).send().await.ok()?.error_for_status().ok()?;
        let data = response.bytes().await.ok()?;
        (data.len() <= MAX_TORRENT_BYTES).then_some(data)
    }
    .await;
    let parsed = fetched.as_deref().and_then(|data| TorrentMeta::parse(data).ok());
    let (name, size, files) = match parsed {
        Some(meta) => (clean_name(&meta.info.name), meta.total_size(), torrent_files(&meta)),
        None => {
            let (size, files) = crate::downloader::engine().check_files(url, crate::downloader::aria2::PROBE_TIMEOUT).await?;
            let name = filename.strip_suffix(".torrent").unwrap_or(filename).to_string();
            (name, size, files.into_iter().map(|f| (f.index, f.path, f.length)).collect())
        }
    };
    Ok(Probe {
        // The torrent's own name: ".torrent" only goes back on when it's
        // downloaded Direct (the preview adds it).
        file_type: torrent_type(&files, &name),
        filename: if name.is_empty() { filename.strip_suffix(".torrent").unwrap_or(filename).to_string() } else { name },
        size: format_size(size),
        backends: vec![LinkBackend::Torrent, LinkBackend::Direct],
        formats: Vec::new(),
        files,
        items: Vec::new(),
        media: None,
        book: None,
        drive: None,
        mega: None,
        gallery: None,
    })
}

/// A Drive file: its name and size (worked out again when it downloads, as
/// its link doesn't last). A folder: its files, like a torrent's.
async fn drive_probe(link: extractors::gdrive::Link) -> Result<Probe, String> {
    use extractors::gdrive::{self, Link};
    let empty = Probe {
        filename: String::new(),
        file_type: FileType::Other,
        size: String::new(),
        backends: vec![LinkBackend::Drive],
        formats: Vec::new(),
        files: Vec::new(),
        items: Vec::new(),
        media: None,
        book: None,
        drive: None,
        mega: None,
        gallery: None,
    };
    match link {
        Link::File(id) => {
            let file = gdrive::resolve(&id, "").await?;
            Ok(Probe {
                file_type: file_type_for(&file.name, None),
                size: file.size.map(format_size).unwrap_or_default(),
                filename: file.name,
                ..empty
            })
        }
        Link::Folder(id) => {
            let folder = gdrive::list_folder(&id).await?;
            if folder.entries.is_empty() {
                return Err("This Drive folder has no files to download".to_string());
            }
            if folder.truncated {
                log::warn!("Drive folder {id} has more than {} files; listing the first", gdrive::MAX_FILES);
            }
            let files: Vec<(usize, String, u64)> =
                folder.entries.iter().enumerate().map(|(i, e)| (i + 1, e.path.clone(), e.size.unwrap_or(0))).collect();
            // Sizes are known for most: a total of those, marked as at least.
            let total: u64 = folder.entries.iter().filter_map(|e| e.size).sum();
            let all_sized = folder.entries.iter().all(|e| e.size.is_some());
            Ok(Probe {
                filename: clean_name(&folder.name),
                file_type: FileType::Folder,
                size: match (total, all_sized) {
                    (0, _) => String::new(),
                    (n, true) => format_size(n),
                    (n, false) => format!("{}+", format_size(n)),
                },
                files,
                drive: Some(folder.entries),
                mega: None,
                gallery: None,
                ..empty
            })
        }
    }
}

async fn mega_probe(link: extractors::mega::Link) -> Result<Probe, String> {
    use extractors::mega::{self, Link};
    let empty = Probe {
        filename: String::new(),
        file_type: FileType::Other,
        size: String::new(),
        backends: vec![LinkBackend::Mega],
        formats: Vec::new(),
        files: Vec::new(),
        items: Vec::new(),
        media: None,
        book: None,
        drive: None,
        mega: None,
        gallery: None,
    };
    let (handle, key, node) = match link {
        Link::File { handle, key } => {
            let file = mega::resolve_file(&handle, &key).await?;
            return Ok(Probe { file_type: file_type_for(&file.name, None), size: format_size(file.size), filename: file.name, ..empty });
        }
        Link::Folder { handle, key, node } => (handle, key, node),
    };
    let folder = mega::list_folder(&handle, &key, node.as_deref()).await?;
    if folder.entries.is_empty() {
        return Err("This MEGA folder has no files to download".to_string());
    }
    if folder.truncated {
        log::warn!("MEGA folder {handle} has more than {} files; listing the first", mega::MAX_FILES);
    }
    // The link points at one file in the folder: that file, as a file.
    if folder.single {
        let entry = &folder.entries[0];
        return Ok(Probe {
            file_type: file_type_for(&entry.path, None),
            size: format_size(entry.size),
            filename: entry.path.clone(),
            mega: Some(folder.entries),
            gallery: None,
            ..empty
        });
    }
    let files: Vec<(usize, String, u64)> = folder.entries.iter().enumerate().map(|(i, e)| (i + 1, e.path.clone(), e.size)).collect();
    Ok(Probe {
        filename: clean_name(&folder.name),
        file_type: FileType::Folder,
        size: format_size(folder.entries.iter().map(|e| e.size).sum()),
        files,
        mega: Some(folder.entries),
        gallery: None,
        ..empty
    })
}

/// A torrent's files in its own order, numbered from 1 like aria2's
/// select-file.
/// A torrent as its icon shows it: a folder when it holds several files,
/// else its file's type (from the torrent's name while its files aren't
/// known yet, as for a magnet).
pub fn torrent_type(files: &[(usize, String, u64)], name: &str) -> FileType {
    match files {
        [_, _, ..] => FileType::Folder,
        [(_, path, _)] => file_type_for(path, None),
        [] => file_type_for(name, None),
    }
}

fn torrent_files(meta: &TorrentMeta) -> Vec<(usize, String, u64)> {
    match &meta.info.files {
        Some(files) => files
            .iter()
            .enumerate()
            .map(|(i, f)| (i + 1, f.path.join("/"), f.length))
            .collect(),
        None => vec![(1, meta.info.name.clone(), meta.info.length.unwrap_or(0))],
    }
}

/// The preview's list of a download's files; `items` (if any) says what
/// each media item is and holds its thumbnail.
fn files_model(files: &[(usize, String, u64)], items: &[ItemMeta]) -> ModelRc<TorrentFile> {
    // A torrent's (or a folder's) files in subfolders: each under its
    // folder's header. Not when they're all in the same one.
    let folder = |path: &str| path.rsplit_once('/').map(|(dir, _)| dir.to_string()).unwrap_or_default();
    let grouped = items.is_empty() && files.windows(2).any(|w| folder(&w[0].1) != folder(&w[1].1));
    let model = ModelRc::new(VecModel::from(
        files
            .iter()
            .enumerate()
            .map(|(i, (index, path, length))| {
                let item = items.get(i);
                let group = if grouped { folder(path) } else { String::new() };
                TorrentFile {
                    index: *index as i32,
                    path: path.into(),
                    name: if group.is_empty() { SharedString::new() } else { path[group.len() + 1..].into() },
                    group: group.into(),
                    group_state: 0,
                    size: if *length > 0 { format_size(*length).into() } else { SharedString::new() },
                    selected: true,
                    kind: item.map(|m| m.kind).unwrap_or(0),
                    thumbnail: item
                        .and_then(|m| m.thumbnail.as_deref())
                        .and_then(|t| slint::Image::load_from_path(t).ok())
                        .unwrap_or_default(),
                    as_audio: false,
                    quality: SharedString::new(),
                    formats: item.map(item_formats).unwrap_or_default(),
                    audio_formats: item.map(item_audio_formats).unwrap_or_default(),
                }
            })
            .collect::<Vec<_>>(),
    ));
    set_group_states(&model);
    model
}

/// A book's chapters as the preview lists them, under their volumes (when
/// it has any). Locked chapters are listed but can't be picked.
fn chapters_model(chapters: &[(String, Option<String>, bool)]) -> ModelRc<TorrentFile> {
    let grouped = chapters.iter().any(|(_, volume, _)| volume.is_some());
    let mut volume = String::new();
    let model = ModelRc::new(VecModel::from(
        chapters
            .iter()
            .enumerate()
            .map(|(i, (title, starts, locked))| {
                if let Some(name) = starts {
                    volume = name.clone();
                }
                TorrentFile {
                    index: i as i32 + 1,
                    path: title.into(),
                    group: if grouped { volume.as_str().into() } else { SharedString::new() },
                    selected: !locked,
                    kind: if *locked { 4 } else { 0 },
                    ..Default::default()
                }
            })
            .collect::<Vec<_>>(),
    ));
    set_group_states(&model);
    model
}

/// Each row's group ticks (0 none, 1 some, 2 all), from the rows that can be
/// picked (a locked chapter can't).
/// How many of a link's files are selected, and the rows of the first and
/// last of them.
fn count_selected(link: &mut PendingLink) {
    let rows: Vec<i32> = link.files.iter().enumerate().filter(|(_, f)| f.selected).map(|(row, _)| row as i32).collect();
    link.files_selected = rows.len() as i32;
    link.files_first = rows.first().copied().unwrap_or(-1);
    link.files_last = rows.last().copied().unwrap_or(-1);
}

fn set_group_states(files: &ModelRc<TorrentFile>) {
    let mut counts: HashMap<SharedString, (usize, usize)> = HashMap::new();
    for file in files.iter().filter(|f| !f.group.is_empty() && f.kind != 4) {
        let entry = counts.entry(file.group.clone()).or_default();
        entry.0 += 1;
        entry.1 += file.selected as usize;
    }
    for row in 0..files.row_count() {
        let Some(mut file) = files.row_data(row) else { continue };
        let state = match counts.get(&file.group) {
            Some((_, 0)) | None => 0,
            Some((all, ticked)) if ticked == all => 2,
            Some(_) => 1,
        };
        if file.group_state != state {
            file.group_state = state;
            files.set_row_data(row, file);
        }
    }
}

/// How long a direct link's aria2 check may take before giving up (magnets
/// get longer: they wait for peers).
const DIRECT_ARIA2_TIMEOUT: Duration = Duration::from_secs(20);

const BROWSER_USER_AGENT: &str =
    "Mozilla/5.0 (Linux; Android 14) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0 Mobile Safari/537.36";

struct HeadInfo {
    status: u16,
    reason: Option<&'static str>,
    final_url: String,
    content_type: Option<String>,
    length: Option<u64>,
    disposition_name: Option<String>,
    /// What the site said with an error status, when it's short text of
    /// its own (not a page).
    message: Option<String>,
}

impl HeadInfo {
    fn is_page(&self) -> bool {
        matches!(self.content_type.as_deref(), Some("text/html") | Some("application/xhtml+xml"))
    }
    fn status_text(&self) -> String {
        let mut text = match self.reason {
            Some(reason) => format!("{} {}", self.status, reason),
            None => format!("Server replied {}", self.status),
        };
        if let Some(message) = &self.message {
            text += &format!(": “{message}”");
        }
        // Turned away: a file that only comes from a visit to its page
        // (cookies, a click) may still come through Eddy's browser.
        if matches!(self.status, 401 | 403) {
            text += ". Open in browser may get it";
        }
        text
    }
}

/// Certificates are checked by the platform: Android's own verifier
/// (set up in platform::init), the OS store elsewhere, so certificates the
/// user installed are trusted too.
fn http_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        // reqwest is built without a crypto provider; share aria2's (ring).
        aria2_core::http::client_pool::ensure_rustls_provider();
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(20))
            // Some CDNs turn away unknown clients; look like a browser.
            .user_agent(BROWSER_USER_AGENT)
            .build()
            .expect("failed to build the HTTP client")
    })
}

/// Response headers for `url`, following redirects. Servers that refuse HEAD
/// get a GET for the first byte instead.
async fn http_head(url: &str) -> Result<HeadInfo, String> {
    let client = http_client();
    let mut response = client.head(url).send().await.map_err(describe_error)?;
    let mut ranged = false;
    if response.status().as_u16() >= 400 {
        if let Ok(retry) = client.get(url).header("Range", "bytes=0-0").send().await {
            response = retry;
            ranged = true;
        }
    }

    let header = |name: &str| {
        response
            .headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
    };
    let content_type = header("content-type")
        .map(|v| v.split(';').next().unwrap_or("").trim().to_ascii_lowercase());
    let length = if ranged && response.status().as_u16() == 206 {
        // "bytes 0-0/12345"
        header("content-range").and_then(|v| v.rsplit('/').next()?.parse().ok())
    } else {
        header("content-length").and_then(|v| v.parse().ok())
    };

    let status = response.status();
    let final_url = response.url().to_string();
    let disposition = header("content-disposition").and_then(|v| disposition_name(&v));
    // A HEAD has no body; an error's GET may say why.
    let message = if ranged && status.as_u16() >= 400 {
        response.text().await.ok().and_then(|body| site_message(&body, content_type.as_deref()))
    } else {
        None
    };
    Ok(HeadInfo {
        status: status.as_u16(),
        reason: status.canonical_reason(),
        final_url,
        content_type,
        length: length.filter(|&l| l > 1 || !ranged),
        disposition_name: disposition,
        message,
    })
}

/// An error response's own words: a JSON body's "error" or "message" (as
/// `{"error":"Automated downloading isn't allowed."}`), or a line of plain
/// text. Not a page's HTML, nor anything long.
fn site_message(body: &str, content_type: Option<&str>) -> Option<String> {
    let body = body.trim();
    let text = if content_type.is_some_and(|t| t.contains("json")) || body.starts_with('{') {
        let json: serde_json::Value = serde_json::from_str(body).ok()?;
        ["error", "message", "detail", "msg"].iter().find_map(|key| match json.get(key)? {
            serde_json::Value::String(text) => Some(text.clone()),
            serde_json::Value::Object(inner) => inner.get("message")?.as_str().map(str::to_string),
            _ => None,
        })?
    } else if content_type.is_none_or(|t| t == "text/plain") && !body.contains('<') && !body.contains('\n') {
        body.to_string()
    } else {
        return None;
    };
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    (!text.is_empty() && text.chars().count() <= 200).then_some(text)
}

fn describe_error(error: reqwest::Error) -> String {
    if error.is_timeout() {
        "The server took too long to answer".to_string()
    } else if error.is_connect() {
        "Couldn't connect to the server".to_string()
    } else {
        error.to_string()
    }
}

/// The file name from a Content-Disposition header, preferring the
/// `filename*=UTF-8''…` form.
pub(crate) fn disposition_name(value: &str) -> Option<String> {
    let mut plain = None;
    for part in value.split(';').map(str::trim) {
        if let Some(encoded) = part.strip_prefix("filename*=") {
            let encoded = encoded.splitn(3, '\'').nth(2).unwrap_or(encoded);
            let name = percent_encoding::percent_decode_str(encoded).decode_utf8_lossy();
            if !name.is_empty() {
                return Some(clean_name(&name));
            }
        } else if let Some(name) = part.strip_prefix("filename=") {
            plain = Some(clean_name(name.trim_matches('"')));
        }
    }
    plain.filter(|n| !n.is_empty())
}

// --- Media (extractors) ---

/// "1080p" for a "1920:1080" quality (the shorter side, so portrait videos
/// read the same), otherwise the key as it is.
fn quality_label(key: &str, kind: MediaKind) -> String {
    match key.split_once(':').and_then(|(w, h)| Some((w.parse::<u64>().ok()?, h.parse::<u64>().ok()?))) {
        Some((w, h)) if kind == MediaKind::Image => format!("{w}×{h}"),
        Some((w, h)) => format!("{}p", w.min(h)),
        None => match key {
            "best" | "default" => "Best".to_string(),
            "original" => "Original".to_string(),
            other => other.to_string(),
        },
    }
}

fn approx(bytes: u64) -> String {
    if bytes > 0 { format!("~{}", format_size(bytes)) } else { String::new() }
}

/// Turns what an extractor found into the preview's data, fetching the
/// thumbnail on the way.
async fn media_probe(info: MediaInfo) -> Probe {
    let first = info.items[0].clone();
    let several = info.items.len() > 1;
    let join = |parts: &[&str]| parts.iter().filter(|p| !p.is_empty()).copied().collect::<Vec<_>>().join(" · ");

    let formats = first
        .qualities
        .iter()
        .map(|q| {
            let dims = q.key.split_once(':').map(|(w, h)| format!("{w}×{h}")).unwrap_or_default();
            let dims = if first.kind == MediaKind::Image { String::new() } else { dims };
            Format {
                selector: q.key.clone(),
                label: quality_label(&q.key, first.kind),
                detail: join(&[&dims, &approx(q.size)]),
            }
        })
        .collect();
    let audio_formats = if first.kind == MediaKind::Image {
        Vec::new()
    } else {
        extractors::audio_presets(first.duration)
            .into_iter()
            .map(|q| {
                let kbps = q.key.trim_end_matches('k').to_string();
                (kbps.clone(), format!("{kbps} kbps"), approx(q.size))
            })
            .collect()
    };
    let total: u64 = info.items.iter().map(|i| i.qualities.first().map(|q| q.size).unwrap_or(0)).sum();
    let files = if several {
        info.items
            .iter()
            .map(|item| {
                let kind = match item.kind {
                    MediaKind::Video => "Video",
                    MediaKind::Audio => "Audio",
                    MediaKind::Image => "Image",
                };
                let name = item.caption.as_deref().map(clean_name).filter(|c| !c.is_empty());
                let name = match name {
                    Some(c) if matches!(info.service, Service::YtDlp | Service::Spotify) => c,
                    _ => format!("{} {} · {kind}", info.service.label(), item.index + 1),
                };
                (item.index + 1, name, item.qualities.first().map(|q| q.size).unwrap_or(0))
            })
            .collect()
    } else {
        Vec::new()
    };

    let thumbnail = fetch_thumbnail(&first.thumbnail).await;
    // Each item's thumbnail, a few at once (a long playlist's first ones).
    let items = if several { item_metas(&info.items).await } else { Vec::new() };
    // Several items go in a folder: the playlist's title, else the post's
    // caption. A playlist's one readable item too (it's downloaded into the
    // playlist's folder).
    let filename = info
        .title
        .as_deref()
        .filter(|_| several || info.playlist)
        .or(first.caption.as_deref())
        .map(clean_name)
        .filter(|c| !c.is_empty())
        .unwrap_or(info.id.clone());
    Probe {
        filename: filename.chars().take(150).collect(),
        file_type: match first.kind {
            MediaKind::Video => FileType::Video,
            MediaKind::Audio => FileType::Audio,
            MediaKind::Image => FileType::Image,
        },
        size: approx(total),
        backends: if info.service == Service::YtDlp {
            vec![LinkBackend::Media, LinkBackend::Direct]
        } else {
            vec![LinkBackend::Media]
        },
        formats,
        files,
        items: items.clone(),
        media: Some(MediaMeta {
            service: info.service,
            kind: first.kind,
            // Even one item of a playlist is fetched as an item of it.
            playlist: info.playlist && matches!(info.service, Service::YtDlp | Service::Spotify),
            entries: info.items.len(),
            available: info.items.iter().map(|i| i.index).collect(),
            items,
            video_choice: String::new(),
            audio_choice: String::new(),
            square_covers: info.items.iter().filter(|i| i.square_cover).map(|i| i.index).collect(),
            audio_formats,
            thumbnail,
            info_json: info.info_json,
            searches: match info.service {
                Service::Spotify => info.items.iter().map(|i| i.caption.clone().unwrap_or_default()).collect(),
                _ => Vec::new(),
            },
        }),
        book: None,
        drive: None,
        mega: None,
        gallery: None,
    }
}

/// gallery-dl's look at a link, when it's there: what it found, or None
/// (nothing, or a site it doesn't know).
async fn gallery_check(url: &str) -> Option<crate::gallerydl::Gallery> {
    if !crate::gallerydl::available() {
        return None;
    }
    match crate::gallerydl::probe(url).await {
        Ok(gallery) => Some(gallery),
        Err(e) if e == "Unsupported URL" => None,
        Err(e) => {
            log::warn!(target: "ytdlp", "gallery-dl: {url}: {e}");
            None
        }
    }
}

/// A media link's check with gallery-dl offered too, when it found
/// something (before Direct).
fn with_gallery(mut probe: Probe, gallery: Option<crate::gallerydl::Gallery>) -> Probe {
    if let Some(gallery) = gallery {
        let at = probe.backends.iter().position(|b| *b == LinkBackend::Direct).unwrap_or(probe.backends.len());
        probe.backends.insert(at, LinkBackend::Gallery);
        probe.gallery = Some(gallery.files.len());
    }
    probe
}

/// A link only gallery-dl found something in: its files, to pick from.
fn gallery_probe(gallery: crate::gallerydl::Gallery) -> Probe {
    let count = gallery.files.len();
    let first = gallery.files.first().map(|(name, _)| name.clone()).unwrap_or_default();
    // One file is named as it is; several go in a folder named after the
    // gallery.
    let filename = if count == 1 { first.clone() } else { clean_name(&gallery.title) };
    Probe {
        file_type: if count == 0 { FileType::Folder } else { file_type_for(&first, None) },
        filename: filename.chars().take(150).collect(),
        size: String::new(),
        backends: vec![LinkBackend::Gallery],
        formats: Vec::new(),
        files: if count > 1 { gallery.files.iter().enumerate().map(|(i, (name, _))| (i + 1, name.clone(), 0)).collect() } else { Vec::new() },
        items: Vec::new(),
        media: None,
        book: None,
        drive: None,
        mega: None,
        gallery: Some(count),
    }
}

/// An item's own qualities, as its quality popup lists them.
fn item_formats(item: &ItemMeta) -> ModelRc<LinkFormat> {
    let kind = if item.kind == 3 { MediaKind::Image } else { MediaKind::Video };
    ModelRc::new(VecModel::from(
        item.qualities
            .iter()
            .map(|q| LinkFormat { selector: q.key.clone().into(), label: quality_label(&q.key, kind).into(), detail: approx(q.size).into() })
            .collect::<Vec<_>>(),
    ))
}

/// The bitrates an item can be saved as audio at, with its sizes.
fn item_audio_formats(item: &ItemMeta) -> ModelRc<LinkFormat> {
    if item.kind == 3 {
        return ModelRc::default();
    }
    ModelRc::new(VecModel::from(
        extractors::audio_presets(item.duration)
            .into_iter()
            .map(|q| {
                let kbps = q.key.trim_end_matches('k').to_string();
                LinkFormat { selector: kbps.clone().into(), label: format!("{kbps} kbps").into(), detail: approx(q.size).into() }
            })
            .collect::<Vec<_>>(),
    ))
}

/// An item's size at `choice`: a bitrate ("128") as audio, else a quality
/// key, picked as yt-dlp would: that quality, else one as tall, else its
/// best. (`label`: the quality's name, for an item given its own.)
fn item_size(item: &ItemMeta, as_audio: bool, choice: &str) -> (u64, String) {
    if as_audio {
        let kbps: u64 = choice.parse().unwrap_or(128);
        let size = item.duration.map(|d| (kbps as f64 * 1000.0 * d / 8.0) as u64).unwrap_or(0);
        return (size, format!("{kbps} kbps"));
    }
    let height = |key: &str| key.split_once(':').map(|(_, h)| h.to_string());
    let picked = item
        .qualities
        .iter()
        .find(|q| q.key == choice)
        .or_else(|| height(choice).and_then(|h| item.qualities.iter().find(|q| height(&q.key).as_deref() == Some(h.as_str()))))
        .or(item.qualities.first());
    let kind = if item.kind == 3 { MediaKind::Image } else { MediaKind::Video };
    picked.map(|q| (q.size, quality_label(&q.key, kind))).unwrap_or_default()
}

/// The items' kinds and thumbnails, fetching eight thumbnails at a time and
/// at most the first hundred.
async fn item_metas(items: &[extractors::MediaItem]) -> Vec<ItemMeta> {
    let mut metas: Vec<ItemMeta> = items
        .iter()
        .map(|item| ItemMeta {
            kind: match item.kind {
                MediaKind::Video => 1,
                MediaKind::Audio => 2,
                MediaKind::Image => 3,
            },
            thumbnail: None,
            qualities: item.qualities.clone(),
            duration: item.duration,
        })
        .collect();
    // Each picture once: a Spotify list's tracks share its cover.
    let mut urls: Vec<String> = Vec::new();
    for item in items.iter().filter(|i| !i.thumbnail.is_empty()).take(100) {
        if !urls.contains(&item.thumbnail) {
            urls.push(item.thumbnail.clone());
        }
    }
    for batch in urls.chunks(8) {
        let mut set = tokio::task::JoinSet::new();
        for url in batch.iter().cloned() {
            set.spawn(async move { (fetch_thumbnail(&url).await, url) });
        }
        while let Some(Ok((path, url))) = set.join_next().await {
            for (meta, item) in metas.iter_mut().zip(items).take(100) {
                if item.thumbnail == url {
                    meta.thumbnail = path.clone();
                }
            }
        }
    }
    metas
}

/// Saves a thumbnail in the app's cache folder for the preview; None if it
/// couldn't be fetched (or isn't a JPEG / PNG, which is what the UI shows).
async fn fetch_thumbnail(url: &str) -> Option<PathBuf> {
    if url.is_empty() {
        return None;
    }
    let response = extractors::http::client().get(url).send().await.ok()?.error_for_status().ok()?;
    let data = response.bytes().await.ok()?;
    save_thumbnail(url, &data)
}

/// Keeps a thumbnail's bytes (PNG or JPEG) in the app's thumbs folder.
fn save_thumbnail(url: &str, data: &[u8]) -> Option<PathBuf> {
    use std::hash::{Hash, Hasher};
    let ext = if data.starts_with(&[0x89, b'P', b'N', b'G']) {
        "png"
    } else if data.starts_with(&[0xFF, 0xD8]) {
        "jpg"
    } else if data.len() >= 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        // Ranobes' covers (Slint reads it with WebP on in Cargo.toml).
        "webp"
    } else {
        return None;
    };
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    url.hash(&mut hasher);
    let dir = PathBuf::from(crate::platform::get_app_data_dir()).join("thumbs");
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join(format!("{:016x}.{ext}", hasher.finish()));
    std::fs::write(&path, data).ok()?;
    Some(path)
}

/// The preview's book options, "book|<from>|<to>|<notes>|<images>|<note
/// images>|<small images>|<parts>|<title>" (numbers, 1/0 switches), as
/// NovelOptions; anything else is the Books defaults.
fn book_options(format: &str) -> crate::novels::NovelOptions {
    let mut options = crate::preferences::novel_defaults();
    let parts: Vec<&str> = format.split('|').collect();
    if let ["book", from, to, notes, images, note_images, small, as_parts, title @ ..] = parts.as_slice() {
        options.parts = *as_parts == "1";
        // The title last, as it may have a "|" of its own.
        options.title = title.join("|").trim().to_string();
        options.from = from.parse().unwrap_or(1);
        options.to = to.parse().unwrap_or(0);
        options.author_notes = *notes == "1";
        options.images = *images == "1";
        options.author_note_images = *note_images == "1";
        options.small_images = *small == "1";
    }
    options
}

/// The items for all of a playlist: none (yt-dlp takes every entry), or,
/// when the check missed some or only one came through, just the ones it
/// read, by their places (the missing ones would fail the run again).
fn whole_playlist(meta: &MediaMeta) -> Vec<usize> {
    let gaps = meta.available.iter().enumerate().any(|(i, &place)| i != place);
    if meta.playlist && (gaps || meta.available.len() == 1) { meta.available.clone() } else { Vec::new() }
}

/// What a media download asks the downloader for: the extractor, the
/// items, and the quality the preview passed (`format`: a quality key, or
/// "audio|<kbps>|<mp3/m4a>" for converting to audio).
fn media_request(id: i32, link: &PendingLink, format: &str) -> MediaRequest {
    let meta = MEDIA.with(|m| m.borrow().get(&id).cloned());
    let mut request = MediaRequest {
        service: meta.as_ref().map(|m| m.service),
        info_json: meta.as_ref().and_then(|m| m.info_json.clone()),
        image: meta.as_ref().is_some_and(|m| m.kind == MediaKind::Image),
        quality: "best".to_string(),
        ..Default::default()
    };
    request.playlist = meta.as_ref().is_some_and(|m| m.playlist);
    request.entries = meta.as_ref().map(|m| m.entries).unwrap_or(0);
    request.square_covers = meta.as_ref().map(|m| m.square_covers.clone()).unwrap_or_default();
    request.searches = meta.as_ref().map(|m| m.searches.clone()).unwrap_or_default();
    match format.split('|').collect::<Vec<_>>().as_slice() {
        ["audio", kbps, codec] => {
            request.audio_codec = codec.to_string();
            request.audio_kbps = kbps.parse().unwrap_or(0);
        }
        // Some items as video (at this quality), the rest as audio.
        ["mix", quality, kbps, codec] => {
            request.quality = quality.to_string();
            request.audio_codec = codec.to_string();
            request.audio_kbps = kbps.parse().unwrap_or(0);
            request.audio_items = link.files.iter().filter(|f| f.selected && f.as_audio).map(|f| (f.index - 1) as usize).collect();
        }
        [quality] if !quality.is_empty() => request.quality = quality.to_string(),
        _ => {}
    }
    // Music sites: audio is all there is.
    if request.audio_codec.is_empty() && meta.as_ref().is_some_and(|m| m.kind == MediaKind::Audio) {
        request.audio_codec = "m4a".to_string();
    }
    if link.files_selected < link.files.row_count() as i32 {
        request.items = link.files.iter().filter(|f| f.selected).map(|f| (f.index - 1) as usize).collect();
    }
    if let Some(meta) = meta.as_ref().filter(|_| request.items.is_empty()) {
        request.items = whole_playlist(meta);
    }
    request.item_qualities =
        link.files.iter().filter(|f| f.selected && !f.quality.is_empty()).map(|f| ((f.index - 1) as usize, f.quality.to_string())).collect();
    request
}

// --- Small helpers ---

fn is_magnet(url: &str) -> bool {
    url.len() > 7 && url[..7].eq_ignore_ascii_case("magnet:")
}

/// The display name (`dn=`) of a magnet link.
fn magnet_name(url: &str) -> Option<String> {
    let query = url.split_once('?')?.1;
    query
        .split('&')
        .find_map(|pair| pair.strip_prefix("dn="))
        .map(|dn| clean_name(&percent_encoding::percent_decode_str(&dn.replace('+', " ")).decode_utf8_lossy()))
        .filter(|n| !n.is_empty())
}

/// The last path segment of a URL, decoded.
fn name_from_url(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    let last = parsed.path_segments()?.rev().find(|s| !s.is_empty())?;
    let name = clean_name(&percent_encoding::percent_decode_str(last).decode_utf8_lossy());
    (!name.is_empty()).then_some(name)
}

fn host_of(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.trim_start_matches("www.").to_string()))
        .unwrap_or_default()
}

/// Makes a name safe to save under: no path separators or control characters.
fn clean_name(name: &str) -> String {
    name.chars()
        .map(|c| if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control() { '_' } else { c })
        .collect::<String>()
        .trim()
        .to_string()
}

/// The list icon for a file, from its extension or else its content type.
pub fn file_type_for(name: &str, content_type: Option<&str>) -> FileType {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "mp4" | "mkv" | "webm" | "avi" | "mov" | "m4v" | "flv" | "wmv" | "ts" | "3gp" => FileType::Video,
        "mp3" | "flac" | "m4a" | "aac" | "ogg" | "opus" | "wav" | "wma" | "alac" => FileType::Audio,
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp" | "svg" | "heic" | "avif" | "tiff" => FileType::Image,
        "pdf" | "doc" | "docx" | "odt" | "txt" | "rtf" | "epub" | "mobi" | "azw" | "azw3" | "kfx" | "fb2" | "djvu" | "xls" | "xlsx" | "ppt" | "pptx" | "md" => FileType::Document,
        "zip" | "rar" | "7z" | "tar" | "gz" | "xz" | "bz2" | "zst" | "tgz" => FileType::Archive,
        "iso" | "img" | "dmg" => FileType::DiskImage,
        "apk" | "apks" | "xapk" | "apkm" => FileType::Apk,
        "exe" | "msi" | "deb" | "rpm" | "appimage" | "pkg" | "sh" => FileType::Program,
        _ => match content_type.and_then(|t| t.split('/').next()) {
            Some("video") => FileType::Video,
            Some("audio") => FileType::Audio,
            Some("image") => FileType::Image,
            Some("text") => FileType::Document,
            _ => FileType::Other,
        },
    }
}

/// "1.2 GB", "52 MB", "4.8 MB": one decimal below 100, none from there.
pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 || value >= 100.0 {
        format!("{:.0} {}", value, UNITS[unit])
    } else {
        let text = format!("{:.1}", value);
        format!("{} {}", text.trim_end_matches(".0"), UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_links_in_text() {
        let text = "grab https://example.com/a.zip and example.org/b.iso, also\n\
                    <magnet:?xt=urn:btih:abc&dn=Some+Thing&tr=http://tracker.example/announce> \
                    and https://example.com/a.zip again";
        assert_eq!(
            extract_links_with(text, false),
            vec![
                "magnet:?xt=urn:btih:abc&dn=Some+Thing&tr=http://tracker.example/announce",
                "https://example.com/a.zip",
                "https://example.org/b.iso",
            ]
        );
    }

    #[test]
    fn magnet_with_spaces_in_its_name() {
        let text = "magnet:?xt=urn:btih:8ca5&dn=Avatar Seven Havens S01E09 [ UIndex.org ]&tr=udp://t.example:1337/announce&tr=udp://u.example:6969/announce well\n\
                    magnet:?xt=urn:btih:abc&dn=Plain and https://example.com/a.zip";
        assert_eq!(
            extract_links_with(text, false),
            vec![
                "magnet:?xt=urn:btih:8ca5&dn=Avatar%20Seven%20Havens%20S01E09%20[%20UIndex.org%20]&tr=udp://t.example:1337/announce&tr=udp://u.example:6969/announce",
                "magnet:?xt=urn:btih:abc&dn=Plain",
                "https://example.com/a.zip",
            ]
        );
        assert_eq!(
            magnet_name("magnet:?xt=urn:btih:8ca5&dn=Avatar%20Seven%20Havens%20S01E09&tr=udp://t").as_deref(),
            Some("Avatar Seven Havens S01E09")
        );
    }

    #[test]
    fn mega_links_stay_whole() {
        // The key is in the fragment; old links use "!" between its parts.
        let new = "https://mega.nz/file/nFcGFbbA#oHX8U0ZjGepKhGjpWrxlxF8UVDpPuWDmGAkZyNLcGwA";
        let old = "https://mega.nz/#!nFcGFbbA!oHX8U0ZjGepKhGjpWrxlxF8UVDpPuWDmGAkZyNLcGwA";
        let folder = "https://mega.nz/folder/TqBmgDyI#USMnXad535FoQtIkHPEb9g/file/myZRBRaa";
        let old_folder = "https://mega.nz/#F!TqBmgDyI!USMnXad535FoQtIkHPEb9g";
        let want = vec![new.to_string(), old.to_string(), folder.to_string(), old_folder.to_string()];
        let text = format!("get it here: {new}\nold one ({old}) and {folder}.\nfolder: {old_folder}!");
        assert_eq!(extract_links_with(&text, false), want);
        // With spaces a link runs to the line's end: one per line.
        let text = format!("get it here: {new}\nold one: {old}\n{folder}.\nfolder: {old_folder}!");
        assert_eq!(extract_links_with(&text, true), want);
    }

    #[test]
    fn highlight_page_link_dropped() {
        let file = "https://x.org/d/My%20Book.epub";
        let page = "https://annas-archive.pk/slow_download/2549/0/0#:~:text=https%3A//x.org,Book.epub";
        let text = format!("\"{file}\"\n{page}");
        assert_eq!(extract_links_with(&text, false), vec![file]);
        assert_eq!(extract_links_with(&text, true), vec![file]);
        // Just the page shared: it stays.
        assert_eq!(extract_links_with(page, false), vec![page]);
    }

    #[test]
    fn links_with_spaces() {
        let text = "see https://example.com/My File.pdf.\n\
                    magnet:?xt=urn:btih:abc&dn=A Name&tr=udp://t.example https://x.org/b c.zip www.y.net/d e\n\
                    and example.org/plain";
        assert_eq!(
            extract_links_with(text, true),
            vec![
                "https://example.com/My%20File.pdf",
                "magnet:?xt=urn:btih:abc&dn=A%20Name&tr=udp://t.example",
                "https://x.org/b%20c.zip",
                "https://www.y.net/d%20e",
                "https://example.org/plain",
            ]
        );
    }

    #[test]
    fn names() {
        assert_eq!(name_from_url("https://x.org/dir/My%20File.pdf?x=1").as_deref(), Some("My File.pdf"));
        assert_eq!(magnet_name("magnet:?xt=urn:btih:abc&dn=Some+Thing").as_deref(), Some("Some Thing"));
        assert_eq!(disposition_name("attachment; filename=\"a b.zip\"").as_deref(), Some("a b.zip"));
        assert_eq!(disposition_name("attachment; filename=x; filename*=UTF-8''%C3%A9t%C3%A9.mp3").as_deref(), Some("été.mp3"));
    }

    #[test]
    fn sizes() {
        assert_eq!(format_size(500), "500 B");
        assert_eq!(format_size(52 * 1024 * 1024), "52 MB");
        assert_eq!(format_size(4_800_000), "4.6 MB");
        assert_eq!(format_size(1_288_490_189), "1.2 GB");
        assert_eq!(format_size(730_000_000), "696 MB");
    }
}
