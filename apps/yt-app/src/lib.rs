pub mod account_ops;
#[cfg(target_os = "android")]
pub mod android;
pub mod i18n;
pub mod playlist_sync;
pub mod state;
pub mod ui;

use dioxus::prelude::*;
use state::{
    ActiveMedia, AppContext, AuthModalMode, AuthState, NavState, PlayerState, Route, UpdateState,
};
use std::path::PathBuf;
use std::sync::Arc;
use tracing_subscriber::filter::Targets;
use tracing_subscriber::layer::SubscriberExt as _;
use tracing_subscriber::util::SubscriberInitExt as _;
use yt_core::YtClient;
use yt_proxy::StreamProxy;
use yt_services::{ServicesClient, UpdateCheckOutcome};
use yt_store::downloads::DownloadManager;
use yt_store::{Store, settings_to_client_config};

static HLS_MIN_JS: &[u8] = include_bytes!("../assets/hls.min.js");
static STYLE_CSS: &str = include_str!("../assets/style.css");

#[cfg(feature = "desktop")]
const DESKTOP_FAVICON_HEAD: &str = r#"<meta name="viewport" content="width=device-width, initial-scale=1.0"><link rel="icon" href="data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 32 32'%3E%3Crect x='2' y='6' width='28' height='20' rx='5' fill='%23e61823'/%3E%3Cpath d='M13 11l9 5-9 5z' fill='%23fff'/%3E%3C/svg%3E">"#;

#[cfg(all(feature = "desktop", target_os = "windows"))]
mod win_glass {
    use std::ffi::c_void;

    const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;

    #[link(name = "dwmapi")]
    unsafe extern "system" {
        fn DwmSetWindowAttribute(
            hwnd: isize,
            dw_attribute: u32,
            pv_attribute: *const c_void,
            cb_attribute: u32,
        ) -> i32;
    }

    pub fn apply_titlebar_theme(hwnd: isize, is_light: bool) {
        if hwnd == 0 {
            return;
        }
        let dark_val: i32 = i32::from(!is_light);
        unsafe {
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                (&raw const dark_val).cast::<c_void>(),
                size_of::<i32>() as u32,
            );
        }
    }
}

#[cfg(all(feature = "desktop", target_os = "windows"))]
const WINDOWS_WEBVIEW2_ARGS_LOW_RAM: &str = "--autoplay-policy=no-user-gesture-required --disable-gpu --disk-cache-size=33554432 --media-cache-size=16777216 --renderer-process-limit=2 --disable-background-networking --disable-component-update --disable-domain-reliability --disable-sync --disable-translate --metrics-recording-only --no-first-run --disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection,BackForwardCache,Translate,OptimizationHints,MediaRouter,EdgeCollections,msEdgeSidebarV2,SkiaGraphite,UseSkiaGraphite";

#[cfg(all(feature = "desktop", target_os = "windows"))]
const WINDOWS_WEBVIEW2_ARGS_HW_GPU: &str = "--autoplay-policy=no-user-gesture-required --disk-cache-size=33554432 --media-cache-size=16777216 --renderer-process-limit=2 --disable-background-networking --disable-component-update --disable-domain-reliability --disable-sync --disable-translate --metrics-recording-only --no-first-run --disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection,BackForwardCache,Translate,OptimizationHints,MediaRouter,EdgeCollections,msEdgeSidebarV2,SkiaGraphite,UseSkiaGraphite";

#[cfg(all(feature = "desktop", target_os = "windows"))]
fn windows_webview2_args(hardware_acceleration: bool) -> &'static str {
    if hardware_acceleration {
        WINDOWS_WEBVIEW2_ARGS_HW_GPU
    } else {
        WINDOWS_WEBVIEW2_ARGS_LOW_RAM
    }
}

#[cfg(all(feature = "desktop", target_os = "windows"))]
fn windows_theme_bg_color(is_light: bool) -> (u8, u8, u8, u8) {
    if is_light {
        (244, 248, 255, 255)
    } else {
        (6, 10, 18, 255)
    }
}

#[cfg(all(feature = "desktop", target_os = "windows"))]
fn set_webview_memory_level(low: bool) {
    use dioxus_desktop::wry::{MemoryUsageLevel, WebViewExtWindows};
    use std::sync::atomic::{AtomicBool, Ordering};
    static IS_LOW: AtomicBool = AtomicBool::new(false);
    if IS_LOW.swap(low, Ordering::AcqRel) == low {
        return;
    }
    let level = if low {
        MemoryUsageLevel::Low
    } else {
        MemoryUsageLevel::Normal
    };
    let _ = dioxus_desktop::window()
        .webview
        .set_memory_usage_level(level);
}

pub fn app_data_dir() -> PathBuf {
    #[cfg(target_os = "android")]
    {
        if let Some(dir) = android::files_dir() {
            return dir.join("YouTubeRust");
        }
        for key in ["ANDROID_APP_DATA_DIR", "FILESDIR", "HOME"] {
            if let Some(val) = std::env::var_os(key).filter(|v| !v.is_empty()) {
                let base = PathBuf::from(val);
                if base.is_dir() {
                    return base.join("YouTubeRust");
                }
            }
        }
        std::env::temp_dir().join("YouTubeRust")
    }
    #[cfg(not(target_os = "android"))]
    {
        Store::default_desktop_dir()
    }
}

