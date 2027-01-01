//! Novel extractors as WASM plugins: Rust crates compiled to WebAssembly
//! (in the eddy-dl/eddy-plugins repo), run parse-only in an embedded wasmi interpreter.
//! The plugin fetches through the host imports below — Eddy's own
//! polite, bot-check-aware fetch (`novels::fetch`) — and returns its
//! parse as JSON. A new plugin build (downloaded from the index,
//! checksum-verified) replaces the bundled one without an app update:
//! that is the point, since sites break their markup without asking.
//!
//! The bundled copy is the fallback (offline, first run, a plugin that
//! traps); a downloaded newer build wins when there is one.

use super::{Book, ChapterRef, Site, clean};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::future::Future;
use std::sync::{Arc, Mutex, OnceLock};
use wasmi::{Caller, Engine, Linker, Memory, Module, Store, Val};

/// Where plugin builds are published (index + .wasm files beside it).
const INDEX_URL: &str = "https://raw.githubusercontent.com/eddy-dl/eddy-plugins/main/dist/index.json";

/// The Madara plugin bundled with the app (built from plugins/madara;
/// plugins/dist is refreshed whenever the plugin changes).
static EMBEDDED_MADARA: &[u8] = include_bytes!("../../plugins/dist/madara.wasm");
static EMBEDDED_LIGHTNOVELWP: &[u8] = include_bytes!("../../plugins/dist/lightnovelwp.wasm");
static EMBEDDED_SCRIBBLEHUB: &[u8] = include_bytes!("../../plugins/dist/scribblehub.wasm");

/// Fuel for one plugin call: generous for a book page's parse in an
/// interpreter, finite so a runaway plugin stops instead of spinning.
const FUEL: u64 = 4_000_000_000;

/// Runs a fetch future to completion from synchronous code (the plugin
/// host's fetches, the native Madara adapter): on a fresh thread, so
/// no runtime worker is held hostage and nothing deadlocks.
pub(crate) fn block_on<F>(future: F) -> F::Output
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    let handle = tokio::runtime::Handle::try_current().ok();
    std::thread::spawn(move || match handle {
        Some(handle) => handle.block_on(future),
        None => crate::downloader::runtime().block_on(future),
    })
    .join()
    .expect("fetch thread panicked")
}

/// What a plugin may fetch through the host (its only window out).
pub trait HostFetch: Send + Sync {
    fn text(&self, url: &str) -> Result<String, String>;
    fn post(&self, url: &str, content_type: &str, body: &[u8], referer: Option<&str>) -> Result<Vec<u8>, String>;
}

struct NativeFetch;

impl HostFetch for NativeFetch {
    fn text(&self, url: &str) -> Result<String, String> {
        let url = url.to_string();
        block_on(async move { super::fetch::text(&url).await })
    }
    fn post(&self, url: &str, content_type: &str, body: &[u8], referer: Option<&str>) -> Result<Vec<u8>, String> {
        let url = url.to_string();
        let content_type = content_type.to_string();
        let body = body.to_vec();
        let referer = referer.map(|referer| referer.to_string());
        block_on(async move {
            let extra: Vec<(&str, &str)> = referer.as_deref().map(|referer| vec![("Referer", referer)]).unwrap_or_default();
            super::fetch::post(&url, &content_type, &extra, body).await
        })
    }
}

struct State {
    fetch: Arc<dyn HostFetch>,
}

fn engine() -> &'static Engine {
    static ENGINE: OnceLock<Engine> = OnceLock::new();
    ENGINE.get_or_init(|| {
        let mut config = wasmi::Config::default();
        config.consume_fuel(true);
        Engine::new(&config)
    })
}

/// Compiled plugin modules, cached by their bytes' hash (a downloaded
/// newer build recompiles once).
fn module(bytes: &[u8]) -> Result<Module, String> {
    static CACHE: Mutex<Option<(u64, Module)>> = Mutex::new(None);
    let key = Sha256::digest(bytes).first_chunk::<8>().map(|bytes| u64::from_ne_bytes(*bytes)).unwrap_or(0) ^ bytes.len() as u64;
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((cached, module)) = cache.as_ref()
        && *cached == key
    {
        return Ok(module.clone());
    }
    let module = Module::new(engine(), bytes).map_err(|e| e.to_string())?;
    *cache = Some((key, module.clone()));
    Ok(module)
}

