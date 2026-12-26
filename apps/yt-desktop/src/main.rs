#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod actions;
mod i18n;
mod icons;
mod image_cache;
mod platform;
mod player;
mod state;
mod theme;
mod ui;

use crate::i18n::tr;
use crate::image_cache::ImageCache;
use crate::platform::{DesktopTray, TrayAction};
use crate::player::PlayerController;
use crate::state::{
    AppEvent, AppServices, AuthState, NavState, QueueState, UpdateState, session_caption_cookie,
};
use crate::ui::UiRoot;
use crate::ui::shared::UiEnv;
use eframe::egui;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};
use tracing_subscriber::filter::Targets;
use tracing_subscriber::prelude::*;
use yt_core::YtClient;
use yt_proxy::StreamProxy;
use yt_services::{InstalledAction, ServicesClient, UpdateCheckOutcome};
use yt_store::downloads::{DownloadJobSnapshot, DownloadManager};
use yt_store::{Settings, Store, UploadJobSnapshot, UploadManager};

struct BootContext {
    store: Arc<Store>,
    yt: YtClient,
    proxy: Arc<StreamProxy>,
    services: ServicesClient,
    downloads: Arc<DownloadManager>,
    uploads: Arc<UploadManager>,
    rt: Arc<tokio::runtime::Runtime>,
    initial_settings: Settings,
    startup_warning: Option<&'static str>,
}

type WindowGeom = (bool, Option<(u32, u32)>, Option<(i32, i32)>);

struct YouTubeDesktopApp {
    svc: AppServices,
    rx: Receiver<AppEvent>,
    settings: Settings,
    nav: NavState,
    auth: AuthState,
    update: UpdateState,
    queue: QueueState,
    player: PlayerController,
    images: ImageCache,
    ui_root: UiRoot,
    downloads: Vec<DownloadJobSnapshot>,
    uploads: Vec<UploadJobSnapshot>,
    tray: Option<DesktopTray>,
    win32_hwnd: Option<isize>,
    last_applied_theme: (bool, u16),
    last_title: String,
    last_route: state::Route,
    last_geom: WindowGeom,
    geom_dirty_since: Option<Instant>,
    pending_memory_trim_at: Option<Instant>,
    hidden_in_tray: bool,
    force_quit: bool,
}

impl YouTubeDesktopApp {
    fn new(cc: &eframe::CreationContext<'_>, boot: BootContext) -> Self {
        theme::install_fonts(&cc.egui_ctx);
        let is_light = boot.initial_settings.theme == "light";
        theme::apply_theme(&cc.egui_ctx, is_light, boot.initial_settings.ui_scale);
        let win32_hwnd = platform::extract_win32_hwnd(cc);
        platform::apply_window_theme(cc, is_light);

        let (tx, rx) = mpsc::channel();
        let (net_tx, _) = tokio::sync::watch::channel(0u64);
        let svc = AppServices {
            store: boot.store.clone(),
            yt: boot.yt.clone(),
            proxy: boot.proxy.clone(),
            services: boot.services.clone(),
            downloads: boot.downloads.clone(),
            uploads: boot.uploads.clone(),
            rt: boot.rt.clone(),
            network_gen: Arc::new(net_tx),
            feed_snapshots: Arc::new(parking_lot::Mutex::new(HashMap::new())),
            tx,
            egui_ctx: Arc::new(parking_lot::Mutex::new(cc.egui_ctx.clone())),
        };

        let images = ImageCache::new(boot.yt.http_client(), boot.rt.clone());
        let mut nav = NavState::new();
        if let Some(warn_key) = boot.startup_warning {
            let msg = tr(&boot.initial_settings.ui_language, warn_key).to_string();
            nav.show_toast(msg, true);
        }

        let auth = AuthState::from_client(&boot.yt, &boot.store, boot.uploads.active_count());
        let queue = QueueState {
            theater: boot.initial_settings.theater_mode,
            ..Default::default()
        };

        let player = PlayerController::new(cc, &boot.initial_settings);
        let downloads = boot.downloads.snapshot();
        let uploads = boot.uploads.snapshot();

        let tray = DesktopTray::create(
            icons::build_app_icon_rgba(32),
            32,
            tr(&boot.initial_settings.ui_language, "Show"),
            tr(&boot.initial_settings.ui_language, "Quit"),
        );

        actions::spawn_background_loops(svc.clone());

        let init_geom = (
            boot.initial_settings.window_maximized,
            Some((
                boot.initial_settings.window_width,
                boot.initial_settings.window_height,
            )),
            boot.initial_settings
                .window_x
                .zip(boot.initial_settings.window_y),
        );

        Self {
            svc,
            rx,
            last_applied_theme: (is_light, boot.initial_settings.ui_scale),
            settings: boot.initial_settings,
            nav,
            auth,
            update: UpdateState::default(),
            queue,
            player,
            images,
            ui_root: UiRoot::new(),
            downloads,
            uploads,
            tray,
            win32_hwnd,
            last_title: "YouTubeRust".to_string(),
            last_route: state::Route::Home,
            last_geom: init_geom,
            geom_dirty_since: None,
            pending_memory_trim_at: Some(Instant::now() + Duration::from_secs(3)),
            hidden_in_tray: false,
            force_quit: false,
        }
    }