#[cfg(feature = "desktop")]
fn build_app_icon_rgba() -> Vec<u8> {
    let w = 32usize;
    let h = 32usize;
    let mut rgba = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let idx = (y * w + x) * 4;
            let in_rect = (2..30).contains(&x) && (6..26).contains(&y);
            if !in_rect {
                continue;
            }
            let dx = if x < 7 { 7 - x } else { x.saturating_sub(24) };
            let dy = if y < 11 { 11 - y } else { y.saturating_sub(20) };
            if dx * dx + dy * dy > 25 {
                continue;
            }
            let py = y as f32 - 16.0;
            let px = x as f32;
            let in_tri = (13.0..=21.0).contains(&px) && py.abs() <= (21.0 - px) * 0.56;
            if in_tri {
                rgba[idx] = 255;
                rgba[idx + 1] = 255;
                rgba[idx + 2] = 255;
                rgba[idx + 3] = 255;
            } else {
                rgba[idx] = 230;
                rgba[idx + 1] = 24;
                rgba[idx + 2] = 35;
                rgba[idx + 3] = 255;
            }
        }
    }
    rgba
}

#[cfg(feature = "desktop")]
fn build_app_icon() -> Option<dioxus_desktop::tao::window::Icon> {
    dioxus_desktop::tao::window::Icon::from_rgba(build_app_icon_rgba(), 32, 32).ok()
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "C" fn main() {
    run();
}

fn session_caption_cookie(yt: &YtClient) -> Option<String> {
    if !yt.has_web_auth() {
        return None;
    }
    let web = yt.auth_session().web?;
    if web.cookies.is_empty() {
        return None;
    }
    Some(
        web.cookies
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; "),
    )
}

pub fn run() {
    #[cfg(target_os = "android")]
    android::install_panic_hook();

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let _ = std::env::set_current_dir(dir);
    }

    let targets = std::env::var("RUST_LOG")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .and_then(|v| v.parse::<Targets>().ok())
        .unwrap_or_else(|| Targets::new().with_default(tracing::Level::INFO));
    let _ = tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer().with_ansi(false))
        .with(targets)
        .try_init();

    let rt = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("tokio runtime"),
    );
    let store = Store::open(app_data_dir()).expect("open application store");
    let settings = store.settings_snapshot();
    let cfg = settings_to_client_config(&settings);
    let mut startup_proxy_warning: Option<&'static str> = None;
    #[cfg(target_os = "android")]
    let yt = match YtClient::new_with_system_proxy(cfg.clone(), android::default_system_proxy()) {
        Ok(client) => client,
        Err(err) => {
            tracing::warn!(
                "invalid proxy configuration ({err}); falling back to direct connection"
            );
            startup_proxy_warning = Some("Invalid proxy configuration");
            let mut direct_cfg = cfg;
            direct_cfg.proxy_url = None;
            YtClient::new_with_system_proxy(direct_cfg, None)
                .expect("initialize direct YouTube client")
        }
    };
    #[cfg(not(target_os = "android"))]
    let yt = match YtClient::new(cfg.clone()) {
        Ok(client) => client,
        Err(err) => {
            tracing::warn!(
                "invalid proxy configuration ({err}); falling back to direct connection"
            );
            startup_proxy_warning = Some("Invalid proxy configuration");
            let mut direct_cfg = cfg;
            direct_cfg.proxy_url = None;
            YtClient::new(direct_cfg).expect("initialize direct YouTube client")
        }
    };
    let initial_vault = store.accounts_vault_load();
    if let Some(active) = initial_vault
        .active_id
        .as_deref()
        .and_then(|id| initial_vault.accounts.iter().find(|a| a.id == id))
    {
        yt.swap_account_session(Some(active.session.clone()), active.studio_oauth.clone());
    } else if let Some(studio_oauth) = store.studio_oauth_load() {
        yt.swap_account_session(None, Some(studio_oauth));
    }
    if let Some(cached_sts) = store.kv_get("sts_cache_v1")
        && let Some((sts_s, ts_s)) = cached_sts.split_once(':')
        && let (Ok(sts), Ok(ts)) = (sts_s.parse::<u64>(), ts_s.parse::<u64>())
    {
        yt.seed_signature_timestamp(sts, ts);
    }
    {
        let updates_dir = store.updates_dir();
        rt.spawn_blocking(move || yt_services::cleanup_old_update_files(&updates_dir));
    }
    let services = ServicesClient::new(yt.http_client());
    let downloads = {
        let _guard = rt.enter();
        DownloadManager::new(Arc::clone(&store), yt.clone())
    };
    let uploads = {
        let _guard = rt.enter();
        yt_store::UploadManager::new(Arc::clone(&store), yt.clone())
    };
    let proxy = rt
        .block_on(StreamProxy::start_with_assets(
            yt.stream_http_clients(),
            HLS_MIN_JS,
            STYLE_CSS.as_bytes(),
        ))
        .expect("start local stream proxy");
    proxy.set_caption_cookie(session_caption_cookie(&yt));
    let css_url = proxy.style_css_url();
    #[cfg(all(
        not(feature = "desktop"),
        feature = "mobile",
        any(target_os = "ios", target_os = "android")
    ))]
    let hls_script_tag = {
        let hls_js_url = proxy.hls_js_url();
        format!(
            r#"<script defer src="{hls_js_url}" onload="this.dataset.ytHlsState='loaded'" onerror="this.dataset.ytHlsState='error'"></script>"#
        )
    };

    let initial_theme = settings.theme.clone();
    let init_w = settings.window_width.clamp(640, 7680) as f64;
    let init_h = settings.window_height.clamp(480, 4320) as f64;
    let init_x = settings.window_x;
    let init_y = settings.window_y;
    let init_max = settings.window_maximized;
    let init_tray = settings.minimize_to_tray;
    #[cfg(all(feature = "desktop", target_os = "windows"))]
    let init_hw_accel = settings.hardware_acceleration;
    let app_ctx = AppContext {
        store,
        yt,
        proxy,
        services,
        downloads,
        uploads,
        rt,
        network_gen: Arc::new(tokio::sync::watch::channel(0u64).0),
        feed_snapshots: Arc::new(parking_lot::Mutex::new(std::collections::HashMap::new())),
        startup_warning: Arc::new(parking_lot::Mutex::new(startup_proxy_warning)),
    };

    #[cfg(target_os = "android")]
    {
        let mut net_rx = android::take_network_change_receiver();
        let net_ctx = app_ctx.clone();
        app_ctx.rt.spawn(async move {
            while let Some(mut latest) = net_rx.recv().await {
                tokio::time::sleep(std::time::Duration::from_millis(400)).await;
                while let Ok(next) = net_rx.try_recv() {
                    latest = next;
                }
                let trimmed = latest.trim();
                let proxy_opt = (!trimmed.is_empty()).then(|| trimmed.to_string());
                net_ctx.refresh_network_on_change(Some(proxy_opt));
            }
        });
    }

    #[cfg(feature = "desktop")]
    {
        let init_theme = if initial_theme == "light" {
            Some(dioxus_desktop::tao::window::Theme::Light)
        } else {
            Some(dioxus_desktop::tao::window::Theme::Dark)
        };
        let mut wb = dioxus_desktop::WindowBuilder::new()
            .with_title("YouTubeRust")
            .with_inner_size(dioxus_desktop::tao::dpi::LogicalSize::new(init_w, init_h))
            .with_min_inner_size(dioxus_desktop::tao::dpi::LogicalSize::new(640.0, 480.0))
            .with_maximized(init_max)
            .with_theme(init_theme)
            .with_visible(true)
            .with_focused(true);
        if let (Some(x), Some(y)) = (init_x, init_y)
            && (-2000..=10000).contains(&x)
            && (-2000..=10000).contains(&y)
        {
            wb = wb.with_position(dioxus_desktop::tao::dpi::PhysicalPosition::new(x, y));
        }
        if let Some(icon) = build_app_icon() {
            wb = wb.with_window_icon(Some(icon));
        }
        let close_behav = if init_tray {
            dioxus_desktop::WindowCloseBehaviour::WindowHides
        } else {
            dioxus_desktop::WindowCloseBehaviour::WindowCloses
        };
        #[allow(unused_mut)]
        let mut desktop_cfg = dioxus_desktop::Config::new()
            .with_window(wb)
            .with_close_behaviour(close_behav)
            .with_menu(None)
            .with_custom_head(format!(
                "{DESKTOP_FAVICON_HEAD}<link rel=\"stylesheet\" href=\"{css_url}\">"
            ));
        #[cfg(target_os = "windows")]
        {
            desktop_cfg = desktop_cfg
                .with_background_color(windows_theme_bg_color(initial_theme == "light"))
                .with_windows_browser_args(windows_webview2_args(init_hw_accel));
        }
        dioxus::LaunchBuilder::desktop()
            .with_context(app_ctx)
            .with_cfg(desktop_cfg)
            .launch(App);
    }

    #[cfg(not(feature = "desktop"))]
    {
        let _ = (
            initial_theme,
            init_w,
            init_h,
            init_x,
            init_y,
            init_max,
            init_tray,
            &css_url,
        );
        #[allow(unused_mut)]
        let mut builder = dioxus::LaunchBuilder::new().with_context(app_ctx);
        #[cfg(all(feature = "mobile", any(target_os = "ios", target_os = "android")))]
        {
            let mobile_cfg = dioxus::mobile::Config::new().with_custom_head(format!(
                r#"<meta name="viewport" content="width=device-width, initial-scale=1.0, viewport-fit=cover"><link rel="stylesheet" href="{css_url}">{hls_script_tag}"#
            ));
            builder = builder.with_cfg(mobile_cfg);
        }
        builder.launch(App);
    }
}