fn memory_of(caller: &Caller<'_, State>) -> Option<Memory> {
    caller.get_export("memory").and_then(|e| e.into_memory())
}

fn read_memory(caller: &Caller<'_, State>, ptr: u32, len: u32) -> Option<Vec<u8>> {
    let memory = memory_of(caller)?;
    let data = memory.data(caller);
    let start = ptr as usize;
    data.get(start..start.checked_add(len as usize)?).map(|slice| slice.to_vec())
}

fn write_u32(caller: &mut Caller<'_, State>, ptr: u32, value: u32) {
    if let Some(memory) = memory_of(caller) {
        let _ = memory.write(&mut *caller, ptr as usize, &value.to_le_bytes());
    }
}

fn write_u64(caller: &mut Caller<'_, State>, ptr: u32, value: u64) {
    if let Some(memory) = memory_of(caller) {
        let _ = memory.write(&mut *caller, ptr as usize, &value.to_le_bytes());
    }
}

fn write_output(caller: &mut Caller<'_, State>, bytes: &[u8]) -> u64 {
    let Some(alloc) = caller.get_export("alloc").and_then(|e| e.into_func()) else { return 0 };
    let mut results = [Val::I32(0)];
    if alloc.call(&mut *caller, &[Val::I32(bytes.len() as i32)], &mut results).is_err() {
        return 0;
    }
    let Val::I32(ptr) = results[0] else { return 0 };
    let Some(memory) = memory_of(caller) else { return 0 };
    if memory.write(&mut *caller, ptr as u32 as usize, bytes).is_err() {
        return 0;
    }
    ((bytes.len() as u64) << 32) | (ptr as u32) as u64
}