    fn drain_events(&mut self, ctx: &egui::Context) {
        while let Ok(ev) = self.rx.try_recv() {
            let mut slot = Some(ev);
            self.player.handle_event(
                &mut slot,
                &self.svc,
                &mut self.settings,
                &mut self.nav,
                &self.auth,
                &mut self.queue,
            );
            let Some(ev) = slot else {
                continue;
            };
            match ev {
                AppEvent::Toast { text, is_error } => {
                    self.nav.show_toast(text, is_error);
                }
                AppEvent::Navigate(route) => {
                    self.nav.navigate(route);
                }
                AppEvent::AuthSwapped {
                    account_id,
                    clear_feed,
                } => {
                    tracing::debug!(?account_id, clear_feed, "auth swapped");
                    self.auth.sync_from_client(&self.svc.yt, &self.svc.store);
                    self.auth.clear_cloud_data();
                    self.svc.sync_caption_cookie();
                    if clear_feed {
                        self.svc.clear_feed_snapshots();
                        self.nav.bump_home_refresh();
                    }
                    self.nav.bump_subs();
                    self.nav.bump_playlists();
                    if self.auth.signed_in {
                        actions::refresh_all_cloud_lists(&self.svc);
                    }
                }
                AppEvent::AuthRefreshed => {
                    self.auth.sync_from_client(&self.svc.yt, &self.svc.store);
                    self.svc.sync_caption_cookie();
                }
                AppEvent::CloudSubscriptions(subs) => {
                    self.auth.cloud_subscriptions = subs;
                    self.nav.bump_subs();
                }
                AppEvent::CloudPlaylists { owned, saved } => {
                    self.auth.cloud_owned_playlists = owned;
                    self.auth.cloud_saved_playlists = saved;
                    self.nav.bump_playlists();
                }
                AppEvent::CloudSearchHistory(hist) => {
                    self.auth.cloud_search_history = hist;
                }
                AppEvent::UnseenNotifs(count) => {
                    self.auth.unseen_notifs = count;
                }
                AppEvent::ActiveUploads(count) => {
                    self.auth.active_uploads = count;
                }
                AppEvent::DownloadsChanged(list) => {
                    self.downloads = list;
                }
                AppEvent::UploadsChanged(list) => {
                    self.auth.active_uploads = list.iter().filter(|j| j.status.is_active()).count();
                    self.uploads = list;
                }
                AppEvent::SettingsChanged(new_settings) => {
                    let http_changed = new_settings.proxy != self.settings.proxy
                        || new_settings.ipv4_only != self.settings.ipv4_only;
                    self.settings = new_settings;
                    if http_changed {
                        self.images.update_http_client(self.svc.yt.http_client());
                    }
                }
                AppEvent::UpdateCheckResult(res) => {
                    self.update.checking = false;
                    self.update.last_checked_unix = Some(yt_core::json::now_unix());
                    match res {
                        Ok(UpdateCheckOutcome::UpdateAvailable(rel)) => {
                            let skipped = self
                                .settings
                                .skipped_update_version
                                .as_deref()
                                .is_some_and(|s| s == rel.version || s == rel.tag_name);
                            self.update.available = Some(rel);
                            self.update.error = None;
                            self.update.status = None;
                            if !skipped {
                                self.update.dismissed = false;
                            }
                        }
                        Ok(UpdateCheckOutcome::UpToDate { .. }) => {
                            self.update.available = None;
                            self.update.error = None;
                            self.update.status =
                                Some(tr(&self.settings.ui_language, "Up to date").to_string());
                        }
                        Err(e) => {
                            self.update.error = Some(e);
                        }
                    }
                }
                AppEvent::UpdateProgress(p) => {
                    self.update.downloading = true;
                    self.update.progress = Some(p);
                }
                AppEvent::UpdateInstallDone(res) => {
                    self.update.downloading = false;
                    match res {
                        Ok(InstalledAction::WindowsSwapScheduled { .. })
                        | Ok(InstalledAction::LinuxReplacedRestart) => {
                            self.force_quit = true;
                            self.svc.store.checkpoint_wal();
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                        Ok(InstalledAction::DownloadedFile {
                            path,
                            open_with_os,
                            ..
                        }) => {
                            self.update.status = Some(format!("{}", path.display()));
                            if open_with_os {
                                platform::open_path_in_file_manager(&path);
                            }
                        }
                        Err(e) => {
                            self.update.error = Some(e.clone());
                            self.nav.show_toast(e, true);
                        }
                    }
                }
                AppEvent::Custom(boxed) => {
                    let palette = theme::palette(self.settings.theme == "light");
                    let mut env = UiEnv {
                        svc: &self.svc,
                        settings: &mut self.settings,
                        nav: &mut self.nav,
                        auth: &mut self.auth,
                        update: &mut self.update,
                        queue: &mut self.queue,
                        player: &mut self.player,
                        images: &self.images,
                        palette,
                        downloads: &self.downloads,
                        uploads: &self.uploads,
                    };
                    self.ui_root.handle_custom_event(boxed.as_ref(), &mut env);
                }
                AppEvent::StreamsLoaded { .. }
                | AppEvent::WatchLoaded { .. }
                | AppEvent::SponsorSegmentsLoaded { .. }
                | AppEvent::RydLoaded { .. }
                | AppEvent::FallbackStreamsLoaded { .. } => {}
            }
        }
    }

    fn sync_theme_and_window(&mut self, ctx: &egui::Context) {
        let is_light = self.settings.theme == "light";
        let desired = (is_light, self.settings.ui_scale);
        if desired != self.last_applied_theme {
            theme::apply_theme(ctx, is_light, self.settings.ui_scale);
            let win_theme = if is_light {
                egui::SystemTheme::Light
            } else {
                egui::SystemTheme::Dark
            };
            ctx.send_viewport_cmd(egui::ViewportCommand::SetTheme(win_theme));
            if let Some(hwnd) = self.win32_hwnd {
                platform::apply_win32_titlebar_theme(hwnd, is_light);
            }
            self.last_applied_theme = desired;
        }

        let title_prefix = self
            .queue
            .active
            .as_ref()
            .map(|a| {
                a.watch
                    .as_deref()
                    .map(|w| w.title.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(a.video.title.as_str())
            })
            .filter(|s| !s.is_empty());
        let title_matches = match title_prefix {
            Some(t) => self.last_title.strip_suffix(" - YouTubeRust") == Some(t),
            None => self.last_title == "YouTubeRust",
        };
        if !title_matches {
            let desired_title = match title_prefix {
                Some(t) => format!("{t} - YouTubeRust"),
                None => "YouTubeRust".to_string(),
            };
            self.last_title = desired_title.clone();
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(desired_title));
        }

        if !self.queue.is_fullscreen && !self.queue.pip_window && !self.hidden_in_tray {
            let (maximized, inner, outer) = ctx.input(|i| {
                let vp = i.viewport();
                (
                    vp.maximized.unwrap_or(false),
                    vp.inner_rect.map(|r| {
                        (
                            r.width().round().max(0.0) as u32,
                            r.height().round().max(0.0) as u32,
                        )
                    }),
                    vp.outer_rect.map(|r| {
                        (r.min.x.round() as i32, r.min.y.round() as i32)
                    }),
                )
            });
            let cur = (maximized, inner, outer);
            if cur != self.last_geom {
                self.last_geom = cur;
                self.geom_dirty_since = Some(Instant::now());
            }
            if let Some(since) = self.geom_dirty_since
                && since.elapsed() >= Duration::from_millis(350)
            {
                self.geom_dirty_since = None;
                let (m, sz, pos) = self.last_geom;
                let store = self.svc.store.clone();
                self.svc.rt.spawn_blocking(move || {
                    platform::persist_window_geometry(&store, m, sz, pos);
                });
            }
        }
    }

    fn poll_tray_and_close(&mut self, ctx: &egui::Context) {
        if let Some(tray) = &self.tray {
            while let Some(action) = tray.poll_action() {
                match action {
                    TrayAction::Show => {
                        self.hidden_in_tray = false;
                        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                        ctx.request_repaint();
                    }
                    TrayAction::Quit => {
                        self.force_quit = true;
                        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        ctx.request_repaint();
                    }
                }
            }
        }

        if self.hidden_in_tray {
            ctx.request_repaint_after(Duration::from_millis(250));
        }

        let close_req = ctx.input(|i| i.viewport().close_requested());
        if close_req && !self.force_quit && self.settings.minimize_to_tray && self.tray.is_some() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            self.hidden_in_tray = true;
            self.images.clear();
            platform::trim_process_memory();
        }

        if *self.nav.current() != self.last_route {
            self.last_route = self.nav.current().clone();
            self.images.trim_to_budget(6 * 1024 * 1024);
            self.pending_memory_trim_at = Some(Instant::now() + Duration::from_secs(2));
        }
        if let Some(trim_at) = self.pending_memory_trim_at
            && Instant::now() >= trim_at
        {
            self.pending_memory_trim_at = None;
            platform::trim_heap_memory();
        }
    }
}