#[component]
pub fn App() -> Element {
    let ctx = use_context::<AppContext>();
    let initial_settings = (*ctx.store.settings_snapshot()).clone();
    let initial_theater = initial_settings.theater_mode;
    let initial_vol = initial_settings.volume.clamp(0.0, 100.0) / 100.0;
    let initial_speed = initial_settings.default_speed.clamp(0.25, 3.0);
    #[cfg(all(feature = "desktop", target_os = "windows"))]
    let initial_is_light = initial_settings.theme == "light";

    let history = use_signal(|| vec![Route::Home]);
    let history_ids = use_signal(|| vec![1u64]);
    let next_nav_id = use_signal(|| 2u64);
    let index = use_signal(|| 0usize);
    let settings = use_signal(|| initial_settings);
    let sidebar_collapsed = use_signal(|| false);
    let mobile_search_open = use_signal(|| false);
    let subs_ver = use_signal(|| 0u64);
    let playlists_ver = use_signal(|| 0u64);
    let home_refresh_tick = use_signal(|| 0u64);
    let escape_tick = use_signal(|| 0u64);
    let toast = use_signal(|| None);
    let toast_seq = use_signal(|| 0u64);
    let nav_retrigger_tick = use_signal(|| 0u64);
    let nav = NavState {
        history,
        history_ids,
        next_nav_id,
        index,
        settings,
        sidebar_collapsed,
        mobile_search_open,
        subs_ver,
        playlists_ver,
        home_refresh_tick,
        escape_tick,
        toast,
        toast_seq,
        nav_retrigger_tick,
    };
    use_context_provider(|| nav);

    let initial_sess = ctx.yt.auth_session();
    let initial_vault = ctx.store.accounts_vault_load();
    let mut auth = AuthState {
        signed_in: use_signal(|| ctx.yt.is_signed_in()),
        has_web: use_signal(|| ctx.yt.has_web_auth()),
        has_tv: use_signal(|| ctx.yt.has_tv_auth()),
        has_studio_oauth: use_signal(|| ctx.yt.has_studio_oauth()),
        active_uploads: use_signal(|| ctx.uploads.active_count()),
        account: use_signal(|| initial_sess.account.clone()),
        channels: use_signal(|| initial_sess.channels.clone()),
        accounts: use_signal(|| initial_vault.accounts),
        active_account_id: use_signal(|| initial_vault.active_id),
        cloud_owned_playlists: use_signal(Vec::new),
        cloud_saved_playlists: use_signal(Vec::new),
        cloud_playlists_loading: use_signal(|| false),
        cloud_playlists_error: use_signal(|| None::<String>),
        cloud_subscriptions: use_signal(Vec::new),
        cloud_subscriptions_loading: use_signal(|| false),
        cloud_subscriptions_error: use_signal(|| None::<String>),
        cloud_search_history: use_signal(Vec::new),
        unseen_notifs: use_signal(|| 0u64),
        show_auth_modal: use_signal(|| false),
        auth_modal_mode: use_signal(|| AuthModalMode::AddAccount),
        sync_status: use_signal(|| None::<String>),
        version: use_signal(|| 0u64),
    };
    use_context_provider(|| auth);

    let mut update = UpdateState {
        checking: use_signal(|| false),
        available: use_signal(|| None),
        banner_dismissed: use_signal(|| false),
        downloading: use_signal(|| false),
        progress: use_signal(|| None),
        status_message: use_signal(|| None::<String>),
        error: use_signal(|| None::<String>),
        last_checked: use_signal(|| None::<String>),
        pending_force_banner: use_signal(|| false),
    };
    use_context_provider(|| update);

    let player = PlayerState {
        active: use_signal(|| None::<ActiveMedia>),
        theater: use_signal(|| initial_theater),
        force_mini: use_signal(|| false),
        keep_mini_once: use_signal(|| false),
        loop_playback: use_signal(|| false),
        muted: use_signal(|| false),
        is_fullscreen: use_signal(|| false),
        pip_window: use_signal(|| false),
        audio_only: use_signal(|| false),
        show_stats: use_signal(|| false),
        show_shortcuts: use_signal(|| false),
        sleep_timer_end: use_signal(|| None),
        sleep_timer_end_of_video: use_signal(|| false),
        queue: use_signal(Vec::new),
        queue_index: use_signal(|| 0usize),
        shuffle: use_signal(|| false),
        repeat_mode: use_signal(|| 0u8),
        show_queue: use_signal(|| false),
        current_time: use_signal(|| 0.0_f64),
        duration: use_signal(|| 0.0_f64),
        playing: use_signal(|| false),
        seek_request: use_signal(|| None::<(u64, f64)>),
        seek_seq: use_signal(|| 0u64),
        load_epoch: use_signal(|| 0u64),
        reload_tick: use_signal(|| 0u64),
        initial_seek: use_signal(|| None::<f64>),
        shuffle_order: use_signal(Vec::new),
        shuffle_pos: use_signal(|| 0usize),
        offline_map: use_signal(std::collections::HashMap::new),
        is_offline_session: use_signal(|| false),
        shorts_nav_req: use_signal(|| (0u64, 0i32)),
        volume: use_signal(|| initial_vol),
        playback_rate: use_signal(|| initial_speed),
        queue_detached: use_signal(|| false),
        queue_source_playlist_id: use_signal(|| None::<String>),
        queue_user_modified: use_signal(|| false),
    };
    use_context_provider(|| player);

    let ctx_cap_cookie = ctx.clone();
    use_effect(move || {
        let _auth_ver = *auth.version.read();
        ctx_cap_cookie
            .proxy
            .set_caption_cookie(session_caption_cookie(&ctx_cap_cookie.yt));
    });

    #[cfg(all(feature = "desktop", target_os = "windows"))]
    use_hook(move || {
        use dioxus_desktop::tao::platform::windows::WindowExtWindows;
        let win = dioxus_desktop::window();
        win_glass::apply_titlebar_theme(win.window.hwnd(), initial_is_light);
    });
    let native_glass = use_signal(|| false);

    #[cfg(target_os = "android")]
    {
        use_effect(move || {
            let mobile_search = (nav.mobile_search_open)();
            let show_modal = (auth.show_auth_modal)();
            let queue_open = (player.show_queue)();
            let is_fs = (player.is_fullscreen)();
            let can_back = nav.can_back();
            let in_media = matches!(nav.current(), Route::Watch { .. } | Route::Shorts { .. });
            android::set_can_handle_back(
                mobile_search || show_modal || queue_open || is_fs || can_back || in_media,
            );
        });

        use_hook(move || {
            let mut rx = android::take_back_receiver();
            let mut auth = auth;
            let mut player = player;
            let mut nav = nav;
            spawn(async move {
                while rx.recv().await.is_some() {
                    if *nav.mobile_search_open.peek() {
                        nav.mobile_search_open.set(false);
                        continue;
                    }
                    if *auth.show_auth_modal.peek() {
                        auth.show_auth_modal.set(false);
                    } else if *player.show_queue.peek() {
                        player.show_queue.set(false);
                    } else if *player.is_fullscreen.peek() {
                        player.is_fullscreen.set(false);
                        state::set_native_fullscreen(false);
                    } else if nav.can_back() {
                        nav.back();
                    } else if matches!(nav.current(), Route::Watch { .. } | Route::Shorts { .. }) {
                        nav.navigate(Route::Home);
                    }
                }
            });
        });
    }

    let ctx_boot = ctx.clone();
    use_hook(move || {
        #[cfg(feature = "desktop")]
        {
            use dioxus_desktop::trayicon::{self, menu::{Menu, MenuItem}};
            let tray_menu = Menu::new();
            let item_show = MenuItem::with_id("show", "Show YouTubeRust", true, None);
            let item_quit = MenuItem::with_id("quit", "Quit", true, None);
            let _ = tray_menu.append_items(&[&item_show, &item_quit]);
            let icon = trayicon::Icon::from_rgba(build_app_icon_rgba(), 32, 32).ok();
            let _tray = trayicon::init_tray_icon(tray_menu, icon);
        }
        if ctx_boot.yt.is_signed_in() {
            let yt = ctx_boot.yt.clone();
            let store = ctx_boot.store.clone();
            let nav_boot = nav;
            let expected_gen = yt.auth_generation();
            spawn(async move {
                if yt.has_web_auth() {
                    let _ = yt.verify_web_session().await;
                    if yt.auth_generation() != expected_gen {
                        return;
                    }
                    if yt.take_auth_dirty() {
                        auth.refresh_from_client(&yt, &store);
                    }
                    if yt.has_web_auth() {
                        let (notif_res, _) = tokio::join!(
                            yt.unseen_notification_count(),
                            crate::playlist_sync::refresh_all_cloud_lists(&yt, auth, nav_boot),
                        );
                        if yt.auth_generation() == expected_gen
                            && let Ok(count) = notif_res
                        {
                            auth.unseen_notifs.set(count);
                        }
                        return;
                    }
                }
                if yt.auth_generation() != expected_gen {
                    return;
                }
                if yt.is_signed_in() {
                    crate::playlist_sync::refresh_all_cloud_lists(&yt, auth, nav_boot).await;
                }
            });
        }
        let ctx_upd = ctx_boot.clone();
        spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(3)).await;
            loop {
                let auto_chk = ctx_upd.store.settings_snapshot().auto_check_updates;
                if auto_chk && !*update.downloading.peek() && !*update.checking.peek() {
                    update.checking.set(true);
                    let check_res = ctx_upd.services.check_for_update().await;
                    let force_banner = *update.pending_force_banner.peek();
                    update.pending_force_banner.set(false);
                    match check_res {
                        Ok(outcome) => {
                            let checked_at = chrono::Local::now().format("%H:%M").to_string();
                            update.last_checked.set(Some(checked_at));
                            if !*update.downloading.peek() {
                                match outcome {
                                    UpdateCheckOutcome::UpdateAvailable(rel) => {
                                        if force_banner {
                                            let _ = ctx_upd.apply_settings(|st| {
                                                st.skipped_update_version = None;
                                            });
                                            update.banner_dismissed.set(false);
                                        } else {
                                            let skipped = ctx_upd
                                                .store
                                                .settings_snapshot()
                                                .skipped_update_version
                                                .as_deref()
                                                == Some(rel.version.as_str());
                                            update.banner_dismissed.set(skipped);
                                        }
                                        update.available.set(Some(rel));
                                        update.status_message.set(None);
                                        update.error.set(None);
                                    }
                                    UpdateCheckOutcome::UpToDate { .. } => {
                                        update.available.set(None);
                                        update.banner_dismissed.set(false);
                                        update.status_message.set(None);
                                        update.error.set(None);
                                    }
                                }
                            }
                        }
                        Err(err) => {
                            if force_banner && !*update.downloading.peek() {
                                update.error.set(Some(err.to_string()));
                            }
                        }
                    }
                    update.checking.set(false);
                }
                tokio::time::sleep(std::time::Duration::from_secs(6 * 3600)).await;
            }
        });
        let ctx_auth_sync = ctx_boot.clone();
        let mut nav_auth_sync = nav;
        spawn(async move {
            let mut ticks = 0u32;
            let mut last_saved_sts: Option<(u64, u64)> =
                ctx_auth_sync.yt.cached_signature_timestamp();
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(10)).await;
                ticks = ticks.wrapping_add(1);
                let _ = ctx_auth_sync.yt.refresh_tv_token_if_expiring(300).await;
                let session_expired = ctx_auth_sync.yt.take_session_expired_notice();
                let auth_dirty = ctx_auth_sync.yt.take_auth_dirty();
                let studio_dirty = ctx_auth_sync.yt.take_studio_oauth_dirty();
                if session_expired || auth_dirty || studio_dirty {
                    auth.refresh_from_client(&ctx_auth_sync.yt, &ctx_auth_sync.store);
                }
                if session_expired {
                    let lang = nav_auth_sync.settings.peek().ui_language.clone();
                    nav_auth_sync.show_toast(
                        crate::i18n::tr(&lang, "YouTube session expired — please sign in again"),
                        true,
                    );
                }
                let cur_sts = ctx_auth_sync.yt.cached_signature_timestamp();
                if cur_sts != last_saved_sts
                    && let Some((sts, ts)) = cur_sts
                {
                    ctx_auth_sync
                        .store
                        .kv_set("sts_cache_v1", &format!("{sts}:{ts}"));
                    last_saved_sts = cur_sts;
                }
                let up_cnt = ctx_auth_sync.uploads.active_count();
                if *auth.active_uploads.peek() != up_cnt {
                    auth.active_uploads.set(up_cnt);
                }
                if ticks.is_multiple_of(18) && ctx_auth_sync.yt.has_web_auth() {
                    let auth_gen = ctx_auth_sync.yt.auth_generation();
                    if let Ok(count) = ctx_auth_sync.yt.unseen_notification_count().await
                        && ctx_auth_sync.yt.auth_generation() == auth_gen
                    {
                        auth.unseen_notifs.set(count);
                    }
                }
            }
        });
    });

    #[cfg(feature = "desktop")]
    {
        let store_tray = ctx.store.clone();
        dioxus_desktop::use_tray_menu_event_handler(move |ev| {
            let win = dioxus_desktop::window();
            match ev.id.0.as_str() {
                "show" => {
                    win.set_visible(true);
                    win.set_minimized(false);
                    win.set_focus();
                    #[cfg(target_os = "windows")]
                    set_webview_memory_level(false);
                }
                "quit" => {
                    let maximized = win.is_maximized();
                    let factor = win.scale_factor().max(1.0);
                    let phys = win.inner_size();
                    let log = phys.to_logical::<f64>(factor);
                    let pos = win.outer_position().ok();
                    let _ = store_tray.update_settings(|st| {
                        st.window_maximized = maximized;
                        if !maximized && log.width >= 640.0 && log.height >= 480.0 {
                            st.window_width = log.width.round() as u32;
                            st.window_height = log.height.round() as u32;
                        }
                        if let Some(p) = pos && !maximized {
                            st.window_x = Some(p.x);
                            st.window_y = Some(p.y);
                        }
                    });
                    store_tray.checkpoint_wal();
                    std::process::exit(0);
                }
                _ => {}
            }
        });

        dioxus_desktop::use_tray_icon_event_handler(move |ev| {
            if matches!(
                ev,
                dioxus_desktop::trayicon::TrayIconEvent::Click { .. }
                    | dioxus_desktop::trayicon::TrayIconEvent::DoubleClick { .. }
            ) {
                let win = dioxus_desktop::window();
                win.set_visible(true);
                win.set_minimized(false);
                win.set_focus();
                #[cfg(target_os = "windows")]
                set_webview_memory_level(false);
            }
        });

        let store_win = ctx.store.clone();
        let rt_win = ctx.rt.clone();
        let win_persist_pending: Arc<std::sync::Mutex<Option<WinPersistSnap>>> =
            Arc::new(std::sync::Mutex::new(None));
        let win_persist_gen = Arc::new(std::sync::atomic::AtomicU64::new(0));
        dioxus_desktop::use_wry_event_handler(move |ev, _| {
            use dioxus_desktop::tao::event::{Event, WindowEvent};
            use std::sync::atomic::Ordering;
            let Event::WindowEvent { event, .. } = ev else {
                return;
            };
            #[cfg(target_os = "windows")]
            match event {
                WindowEvent::Focused(_) => {
                    let win = dioxus_desktop::window();
                    let low = win.is_minimized() || !win.is_visible();
                    set_webview_memory_level(low);
                }
                WindowEvent::Resized(size) => {
                    let win = dioxus_desktop::window();
                    let low = size.width == 0
                        || size.height == 0
                        || win.is_minimized()
                        || !win.is_visible();
                    set_webview_memory_level(low);
                }
                WindowEvent::CloseRequested if nav.settings.peek().minimize_to_tray => {
                    set_webview_memory_level(true);
                }
                _ => {}
            }
            let is_close = matches!(event, WindowEvent::CloseRequested);
            if !is_close && !matches!(event, WindowEvent::Resized(_) | WindowEvent::Moved(_)) {
                return;
            }
            if is_close {
                win_persist_gen.fetch_add(1, Ordering::SeqCst);
                if let Ok(mut pending) = win_persist_pending.lock() {
                    *pending = None;
                }
                if !*player.is_fullscreen.peek() && !*player.pip_window.peek() {
                    let (maximized, dims, xy) = capture_window_geometry();
                    persist_window_geometry(&store_win, maximized, dims, xy);
                }
                if !nav.settings.peek().minimize_to_tray {
                    store_win.checkpoint_wal();
                }
                return;
            }
            if *player.is_fullscreen.peek() || *player.pip_window.peek() {
                return;
            }
            let (maximized, dims, xy) = capture_window_geometry();
            if let Ok(mut pending) = win_persist_pending.lock() {
                *pending = Some((maximized, dims, xy));
            }
            let my_gen = win_persist_gen.fetch_add(1, Ordering::SeqCst) + 1;
            let pending = Arc::clone(&win_persist_pending);
            let gen_ctr = Arc::clone(&win_persist_gen);
            let store_task = Arc::clone(&store_win);
            rt_win.spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                if gen_ctr.load(Ordering::SeqCst) != my_gen {
                    return;
                }
                let snap = pending.lock().ok().and_then(|mut guard| guard.take());
                if let Some((max, dims, xy)) = snap {
                    let _ = tokio::task::spawn_blocking(move || {
                        persist_window_geometry(&store_task, max, dims, xy);
                    })
                    .await;
                }
            });
        });

        #[cfg(target_os = "windows")]
        use_hook(move || {
            spawn(async move {
                let mut eval = document::eval(
                    r#"
                    if (window.__ytMemVisListener) document.removeEventListener('visibilitychange', window.__ytMemVisListener);
                    window.__ytMemVisListener = () => dioxus.send(document.hidden);
                    document.addEventListener('visibilitychange', window.__ytMemVisListener);
                    await new Promise(() => {});
                    "#,
                );
                while let Ok(hidden) = eval.recv::<bool>().await {
                    if hidden {
                        set_webview_memory_level(true);
                    } else {
                        let win = dioxus_desktop::window();
                        if win.is_visible() && !win.is_minimized() {
                            set_webview_memory_level(false);
                        }
                    }
                }
            });
        });

        let ctx_zoom = ctx.clone();
        use_hook(move || {
            let mut nav_zoom = nav;
            spawn(async move {
                let mut eval = document::eval(
                    r#"
                    if (window.__ytZoomKeyListener) window.removeEventListener('keydown', window.__ytZoomKeyListener);
                    window.__ytZoomKeyListener = (e) => {
                        if (!(e.ctrlKey || e.metaKey) || e.altKey) return;
                        if (e.key === '+' || e.key === '=' || e.code === 'NumpadAdd') {
                            e.preventDefault();
                            dioxus.send(1);
                        } else if (e.key === '-' || e.key === '_' || e.code === 'NumpadSubtract') {
                            e.preventDefault();
                            dioxus.send(-1);
                        } else if (e.key === '0' || e.code === 'Numpad0') {
                            e.preventDefault();
                            dioxus.send(0);
                        }
                    };
                    window.addEventListener('keydown', window.__ytZoomKeyListener);
                    await new Promise(() => {});
                    "#,
                );
                const STEPS: [u16; 8] = [75, 85, 90, 100, 110, 125, 140, 150];
                while let Ok(cmd) = eval.recv::<i32>().await {
                    let cur = nav_zoom.settings.peek().ui_scale;
                    let next_val = if cmd == 0 {
                        0
                    } else {
                        let base = if cur == 0 { 100 } else { cur };
                        if cmd > 0 {
                            STEPS.iter().copied().find(|&v| v > base).unwrap_or(150)
                        } else {
                            STEPS.iter().copied().rev().find(|&v| v < base).unwrap_or(75)
                        }
                    };
                    let updated = ctx_zoom.apply_settings(|st| st.ui_scale = next_val);
                    nav_zoom.settings.set(updated);
                }
            });
        });
    }

    rsx! {
        AppShell { native_glass }
    }
}

