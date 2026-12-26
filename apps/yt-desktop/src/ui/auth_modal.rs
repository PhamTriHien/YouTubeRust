use crate::icons::{Icon, draw_icon, icon_button};
use crate::state::{AppEvent, AuthModalMode};
use crate::theme::Palette;
use crate::ui::shared::{self, UiEnv};
use eframe::egui::{
    self, Align, CornerRadius, CursorIcon, Id, Layout, Margin, RichText, ScrollArea, Sense, Stroke,
    StrokeKind, TextEdit, Vec2, vec2,
};
use std::any::Any;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use yt_core::{AuthSession, DeviceCode, DevicePollResult};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum AuthTab {
    #[default]
    Browser,
    TvCode,
    Cookies,
}

enum AuthModalEvent {
    Completed {
        epoch: u64,
        session: Option<AuthSession>,
    },
    Failed {
        epoch: u64,
        error: String,
    },
    TvCodeReady {
        epoch: u64,
        code: DeviceCode,
        status: String,
    },
    CookieFilePicked {
        epoch: u64,
        add_mode: bool,
        result: Option<Result<String, String>>,
    },
}

pub struct AuthModalState {
    tab: AuthTab,
    was_open: bool,
    detected_browser: Option<String>,
    cancel_flag: Option<Arc<AtomicBool>>,
    epoch: u64,
    busy: bool,
    loading_code: bool,
    picking_file: bool,
    status: Option<String>,
    error: Option<String>,
    device_code: Option<DeviceCode>,
    copied_until: Option<Instant>,
    cookie_input: String,
}

impl Default for AuthModalState {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for AuthModalState {
    fn drop(&mut self) {
        if let Some(flag) = self.cancel_flag.take() {
            flag.store(true, Ordering::SeqCst);
        }
    }
}

impl AuthModalState {
    pub fn new() -> Self {
        Self {
            tab: AuthTab::Browser,
            was_open: false,
            detected_browser: None,
            cancel_flag: None,
            epoch: 0,
            busy: false,
            loading_code: false,
            picking_file: false,
            status: None,
            error: None,
            device_code: None,
            copied_until: None,
            cookie_input: String::new(),
        }
    }

    pub fn cancel_inflight(&mut self) {
        if let Some(flag) = self.cancel_flag.take() {
            flag.store(true, Ordering::SeqCst);
        }
        self.epoch = self.epoch.wrapping_add(1);
        self.busy = false;
        self.loading_code = false;
        self.picking_file = false;
        self.device_code = None;
        self.status = None;
    }

    pub fn handle_custom_event(&mut self, ev: &dyn Any, env: &mut UiEnv<'_>) -> bool {
        let Some(auth_ev) = ev.downcast_ref::<AuthModalEvent>() else {
            return false;
        };
        match auth_ev {
            AuthModalEvent::Completed { epoch, session } => {
                if *epoch != self.epoch {
                    return true;
                }
                self.cancel_flag = None;
                self.busy = false;
                self.loading_code = false;
                self.picking_file = false;
                self.device_code = None;
                self.status = None;
                self.error = None;
                self.cookie_input.clear();
                self.was_open = false;
                env.auth.show_modal = false;
                env.auth.modal_mode = AuthModalMode::AddAccount;

                if let Some(sess) = session.clone() {
                    crate::actions::activate_new_account(env.svc, sess, None, false);
                    return true;
                }

                env.svc.yt.clear_stream_cache();
                env.svc.sync_caption_cookie();
                env.auth.sync_from_client(&env.svc.yt, &env.svc.store);
                let svc = env.svc.clone();
                let expected_gen = svc.yt.auth_generation();
                svc.rt.clone().spawn(async move {
                    if svc.yt.has_web_auth()
                        && let Ok(cnt) = svc.yt.unseen_notification_count().await
                        && svc.yt.auth_generation() == expected_gen
                    {
                        svc.emit(AppEvent::UnseenNotifs(cnt));
                    }
                });
                if env.svc.yt.is_signed_in() {
                    crate::actions::refresh_all_cloud_lists(env.svc);
                }
            }
            AuthModalEvent::Failed { epoch, error } => {
                if *epoch != self.epoch {
                    return true;
                }
                self.cancel_flag = None;
                self.busy = false;
                self.loading_code = false;
                self.picking_file = false;
                self.device_code = None;
                self.status = None;
                self.error = Some(error.clone());
            }
            AuthModalEvent::TvCodeReady {
                epoch,
                code,
                status,
            } => {
                if *epoch != self.epoch {
                    return true;
                }
                self.loading_code = false;
                self.device_code = Some(code.clone());
                self.status = Some(status.clone());
            }
            AuthModalEvent::CookieFilePicked {
                epoch,
                add_mode,
                result,
            } => {
                if *epoch != self.epoch {
                    return true;
                }
                self.picking_file = false;
                match result {
                    None => {}
                    Some(Err(err)) => {
                        self.error = Some(err.clone());
                    }
                    Some(Ok(text)) => {
                        self.start_cookies_txt_connect(env, *add_mode, text.clone());
                    }
                }
            }
        }
        true
    }