impl eframe::App for YouTubeDesktopApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let _rt_guard = self.svc.rt.enter();
        self.images.drain_ready(ctx);
        self.poll_tray_and_close(ctx);
        self.drain_events(ctx);
        self.nav.tick_toast();
        let minimized = ctx.input(|i| i.viewport().minimized.unwrap_or(false));
        let occluded = self.hidden_in_tray || minimized;
        self.player.set_video_visible(
            !occluded && !self.queue.audio_only && self.queue.active.is_some(),
        );
        self.player.tick(
            ctx,
            &self.svc,
            &mut self.settings,
            &mut self.nav,
            &self.auth,
            &mut self.queue,
        );
        self.sync_theme_and_window(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let _rt_guard = self.svc.rt.enter();
        let minimized = ui.ctx().input(|i| i.viewport().minimized.unwrap_or(false));
        let occluded = self.hidden_in_tray || minimized;
        let video_hidden = occluded || self.queue.audio_only || self.queue.active.is_none();
        self.player
            .flush_deferred_memory_tasks(ui, video_hidden, platform::trim_process_memory);
        if occluded {
            return;
        }
        let palette = theme::palette(self.settings.theme == "light");
        let mut env = UiEnv {
            svc: &self.svc,
            settings: &mut self.settings,
            nav: &mut self.nav,
            auth: &mut self.auth,
            update: &mut self.update,
            queue: &mut self.queue,
            player: &mut self.player,
            images: &self.images,
            palette,
            downloads: &self.downloads,
            uploads: &self.uploads,
        };
        self.ui_root.show(ui, frame, &mut env);
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        let pal = theme::palette(self.settings.theme == "light");
        pal.bg_canvas.to_normalized_gamma_f32()
    }

    fn on_exit(&mut self, gl: Option<&eframe::glow::Context>) {
        self.player.shutdown(gl);
        let (m, sz, pos) = self.last_geom;
        platform::persist_window_geometry(&self.svc.store, m, sz, pos);
        self.svc.store.checkpoint_wal();
    }
}