#[cfg(feature = "desktop")]
type WinPersistSnap = (bool, Option<(u32, u32)>, Option<(i32, i32)>);

#[cfg(feature = "desktop")]
fn capture_window_geometry() -> WinPersistSnap {
    let win = dioxus_desktop::window();
    let maximized = win.is_maximized();
    let factor = win.scale_factor().max(1.0);
    let log = win.inner_size().to_logical::<f64>(factor);
    let pos = win.outer_position().ok();
    let dims = if !maximized && log.width >= 640.0 && log.height >= 480.0 {
        Some((log.width.round() as u32, log.height.round() as u32))
    } else {
        None
    };
    let xy = if !maximized {
        pos.map(|p| (p.x, p.y))
    } else {
        None
    };
    (maximized, dims, xy)
}

#[cfg(feature = "desktop")]
fn persist_window_geometry(
    store: &Store,
    maximized: bool,
    dims: Option<(u32, u32)>,
    xy: Option<(i32, i32)>,
) {
    let _ = store.update_settings(|st| {
        st.window_maximized = maximized;
        if let Some((w, h)) = dims {
            st.window_width = w;
            st.window_height = h;
        }
        if let Some((x, y)) = xy {
            st.window_x = Some(x);
            st.window_y = Some(y);
        }
    });
}

