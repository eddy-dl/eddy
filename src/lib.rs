pub mod backup;
pub mod browser;
pub mod cache;
pub mod children;
pub mod components;
pub mod cookies;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub mod components_desktop;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub mod desktop_notify;
pub mod db;
pub mod downloader;
pub mod downloads;
pub mod extractors;
pub mod folders;
pub mod gallerydl;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub mod handoff;
pub mod library;
pub mod links;
pub mod logs;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub mod native_host;
pub mod novels;
pub mod platform;
pub mod preferences;
pub mod selection;
pub mod updates;
pub mod storage;
pub mod usage;
pub mod ytdlp_plugin;

// The UI (ui/, a crate of its own so Rust edits don't re-check it).
pub use eddy_ui::*;

#[cfg(target_os = "android")]
use android_activity::AndroidApp;

pub const APP_ID: &str = "dev.pah.eddy";
pub const SLINT_VERSION: &str = env!("DEPENDENCY_SLINT_VERSION");
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: AndroidApp) {
    logs::init();

    log::info!("Starting Slint App on Android");
    platform::init(app.clone());
    if let Err(e) = slint::android::init(app) {
        log::error!("Failed to initialize Slint Android backend: {:?}", e);
        return;
    }


    if platform::is_share_popup() {
        run_share_popup();
        platform::deinit();
        return;
    }

    if platform::is_add_popup() {
        run_add_popup();
        platform::deinit();
        return;
    }

    let ui = match DownloaderApp::new() {
        Ok(ui) => ui,
        Err(e) => {
            log::error!("Failed to create Slint window: {:?}", e);
            return;
        }
    };
    // Logs that grew too big since last time (in the background).
    logs::trim();
    preferences::apply_font(&ui.global::<ThemeSettings>());
    let ui_weak = ui.as_weak();
    let update_system_accent = move || {
        if let Some(ui) = ui_weak.upgrade() {
            let theme = ui.global::<ThemeSettings>();
            if let Some(accent) = platform::system_accent() {
                theme.set_system_accent(accent);
            }
            let second = platform::system_second_accent();
            theme.set_system_has_second(second.is_some());
            if let Some(second) = second {
                theme.set_system_second_accent(second);
            }
        }
    };
    update_system_accent();

    let ui_weak = ui.as_weak();

    preferences::load_preferences(ui_weak.clone());
    usage::start(&ui);
    ui.global::<AppSettings>().on_share_logs(|| {
        let files = logs::files();
        if files.is_empty() {
            platform::show_toast("No logs yet");
        } else {
            platform::share(&files, "");
        }
    });
    let update_system_bars = move || {
        if let Some(ui) = ui_weak.upgrade() {
            let dark_icons = !ui.global::<ThemeSettings>().get_is_dark();
            platform::set_bar_icons_dark(dark_icons);
        }
    };

    update_system_bars();
    let app_settings = ui.global::<AppSettings>();
    app_settings.on_theme_changed({
        move || {
            update_system_bars();
            update_system_accent();
        }
    });
    let ui_weak = ui.as_weak();
    let settings_weak = slint::Global::<'_, DownloaderApp>::as_weak(&app_settings);
    app_settings.on_language_changed(move || {
        if let Some(settings) = settings_weak.upgrade() {
            preferences::apply_language(&settings.get_language());
        }
    });
    app_settings.on_preferences_changed({
        move || {
            preferences::save_preferences(ui_weak.clone());
        }
    });

    let settings_weak = slint::Global::<'_, DownloaderApp>::as_weak(&app_settings);
    app_settings.on_select_download_folder({
        move || {
            let settings_weak_clone = settings_weak.clone();

            platform::pick_download_folder(move |raw_path, display_name| {
                if let Err(e) =
                    platform::save_pref(preferences::DOWNLOAD_DIR_DISPLAY, &display_name)
                {
                    eprintln!("Failed to save display path to pref: {}", e);
                }

                if let Err(e) = db::set_raw_download_path(&raw_path) {
                    eprintln!("Failed to save raw path to DB: {}", e);
                }

                let settings_weak_slint = settings_weak_clone.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(settings) = settings_weak_slint.upgrade() {
                        settings.set_current_download_path(display_name.into());
                    }
                });
            });
        }
    });

    app_settings.set_is_mobile(true);
    app_settings.set_app_version(VERSION.into());
    app_settings.set_slint_version(SLINT_VERSION.into());
    app_settings.on_open_url(|url| platform::open_url(&url));
    app_settings.set_default_download_path(storage::default_display().into());
    app_settings.set_all_files_access(platform::has_all_files_access());
    app_settings.on_request_all_files_access(platform::request_all_files_access);
    let settings_weak = slint::Global::<'_, DownloaderApp>::as_weak(&app_settings);
    app_settings.on_storage_access_check(move || {
        if let Some(settings) = settings_weak.upgrade() {
            settings.set_all_files_access(platform::has_all_files_access());
        }
    });
    links::install_main(&ui);
    selection::install(&ui);
    downloads::install(&ui);
    folders::install(&ui);
    components::install(&ui);
    cookies::install(&ui);
    cache::install(&ui);
    backup::install(&ui);
    updates::install(&ui);
    ui.run().expect("Failed to run Slint app");
    platform::deinit();
}