fn boot_services() -> Result<BootContext, String> {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let _ = std::env::set_current_dir(dir);
    }

    let targets = std::env::var("RUST_LOG")
        .ok()
        .and_then(|s| s.parse::<Targets>().ok())
        .unwrap_or_else(|| {
            "info,winit=warn,eframe=warn,egui_glow=warn"
                .parse::<Targets>()
                .unwrap_or_default()
        });
    let _ = tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer().with_ansi(false))
        .with(targets)
        .try_init();

    let rt = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .max_blocking_threads(4)
            .thread_keep_alive(Duration::from_secs(3))
            .enable_all()
            .build()
            .map_err(|e| format!("failed to build Tokio runtime: {e}"))?,
    );

    let data_dir = Store::default_desktop_dir();
    let store = Store::open(data_dir).map_err(|e| format!("failed to open store: {e}"))?;
    let initial_settings = (*store.settings_snapshot()).clone();

    let mut startup_warning: Option<&'static str> = None;
    let cfg = yt_store::settings_to_client_config(&initial_settings);
    let yt = match YtClient::new(cfg.clone()) {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!("invalid proxy config at startup, falling back to direct: {e}");
            startup_warning = Some("Invalid proxy configuration");
            let mut fallback_cfg = cfg;
            fallback_cfg.proxy_url = None;
            YtClient::new(fallback_cfg)
                .map_err(|e2| format!("failed to initialize YouTube client: {e2}"))?
        }
    };

    // Restore saved accounts vault and Studio OAuth session.
    let vault = store.accounts_vault_load();
    if let Some(active_id) = vault.active_id.as_deref()
        && let Some(acc) = vault.accounts.iter().find(|a| a.id == active_id)
    {
        yt.swap_account_session(Some(acc.session.clone()), acc.studio_oauth.clone());
    } else if let Some(studio_oauth) = store.studio_oauth_load() {
        yt.load_studio_oauth(Some(studio_oauth));
    }

    if let Some(raw_sts) = store.kv_get("sts_cache_v1")
        && let Some((sts_s, ts_s)) = raw_sts.split_once(':')
        && let (Ok(sts), Ok(ts)) = (sts_s.parse::<u64>(), ts_s.parse::<u64>())
    {
        yt.seed_signature_timestamp(sts, ts);
    }

    let proxy = rt
        .block_on(StreamProxy::start_with_assets(
            yt.stream_http_clients(),
            b"",
            b"",
        ))
        .map_err(|e| format!("failed to start stream proxy: {e}"))?;
    proxy.set_caption_cookie(session_caption_cookie(&yt));

    let services = ServicesClient::new(yt.http_client());
    let downloads = {
        let _g = rt.enter();
        DownloadManager::new(store.clone(), yt.clone())
    };
    let uploads = {
        let _g = rt.enter();
        UploadManager::new(store.clone(), yt.clone())
    };

    Ok(BootContext {
        store,
        yt,
        proxy,
        services,
        downloads,
        uploads,
        rt,
        initial_settings,
        startup_warning,
    })
}