    pub fn show(&mut self, ctx: &egui::Context, env: &mut UiEnv<'_>) {
        if !env.auth.show_modal {
            if self.was_open {
                self.cancel_inflight();
                self.was_open = false;
            }
            return;
        }

        let add_mode =
            matches!(env.auth.modal_mode, AuthModalMode::AddAccount) || !env.auth.signed_in;

        if !self.was_open {
            self.was_open = true;
            self.tab = default_tab(add_mode, env.auth.has_web, env.auth.has_tv);
            self.error = None;
            self.status = None;
            self.device_code = None;
            self.copied_until = None;
            self.detected_browser = yt_core::detected_browser_name();
            let data_dir = env.svc.store.data_dir().to_path_buf();
            env.svc
                .rt
                .spawn_blocking(move || cleanup_stale_browser_profiles(&data_dir));
        }

        if let Some(until) = self.copied_until {
            if Instant::now() >= until {
                self.copied_until = None;
            } else {
                ctx.request_repaint_after(Duration::from_millis(120));
            }
        }

        let palette = env.palette;
        let modal_w = (ctx.content_rect().width() - 32.0).clamp(300.0, 460.0);
        let heading = if add_mode && env.auth.signed_in {
            env.tr("Add account")
        } else {
            env.tr("Sign in to YouTube")
        };

        let mut close_clicked = false;
        let frame = egui::Frame::new()
            .fill(palette.bg_elevated)
            .stroke(Stroke::new(1.0, palette.border))
            .corner_radius(CornerRadius::same(14))
            .inner_margin(Margin::same(18))
            .shadow(ctx.global_style().visuals.window_shadow);

        let modal_resp = egui::Modal::new(Id::unique("yt_auth_modal"))
            .backdrop_color(palette.overlay_scrim)
            .frame(frame)
            .show(ctx, |ui| {
                ui.set_width(modal_w);
                ui.spacing_mut().item_spacing.y = 12.0;

                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(heading)
                            .size(18.0)
                            .strong()
                            .color(palette.text_primary),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if icon_button(
                            ui,
                            Icon::Close,
                            16.0,
                            palette.text_secondary,
                            env.tr("Close"),
                        )
                        .clicked()
                        {
                            close_clicked = true;
                        }
                    });
                });

