# Novel extensions: porting plan

Bringing LNReader's novel sites into Eddy. LNReader plugins are
TypeScript/JavaScript (Cheerio, React-Native runtime), so they cannot run
in Eddy directly. The settled approach: **port each site *template family*
once, natively in Rust, as a parse-only core; ship it as a WASM plugin**
that Eddy's host (`src/novels/wasm_plugin.rs`) runs with wasmi. The host
does all fetching, cleaning, caching and EPUB packing; the plugin only
turns HTML into book/chapter data.

Status of this document: plan only. No new family is started by it.

## Where we are

Verified 2026-12-31 (app HEAD uncommitted, plugins repo
`eddy-dl/eddy-plugins` pushed at `5655791`).

### Already in Eddy, before the plugin work (native extractors)

14 `Site` variants in `src/novels/mod.rs:46-61`: RoyalRoad, AO3, Wattpad,
SufficientVelocity, Wuxiaworld, SpaceBattles, FanFiction, FictionPress,
NovelPing, NovelBin, Ranobes, plus the three plugin families below.
Dispatch lives in three matches that every new family must touch:
detection `site_for()` (`src/novels/mod.rs:105-119`), `book()`
(`src/novels/mod.rs:201-215`) and `chapter()` (`src/novels/mod.rs:239-251`),
plus `label()`/`key()` (`src/novels/mod.rs:64-101`). `key()` names the
chapter-cache folder, so it is stable API once shipped — cache files
already saved under a key must keep matching.

### Plugin infrastructure (done)

- Separate repo `eddy-dl/eddy-plugins`: root crate `eddy-novel-cores`
  re-exports each family core (the app depends on it once, by git,
  `Cargo.toml:76`; wasmi is `Cargo.toml:75`). Each family is a
  `<family>-core` crate (pure parsing behind a sync `Fetch` trait) and a
  `<family>` WASM entry crate. `dist/<id>.wasm` + `dist/index.json`
  (id, version, sha256) is the published channel.
- Host (`src/novels/wasm_plugin.rs`): wasmi, fuel-limited, module cache
  by sha256, guest imports `env.eddy_fetch_text`/`eddy_fetch_post`,
  minimal WASI stubs, packed `(ptr,len)` JSON ABI
  (`alloc`/`dealloc`/`plugin_info`/`parse_book`/`parse_chapter`,
  ptr 0 = error). Generic entry points `plugin_book()`/`plugin_chapter()`
  (`src/novels/wasm_plugin.rs:350-358`); Madara additionally has typed
  wrappers (`src/novels/wasm_plugin.rs:282-290`).
- Updates: on first plugin use the app spawns a silent index refresh
  (`src/novels/wasm_plugin.rs:20,434-475`) from
  `raw.githubusercontent.com/eddy-dl/eddy-plugins/main/dist/index.json`,
  verifies sha256, swaps atomically. Silent when the index is absent.
- Fallback: bundled snapshots in `plugins/dist/*.wasm`, embedded with
  `include_bytes!` (`src/novels/wasm_plugin.rs:24-26,412-414`).
  Adapters are WASM-first, native-core fallback
  (`src/novels/lightnovelwp.rs:31-38`, `src/novels/scribblehub.rs:31-38`),
  so a broken plugin never breaks a site.

### Families ported (3, ≈100 hosts)

| Family | Hosts | Core tests | Notes |
|---|---|---|---|
| Madara | 71 (`madara-core` `HOSTS`) | 4 | WordPress theme; multisrc template port |
| LightNovelWP | ~29 live (30 listed) | 4 | WordPress novel theme; locked chapters, cross-host chapter links normalised |
| ScribbleHub | 1 | 3 | AJAX paged TOC (`admin-ajax.php`) |

Each has an app adapter, a `Site` variant, an embedded WASM, and fixture
tests (`src/novels/wasm_plugin.rs:544-575`). The three embedded WASMs are
1.3 MB each — see the size decision in Phase 3.

### Known stale spots

- `docs/novel-extractors.md:7-19,240-249` still says Scribble Hub and
  Webnovel are "left for later" and lists only the pre-plugin sites.
  Phase 0 fixes this.
- All app-side work for this stack (adapters, vendored `plugins/dist/`,
  the git dependency) is uncommitted. Phase 0 checkpoints it before new
  families land on top.

## Rules (unchanged, from `docs/novel-extractors.md:251-256`)

- Public chapters only. Paid, early-access and login-locked chapters are
  listed as locked and skipped, never worked around.
- Polite: one request at a time per site, delays between chapters,
  back off on 429/503 (existing `src/novels/fetch.rs` behaviour,
  including per-site pacing and `Retry-After`).
- A site that only opens behind a browser check is reported as such;
  Eddy does not try to defeat Cloudflare, it passes the check in a
  WebView like the existing sites.

## Phase 0 — Checkpoint the shipped stack

Before porting anything else:

1. Live-verify the three shipped families on device (checklist in
   Phase 5), at least: book preview, first + last chapter, one locked
   chapter where the site has them, "check for updates" finds 0 new,
   resume after interruption.
2. Audit each `HOSTS` list: drop dead mirrors (the LightNovelWP port
   already excluded down-marked hosts), confirm no host is claimed by
   two families (detection order in `site_for()` would silently pick
   one).
3. Update `docs/novel-extractors.md` status lines to include
   Madara/LightNovelWP/ScribbleHub and point at this plan.
4. Commit in logical slices (IME/shortcut work separately from the
   novel-plugin work), push app. Plugins repo is already pushed.
5. Decide whether to pin the `eddy-novel-cores` git dependency to a rev in `Cargo.toml:76` (now line 77) (today it tracks the default branch, `Cargo.lock`
   pins the resolved rev). Pinning makes app builds reproducible;
   plugin fixes then arrive by an explicit lock bump.

Exit criteria: device checks pass or failures are filed as bugs against
the shipped families; repo clean.

## Phase 1 — Census and clustering (do once, before Batch A)

The remaining LNReader catalogue (~265 plugins) was analysed earlier;
re-verify it against a fresh LNReader plugins snapshot, since hosts die
and templates get renamed. For every plugin record: hosts, template/
theme if shared, TOC shape (static HTML list, AJAX-paged, JSON in a
`<script>` tag, API), chapter body shape, locked-chapter handling,
Cloudflare posture, and whether Eddy already covers the host natively.

Working estimates from the earlier census, to be confirmed here
(hosts per template family):

- Fictioneer ~8, ReadNovelFull ~8, ReadWN ~7, MTLNovel ~5,
  HotNovelPub ~4, WebNovelWorld ~3, Rulate ~3,
  NovelFire / NovelCool / IFreedom ~2 each.
- One-offs: WebNovel, Baka-Tsuki, and a long tail of single-site plugins.

Output: a ranked backlog table (family, hosts, effort S/M/L, risk)
checked into this file or the plugins repo README. Effort is driven by
TOC shape, not host count: static-HTML template families are S,
AJAX/JSON TOCs are M, APIs and login-gated sites are L or out of scope.

**Overlap check first:** `src/novels/novelbin.rs` already covers
NovelPing/NovelBin (`src/novels/mod.rs:209,246`). If ReadNovelFull is
the same theme as NovelBin's, the job is extending a host list, not a
new core. Resolve this in the census before scheduling it.

## Phase 2 — Port a family core (repeat per family)

Work happens in `eddy-plugins`, never in the app's `src/novels/`:

1. **Fixtures first.** Save (or synthesise from real markup) a book page,
   a chapter page, a locked-chapter case if any, a multi-volume case if
   any, and a paginated-TOC case if any. Fixture HTML becomes the core's
   inline tests, mirroring the existing cores (Madara 4 tests,
   LightNovelWP 4, ScribbleHub 3).
2. **Core API, same shape as the shipped three:** `HOSTS` list,
   `is_book_url()`, `book(url, &dyn Fetch) -> BookOut`,
   `chapter(html) -> String`. The core is synchronous and fetch-free
   except through the `Fetch` trait; Eddy's async fetchers are bridged
   by `NativeCoreFetch` (`src/novels/wasm_plugin.rs`).