/// A minimal wasi_snapshot_preview1: enough for the plugin's std
/// runtime to start (no filesystem, no output; host fetches are the
/// only way out). Signatures are WASI's; environment/argument counts
/// answer zero, clocks read a fixed epoch, anything file-shaped fails
/// with BADF (8) like a directory-free sandbox should.
fn define_wasi_stubs_on(linker: &mut Linker<State>, store: &mut Store<State>) -> Result<(), String> {
    macro_rules! wrap {
        ($name:literal, $closure:expr) => {
            linker.func_wrap("wasi_snapshot_preview1", $name, $closure).map_err(|e| e.to_string())?;
        };
    }
    wrap!("fd_write", |mut caller: Caller<'_, State>, _fd: i32, _iovs: u32, _len: u32, nwritten: u32| -> i32 {
        write_u32(&mut caller, nwritten, 0);
        0
    });
    wrap!("fd_read", |mut caller: Caller<'_, State>, _fd: i32, _iovs: u32, _len: u32, nread: u32| -> i32 {
        write_u32(&mut caller, nread, 0);
        0
    });
    wrap!("fd_close", |_: Caller<'_, State>, _fd: i32| -> i32 { 0 });
    wrap!("fd_seek", |_: Caller<'_, State>, _fd: i32, _offset: i64, _whence: u32, _result: u32| -> i32 { 8 });
    wrap!("fd_fdstat_get", |_: Caller<'_, State>, _fd: i32, _result: u32| -> i32 { 8 });
    wrap!("fd_filestat_get", |_: Caller<'_, State>, _fd: i32, _result: u32| -> i32 { 8 });
    wrap!("fd_prestat_get", |_: Caller<'_, State>, _fd: i32, _result: u32| -> i32 { 8 });
    wrap!("fd_prestat_dir_name", |_: Caller<'_, State>, _fd: i32, _path: u32, _len: u32| -> i32 { 8 });
    wrap!("fd_sync", |_: Caller<'_, State>, _fd: i32| -> i32 { 0 });
    wrap!("fd_datasync", |_: Caller<'_, State>, _fd: i32| -> i32 { 0 });
    wrap!("sched_yield", |_: Caller<'_, State>| -> i32 { 0 });
    wrap!("proc_exit", |_: Caller<'_, State>, _code: i32| {});
    wrap!("random_get", |_: Caller<'_, State>, _buf: u32, _len: u32| -> i32 { 0 });
    wrap!("clock_time_get", |mut caller: Caller<'_, State>, _id: u32, _precision: u64, result: u32| -> i32 {
        write_u64(&mut caller, result, 0);
        0
    });
    wrap!("clock_res_get", |mut caller: Caller<'_, State>, _id: u32, result: u32| -> i32 {
        write_u64(&mut caller, result, 1_000_000);
        0
    });
    wrap!("environ_sizes_get", |mut caller: Caller<'_, State>, count: u32, size: u32| -> i32 {
        write_u32(&mut caller, count, 0);
        write_u32(&mut caller, size, 0);
        0
    });
    wrap!("args_sizes_get", |mut caller: Caller<'_, State>, count: u32, size: u32| -> i32 {
        write_u32(&mut caller, count, 0);
        write_u32(&mut caller, size, 0);
        0
    });
    wrap!("environ_get", |_: Caller<'_, State>, _environ: u32, _buf: u32| -> i32 { 0 });
    wrap!("args_get", |_: Caller<'_, State>, _argv: u32, _buf: u32| -> i32 { 0 });
    wrap!("path_open", |_: Caller<'_, State>, _fd: i32, _dirflags: u32, _path: u32, _path_len: u32, _oflags: u32, _base: u64, _inh: u64, _fdflags: u32, _result: u32| -> i32 { 8 });
    wrap!("path_filestat_get", |_: Caller<'_, State>, _fd: i32, _flags: u32, _path: u32, _len: u32, _result: u32| -> i32 { 8 });
    wrap!("path_create_directory", |_: Caller<'_, State>, _fd: i32, _path: u32, _len: u32| -> i32 { 8 });
    wrap!("path_unlink_file", |_: Caller<'_, State>, _fd: i32, _path: u32, _len: u32| -> i32 { 8 });
    wrap!("poll_oneoff", |mut caller: Caller<'_, State>, _in: u32, _out: u32, _n: u32, nevents: u32| -> i32 {
        write_u32(&mut caller, nevents, 0);
        0
    });
    let _ = store;
    Ok(())
}

/// Calls one plugin export with a JSON input, returning its JSON
/// output bytes (the {"error": …} shape is the plugin's to produce).
///
/// Runs on a thread with a deep stack. The Cargo feature
/// `wasmi/portable-dispatch` is the main stack bound (the default
/// tail-call backend can recurse natively when LLVM skips the sibling
/// call under our fat-LTO/opt-z release profile); this thread also keeps
/// the call off libtest/tokio worker stacks, which are 2 MiB, and turns
/// a panicked plugin thread into an Err instead of unwinding through
/// the interpreter (release builds are `panic = "abort"`).
fn call_plugin(bytes: &[u8], export: &str, input: &[u8], fetch: Arc<dyn HostFetch>) -> Result<Vec<u8>, String> {
    let bytes = bytes.to_vec();
    let export = export.to_string();
    let input = input.to_vec();
    let joined = std::thread::Builder::new()
        .name("eddy-plugin".to_string())
        .stack_size(16 << 20)
        .spawn(move || call_plugin_inner(&bytes, &export, &input, fetch))
        .map_err(|e| format!("plugin thread: {e}"))?
        .join();
    match joined {
        Ok(result) => result,
        Err(_) => Err("plugin thread panicked".to_string()),
    }
}

fn call_plugin_inner(bytes: &[u8], export: &str, input: &[u8], fetch: Arc<dyn HostFetch>) -> Result<Vec<u8>, String> {
    let module = module(bytes)?;
    let mut store = Store::new(engine(), State { fetch });
    let _ = store.set_fuel(FUEL);
    let mut linker = Linker::new(engine());
    linker
        .func_wrap("env", "eddy_fetch_text", |mut caller: Caller<'_, State>, ptr: u32, len: u32| -> u64 {
            let Some(raw) = read_memory(&caller, ptr, len) else { return 0 };
            let Ok(url) = String::from_utf8(raw) else { return 0 };
            match caller.data().fetch.text(&url) {
                Ok(text) => write_output(&mut caller, text.as_bytes()),
                Err(e) => {
                    log::warn!("plugin fetch {url}: {e}");
                    0
                }
            }
        })
        .map_err(|e| e.to_string())?;
    linker
        .func_wrap(
            "env",
            "eddy_fetch_post",
            |mut caller: Caller<'_, State>, url_ptr: u32, url_len: u32, ct_ptr: u32, ct_len: u32, body_ptr: u32, body_len: u32, ref_ptr: u32, ref_len: u32| -> u64 {
                let (Some(url_raw), Some(ct_raw), Some(body)) = (
                    read_memory(&caller, url_ptr, url_len),
                    read_memory(&caller, ct_ptr, ct_len),
                    read_memory(&caller, body_ptr, body_len),
                ) else {
                    return 0;
                };
                let (Ok(url), Ok(content_type)) = (String::from_utf8(url_raw), String::from_utf8(ct_raw)) else { return 0 };
                let referer = if ref_len > 0 {
                    read_memory(&caller, ref_ptr, ref_len).and_then(|raw| String::from_utf8(raw).ok())
                } else {
                    None
                };
                match caller.data().fetch.post(&url, &content_type, &body, referer.as_deref()) {
                    Ok(bytes) => write_output(&mut caller, &bytes),
                    Err(e) => {
                        log::warn!("plugin post {url}: {e}");
                        0
                    }
                }
            },
        )
        .map_err(|e| e.to_string())?;
    define_wasi_stubs_on(&mut linker, &mut store).map_err(|e| e.to_string())?;
    let instance = linker.instantiate_and_start(&mut store, &module).map_err(|e| e.to_string())?;
    let memory = instance.get_memory(&store, "memory").ok_or("plugin has no memory")?;
    let alloc = instance.get_typed_func::<u32, u32>(&store, "alloc").map_err(|e| e.to_string())?;
    let ptr = alloc.call(&mut store, input.len() as u32).map_err(|e| e.to_string())?;
    memory.write(&mut store, ptr as usize, input).map_err(|e| e.to_string())?;
    let func = instance.get_typed_func::<(u32, u32), u64>(&store, export).map_err(|e| e.to_string())?;
    let packed = func.call(&mut store, (ptr, input.len() as u32)).map_err(|e| e.to_string())?;
    let out_ptr = packed as u32;
    let out_len = (packed >> 32) as u32;
    if out_ptr == 0 {
        return Err("plugin returned no answer".to_string());
    }
    let mut out = vec![0u8; out_len as usize];
    memory.read(&store, out_ptr as usize, &mut out).map_err(|e| e.to_string())?;
    if let Ok(dealloc) = instance.get_typed_func::<(u32, u32), ()>(&store, "dealloc") {
        let _ = dealloc.call(&mut store, (out_ptr, out_len));
    }
    Ok(out)
}

fn plugin_result<T: serde::de::DeserializeOwned>(bytes: Vec<u8>) -> Result<T, String> {
    let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(|e| format!("bad plugin answer: {e}"))?;
    if let Some(error) = value.get("error").and_then(|e| e.as_str()) {
        return Err(error.to_string());
    }
    serde_json::from_value(value).map_err(|e| format!("bad plugin answer: {e}"))
}

/// The Madara plugin's book for `url` (a downloaded newer build when
/// there is one, else the bundled one); None when no plugin is usable
/// (the native extractor then applies).
pub fn madara_book(url: &str) -> Option<Result<eddy_novel_cores::madara::BookOut, String>> {
    refresh_plugins_once();
    let bytes = plugin_bytes("madara")?;
    let input = serde_json::json!({ "url": url }).to_string();
    Some(call_plugin(&bytes, "parse_book", input.as_bytes(), Arc::new(NativeFetch)).and_then(plugin_result))
}

/// The Madara plugin's chapter body for a fetched chapter page.
pub fn madara_chapter(html: &str) -> Option<Result<String, String>> {
    refresh_plugins_once();
    let bytes = plugin_bytes("madara")?;
    #[derive(Deserialize)]
    struct Answered {
        body: String,
    }
    let input = serde_json::json!({ "html": html }).to_string();
    Some(
        call_plugin(&bytes, "parse_chapter", input.as_bytes(), Arc::new(NativeFetch))
            .and_then(plugin_result)
            .map(|answered: Answered| answered.body),
    )
}

/// A plugin's book as JSON (every plugin core emits this shape).
#[derive(Deserialize)]
pub struct BookDto {
    pub id: String,
    pub url: String,
    pub title: String,
    pub author: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    pub description: Option<String>,
    #[serde(default)]
    pub covers: Vec<String>,
    pub language: Option<String>,
    pub chapters: Vec<ChapterDto>,
}

#[derive(Deserialize)]
pub struct ChapterDto {
    pub url: String,
    pub title: String,
    #[serde(default)]
    pub volume: Option<String>,
    #[serde(default)]
    pub locked: bool,
}

/// A plugin book as Eddy's own (its description cleaned here, once).
pub fn dto_to_book(site: Site, dto: BookDto) -> Book {
    let description = dto.description.map(|d| clean::clean(&d, &[], &dto.url, false)).filter(|d| !d.trim().is_empty());
    Book {
        site,
        id: dto.id,
        url: dto.url,
        title: dto.title,
        author: dto.author,
        description,
        covers: dto.covers,
        language: dto.language,
        tags: dto.tags,
        chapters: dto.chapters.into_iter().map(|c| ChapterRef { url: c.url, title: c.title, volume: c.volume, locked: c.locked }).collect(),
    }
}

/// Plugin `id`'s book for `url`; None when no plugin is usable (the
/// native extractor then applies).
pub fn plugin_book(id: &str, url: &str) -> Option<Result<BookDto, String>> {
    refresh_plugins_once();
    let bytes = plugin_bytes(id)?;
    let input = serde_json::json!({ "url": url }).to_string();
    Some(call_plugin(&bytes, "parse_book", input.as_bytes(), Arc::new(NativeFetch)).and_then(plugin_result))
}

/// Plugin `id`'s chapter body for a fetched chapter page.
pub fn plugin_chapter(id: &str, html: &str) -> Option<Result<String, String>> {
    refresh_plugins_once();
    let bytes = plugin_bytes(id)?;
    #[derive(Deserialize)]
    struct Answered {
        body: String,
    }
    let input = serde_json::json!({ "html": html }).to_string();
    Some(
        call_plugin(&bytes, "parse_chapter", input.as_bytes(), Arc::new(NativeFetch))
            .and_then(plugin_result)
            .map(|answered: Answered| answered.body),
    )
}

/// The native fetcher for plugin cores run in-process (their Fetch
/// traits share one shape; each delegates to the host fetch above).
pub(crate) struct NativeCoreFetch;

impl HostFetch for NativeCoreFetch {
    fn text(&self, url: &str) -> Result<String, String> {
        <NativeFetch as HostFetch>::text(&NativeFetch, url)
    }
    fn post(&self, url: &str, content_type: &str, body: &[u8], referer: Option<&str>) -> Result<Vec<u8>, String> {
        <NativeFetch as HostFetch>::post(&NativeFetch, url, content_type, body, referer)
    }
}

macro_rules! core_fetch {
    ($t:ty) => {
        impl $t for NativeCoreFetch {
            fn text(&self, url: &str) -> Result<String, String> {
                <Self as HostFetch>::text(self, url)
            }
            fn post(&self, url: &str, content_type: &str, body: &[u8], referer: Option<&str>) -> Result<Vec<u8>, String> {
                <Self as HostFetch>::post(self, url, content_type, body, referer)
            }
        }
    };
}
core_fetch!(eddy_novel_cores::madara::Fetch);
core_fetch!(eddy_novel_cores::lightnovelwp::Fetch);
core_fetch!(eddy_novel_cores::scribblehub::Fetch);

/// The plugin's bytes: a downloaded newer build if there is one, else
/// the bundled copy.
fn plugin_bytes(id: &str) -> Option<Vec<u8>> {
    let downloaded = std::path::PathBuf::from(crate::platform::get_app_data_dir()).join("plugins").join(format!("{id}.wasm"));
    if let Ok(bytes) = std::fs::read(&downloaded)
        && !bytes.is_empty()
    {
        return Some(bytes);
    }
    match id {
        "madara" => Some(EMBEDDED_MADARA.to_vec()),
        "lightnovelwp" => Some(EMBEDDED_LIGHTNOVELWP.to_vec()),
        "scribblehub" => Some(EMBEDDED_SCRIBBLEHUB.to_vec()),
        _ => None,
    }
}

#[derive(Deserialize)]
struct IndexEntry {
    id: String,
    version: u64,
    file: String,
    sha256: String,
}

/// Fetches the plugin index once per run and updates any built-in
/// plugin with a newer downloaded build (checksum-verified).
fn refresh_plugins_once() {
    static ONCE: OnceLock<()> = OnceLock::new();
    if ONCE.get().is_none()
        && ONCE.set(()).is_ok()
    {
        crate::downloader::runtime().spawn(refresh_plugins());
    }
}

async fn refresh_plugins() {
    let client = crate::extractors::http::client();
    let Ok(response) = client.get(INDEX_URL).send().await else { return };
    // Absent until the index is published: quietly keep the bundled
    // plugin (a 404 body must not be parsed as if it were the index).
    if !response.status().is_success() {
        return;
    }
    let Ok(text) = response.text().await else { return };
    #[derive(Deserialize)]
    struct IndexFile {
        plugins: Vec<IndexEntry>,
    }
    let entries: Vec<IndexEntry> = match serde_json::from_str::<IndexFile>(&text) {
        Ok(file) => file.plugins,
        Err(_) => match serde_json::from_str::<Vec<IndexEntry>>(&text) {
            Ok(entries) => entries,
            Err(e) => {
                log::warn!("plugin index: {e}");
                return;
            }
        },
    };
    let dir = std::path::PathBuf::from(crate::platform::get_app_data_dir()).join("plugins");
    for entry in entries {
        let meta_path = dir.join(format!("{}.meta.json", entry.id));
        let downloaded: u64 = std::fs::read_to_string(&meta_path)
            .ok()
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
            .and_then(|value| value.get("version").and_then(|v| v.as_u64()))
            .unwrap_or(0);
        if entry.version <= downloaded {
            continue;
        }
        let file_url = if entry.file.starts_with("http") {
            entry.file.clone()
        } else {
            let base = INDEX_URL.rsplit_once('/').map(|(base, _)| base).unwrap_or(INDEX_URL);
            format!("{base}/{}", entry.file.trim_start_matches('/'))
        };
        let Ok(response) = client.get(&file_url).send().await else { continue };
        let Ok(bytes) = response.bytes().await else { continue };
        let sum = hex(&Sha256::digest(&bytes));
        if sum != entry.sha256.to_lowercase() {
            log::warn!("plugin {} download didn't verify ({} != {})", entry.id, sum, entry.sha256);
            continue;
        }
        if let Err(e) = std::fs::create_dir_all(&dir)
            .and_then(|()| std::fs::write(dir.join(format!("{}.wasm.tmp", entry.id)), &bytes))
            .and_then(|()| std::fs::rename(dir.join(format!("{}.wasm.tmp", entry.id)), dir.join(format!("{}.wasm", entry.id))))
            .and_then(|()| std::fs::write(&meta_path, serde_json::json!({ "version": entry.version, "sha256": sum }).to_string()))
        {
            log::warn!("couldn't keep plugin {}: {e}", entry.id);
        } else {
            log::info!("plugin {} updated to version {}", entry.id, entry.version);
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"<html lang="en"><body>
      <div class="post-title"><h1>Test Novel</h1></div>
      <div class="post-content_item"><h5>Author(s)</h5><div class="summary-content"><a>Jane Doe</a></div></div>
      </body></html>"#;
    const CHAPTERS: &str = r#"
      <li class="wp-manga-chapter"><a href="https://lightnovelheaven.com/novel/test-novel/chapter-2/">Chapter 2</a></li>
      <li class="wp-manga-chapter"><a href="https://lightnovelheaven.com/novel/test-novel/chapter-1/">Chapter 1</a></li>"#;

    struct Fixture {
        page: &'static str,
        post: &'static [u8],
    }
    impl HostFetch for Fixture {
        fn text(&self, url: &str) -> Result<String, String> {
            if url.contains("test-novel") { Ok(self.page.to_string()) } else { Err("no page".to_string()) }
        }
        fn post(&self, _url: &str, _ct: &str, _body: &[u8], _referer: Option<&str>) -> Result<Vec<u8>, String> {
            Ok(self.post.to_vec())
        }
    }

    const LWN_PAGE: &str = r#"<html lang="en"><body>
      <div class="ts-post-image" title="Test Novel" data-src="https://example.com/cover.jpg"></div>
      <div class="serl"><span>Author</span><span>Jane Doe</span></div>
      <ul class="eplister">
        <li><a href="/series/test-novel/chapter-2/">x</a><span class="epl-num">2</span><span class="epl-title">Chapter 2</span><span class="epl-price">Free</span></li>
        <li><a href="/series/test-novel/chapter-1/">x</a><span class="epl-num">1</span><span class="epl-title">Chapter 1</span><span class="epl-price"></span></li>
      </ul>
      </body></html>"#;

    const SH_PAGE: &str = r#"<html lang="en"><body>
      <div class="fic_title">Test Novel</div>
      <div class="auth_name_fic">Jane Doe</div>
      <input id="mypostid" value="42">
      </body></html>"#;
    const SH_TOC: &str = r#"
      <div class="toc_w" order="2"><a class="toc_a" href="https://www.scribblehub.com/read/42-test-novel/chapter/200/">Chapter 2</a></div>
      <div class="toc_w" order="1"><a class="toc_a" href="https://www.scribblehub.com/read/42-test-novel/chapter/100/">Chapter 1</a></div>"#;

    #[test]
    fn bundled_madara_plugin_parses_a_book() {
        let input = serde_json::json!({ "url": "https://lightnovelheaven.com/novel/test-novel" }).to_string();
        let fixture = Fixture { page: PAGE, post: CHAPTERS.as_bytes() };
        let out = call_plugin(EMBEDDED_MADARA, "parse_book", input.as_bytes(), Arc::new(fixture)).unwrap();
        let book: eddy_novel_cores::madara::BookOut = plugin_result(out).unwrap();
        assert_eq!(book.title, "Test Novel");
        assert_eq!(book.chapters.len(), 2);
        assert!(book.chapters[0].url.ends_with("chapter-1/"));
    }
    #[test]
    fn bundled_lightnovelwp_plugin_parses_a_book() {
        let fixture = Fixture { page: LWN_PAGE, post: b"" };
        let input = serde_json::json!({ "url": "https://kolnovel.com/series/test-novel" }).to_string();
        let out = call_plugin(EMBEDDED_LIGHTNOVELWP, "parse_book", input.as_bytes(), Arc::new(fixture)).unwrap();
        let book: BookDto = plugin_result(out).unwrap();
        assert_eq!(book.title, "Test Novel");
        assert_eq!(book.chapters.len(), 2);
        // Oldest first, whatever order the page lists them in.
        assert!(book.chapters[0].url.ends_with("chapter-1/"));
    }

    #[test]
    fn bundled_scribblehub_plugin_parses_a_book() {
        let fixture = Fixture { page: SH_PAGE, post: SH_TOC.as_bytes() };
        let input = serde_json::json!({ "url": "https://www.scribblehub.com/series/42/test-novel" }).to_string();
        let out = call_plugin(EMBEDDED_SCRIBBLEHUB, "parse_book", input.as_bytes(), Arc::new(fixture)).unwrap();
        let book: BookDto = plugin_result(out).unwrap();
        assert_eq!(book.title, "Test Novel");
        assert_eq!(book.chapters.len(), 2);
        assert!(book.chapters[0].url.ends_with("/chapter/100/"));
    }

}