                ui.add_enabled_ui(!self.busy && !self.picking_file, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if auth_tab_chip(
                            ui,
                            env.tr("Browser"),
                            self.tab == AuthTab::Browser,
                            !add_mode && env.auth.has_web,
                            palette,
                        ) {
                            self.error = None;
                            self.tab = AuthTab::Browser;
                        }
                        if auth_tab_chip(
                            ui,
                            env.tr("TV Code"),
                            self.tab == AuthTab::TvCode,
                            !add_mode && env.auth.has_tv,
                            palette,
                        ) {
                            self.error = None;
                            self.tab = AuthTab::TvCode;
                        }
                        if auth_tab_chip(
                            ui,
                            env.tr("Cookies"),
                            self.tab == AuthTab::Cookies,
                            !add_mode && env.auth.has_web,
                            palette,
                        ) {
                            self.error = None;
                            self.tab = AuthTab::Cookies;
                        }
                    });
                });

                if let Some(err) = self.error.clone() {
                    let _ = shared::error_banner(ui, &err, None, palette);
                }

                match self.tab {
                    AuthTab::Browser => self.render_browser_tab(ui, env, add_mode, palette),
                    AuthTab::TvCode => self.render_tv_tab(ui, ctx, env, add_mode, palette),
                    AuthTab::Cookies => self.render_cookies_tab(ui, env, add_mode, palette),
                }
            });

        if close_clicked || (modal_resp.should_close() && !self.busy && !self.picking_file) {
            self.cancel_inflight();
            self.error = None;
            self.was_open = false;
            env.auth.show_modal = false;
            env.auth.modal_mode = AuthModalMode::AddAccount;
        }
    }

    fn render_browser_tab(
        &mut self,
        ui: &mut egui::Ui,
        env: &mut UiEnv<'_>,
        add_mode: bool,
        palette: Palette,
    ) {
        let info_text = if self.detected_browser.is_none() {
            env.tr("No supported browser detected on this device. Try TV Code or Cookies instead.")
        } else {
            env.tr("A browser window will open so you can sign in to your Google account.")
        };
        ui.label(
            RichText::new(info_text)
                .size(13.0)
                .color(palette.text_secondary),
        );

        if self.busy {
            shared::surface_frame(palette).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 3.0;
                        ui.label(
                            RichText::new(env.tr("Waiting for browser sign-in..."))
                                .size(13.5)
                                .strong()
                                .color(palette.text_primary),
                        );
                        ui.label(
                            RichText::new(
                                env.tr("Finish signing in inside the opened browser window."),
                            )
                            .size(12.5)
                            .color(palette.text_secondary),
                        );
                    });
                });
            });

            if shared::secondary_button(ui, env.tr("Cancel"), palette).clicked() {
                self.cancel_inflight();
            }
            return;
        }

        let button_label = match &self.detected_browser {
            Some(name) => format!("{} {name}", env.tr("Sign in with")),
            None => env.tr("Sign in with Chrome / Edge").to_string(),
        };

        let clicked = ui
            .add_enabled_ui(self.detected_browser.is_some(), |ui| {
                shared::primary_button(ui, &button_label, palette).clicked()
            })
            .inner;

        if clicked {
            self.start_browser_sign_in(env, add_mode);
        }
    }

    fn start_browser_sign_in(&mut self, env: &UiEnv<'_>, add_mode: bool) {
        self.cancel_inflight();
        let flag = Arc::new(AtomicBool::new(false));
        self.cancel_flag = Some(Arc::clone(&flag));
        self.busy = true;
        self.error = None;
        let epoch = self.epoch;
        let svc = env.svc.clone();
        let target_yt = if add_mode {
            svc.yt.detached_client()
        } else {
            svc.yt.clone()
        };
        let profile_dir = ephemeral_browser_profile_dir(svc.store.data_dir());

        svc.rt.clone().spawn(async move {
            let res = target_yt
                .browser_sign_in(profile_dir.clone(), Arc::clone(&flag))
                .await;
            let _ = std::fs::remove_dir_all(&profile_dir);
            if flag.load(Ordering::SeqCst) {
                return;
            }
            match res {
                Ok(_) => {
                    let session = add_mode.then(|| target_yt.auth_session());
                    svc.emit(AppEvent::Custom(Box::new(AuthModalEvent::Completed {
                        epoch,
                        session,
                    })));
                }
                Err(err) => {
                    svc.emit(AppEvent::Custom(Box::new(AuthModalEvent::Failed {
                        epoch,
                        error: err.to_string(),
                    })));
                }
            }
        });
    }

    fn render_tv_tab(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        env: &mut UiEnv<'_>,
        add_mode: bool,
        palette: Palette,
    ) {
        ui.label(
            RichText::new(env.tr("Link your account using a one-time code on any device."))
                .size(13.0)
                .color(palette.text_secondary),
        );
        ui.label(
            RichText::new(env.tr(
                "Supports feeds, likes, subscriptions, and watch history. Browser or Cookies sign-in is required for comments, playlists, notifications, and channel switching.",
            ))
            .size(12.0)
            .color(palette.text_muted),
        );

        if let Some(dc) = self.device_code.clone() {
            let ver_url = if dc.verification_url.trim().is_empty() {
                "https://www.google.com/device".to_string()
            } else {
                dc.verification_url.clone()
            };
            let copied = self
                .copied_until
                .is_some_and(|until| Instant::now() < until);

            shared::surface_frame(palette).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.vertical_centered(|ui| {
                    ui.spacing_mut().item_spacing.y = 8.0;
                    ui.label(
                        RichText::new(env.tr("Visit this link and enter the code:"))
                            .size(12.5)
                            .color(palette.text_secondary),
                    );
                    let link_resp = ui
                        .add(
                            egui::Label::new(
                                RichText::new(&ver_url)
                                    .size(13.5)
                                    .strong()
                                    .underline()
                                    .color(palette.accent_blue),
                            )
                            .sense(Sense::click()),
                        )
                        .on_hover_cursor(CursorIcon::PointingHand);
                    if link_resp.clicked() {
                        crate::platform::open_external_url(&ver_url);
                    }

                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(&dc.user_code)
                            .monospace()
                            .size(28.0)
                            .strong()
                            .color(palette.text_primary),
                    );
                    ui.add_space(4.0);

                    ui.horizontal(|ui| {
                        let copy_lbl = if copied {
                            env.tr("Copied")
                        } else {
                            env.tr("Copy code")
                        };
                        if shared::primary_button(ui, copy_lbl, palette).clicked() {
                            ctx.copy_text(dc.user_code.clone());
                            self.copied_until = Some(Instant::now() + Duration::from_millis(1500));
                        }
                        if shared::secondary_button(ui, env.tr("Cancel"), palette).clicked() {
                            self.cancel_inflight();
                        }
                    });

                    if let Some(st) = &self.status {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(RichText::new(st).size(12.0).color(palette.text_secondary));
                        });
                    }
                });
            });
            return;
        }

        let btn_label = if self.loading_code {
            env.tr("Requesting code...")
        } else {
            env.tr("Get Sign-In Code")
        };
        let clicked = ui
            .add_enabled_ui(!self.busy && !self.loading_code, |ui| {
                shared::primary_button(ui, btn_label, palette).clicked()
            })
            .inner;

        if clicked {
            self.start_tv_code_auth(env, add_mode);
        }
    }

    fn start_tv_code_auth(&mut self, env: &UiEnv<'_>, add_mode: bool) {
        self.cancel_inflight();
        let flag = Arc::new(AtomicBool::new(false));
        self.cancel_flag = Some(Arc::clone(&flag));
        self.busy = true;
        self.loading_code = true;
        self.error = None;
        self.device_code = None;
        self.status = None;
        let epoch = self.epoch;
        let svc = env.svc.clone();
        let lang = env.lang().to_string();
        let target_yt = if add_mode {
            svc.yt.detached_client()
        } else {
            svc.yt.clone()
        };

        svc.rt.clone().spawn(async move {
            let dc = match target_yt.start_tv_device_auth().await {
                Ok(dc) => dc,
                Err(err) => {
                    if !flag.load(Ordering::SeqCst) {
                        svc.emit(AppEvent::Custom(Box::new(AuthModalEvent::Failed {
                            epoch,
                            error: err.to_string(),
                        })));
                    }
                    return;
                }
            };
            if flag.load(Ordering::SeqCst) {
                return;
            }
            let mut wait_secs = dc.interval.max(3);
            let max_wait = Duration::from_secs(dc.expires_in.max(60));
            let wait_msg = crate::i18n::tr(&lang, "Waiting for approval...").to_string();
            svc.emit(AppEvent::Custom(Box::new(AuthModalEvent::TvCodeReady {
                epoch,
                code: dc.clone(),
                status: wait_msg,
            })));

            let started = Instant::now();
            loop {
                if !sleep_cancellable(Duration::from_secs(wait_secs), &flag).await {
                    break;
                }
                if started.elapsed() >= max_wait {
                    svc.emit(AppEvent::Custom(Box::new(AuthModalEvent::Failed {
                        epoch,
                        error: crate::i18n::tr(&lang, "The code expired. Try again.").to_string(),
                    })));
                    break;
                }
                match target_yt
                    .poll_tv_device_auth_with_cancel(&dc, Some(&flag))
                    .await
                {
                    Ok(DevicePollResult::Pending) => {}
                    Ok(DevicePollResult::SlowDown) => {
                        wait_secs = wait_secs.saturating_add(2);
                    }
                    Ok(DevicePollResult::Done(_)) => {
                        if !flag.load(Ordering::SeqCst) {
                            let session = add_mode.then(|| target_yt.auth_session());
                            svc.emit(AppEvent::Custom(Box::new(AuthModalEvent::Completed {
                                epoch,
                                session,
                            })));
                        }
                        break;
                    }
                    Err(err) => {
                        if !flag.load(Ordering::SeqCst) {
                            svc.emit(AppEvent::Custom(Box::new(AuthModalEvent::Failed {
                                epoch,
                                error: err.to_string(),
                            })));
                        }
                        break;
                    }
                }
            }
        });
    }

    fn render_cookies_tab(
        &mut self,
        ui: &mut egui::Ui,
        env: &mut UiEnv<'_>,
        add_mode: bool,
        palette: Palette,
    ) {
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 6.0;
            ui.label(
                RichText::new(env.tr("Upload cookies file (.txt)"))
                    .size(13.0)
                    .strong()
                    .color(palette.text_primary),
            );
            let pick_clicked = ui
                .add_enabled_ui(!self.busy && !self.picking_file, |ui| {
                    shared::icon_text_button(
                        ui,
                        Icon::Folder,
                        env.tr("Choose cookies.txt"),
                        false,
                        palette,
                    )
                    .clicked()
                })
                .inner;
            if pick_clicked {
                self.start_cookie_file_picker(env, add_mode);
            }
        });

        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 6.0;
            ui.label(
                RichText::new(env.tr("Or paste cookies"))
                    .size(13.0)
                    .strong()
                    .color(palette.text_primary),
            );
            ScrollArea::vertical()
                .id_salt("auth_cookie_paste_scroll")
                .max_height(130.0)
                .show(ui, |ui| {
                    ui.add(
                        TextEdit::multiline(&mut self.cookie_input)
                            .desired_rows(5)
                            .desired_width(f32::INFINITY)
                            .interactive(!self.busy && !self.picking_file)
                            .hint_text(
                                env.tr("Paste exported cookies.txt contents or Cookie header"),
                            ),
                    );
                });
        });

        ui.horizontal(|ui| {
            let can_submit =
                !self.busy && !self.picking_file && !self.cookie_input.trim().is_empty();
            let lbl = if self.busy {
                env.tr("Connecting...")
            } else {
                env.tr("Connect Cookies")
            };
            let submit_clicked = ui
                .add_enabled_ui(can_submit, |ui| {
                    shared::primary_button(ui, lbl, palette).clicked()
                })
                .inner;
            if submit_clicked {
                let raw = self.cookie_input.trim().to_string();
                self.start_cookie_header_connect(env, add_mode, raw);
            }
            if self.busy && shared::secondary_button(ui, env.tr("Cancel"), palette).clicked() {
                self.cancel_inflight();
            }
        });
    }

    fn start_cookie_file_picker(&mut self, env: &UiEnv<'_>, add_mode: bool) {
        self.picking_file = true;
        self.error = None;
        let epoch = self.epoch;
        let svc = env.svc.clone();
        svc.rt.clone().spawn_blocking(move || {
            let picked = rfd::FileDialog::new()
                .add_filter("Cookies", &["txt"])
                .pick_file();
            let result = picked.map(|path| {
                std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))
            });
            svc.emit(AppEvent::Custom(Box::new(
                AuthModalEvent::CookieFilePicked {
                    epoch,
                    add_mode,
                    result,
                },
            )));
        });
    }

    fn start_cookies_txt_connect(&mut self, env: &UiEnv<'_>, add_mode: bool, text: String) {
        self.cancel_inflight();
        let flag = Arc::new(AtomicBool::new(false));
        self.cancel_flag = Some(Arc::clone(&flag));
        self.busy = true;
        self.error = None;
        let epoch = self.epoch;
        let svc = env.svc.clone();
        let target_yt = if add_mode {
            svc.yt.detached_client()
        } else {
            svc.yt.clone()
        };

        svc.rt.clone().spawn(async move {
            let res = target_yt
                .connect_web_cookies_txt_with_cancel(&text, Some(&flag))
                .await;
            if flag.load(Ordering::SeqCst) {
                return;
            }
            match res {
                Ok(_) => {
                    let session = add_mode.then(|| target_yt.auth_session());
                    svc.emit(AppEvent::Custom(Box::new(AuthModalEvent::Completed {
                        epoch,
                        session,
                    })));
                }
                Err(err) => {
                    svc.emit(AppEvent::Custom(Box::new(AuthModalEvent::Failed {
                        epoch,
                        error: err.to_string(),
                    })));
                }
            }
        });
    }

    fn start_cookie_header_connect(&mut self, env: &UiEnv<'_>, add_mode: bool, raw: String) {
        self.cancel_inflight();
        let flag = Arc::new(AtomicBool::new(false));
        self.cancel_flag = Some(Arc::clone(&flag));
        self.busy = true;
        self.error = None;
        let epoch = self.epoch;
        let svc = env.svc.clone();
        let target_yt = if add_mode {
            svc.yt.detached_client()
        } else {
            svc.yt.clone()
        };

        svc.rt.clone().spawn(async move {
            let res = target_yt
                .connect_web_cookie_header_with_cancel(&raw, Some(&flag))
                .await;
            if flag.load(Ordering::SeqCst) {
                return;
            }
            match res {
                Ok(_) => {
                    let session = add_mode.then(|| target_yt.auth_session());
                    svc.emit(AppEvent::Custom(Box::new(AuthModalEvent::Completed {
                        epoch,
                        session,
                    })));
                }
                Err(err) => {
                    svc.emit(AppEvent::Custom(Box::new(AuthModalEvent::Failed {
                        epoch,
                        error: err.to_string(),
                    })));
                }
            }
        });
    }
}