fn main() -> eframe::Result {
    let boot = match boot_services() {
        Ok(b) => b,
        Err(e) => {
            eprintln!("YouTubeRust startup error: {e}");
            std::process::exit(1);
        }
    };

    let width = boot.initial_settings.window_width.clamp(640, 7680) as f32;
    let height = boot.initial_settings.window_height.clamp(480, 4320) as f32;
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("YouTubeRust")
        .with_app_id("dev.youtuberust.app")
        .with_inner_size([width, height])
        .with_min_inner_size([640.0, 480.0])
        .with_maximized(boot.initial_settings.window_maximized)
        .with_icon(Arc::new(egui::IconData {
            rgba: icons::build_app_icon_rgba(64),
            width: 64,
            height: 64,
        }));

    if let (Some(x), Some(y)) = (
        boot.initial_settings.window_x,
        boot.initial_settings.window_y,
    ) && (-2000..=10000).contains(&x)
        && (-2000..=10000).contains(&y)
    {
        viewport = viewport.with_position([x as f32, y as f32]);
    }

    let options = eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Glow,
        multisampling: 0,
        depth_buffer: 0,
        stencil_buffer: 0,
        ..Default::default()
    };

    eframe::run_native(
        "YouTubeRust",
        options,
        Box::new(move |cc| Ok(Box::new(YouTubeDesktopApp::new(cc, boot)))),
    )
}