#[component]
fn AppShell(native_glass: Signal<bool>) -> Element {
    let ctx = use_context::<AppContext>();
    let mut nav = use_context::<NavState>();
    let player = use_context::<PlayerState>();
    use_hook(move || {
        if let Some(warn_key) = ctx.startup_warning.lock().take() {
            let lang = nav.settings.peek().ui_language.clone();
            nav.show_toast(crate::i18n::tr(&lang, warn_key), true);
        }
    });
    let settings_render = nav.settings.read().clone();
    let is_light = settings_render.theme == "light";

    #[cfg(target_os = "android")]
    use_effect(use_reactive((&is_light,), move |(light,)| {
        crate::android::set_system_bars_appearance(light);
    }));

    #[cfg(feature = "desktop")]
    {
        let is_light_eff = is_light;
        let min_tray = settings_render.minimize_to_tray;
        use_effect(use_reactive((&is_light_eff, &min_tray), move |(light, tray)| {
            let win = dioxus_desktop::window();
            win.set_theme(Some(if light {
                dioxus_desktop::tao::window::Theme::Light
            } else {
                dioxus_desktop::tao::window::Theme::Dark
            }));
            win.set_close_behavior(if tray {
                dioxus_desktop::WindowCloseBehaviour::WindowHides
            } else {
                dioxus_desktop::WindowCloseBehaviour::WindowCloses
            });
            #[cfg(target_os = "windows")]
            {
                use dioxus_desktop::tao::platform::windows::WindowExtWindows;
                win_glass::apply_titlebar_theme(win.window.hwnd(), light);
                let _ = win
                    .webview
                    .set_background_color(windows_theme_bg_color(light));
            }
        }));
    }

    let ui_scale_eff = settings_render.ui_scale;
    use_effect(use_reactive((&ui_scale_eff,), move |(scale,)| {
        let js = if scale == 0 {
            "document.documentElement.style.setProperty('--ui-scale', '1'); document.documentElement.style.removeProperty('--base-font-size');".to_string()
        } else {
            let factor = (scale as f64) / 100.0;
            format!(
                "document.documentElement.style.removeProperty('--base-font-size'); document.documentElement.style.setProperty('--ui-scale', '{factor:.2}');"
            )
        };
        let _ = document::eval(&js);
    }));

    let is_fullscreen = *player.is_fullscreen.read();
    let is_pip = *player.pip_window.read();
    let mut shell_class = String::from("app-shell");
    if is_light {
        shell_class.push_str(" theme-light");
    }
    if is_fullscreen {
        shell_class.push_str(" native-fullscreen");
    }
    if is_pip {
        shell_class.push_str(" pip-window");
    }
    if *native_glass.read() {
        shell_class.push_str(" native-glass");
    }
    let cur_route = nav.current();
    let has_active = use_memo(move || player.active.read().is_some());
    let has_mini = has_active()
        && !matches!(cur_route, Route::Shorts { .. })
        && (!matches!(cur_route, Route::Watch { .. }) || *player.force_mini.read());
    if matches!(cur_route, Route::Shorts { .. }) {
        shell_class.push_str(" route-shorts");
    }
    if has_mini {
        shell_class.push_str(" has-mini-player");
    }
    let body_class = if *nav.sidebar_collapsed.read() {
        "shell-body sidebar-is-collapsed"
    } else {
        "shell-body"
    };
    let cap_font = settings_render.caption_font_size;
    let cap_op = (settings_render.caption_bg_opacity as f64) / 100.0;
    let shell_style = format!("--cap-font-size: {cap_font}%; --cap-bg-opacity: {cap_op:.2};");

    rsx! {
        div { class: "{shell_class}", style: "{shell_style}",
            ui::shell::TopBar {}
            div { class: "{body_class}",
                ui::shell::Sidebar {}
                main { class: "main-scroll", id: "yt-main-scroll",
                    ui::update_banner::UpdateBanner {}
                    ui::pages::RouteView {}
                }
            }
            ui::shell::MobileNav {}
            ui::player::PersistentPlayer {}
            ui::queue::QueueDrawer {}
            ui::auth_modal::AuthModal {}
            ui::toast::GlobalToast {}
        }
    }
}