/// iOS: the app as on Android (the phone layout), with downloads run in the
/// app's own process. Started by the eddy-ios binary.
#[cfg(target_os = "ios")]
pub fn ios_main() {
    logs::init();
    log::info!("Starting Eddy on iOS");
    if let Err(e) = db::init(platform::get_app_data_dir()) {
        log::error!("Failed to initialize database: {e}");
    }
    // Settings' System font, before Slint picks its font (as it starts).
    platform::font::apply(preferences::system_font_wanted());
    let ui = match DownloaderApp::new() {
        Ok(ui) => ui,
        Err(e) => {
            log::error!("Failed to create Slint window: {:?}", e);
            return;
        }
    };
    logs::trim();
    let ui_weak = ui.as_weak();
    // Short messages show in the app's snackbar (no system toasts).
    platform::set_toast_handler(move |message| {
        let ui_weak = ui_weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = ui_weak.upgrade() {
                let snackbar = ui.global::<Snackbar>();
                snackbar.set_message(message.into());
                snackbar.set_serial(snackbar.get_serial().wrapping_add(1));
            }
        });
    });
    let ui_weak = ui.as_weak();
    preferences::load_preferences(ui_weak.clone());
    usage::start(&ui);
    let app_settings = ui.global::<AppSettings>();
    app_settings.on_preferences_changed(move || preferences::save_preferences(ui_weak.clone()));
    let settings_weak = slint::Global::<'_, DownloaderApp>::as_weak(&app_settings);
    app_settings.on_language_changed(move || {
        if let Some(settings) = settings_weak.upgrade() {
            preferences::apply_language(&settings.get_language());
        }
    });
    app_settings.set_is_mobile(true);
    // iOS has no toasts: messages go in the app's snackbar.
    app_settings.set_snackbar(true);
    // iOS's own look where it differs (the back button).
    app_settings.set_ios(true);
    app_settings.set_app_version(VERSION.into());
    app_settings.set_slint_version(SLINT_VERSION.into());
    app_settings.on_open_url(|url| platform::open_url(&url));
    app_settings.set_default_download_path(storage::default_display().into());
    // Downloads go to the app's Documents, which needs no permission.
    app_settings.set_all_files_access(true);
    links::install_main(&ui);
    selection::install(&ui);
    downloads::install(&ui);
    folders::install(&ui);
    cookies::install(&ui);
    cache::install(&ui);
    backup::install(&ui);
    updates::install(&ui);
    // Downloads' ends, and their time in the background.
    platform::background::install();
    // yt-dlp and gallery-dl updates (Settings → External packages).
    platform::packages::install(&ui);
    // The browser for sites behind bot checks, built in this window.
    platform::webview::install(&ui);
    // Back, from a swipe at the left edge (iOS has no Back key).
    platform::back::install(&ui);
    // Settings → Appearance → Font: any font, with Apple's picker.
    platform::font::install(&ui);
    if let Err(e) = ui.run() {
        log::error!("Eddy stopped: {:?}", e);
    }
}

/// The share popup ("Download with Eddy" / "Preview in Eddy"): a small Slint
/// window over the app the links came from, in its own process. Whatever
/// isn't started or skipped stays pending for the main app.
#[cfg(target_os = "android")]
fn run_share_popup() {
    let Some((mode, shared)) = platform::popup_share() else {
        platform::finish_activity();
        return;
    };
    let ui = match PreviewApp::new() {
        Ok(ui) => ui,
        Err(e) => {
            log::error!("Failed to create the share popup: {:?}", e);
            platform::finish_activity();
            return;
        }
    };
    preferences::apply_font(&ui.global::<ThemeSettings>());
    preferences::load_theme(&ui);
    preferences::apply_download_defaults(&ui.global::<AppSettings>());
    // The main app's loader (which sets this) doesn't run in this process.
    let app_settings = ui.global::<AppSettings>();
    app_settings.set_dialog_blur(
        platform::get_pref("dialog_blur", "true").ok().is_none_or(|v| v != "false"),
    );
    folders::install(&ui);
    ui.set_mode(mode);
    links::install(&ui);

    let added = match shared {
        platform::Shared::Text(text) => links::add_links_from_text(&text),
        platform::Shared::File { path, name } => links::add_file(&path, &name),
    };
    if added.is_empty() {
        platform::show_toast("No links found");
        platform::finish_activity();
        return;
    }

    let close = || {
        platform::finish_activity();
        let _ = slint::quit_event_loop();
    };
    links::on_empty(close);
    ui.on_close_requested(close);

    if let Err(e) = ui.run() {
        log::error!("Share popup failed: {:?}", e);
    }
}

/// The launcher shortcut's standalone "Add" popup: the add-links sheet
/// over whatever is on screen, in its own process. Processing links
/// flips to the share popup's preview; dealing with them all closes it,
/// as does Cancel. Anything left stays pending in the main app.
#[cfg(target_os = "android")]
fn run_add_popup() {
    let ui = match AddPopupApp::new() {
        Ok(ui) => ui,
        Err(e) => {
            log::error!("Failed to create the add popup: {:?}", e);
            platform::finish_activity();
            return;
        }
    };
    preferences::apply_font(&ui.global::<ThemeSettings>());
    preferences::load_theme(&ui);
    preferences::apply_download_defaults(&ui.global::<AppSettings>());
    // The main app's loader (which sets this) doesn't run in this process.
    let app_settings = ui.global::<AppSettings>();
    app_settings.set_dialog_blur(
        platform::get_pref("dialog_blur", "true").ok().is_none_or(|v| v != "false"),
    );
    folders::install(&ui);
    links::install(&ui);

    let close = || {
        platform::finish_activity();
        let _ = slint::quit_event_loop();
    };
    links::on_empty(close);
    ui.on_close_requested(close);

    if let Err(e) = ui.run() {
        log::error!("Add popup failed: {:?}", e);
    }
}