fn default_tab(add_mode: bool, has_web: bool, has_tv: bool) -> AuthTab {
    if !add_mode && has_web && !has_tv {
        AuthTab::TvCode
    } else {
        AuthTab::Browser
    }
}

fn cleanup_stale_browser_profiles(data_dir: &Path) {
    let Ok(entries) = std::fs::read_dir(data_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if (name_str == "signin-browser" || name_str.starts_with("signin-browser-"))
            && entry.path().is_dir()
        {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

fn ephemeral_browser_profile_dir(data_dir: &Path) -> PathBuf {
    static PROFILE_SEQ: AtomicU64 = AtomicU64::new(0);
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let seq = PROFILE_SEQ.fetch_add(1, Ordering::Relaxed);
    data_dir.join(format!("signin-browser-{ts}-{seq}"))
}

async fn sleep_cancellable(total: Duration, cancel: &AtomicBool) -> bool {
    let deadline = Instant::now() + total;
    loop {
        if cancel.load(Ordering::SeqCst) {
            return false;
        }
        let now = Instant::now();
        if now >= deadline {
            return true;
        }
        let step = (deadline - now).min(Duration::from_millis(200));
        tokio::time::sleep(step).await;
    }
}

fn auth_tab_chip(
    ui: &mut egui::Ui,
    label: &str,
    selected: bool,
    connected: bool,
    palette: Palette,
) -> bool {
    let (fill, fg, stroke) = if selected {
        (palette.text_primary, palette.bg_canvas, Stroke::NONE)
    } else {
        (
            palette.bg_card,
            palette.text_primary,
            Stroke::new(1.0, palette.border),
        )
    };
    let galley =
        ui.painter()
            .layout_no_wrap(label.to_string(), egui::FontId::proportional(12.5), fg);
    let check_w = if connected { 17.0 } else { 0.0 };
    let pad_x = 12.0;
    let total_w = pad_x * 2.0 + galley.size().x + check_w;
    let (rect, resp) = ui.allocate_exact_size(vec2(total_w, 30.0), Sense::click());
    if ui.is_rect_visible(rect) {
        let bg = if resp.hovered() && !selected {
            palette.bg_card_hover
        } else {
            fill
        };
        ui.painter()
            .rect(rect, CornerRadius::same(15), bg, stroke, StrokeKind::Inside);
        let text_pos = egui::pos2(rect.left() + pad_x, rect.center().y - galley.size().y * 0.5);
        ui.painter().galley(text_pos, galley, fg);
        if connected {
            let icon_rect = egui::Rect::from_center_size(
                egui::pos2(rect.right() - pad_x - 6.0, rect.center().y),
                Vec2::splat(13.0),
            );
            let check_color = if selected {
                palette.bg_canvas
            } else {
                palette.success
            };
            draw_icon(ui.painter(), icon_rect, Icon::Check, check_color);
        }
    }
    resp.on_hover_cursor(CursorIcon::PointingHand).clicked()
}