3. **Parsing details that have bitten before, check each:**
   - chapter order on the page (newest-first vs oldest-first — detect,
     don't assume; LightNovelWP auto-detects);
   - volumes/sections → `ChapterRef.volume`;
   - locked chapters → listed with `locked: true`, body never fetched;
   - chapter URLs pointing at a sister host → normalise to the book host;
   - title/cover/author/tags/language, incl. non-English label variants;
   - TOC in a JSON `<script>` block or AJAX endpoint (Ranobes and
     ScribbleHub are the in-tree examples).
4. **Tests offline only.** No network in core tests; live checks happen
   in Phase 5.

## Phase 3 — WASM entry and publishing (repeat per family)

1. Thin `<family>` cdylib crate calling the core, exporting the v1 ABI,
   importing `env.eddy_fetch_text`/`eddy_fetch_post`. Panic = abort.
2. Build `wasm32`, add `dist/<id>.wasm` and an `index.json` entry
   (version 1 for a new family, sha256 of the artifact).
3. Root `eddy-novel-cores` re-export gains the new module (single git
   dependency in the app, no `Cargo.toml` churn per family beyond the
   lock bump).
4. Push the plugins repo; the app picks up native fallbacks only when
   its lockfile rev is bumped (Phase 4 step 5).

**Size decision gate (before Batch B):** every embedded WASM costs
~1.3 MB of APK. Three families = ~4 MB today; ten families ≈ 13 MB.
Options: (a) keep embedding everything (offline-safe, simple);
(b) embed nothing and rely on the index download (needs first-run
network, plugin unusable offline until fetched); (c) embed only the
shipped three and add later families download-only; (d) compress the
WASM and decompress in the host before wasmi (smaller APK, host change +
corrupt-download risk). Decide with a measured APK size, not by guess.

## Phase 4 — App integration (repeat per family)

Following the LightNovelWP/ScribbleHub pattern
(`src/novels/lightnovelwp.rs:31-38`):

1. `Site` variant + `label()`/`key()` (`src/novels/mod.rs:46-101`).
   For one-off sites beyond the template families, consider a generic
   plugin-backed variant instead of growing the enum — decide in the
   census; template families keep their own variant because `key()`
   names on-disk cache folders.
2. Detection: add the adapter's `site_for()` to the chain in
   `site_for()` (`src/novels/mod.rs:117`), keeping order deliberate
   where hosts overlap.
3. Adapter `src/novels/<family>.rs`: WASM-first via
   `wasm_plugin::plugin_book()`/`plugin_chapter()`, native-core
   fallback, DTO mapping via `dto_to_book()` (description cleaned once,
   in the host).
4. Wire `book()`/`chapter()` matches (`src/novels/mod.rs:211-213,248-250`).
5. Vendor `plugins/dist/<id>.wasm` (must match the published sha256),
   add the `EMBEDDED_` const and match arm
   (`src/novels/wasm_plugin.rs:24-26,412-414`), bump the
   `eddy-novel-cores` lock rev, add a WASM fixture test beside
   `src/novels/wasm_plugin.rs:544-575`.
6. No UI work expected: preview, Books tab, update checks, cache and
   EPUB packing are site-generic. If a family needs an option the
   preview lacks (e.g. a quality choice), that's a separate decision.

## Phase 5 — Verification (repeat per family)

1. Core tests pass in the plugins repo (offline fixtures).
2. App builds: `cargo test --lib` when VPS disk allows; otherwise the
   release APK build on the VPS is the integration check (NDK r30 pin,
   `-Wl,-z,defs` — see `platforms/android/app/build.gradle.kts`).
3. WASM fixture tests pass in the app suite.
4. On-device, per family, at least one host: preview shows correct
   title/author/cover/chapter count; first and last chapters readable;
   locked chapters listed but not fetched; update check after a real
   new chapter counts it; interrupted download resumes from cache.
5. Confirm the `.so`/APK has no undefined symbols and the embedded
   WASM's sha256 matches `dist/index.json`.

## Batches

Ordering is by hosts covered per effort, subject to the Phase 1 census
and to what the user actually reads (a user's own reading list outranks
this order).

- **Batch A (next): Fictioneer, ReadWN.** WordPress-style templates,
  no known overlap with existing native extractors. Expected S/M each.
- **Batch B: MTLNovel, HotNovelPub, WebNovelWorld, Rulate,
  NovelFire, NovelCool, IFreedom.** Smaller families; schedule after
  the Phase 3 size decision.
- **Batch C: ReadNovelFull** — only after the NovelBin overlap check;
  may collapse into a host-list extension of `novelbin.rs`.
- **Batch D: one-offs.** WebNovel (API + coin-locked chapters: likely
  partial, public chapters only), Baka-Tsuki (MediaWiki), then the
  single-site long tail strictly by user demand. Each one-off gets the
  Phase 2–5 treatment; several may be S if their HTML is plain.

## Risks

- **Markup churn / dead hosts:** sites restyle and mirrors die. `HOSTS`
  lists need periodic pruning; fixture tests catch our parser breaking,
  not a host disappearing.
- **Cloudflare:** more hosts will sit behind browser checks. That path
  exists (`fetch.rs` WebView fallback) but is slow and Android-only in
  its current form; a family whose hosts are all CF-walled may be
  effectively desktop-crippled. Flag per-host in the census.
- **APK size:** see Phase 3 gate.
- **Detection collisions:** generic WordPress themes make URL shapes
  similar; `is_book_url()` must stay strict (host allowlist first,
  path shape second), and `site_for()` order decides ties.
- **Protocol v1 limits:** parse-only JSON DTOs cover the shipped three.
  A family needing request headers, POST bodies beyond the existing
  `eddy_fetch_post`, or paged chapter *bodies* may force ABI questions;
  keep the guest surface frozen unless a family proves it needs more —
  plugins already downloaded by users must keep working.
- **Verification bandwidth:** on-device checks are the bottleneck, not
  the porting. Ship families in small batches so each gets device time.

## Definition of done (per family)

- [ ] Census row recorded (hosts, TOC shape, CF posture, overlaps)
- [ ] Core + fixture tests in `eddy-plugins`, passing offline
- [ ] WASM in `dist/` with index entry, pushed
- [ ] App: Site variant, adapter, dispatch, embedded WASM, fixture test
- [ ] App builds; embedded sha256 matches the published index
- [ ] On-device checklist (Phase 5.4) passed for ≥1 host
- [ ] `docs/novel-extractors.md` status updated
