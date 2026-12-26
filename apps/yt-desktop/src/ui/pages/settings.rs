use crate::actions::{
    check_updates_now, format_progress_text, refresh_all_cloud_lists, saved_account_display,
    sign_out_account, sign_out_all_accounts, switch_to_account, trigger_install_update,
};
use crate::icons::{Icon, draw_icon};
use crate::image_cache::draw_qr_svg;
use crate::platform;
use crate::state::AppEvent;
use crate::theme::{Palette, UI_SCALE_STEPS};
use crate::ui::shared::{self, UiEnv};
use chrono::{DateTime, Local};
use eframe::egui::{
    self, Align, Color32, ComboBox, CornerRadius, CursorIcon, FontId, Frame, Key, Layout, Margin,
    Rect, RichText, ScrollArea, Sense, Slider, Stroke, StrokeKind, TextEdit, Ui, pos2, vec2,
};
use parking_lot::Mutex;
use std::any::Any;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use yt_services::{CURRENT_VERSION, SB_CATEGORIES, format_saved_minutes};
use yt_store::sync::{LanSyncHost, LanSyncInfo, SyncMergeStats, lan_sync_exchange};
use yt_store::{Settings, portability, settings_to_client_config};

const CONTENT_LANGUAGES: &[(&str, &str)] = &[
    ("en", "English"),
    ("vi", "Tiếng Việt"),
    ("ja", "日本語"),
    ("ko", "한국어"),
    ("zh-CN", "中文 (简体)"),
    ("zh-TW", "中文 (繁體)"),
    ("de", "Deutsch"),
    ("fr", "Français"),
    ("es", "Español"),
    ("pt", "Português"),
    ("ru", "Русский"),
    ("th", "ไทย"),
    ("id", "Bahasa Indonesia"),
];

const CAPTION_LANGUAGES: &[(&str, &str)] = &[
    ("en", "English"),
    ("vi", "Tiếng Việt"),
    ("ja", "日本語"),
    ("de", "Deutsch"),
    ("fr", "Français"),
    ("es", "Español"),
];

const QUALITY_OPTIONS: &[u32] = &[4320, 2160, 1440, 1080, 720, 480, 360, 240, 144];
const SPEED_OPTIONS: &[(f64, &str)] = &[
    (0.25, "0.25x"),
    (0.50, "0.5x"),
    (0.75, "0.75x"),
    (1.00, "Normal (1x)"),
    (1.25, "1.25x"),
    (1.50, "1.5x"),
    (1.75, "1.75x"),
    (2.00, "2x"),
    (2.50, "2.5x"),
    (3.00, "3x"),
];
const CAPTION_FONT_SIZES: &[u32] = &[75, 100, 125, 150, 175, 200];
const CAPTION_OPACITIES: &[u32] = &[0, 25, 50, 75, 100];

struct LanHostHolder(Mutex<Option<LanSyncHost>>);

impl LanHostHolder {
    fn new(host: LanSyncHost) -> Self {
        Self(Mutex::new(Some(host)))
    }

    fn take(&self) -> Option<LanSyncHost> {
        self.0.lock().take()
    }
}

impl Drop for LanHostHolder {
    fn drop(&mut self) {
        if let Some(mut host) = self.0.get_mut().take() {
            host.stop();
        }
    }
}

enum SettingsEvent {
    SbStatsLoaded {
        seq: u64,
        res: Result<(u64, u64, f64), String>,
    },
    ImportFinished {
        res: Option<Result<(), String>>,
    },
    LanHostStarted {
        epoch: u64,
        res: Result<LanHostHolder, String>,
    },
    LanHostSynced {
        epoch: u64,
        stats: SyncMergeStats,
        auth_updated: bool,
    },
    LanClientDone {
        res: Result<(SyncMergeStats, bool), String>,
    },
}

pub struct SettingsPageState {
    alive: Arc<AtomicBool>,
    drafts_initialized: bool,
    proxy_draft: String,
    sb_server_draft: String,
    sb_uid_draft: String,
    synced_proxy: String,
    synced_sb_server: String,
    synced_sb_uid: String,

    sb_status: Option<(bool, String)>,
    sb_stats: Option<Result<(u64, u64, f64), String>>,
    sb_stats_loading: bool,
    sb_stats_reload: u64,
    sb_stats_key: Option<(bool, String, String, u64)>,
    sb_stats_seq: u64,

    network_status: Option<(bool, String)>,
    storage_status: Option<(bool, String)>,
    import_status: Option<(bool, String)>,
    importing_file: bool,
    confirm_reset: bool,

    lan_host: Option<LanSyncHost>,
    lan_host_info: Option<LanSyncInfo>,
    lan_host_starting: bool,
    lan_host_include_auth: bool,
    lan_host_copied_until: Option<Instant>,
    lan_host_status: Option<(bool, String)>,
    lan_host_epoch: u64,

    lan_client_target: String,
    lan_client_pin: String,
    lan_client_include_auth: bool,
    lan_client_syncing: bool,
    lan_client_status: Option<(bool, String)>,
}

impl Default for SettingsPageState {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for SettingsPageState {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::SeqCst);
        if let Some(mut host) = self.lan_host.take() {
            host.stop();
        }
    }
}

impl SettingsPageState {
    pub fn new() -> Self {
        Self {
            alive: Arc::new(AtomicBool::new(true)),
            drafts_initialized: false,
            proxy_draft: String::new(),
            sb_server_draft: String::new(),
            sb_uid_draft: String::new(),
            synced_proxy: String::new(),
            synced_sb_server: String::new(),
            synced_sb_uid: String::new(),
            sb_status: None,
            sb_stats: None,
            sb_stats_loading: false,
            sb_stats_reload: 0,
            sb_stats_key: None,
            sb_stats_seq: 0,
            network_status: None,
            storage_status: None,
            import_status: None,
            importing_file: false,
            confirm_reset: false,
            lan_host: None,
            lan_host_info: None,
            lan_host_starting: false,
            lan_host_include_auth: false,
            lan_host_copied_until: None,
            lan_host_status: None,
            lan_host_epoch: 0,
            lan_client_target: String::new(),
            lan_client_pin: String::new(),
            lan_client_include_auth: false,
            lan_client_syncing: false,
            lan_client_status: None,
        }
    }

    pub fn handle_custom_event(&mut self, ev: &dyn Any, env: &mut UiEnv<'_>) -> bool {
        let Some(set_ev) = ev.downcast_ref::<SettingsEvent>() else {
            return false;
        };
        match set_ev {
            SettingsEvent::SbStatsLoaded { seq, res } => {
                if *seq != self.sb_stats_seq {
                    return true;
                }
                self.sb_stats = Some(res.clone());
                self.sb_stats_loading = false;
            }
            SettingsEvent::ImportFinished { res } => {
                self.importing_file = false;
                match res {
                    None => {}
                    Some(Ok(())) => {
                        self.apply_synced_state(env, false);
                        let msg = env.tr("Settings imported").to_string();
                        self.import_status = Some((false, msg));
                    }
                    Some(Err(err)) => {
                        self.import_status = Some((true, format!("Import failed: {err}")));
                    }
                }
            }
            SettingsEvent::LanHostStarted { epoch, res } => {
                if *epoch != self.lan_host_epoch {
                    return true;
                }
                self.lan_host_starting = false;
                match res {
                    Ok(holder) => {
                        if let Some(host) = holder.take() {
                            if let Some(mut prev) = self.lan_host.take() {
                                prev.stop();
                            }
                            self.lan_host_info = Some(host.info().clone());
                            self.lan_host = Some(host);
                        }
                    }
                    Err(err) => {
                        self.lan_host_status = Some((true, err.clone()));
                    }
                }
            }
            SettingsEvent::LanHostSynced {
                epoch,
                stats,
                auth_updated,
            } => {
                if *epoch != self.lan_host_epoch {
                    return true;
                }
                self.apply_synced_state(env, *auth_updated);
                let summary = format_sync_summary(env.lang(), stats, *auth_updated);
                self.lan_host_status = Some((false, summary));
            }
            SettingsEvent::LanClientDone { res } => {
                self.lan_client_syncing = false;
                match res {
                    Ok((stats, auth_updated)) => {
                        self.apply_synced_state(env, *auth_updated);
                        let summary = format_sync_summary(env.lang(), stats, *auth_updated);
                        self.lan_client_status = Some((false, summary));
                    }
                    Err(err) => {
                        self.lan_client_status = Some((true, err.clone()));
                    }
                }
            }
        }
        true
    }

    pub fn show(&mut self, ui: &mut egui::Ui, env: &mut UiEnv<'_>) {
        self.sync_buffers_and_effects(ui.ctx(), env);
        let palette = env.palette;

        ScrollArea::vertical()
            .id_salt("settings_page_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                Frame::new()
                    .inner_margin(Margin::symmetric(20, 16))
                    .show(ui, |ui| {
                        let max_w = ui.available_width().min(860.0);
                        ui.set_max_width(max_w);

                        ui.label(
                            RichText::new(env.tr("Settings"))
                                .size(21.0)
                                .strong()
                                .color(palette.text_primary),
                        );
                        ui.add_space(14.0);

                        self.show_accounts_section(ui, env, palette);
                        ui.add_space(14.0);

                        self.show_appearance_section(ui, env, palette);
                        ui.add_space(14.0);

                        self.show_playback_section(ui, env, palette);
                        ui.add_space(14.0);

                        self.show_sponsorblock_section(ui, env, palette);
                        ui.add_space(14.0);

                        self.show_network_section(ui, env, palette);
                        ui.add_space(14.0);

                        self.show_desktop_section(ui, env, palette);
                        ui.add_space(14.0);

                        self.show_updates_section(ui, env, palette);
                        ui.add_space(14.0);

                        self.show_storage_section(ui, env, palette);
                        ui.add_space(14.0);

                        self.show_portability_section(ui, env, palette);
                        ui.add_space(14.0);

                        self.show_lan_sync_section(ui, env, palette);
                        ui.add_space(24.0);
                    });
            });
    }

    fn sync_buffers_and_effects(&mut self, ctx: &egui::Context, env: &UiEnv<'_>) {
        if !self.drafts_initialized {
            self.drafts_initialized = true;
            self.reset_drafts_from(env.settings);
        } else {
            if env.settings.proxy != self.synced_proxy {
                self.synced_proxy = env.settings.proxy.clone();
                self.proxy_draft = env.settings.proxy.clone();
            }
            if env.settings.sponsorblock_server != self.synced_sb_server {
                self.synced_sb_server = env.settings.sponsorblock_server.clone();
                self.sb_server_draft = env.settings.sponsorblock_server.clone();
            }
            if env.settings.sb_user_id != self.synced_sb_uid {
                self.synced_sb_uid = env.settings.sb_user_id.clone();
                self.sb_uid_draft = env.settings.sb_user_id.clone();
            }
        }

        if let Some(until) = self.lan_host_copied_until {
            if Instant::now() >= until {
                self.lan_host_copied_until = None;
            } else {
                ctx.request_repaint_after(Duration::from_millis(120));
            }
        }

        if let Some(host) = &self.lan_host {
            if !host.is_running() {
                self.lan_host = None;
                self.lan_host_info = None;
                self.lan_host_starting = false;
                self.lan_host_epoch = self.lan_host_epoch.wrapping_add(1);
            } else {
                ctx.request_repaint_after(Duration::from_secs(2));
            }
        }

        let enabled = env.settings.sponsorblock;
        let server = env
            .settings
            .sponsorblock_server
            .trim()
            .trim_end_matches('/')
            .to_string();
        let uid = env.settings.sb_user_id.trim().to_string();
        let key = (enabled, server.clone(), uid.clone(), self.sb_stats_reload);
        if self.sb_stats_key.as_ref() != Some(&key) {
            self.sb_stats_key = Some(key);
            if !enabled || server.is_empty() || uid.is_empty() {
                self.sb_stats = None;
                self.sb_stats_loading = false;
            } else {
                self.sb_stats_seq = self.sb_stats_seq.wrapping_add(1);
                let seq = self.sb_stats_seq;
                self.sb_stats_loading = true;
                let svc = env.svc.clone();
                let alive = Arc::clone(&self.alive);
                svc.rt.clone().spawn(async move {
                    let http = svc.yt.http_client();
                    let endpoint = format!("{server}/api/userInfo");
                    let res = match http
                        .get(&endpoint)
                        .query(&[("userID", uid.as_str())])
                        .send()
                        .await
                    {
                        Ok(resp) => {
                            let status = resp.status().as_u16();
                            if status == 404 {
                                Ok((0, 0, 0.0))
                            } else if status >= 400 {
                                Err(format!("HTTP {status}"))
                            } else {
                                match resp.json::<serde_json::Value>().await {
                                    Ok(v) => {
                                        let num = |k: &str| {
                                            v.get(k).and_then(|x| x.as_f64()).unwrap_or(0.0)
                                        };
                                        Ok((
                                            num("segmentCount") as u64,
                                            num("viewCount") as u64,
                                            num("minutesSaved"),
                                        ))
                                    }
                                    Err(e) => Err(e.to_string()),
                                }
                            }
                        }
                        Err(e) => Err(e.to_string()),
                    };
                    if alive.load(Ordering::SeqCst) {
                        svc.emit(AppEvent::Custom(Box::new(SettingsEvent::SbStatsLoaded {
                            seq,
                            res,
                        })));
                    }
                });
            }
        }
    }

    fn reset_drafts_from(&mut self, settings: &Settings) {
        self.synced_proxy = settings.proxy.clone();
        self.proxy_draft = settings.proxy.clone();
        self.synced_sb_server = settings.sponsorblock_server.clone();
        self.sb_server_draft = settings.sponsorblock_server.clone();
        self.synced_sb_uid = settings.sb_user_id.clone();
        self.sb_uid_draft = settings.sb_user_id.clone();
    }

    fn apply_synced_state(&mut self, env: &mut UiEnv<'_>, auth_updated: bool) {
        let updated = (*env.svc.store.settings_snapshot()).clone();
        let cfg = settings_to_client_config(&updated);
        if env.svc.yt.update_config(cfg).is_ok() {
            env.svc.sync_http_clients();
            env.images.update_http_client(env.svc.yt.http_client());
        }
        self.reset_drafts_from(&updated);
        env.queue.theater = updated.theater_mode;
        env.player.set_hwdec(updated.hardware_acceleration);
        env.player
            .apply_caption_style(updated.caption_font_size, updated.caption_bg_opacity);
        *env.settings = updated.clone();
        env.player
            .set_volume(updated.volume, env.svc, env.settings, false);
        env.svc.clear_feed_snapshots();
        env.svc.emit(AppEvent::SettingsChanged(updated));

        if auth_updated {
            let vault = env.svc.store.accounts_vault_load();
            let active = vault
                .active_id
                .as_deref()
                .and_then(|id| vault.accounts.iter().find(|a| a.id == id))
                .cloned();
            env.svc
                .uploads
                .on_account_changed(active.as_ref().map(|a| a.id.as_str()));
            env.svc.yt.swap_account_session(
                active.as_ref().map(|a| a.session.clone()),
                active.as_ref().and_then(|a| a.studio_oauth.clone()),
            );
            env.svc.sync_caption_cookie();
            env.svc.store.clear_caches();
            env.auth.unseen_notifs = 0;
            env.auth.active_uploads = env.svc.uploads.active_count();
            env.auth.apply_vault(vault, &env.svc.yt);
            env.auth.clear_cloud_data();
            env.svc.emit(AppEvent::AuthSwapped {
                account_id: active.map(|a| a.id),
                clear_feed: true,
            });
            if env.svc.yt.is_signed_in() {
                refresh_all_cloud_lists(env.svc);
            }
        } else {
            env.auth.sync_from_client(&env.svc.yt, &env.svc.store);
        }

        env.nav.bump_subs();
        env.nav.bump_playlists();
        env.nav.bump_home_refresh();
    }

    fn show_accounts_section(&mut self, ui: &mut Ui, env: &mut UiEnv<'_>, palette: Palette) {
        let accounts = env.auth.accounts.clone();
        let active_id = env.auth.active_account_id.clone();
        let signed_in = env.auth.signed_in;

        enum AccountAction {
            OpenAdd,
            OpenManage,
            Switch(String),
            SignOut(String),
            SignOutAll,
        }
        let mut act: Option<AccountAction> = None;

        section_card(ui, env.tr("Accounts"), palette, |ui| {
            if accounts.is_empty() && !signed_in {
                setting_row(ui, env.tr("Not signed in"), palette, |ui| {
                    if shared::primary_button(ui, env.tr("Sign in"), palette).clicked() {
                        act = Some(AccountAction::OpenAdd);
                    }
                });
                return;
            }

            for acc in &accounts {
                let is_active = active_id.as_deref() == Some(acc.id.as_str());
                let (name, subtitle, avatar) = saved_account_display(acc);
                let row_fill = if is_active {
                    palette.accent_blue.gamma_multiply(0.10)
                } else {
                    palette.bg_card
                };
                let row_stroke = if is_active {
                    Stroke::new(1.0, palette.accent_blue.gamma_multiply(0.45))
                } else {
                    Stroke::new(1.0, palette.border)
                };

                Frame::new()
                    .fill(row_fill)
                    .stroke(row_stroke)
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            shared::draw_avatar(
                                ui,
                                avatar.as_deref(),
                                &name,
                                34.0,
                                env.images,
                                palette,
                            );
                            ui.vertical(|ui| {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(&name)
                                            .size(13.5)
                                            .strong()
                                            .color(palette.text_primary),
                                    );
                                    if is_active {
                                        Frame::new()
                                            .fill(palette.accent_blue.gamma_multiply(0.20))
                                            .corner_radius(CornerRadius::same(8))
                                            .inner_margin(Margin::symmetric(7, 2))
                                            .show(ui, |ui| {
                                                ui.label(
                                                    RichText::new(env.tr("Current"))
                                                        .size(11.0)
                                                        .strong()
                                                        .color(palette.accent_blue),
                                                );
                                            });
                                    }
                                });
                                if !subtitle.is_empty() {
                                    ui.label(
                                        RichText::new(&subtitle)
                                            .size(12.0)
                                            .color(palette.text_secondary),
                                    );
                                }
                            });

                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                if shared::secondary_button(ui, env.tr("Sign out"), palette)
                                    .clicked()
                                {
                                    act = Some(AccountAction::SignOut(acc.id.clone()));
                                }
                                if is_active {
                                    if shared::secondary_button(
                                        ui,
                                        env.tr("Manage Account"),
                                        palette,
                                    )
                                    .clicked()
                                    {
                                        act = Some(AccountAction::OpenManage);
                                    }
                                } else if shared::primary_button(ui, env.tr("Switch"), palette)
                                    .clicked()
                                {
                                    act = Some(AccountAction::Switch(acc.id.clone()));
                                }
                            });
                        });
                    });
                ui.add_space(6.0);
            }

            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
                if shared::primary_button(ui, env.tr("Add account"), palette).clicked() {
                    act = Some(AccountAction::OpenAdd);
                }
                if accounts.len() > 1
                    && shared::secondary_button(ui, env.tr("Sign out all"), palette).clicked()
                {
                    act = Some(AccountAction::SignOutAll);
                }
            });
        });

        if let Some(a) = act {
            match a {
                AccountAction::OpenAdd => env.auth.open_add_account(),
                AccountAction::OpenManage => env.auth.open_connect_method(),
                AccountAction::Switch(id) => switch_to_account(env.svc, id),
                AccountAction::SignOut(id) => sign_out_account(env.svc, id),
                AccountAction::SignOutAll => sign_out_all_accounts(env.svc),
            }
        }
    }

    fn show_appearance_section(&mut self, ui: &mut Ui, env: &mut UiEnv<'_>, palette: Palette) {
        let mut next_theme: Option<String> = None;
        let mut next_scale: Option<u16> = None;
        let mut next_region: Option<String> = None;
        let mut next_ui_lang: Option<String> = None;
        let mut next_content_lang: Option<String> = None;
        let mut hide_shorts = env.settings.hide_shorts;
        let mut infinite_scroll = env.settings.infinite_scroll;
        let prev_hide_shorts = hide_shorts;
        let prev_infinite_scroll = infinite_scroll;

        section_card(ui, env.tr("Appearance & Region"), palette, |ui| {
            setting_row(ui, env.tr("Theme"), palette, |ui| {
                let selected_txt = if env.settings.theme == "light" {
                    env.tr("Light")
                } else {
                    env.tr("Dark")
                };
                ComboBox::from_id_salt("settings_theme")
                    .width(200.0)
                    .selected_text(selected_txt)
                    .show_ui(ui, |ui| {
                        if ui
                            .selectable_label(env.settings.theme == "dark", env.tr("Dark"))
                            .clicked()
                        {
                            next_theme = Some("dark".to_string());
                        }
                        if ui
                            .selectable_label(env.settings.theme == "light", env.tr("Light"))
                            .clicked()
                        {
                            next_theme = Some("light".to_string());
                        }
                    });
            });

            row_divider(ui, palette);

            setting_row(ui, env.tr("UI scale"), palette, |ui| {
                let cur = env.settings.ui_scale;
                let selected_txt = if cur == 0 {
                    env.tr("Auto (Responsive)").to_string()
                } else {
                    format!("{cur}%")
                };
                ComboBox::from_id_salt("settings_ui_scale")
                    .width(200.0)
                    .selected_text(selected_txt)
                    .show_ui(ui, |ui| {
                        if ui
                            .selectable_label(cur == 0, env.tr("Auto (Responsive)"))
                            .clicked()
                        {
                            next_scale = Some(0);
                        }
                        for &pct in UI_SCALE_STEPS {
                            if ui.selectable_label(cur == pct, format!("{pct}%")).clicked() {
                                next_scale = Some(pct);
                            }
                        }
                    });
            });

            row_divider(ui, palette);

            setting_row(ui, env.tr("Region"), palette, |ui| {
                let cur = env.settings.region.as_str();
                let selected_txt = if cur == yt_core::REGION_ALL {
                    env.tr("All regions (Global)").to_string()
                } else {
                    yt_core::WORLD_REGIONS
                        .iter()
                        .find(|&&(code, _)| code == cur)
                        .map(|&(code, label)| format!("{code} — {label}"))
                        .unwrap_or_else(|| cur.to_string())
                };
                ComboBox::from_id_salt("settings_region")
                    .width(230.0)
                    .selected_text(selected_txt)
                    .show_ui(ui, |ui| {
                        for &(code, label) in yt_core::WORLD_REGIONS {
                            let disp = if code == yt_core::REGION_ALL {
                                env.tr("All regions (Global)").to_string()
                            } else {
                                format!("{code} — {label}")
                            };
                            if ui.selectable_label(cur == code, disp).clicked() {
                                next_region = Some(code.to_string());
                            }
                        }
                    });
            });

            row_divider(ui, palette);

            setting_row(ui, env.tr("Interface language"), palette, |ui| {
                let cur = env.settings.ui_language.as_str();
                let selected_txt = if cur == "vi" {
                    "Tiếng Việt"
                } else {
                    "English"
                };
                ComboBox::from_id_salt("settings_ui_language")
                    .width(200.0)
                    .selected_text(selected_txt)
                    .show_ui(ui, |ui| {
                        if ui.selectable_label(cur == "en", "English").clicked() {
                            next_ui_lang = Some("en".to_string());
                        }
                        if ui.selectable_label(cur == "vi", "Tiếng Việt").clicked() {
                            next_ui_lang = Some("vi".to_string());
                        }
                    });
            });

            row_divider(ui, palette);

            setting_row(ui, env.tr("Content language"), palette, |ui| {
                let cur = env.settings.language.as_str();
                let selected_txt = CONTENT_LANGUAGES
                    .iter()
                    .find(|&&(code, _)| code == cur)
                    .map(|&(_, lbl)| lbl)
                    .unwrap_or(cur);
                ComboBox::from_id_salt("settings_content_language")
                    .width(200.0)
                    .selected_text(selected_txt)
                    .show_ui(ui, |ui| {
                        for &(code, label) in CONTENT_LANGUAGES {
                            if ui.selectable_label(cur == code, label).clicked() {
                                next_content_lang = Some(code.to_string());
                            }
                        }
                    });
            });

            row_divider(ui, palette);

            setting_row(ui, env.tr("Hide Shorts"), palette, |ui| {
                toggle_switch(ui, &mut hide_shorts, true, palette);
            });

            row_divider(ui, palette);

            setting_row(ui, env.tr("Infinite scroll"), palette, |ui| {
                toggle_switch(ui, &mut infinite_scroll, true, palette);
            });
        });

        if let Some(t) = next_theme {
            env.apply_settings(|st| st.theme = t);
        }
        if let Some(sc) = next_scale {
            env.apply_settings(|st| st.ui_scale = sc);
        }
        if let Some(reg) = next_region {
            env.apply_settings(|st| st.region = reg);
            env.svc.store.clear_caches();
            env.nav.bump_home_refresh();
        }
        if let Some(lang) = next_ui_lang {
            env.apply_settings(|st| st.ui_language = lang);
        }
        if let Some(lang) = next_content_lang {
            env.apply_settings(|st| st.language = lang);
            env.svc.store.clear_caches();
            env.nav.bump_home_refresh();
        }
        if hide_shorts != prev_hide_shorts {
            env.apply_settings(|st| st.hide_shorts = hide_shorts);
        }
        if infinite_scroll != prev_infinite_scroll {
            env.apply_settings(|st| st.infinite_scroll = infinite_scroll);
        }
    }

    fn show_playback_section(&mut self, ui: &mut Ui, env: &mut UiEnv<'_>, palette: Palette) {
        let mut next_quality: Option<u32> = None;
        let mut next_codec: Option<String> = None;
        let mut next_speed: Option<f64> = None;
        let mut captions_enabled = env.settings.captions_enabled;
        let mut next_captions_lang: Option<String> = None;
        let mut next_caption_size: Option<u32> = None;
        let mut next_caption_opacity: Option<u32> = None;
        let mut ambient_mode = env.settings.ambient_mode;
        let mut hw_accel = env.settings.hardware_acceleration;
        let mut autoplay_next = env.settings.autoplay_next;
        let mut shorts_autoadvance = env.settings.shorts_autoadvance;
        let mut resume_playback = env.settings.resume_playback;
        let mut original_audio = env.settings.original_audio;
        let mut vol_val = env.settings.volume.clamp(0.0, 100.0);
        let mut vol_update: Option<(f64, bool)> = None;
        let mut theater_mode = env.settings.theater_mode;

        let prev_captions = captions_enabled;
        let prev_ambient = ambient_mode;
        let prev_hw_accel = hw_accel;
        let prev_autoplay = autoplay_next;
        let prev_shorts_auto = shorts_autoadvance;
        let prev_resume = resume_playback;
        let prev_original = original_audio;
        let prev_theater = theater_mode;

        section_card(ui, env.tr("Playback"), palette, |ui| {
            setting_row(ui, env.tr("Default quality"), palette, |ui| {
                let cur = env.settings.default_quality;
                let selected_txt = if cur == 0 {
                    env.tr("Auto / Best").to_string()
                } else {
                    format!("{cur}p")
                };
                ComboBox::from_id_salt("settings_quality")
                    .width(200.0)
                    .selected_text(selected_txt)
                    .show_ui(ui, |ui| {
                        if ui
                            .selectable_label(cur == 0, env.tr("Auto / Best"))
                            .clicked()
                        {
                            next_quality = Some(0);
                        }
                        for &q in QUALITY_OPTIONS {
                            if ui.selectable_label(cur == q, format!("{q}p")).clicked() {
                                next_quality = Some(q);
                            }
                        }
                    });
            });

            row_divider(ui, palette);

            setting_row(ui, env.tr("Preferred codec"), palette, |ui| {
                let cur = env.settings.codec_pref.as_str();
                let selected_txt = match cur {
                    "h264" => "H.264",
                    "av1" => "AV1",
                    _ => "VP9",
                };
                ComboBox::from_id_salt("settings_codec")
                    .width(200.0)
                    .selected_text(selected_txt)
                    .show_ui(ui, |ui| {
                        for (val, label) in [("vp9", "VP9"), ("h264", "H.264"), ("av1", "AV1")] {
                            if ui.selectable_label(cur == val, label).clicked() {
                                next_codec = Some(val.to_string());
                            }
                        }
                    });
            });

            row_divider(ui, palette);

            setting_row(ui, env.tr("Default playback speed"), palette, |ui| {
                let cur = env.settings.default_speed;
                let selected_txt = SPEED_OPTIONS
                    .iter()
                    .find(|&&(v, _)| (v - cur).abs() < 0.01)
                    .map(|&(_, lbl)| env.tr(lbl).to_string())
                    .unwrap_or_else(|| format!("{cur:.2}x"));
                ComboBox::from_id_salt("settings_speed")
                    .width(200.0)
                    .selected_text(selected_txt)
                    .show_ui(ui, |ui| {
                        for &(val, lbl) in SPEED_OPTIONS {
                            if ui
                                .selectable_label((val - cur).abs() < 0.01, env.tr(lbl))
                                .clicked()
                            {
                                next_speed = Some(val);
                            }
                        }
                    });
            });

            row_divider(ui, palette);

            setting_row(ui, env.tr("Auto-enable captions"), palette, |ui| {
                toggle_switch(ui, &mut captions_enabled, true, palette);
            });

            row_divider(ui, palette);

            setting_row(ui, env.tr("Preferred caption language"), palette, |ui| {
                let cur = env.settings.captions_lang.as_str();
                let selected_txt = CAPTION_LANGUAGES
                    .iter()
                    .find(|&&(c, _)| c == cur)
                    .map(|&(_, l)| l)
                    .unwrap_or(cur);
                ComboBox::from_id_salt("settings_caption_lang")
                    .width(200.0)
                    .selected_text(selected_txt)
                    .show_ui(ui, |ui| {
                        for &(code, label) in CAPTION_LANGUAGES {
                            if ui.selectable_label(cur == code, label).clicked() {
                                next_captions_lang = Some(code.to_string());
                            }
                        }
                    });
            });

            row_divider(ui, palette);

            setting_row(ui, env.tr("Caption font size"), palette, |ui| {
                let cur = env.settings.caption_font_size;
                ComboBox::from_id_salt("settings_caption_size")
                    .width(200.0)
                    .selected_text(format!("{cur}%"))
                    .show_ui(ui, |ui| {
                        for &sz in CAPTION_FONT_SIZES {
                            if ui.selectable_label(cur == sz, format!("{sz}%")).clicked() {
                                next_caption_size = Some(sz);
                            }
                        }
                    });
            });

            row_divider(ui, palette);

            setting_row(ui, env.tr("Caption background opacity"), palette, |ui| {
                let cur = env.settings.caption_bg_opacity;
                ComboBox::from_id_salt("settings_caption_opacity")
                    .width(200.0)
                    .selected_text(format!("{cur}%"))
                    .show_ui(ui, |ui| {
                        for &op in CAPTION_OPACITIES {
                            if ui.selectable_label(cur == op, format!("{op}%")).clicked() {
                                next_caption_opacity = Some(op);
                            }
                        }
                    });
            });

            row_divider(ui, palette);

            setting_row(ui, env.tr("Ambient mode"), palette, |ui| {
                toggle_switch(ui, &mut ambient_mode, true, palette);
            });

            row_divider(ui, palette);

            setting_row(ui, env.tr("Hardware GPU acceleration"), palette, |ui| {
                toggle_switch(ui, &mut hw_accel, true, palette);
            });

            row_divider(ui, palette);

            setting_row(ui, env.tr("Autoplay next video"), palette, |ui| {
                toggle_switch(ui, &mut autoplay_next, true, palette);
            });

            row_divider(ui, palette);

            setting_row(ui, env.tr("Auto-advance Shorts"), palette, |ui| {
                toggle_switch(ui, &mut shorts_autoadvance, true, palette);
            });

            row_divider(ui, palette);

            setting_row(ui, env.tr("Resume playback position"), palette, |ui| {
                toggle_switch(ui, &mut resume_playback, true, palette);
            });

            row_divider(ui, palette);

            setting_row(ui, env.tr("Prefer original audio track"), palette, |ui| {
                toggle_switch(ui, &mut original_audio, true, palette);
            });

            row_divider(ui, palette);

            setting_row(ui, env.tr("Default volume"), palette, |ui| {
                ui.label(
                    RichText::new(format!("{:.0}%", vol_val.round()))
                        .size(12.5)
                        .color(palette.text_secondary),
                );
                ui.add_space(6.0);
                ui.spacing_mut().slider_width = 160.0;
                let resp = ui.add(Slider::new(&mut vol_val, 0.0..=100.0).show_value(false));
                if resp.changed() || resp.drag_stopped() {
                    vol_update = Some((vol_val, resp.drag_stopped() || resp.clicked()));
                }
            });

            row_divider(ui, palette);

            setting_row(ui, env.tr("Theater mode default"), palette, |ui| {
                toggle_switch(ui, &mut theater_mode, true, palette);
            });
        });

        if let Some(q) = next_quality {
            env.apply_settings(|st| st.default_quality = q);
        }
        if let Some(c) = next_codec {
            env.apply_settings(|st| st.codec_pref = c);
        }
        if let Some(sp) = next_speed {
            env.apply_settings(|st| st.default_speed = sp);
        }
        if captions_enabled != prev_captions {
            env.apply_settings(|st| st.captions_enabled = captions_enabled);
        }
        if let Some(lang) = next_captions_lang {
            env.apply_settings(|st| st.captions_lang = lang);
        }
        if let Some(sz) = next_caption_size {
            env.apply_settings(|st| st.caption_font_size = sz);
            env.player
                .apply_caption_style(sz, env.settings.caption_bg_opacity);
        }
        if let Some(op) = next_caption_opacity {
            env.apply_settings(|st| st.caption_bg_opacity = op);
            env.player
                .apply_caption_style(env.settings.caption_font_size, op);
        }
        if ambient_mode != prev_ambient {
            env.apply_settings(|st| st.ambient_mode = ambient_mode);
        }
        if hw_accel != prev_hw_accel {
            env.apply_settings(|st| st.hardware_acceleration = hw_accel);
            env.player.set_hwdec(hw_accel);
        }
        if autoplay_next != prev_autoplay {
            env.apply_settings(|st| st.autoplay_next = autoplay_next);
        }
        if shorts_autoadvance != prev_shorts_auto {
            env.apply_settings(|st| st.shorts_autoadvance = shorts_autoadvance);
            if env.queue.active.as_ref().is_some_and(|a| a.video.is_short) {
                env.queue.loop_playback = !shorts_autoadvance;
            }
        }
        if resume_playback != prev_resume {
            env.apply_settings(|st| st.resume_playback = resume_playback);
        }
        if original_audio != prev_original {
            env.apply_settings(|st| st.original_audio = original_audio);
        }
        if let Some((vol, persist)) = vol_update {
            env.player.set_volume(vol, env.svc, env.settings, persist);
        }
        if theater_mode != prev_theater {
            env.apply_settings(|st| st.theater_mode = theater_mode);
            env.queue.theater = theater_mode;
        }
    }

    fn show_sponsorblock_section(&mut self, ui: &mut Ui, env: &mut UiEnv<'_>, palette: Palette) {
        let mut sponsorblock = env.settings.sponsorblock;
        let mut dearrow_titles = env.settings.dearrow_titles;
        let mut dearrow_thumbs = env.settings.dearrow_thumbnails;
        let mut ryd = env.settings.ryd;
        let prev_sb = sponsorblock;
        let prev_da_titles = dearrow_titles;
        let prev_da_thumbs = dearrow_thumbs;
        let prev_ryd = ryd;

        let mut save_server = false;
        let mut save_uid = false;
        let mut refresh_stats = false;
        let mut category_change: Option<(String, String)> = None;

        let lang = env.lang().to_string();

        section_card(ui, env.tr("SponsorBlock & Enhancements"), palette, |ui| {
            setting_row(ui, "SponsorBlock", palette, |ui| {
                toggle_switch(ui, &mut sponsorblock, true, palette);
            });

            row_divider(ui, palette);

            setting_row(ui, env.tr("SponsorBlock server"), palette, |ui| {
                if shared::icon_text_button(ui, Icon::Check, env.tr("Save"), false, palette)
                    .clicked()
                {
                    save_server = true;
                }
                let resp =
                    ui.add(TextEdit::singleline(&mut self.sb_server_draft).desired_width(240.0));
                if resp.changed() {
                    self.sb_status = None;
                }
                if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                    save_server = true;
                }
            });

            row_divider(ui, palette);

            setting_row(ui, env.tr("SponsorBlock user ID"), palette, |ui| {
                if shared::icon_text_button(ui, Icon::Check, env.tr("Save"), false, palette)
                    .clicked()
                {
                    save_uid = true;
                }
                let resp = ui.add(
                    TextEdit::singleline(&mut self.sb_uid_draft)
                        .desired_width(240.0)
                        .hint_text(env.tr("Optional SponsorBlock user ID")),
                );
                if resp.changed() {
                    self.sb_status = None;
                }
                if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                    save_uid = true;
                }
            });

            if env.settings.sponsorblock {
                row_divider(ui, palette);

                setting_row(ui, env.tr("SponsorBlock time saved"), palette, |ui| {
                    let clicked = ui
                        .add_enabled_ui(!self.sb_stats_loading, |ui| {
                            shared::icon_text_button(
                                ui,
                                Icon::Refresh,
                                env.tr("Refresh"),
                                false,
                                palette,
                            )
                            .clicked()
                        })
                        .inner;
                    if clicked {
                        refresh_stats = true;
                    }

                    if self.sb_stats_loading {
                        ui.label(
                            RichText::new(env.tr("Loading..."))
                                .size(12.5)
                                .color(palette.text_secondary),
                        );
                    } else {
                        match &self.sb_stats {
                            Some(Ok((segments, views, minutes_saved))) => {
                                let text = format!(
                                    "{} · {} {} · {} {}",
                                    format_saved_minutes(*minutes_saved),
                                    segments,
                                    env.tr("segments"),
                                    views,
                                    env.tr("skips")
                                );
                                ui.label(
                                    RichText::new(text).size(12.5).color(palette.text_secondary),
                                );
                            }
                            Some(Err(err)) => {
                                ui.label(RichText::new(err).size(12.5).color(palette.danger));
                            }
                            None => {
                                ui.label(
                                    RichText::new(format_saved_minutes(0.0))
                                        .size(12.5)
                                        .color(palette.text_secondary),
                                );
                            }
                        }
                    }
                });
            }

            if let Some((is_err, msg)) = &self.sb_status {
                ui.add_space(6.0);
                status_box(ui, msg, *is_err, palette);
            }

            if env.settings.sponsorblock {
                for &(cat, default_label, hex_color) in SB_CATEGORIES {
                    row_divider(ui, palette);
                    let cur_act = env
                        .settings
                        .sb_actions
                        .get(cat)
                        .map(String::as_str)
                        .unwrap_or("show");
                    let selected_lbl = sb_action_label(cur_act, &lang);
                    let cat_color = color_from_rgb_u32(hex_color);

                    ui.horizontal(|ui| {
                        let (dot_rect, _) =
                            ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
                        ui.painter()
                            .circle_filled(dot_rect.center(), 4.5, cat_color);
                        ui.label(
                            RichText::new(sb_category_label(&lang, cat, default_label))
                                .size(13.0)
                                .color(palette.text_primary),
                        );

                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ComboBox::from_id_salt(("settings_sb_cat", cat))
                                .width(175.0)
                                .selected_text(selected_lbl)
                                .show_ui(ui, |ui| {
                                    for (val, lbl_key) in [
                                        ("skip", "Skip"),
                                        ("mute", "Mute"),
                                        ("show", "Show on seekbar"),
                                        ("off", "Off"),
                                    ] {
                                        if ui
                                            .selectable_label(cur_act == val, env.tr(lbl_key))
                                            .clicked()
                                        {
                                            category_change =
                                                Some((cat.to_string(), val.to_string()));
                                        }
                                    }
                                });
                        });
                    });
                }
            }

            row_divider(ui, palette);

            setting_row(ui, env.tr("DeArrow titles"), palette, |ui| {
                toggle_switch(ui, &mut dearrow_titles, true, palette);
            });

            row_divider(ui, palette);

            setting_row(ui, env.tr("DeArrow thumbnails"), palette, |ui| {
                toggle_switch(ui, &mut dearrow_thumbs, true, palette);
            });

            row_divider(ui, palette);

            setting_row(ui, env.tr("Return YouTube Dislike"), palette, |ui| {
                toggle_switch(ui, &mut ryd, true, palette);
            });
        });

        if sponsorblock != prev_sb {
            env.apply_settings(|st| st.sponsorblock = sponsorblock);
        }
        if save_server {
            let val = self.sb_server_draft.trim().to_string();
            match validate_http_url(&val) {
                Ok(()) => {
                    env.apply_settings(|st| st.sponsorblock_server = val.clone());
                    self.synced_sb_server = env.settings.sponsorblock_server.clone();
                    self.sb_server_draft = env.settings.sponsorblock_server.clone();
                    self.sb_status = Some((false, env.tr("Saved").to_string()));
                }
                Err(err) => {
                    self.sb_status = Some((true, err.to_string()));
                }
            }
        }
        if save_uid {
            let val = self.sb_uid_draft.trim().to_string();
            env.apply_settings(|st| st.sb_user_id = val);
            self.synced_sb_uid = env.settings.sb_user_id.clone();
            self.sb_uid_draft = env.settings.sb_user_id.clone();
            self.sb_status = Some((false, env.tr("Saved").to_string()));
        }
        if refresh_stats {
            self.sb_stats_reload = self.sb_stats_reload.wrapping_add(1);
        }
        if let Some((cat, act)) = category_change {
            env.apply_settings(|st| {
                st.sb_actions.insert(cat, act);
            });
        }
        if dearrow_titles != prev_da_titles {
            env.apply_settings(|st| st.dearrow_titles = dearrow_titles);
        }
        if dearrow_thumbs != prev_da_thumbs {
            env.apply_settings(|st| st.dearrow_thumbnails = dearrow_thumbs);
        }
        if ryd != prev_ryd {
            env.apply_settings(|st| st.ryd = ryd);
        }
    }

    fn show_network_section(&mut self, ui: &mut Ui, env: &mut UiEnv<'_>, palette: Palette) {
        let mut history_enabled = env.settings.history_enabled;
        let mut ipv4_only = env.settings.ipv4_only;
        let prev_history = history_enabled;
        let prev_ipv4 = ipv4_only;
        let mut apply_proxy = false;

        section_card(ui, env.tr("Network & Privacy"), palette, |ui| {
            setting_row(ui, env.tr("Save watch history"), palette, |ui| {
                toggle_switch(ui, &mut history_enabled, true, palette);
            });

            row_divider(ui, palette);

            setting_row(ui, env.tr("IPv4 only"), palette, |ui| {
                toggle_switch(ui, &mut ipv4_only, true, palette);
            });

            row_divider(ui, palette);

            setting_row(ui, env.tr("Network proxy URL"), palette, |ui| {
                if shared::icon_text_button(ui, Icon::Check, env.tr("Apply"), false, palette)
                    .clicked()
                {
                    apply_proxy = true;
                }
                let resp = ui.add(
                    TextEdit::singleline(&mut self.proxy_draft)
                        .desired_width(240.0)
                        .hint_text("http://127.0.0.1:8080"),
                );
                if resp.changed() {
                    self.network_status = None;
                }
                if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                    apply_proxy = true;
                }
            });

            if let Some((is_err, msg)) = &self.network_status {
                ui.add_space(6.0);
                status_box(ui, msg, *is_err, palette);
            }
        });

        if history_enabled != prev_history {
            env.apply_settings(|st| st.history_enabled = history_enabled);
        }
        if ipv4_only != prev_ipv4 {
            env.apply_settings(|st| st.ipv4_only = ipv4_only);
            env.images.update_http_client(env.svc.yt.http_client());
        }
        if apply_proxy {
            let val = self.proxy_draft.trim().to_string();
            match validate_proxy_url(&val) {
                Ok(()) => {
                    env.apply_settings(|st| st.proxy = val);
                    env.images.update_http_client(env.svc.yt.http_client());
                    self.synced_proxy = env.settings.proxy.clone();
                    self.proxy_draft = env.settings.proxy.clone();
                    self.network_status = Some((false, env.tr("Saved").to_string()));
                }
                Err(err) => {
                    self.network_status = Some((true, err.to_string()));
                }
            }
        }
    }

    fn show_desktop_section(&mut self, ui: &mut Ui, env: &mut UiEnv<'_>, palette: Palette) {
        let mut minimize_to_tray = env.settings.minimize_to_tray;
        let prev = minimize_to_tray;

        section_card(ui, env.tr("Desktop & System"), palette, |ui| {
            setting_row(
                ui,
                env.tr("Minimize to system tray on close"),
                palette,
                |ui| {
                    toggle_switch(ui, &mut minimize_to_tray, true, palette);
                },
            );
        });

        if minimize_to_tray != prev {
            env.apply_settings(|st| st.minimize_to_tray = minimize_to_tray);
        }
    }

    fn show_updates_section(&mut self, ui: &mut Ui, env: &mut UiEnv<'_>, palette: Palette) {
        let checking = env.update.checking;
        let downloading = env.update.downloading;
        let avail = env.update.available.clone();
        let prog = env.update.progress.clone();
        let err = env.update.error.clone();
        let status = env.update.status.clone();
        let last_checked_unix = env.update.last_checked_unix;
        let lang = env.lang().to_string();

        let mut auto_check = env.settings.auto_check_updates;
        let prev_auto_check = auto_check;
        let mut trigger_check = false;
        let mut trigger_install = false;

        section_card(ui, env.tr("Updates"), palette, |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new(format!("{}: v{CURRENT_VERSION}", env.tr("Current version")))
                            .size(13.5)
                            .strong()
                            .color(palette.text_primary),
                    );
                    if let Some(rel) = &avail {
                        ui.label(
                            RichText::new(format!(
                                "{}: v{}",
                                env.tr("Update available"),
                                rel.version
                            ))
                            .size(12.0)
                            .color(palette.accent_blue),
                        );
                    } else if err.is_none()
                        && let Some(ts) = last_checked_unix
                        && let Some(t) = format_unix_local_time(ts)
                    {
                        ui.label(
                            RichText::new(format!(
                                "{} · {} {t}",
                                env.tr("Up to date"),
                                env.tr("Last checked")
                            ))
                            .size(12.0)
                            .color(palette.text_secondary),
                        );
                    } else if checking {
                        ui.label(
                            RichText::new(env.tr("Checking..."))
                                .size(12.0)
                                .color(palette.text_secondary),
                        );
                    }
                });

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let lbl = if checking {
                        env.tr("Checking...")
                    } else {
                        env.tr("Check for updates")
                    };
                    let clicked = ui
                        .add_enabled_ui(!checking && !downloading, |ui| {
                            shared::icon_text_button(ui, Icon::Refresh, lbl, false, palette)
                                .clicked()
                        })
                        .inner;
                    if clicked {
                        trigger_check = true;
                    }
                });
            });

            row_divider(ui, palette);

            setting_row(
                ui,
                env.tr("Automatically check for updates"),
                palette,
                |ui| {
                    toggle_switch(ui, &mut auto_check, true, palette);
                },
            );

            if let Some(rel) = &avail {
                row_divider(ui, palette);

                let frac = prog.as_ref().and_then(|p| {
                    p.total_bytes
                        .filter(|&t| t > 0)
                        .map(|t| (p.downloaded_bytes as f32 / t as f32).clamp(0.0, 1.0))
                });
                let btn_lbl = if downloading {
                    prog.as_ref()
                        .map(|p| format_progress_text(&lang, p))
                        .unwrap_or_else(|| env.tr("Downloading...").to_string())
                } else if rel.asset_url.is_some() {
                    env.tr("Download & install").to_string()
                } else {
                    env.tr("Open release page").to_string()
                };

                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("v{}", rel.version))
                            .size(13.5)
                            .strong()
                            .color(palette.text_primary),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if shared::icon_text_button(
                            ui,
                            Icon::ExternalLink,
                            env.tr("Release notes"),
                            false,
                            palette,
                        )
                        .clicked()
                        {
                            platform::open_external_url(&rel.html_url);
                        }
                        let clicked = ui
                            .add_enabled_ui(!downloading, |ui| {
                                shared::primary_button(ui, &btn_lbl, palette).clicked()
                            })
                            .inner;
                        if clicked {
                            trigger_install = true;
                        }
                    });
                });

                if downloading {
                    ui.add_space(6.0);
                    draw_update_bar(ui, ui.available_width(), frac, palette);
                }

                if !rel.body.trim().is_empty() {
                    ui.add_space(8.0);
                    Frame::new()
                        .fill(palette.bg_card)
                        .stroke(Stroke::new(1.0, palette.border))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::same(10))
                        .show(ui, |ui| {
                            ScrollArea::vertical()
                                .id_salt("settings_release_notes_scroll")
                                .max_height(140.0)
                                .auto_shrink([false, true])
                                .show(ui, |ui| {
                                    ui.label(
                                        RichText::new(rel.body.trim())
                                            .size(12.0)
                                            .color(palette.text_secondary),
                                    );
                                });
                        });
                }
            }

            if let Some(msg) = &status {
                ui.add_space(8.0);
                status_box(ui, msg, false, palette);
            }
            if let Some(e) = &err {
                ui.add_space(8.0);
                status_box(ui, e, true, palette);
            }
        });

        if auto_check != prev_auto_check {
            env.apply_settings(|st| st.auto_check_updates = auto_check);
        }
        if trigger_check {
            env.update.checking = true;
            env.update.error = None;
            env.update.status = None;
            check_updates_now(env.svc, true);
        }
        if trigger_install && let Some(rel) = avail {
            if rel.asset_url.is_some() {
                env.update.downloading = true;
                env.update.error = None;
                env.update.status = None;
                trigger_install_update(env.svc, rel);
            } else {
                platform::open_external_url(&rel.html_url);
            }
        }
    }

    fn show_storage_section(&mut self, ui: &mut Ui, env: &mut UiEnv<'_>, palette: Palette) {
        let mut clear_cache = false;
        let mut confirm_reset_now = false;

        section_card(ui, env.tr("Storage & Reset"), palette, |ui| {
            setting_row(ui, env.tr("Stream & app cache"), palette, |ui| {
                if shared::icon_text_button(ui, Icon::Trash, env.tr("Clear cache"), false, palette)
                    .clicked()
                {
                    clear_cache = true;
                }
            });

            row_divider(ui, palette);

            setting_row(ui, env.tr("Reset preferences"), palette, |ui| {
                if self.confirm_reset {
                    if shared::secondary_button(ui, env.tr("Cancel"), palette).clicked() {
                        self.confirm_reset = false;
                    }
                    if shared::danger_button(ui, env.tr("Confirm"), palette).clicked() {
                        confirm_reset_now = true;
                    }
                    ui.label(
                        RichText::new(env.tr("Reset all settings?"))
                            .size(12.5)
                            .color(palette.text_secondary),
                    );
                } else if shared::icon_text_button(
                    ui,
                    Icon::Refresh,
                    env.tr("Reset settings to defaults"),
                    false,
                    palette,
                )
                .clicked()
                {
                    self.confirm_reset = true;
                }
            });

            if let Some((is_err, msg)) = &self.storage_status {
                ui.add_space(6.0);
                status_box(ui, msg, *is_err, palette);
            }
        });

        if clear_cache {
            env.svc.store.clear_caches();
            env.svc.yt.clear_stream_cache();
            env.images.clear();
            self.storage_status = Some((false, env.tr("Cache cleared").to_string()));
        }

        if confirm_reset_now {
            let defaults = Settings::default();
            env.apply_settings(|st| *st = defaults);
            env.images.update_http_client(env.svc.yt.http_client());
            self.reset_drafts_from(env.settings);
            env.queue.theater = env.settings.theater_mode;
            env.player.set_hwdec(env.settings.hardware_acceleration);
            env.player.apply_caption_style(
                env.settings.caption_font_size,
                env.settings.caption_bg_opacity,
            );
            let vol = env.settings.volume;
            env.player.set_volume(vol, env.svc, env.settings, false);
            env.svc.store.clear_caches();
            env.nav.bump_home_refresh();
            self.confirm_reset = false;
            self.storage_status = Some((false, env.tr("Settings reset to defaults").to_string()));
        }
    }

    fn show_portability_section(&mut self, ui: &mut Ui, env: &mut UiEnv<'_>, palette: Palette) {
        let mut trigger_import = false;
        let mut trigger_export = false;
        let mut open_exports = false;

        section_card(ui, env.tr("Import & Export"), palette, |ui| {
            setting_row(ui, env.tr("Import data"), palette, |ui| {
                let clicked = ui
                    .add_enabled_ui(!self.importing_file, |ui| {
                        shared::icon_text_button(
                            ui,
                            Icon::Folder,
                            env.tr("Choose backup file..."),
                            false,
                            palette,
                        )
                        .clicked()
                    })
                    .inner;
                if clicked {
                    trigger_import = true;
                }
            });

            row_divider(ui, palette);

            setting_row(ui, env.tr("Export data"), palette, |ui| {
                if shared::icon_text_button(
                    ui,
                    Icon::Folder,
                    env.tr("Open exports folder"),
                    false,
                    palette,
                )
                .clicked()
                {
                    open_exports = true;
                }
                if shared::icon_text_button(
                    ui,
                    Icon::Downloads,
                    env.tr("Export Settings"),
                    false,
                    palette,
                )
                .clicked()
                {
                    trigger_export = true;
                }
            });

            if let Some((is_err, msg)) = &self.import_status {
                ui.add_space(6.0);
                status_box(ui, msg, *is_err, palette);
            }
        });

        if trigger_import {
            self.start_import_backup(env);
        }
        if trigger_export {
            let saved_lbl = env.tr("Saved").to_string();
            match portability::export_settings_json(&env.svc.store)
                .map_err(|e| e.to_string())
                .and_then(|json| {
                    env.svc
                        .store
                        .export_to_file("yt-settings.json", json.as_bytes())
                }) {
                Ok(path) => {
                    self.import_status = Some((false, format!("{saved_lbl}: {}", path.display())));
                }
                Err(err) => {
                    self.import_status = Some((true, err));
                }
            }
        }
        if open_exports {
            let dir = env.svc.store.exports_dir();
            let _ = std::fs::create_dir_all(&dir);
            platform::open_path_in_file_manager(&dir);
        }
    }

    fn start_import_backup(&mut self, env: &UiEnv<'_>) {
        if self.importing_file {
            return;
        }
        self.importing_file = true;
        self.import_status = None;
        let svc = env.svc.clone();
        let alive = Arc::clone(&self.alive);
        svc.rt.clone().spawn_blocking(move || {
            let picked = rfd::FileDialog::new()
                .add_filter("JSON", &["json"])
                .pick_file();
            let res = picked.map(|path| {
                let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
                portability::import_settings_bytes(&svc.store, &bytes).map_err(|e| e.to_string())
            });
            if alive.load(Ordering::SeqCst) {
                svc.emit(AppEvent::Custom(Box::new(SettingsEvent::ImportFinished {
                    res,
                })));
            }
        });
    }

    fn show_lan_sync_section(&mut self, ui: &mut Ui, env: &mut UiEnv<'_>, palette: Palette) {
        let mut start_host = false;
        let mut stop_host = false;
        let mut copy_uri: Option<String> = None;
        let mut trigger_client_sync = false;

        section_card(
            ui,
            env.tr("Sync Devices (Desktop ↔ Mobile)"),
            palette,
            |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(env.tr("Share from this device"))
                            .size(13.5)
                            .strong()
                            .color(palette.text_primary),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if self.lan_host_info.is_some() {
                            if shared::danger_button(ui, env.tr("Stop LAN Sync"), palette).clicked()
                            {
                                stop_host = true;
                            }
                        } else {
                            let lbl = if self.lan_host_starting {
                                env.tr("Starting...")
                            } else {
                                env.tr("Start LAN Sync")
                            };
                            let clicked = ui
                                .add_enabled_ui(!self.lan_host_starting, |ui| {
                                    shared::primary_button(ui, lbl, palette).clicked()
                                })
                                .inner;
                            if clicked {
                                start_host = true;
                            }
                        }

                        ui.add_space(4.0);
                        let can_toggle = self.lan_host_info.is_none() && !self.lan_host_starting;
                        ui.label(
                            RichText::new(env.tr("Include YouTube sign-in session"))
                                .size(12.5)
                                .color(palette.text_secondary),
                        );
                        toggle_switch(ui, &mut self.lan_host_include_auth, can_toggle, palette);
                    });
                });

                if let Some(info) = self.lan_host_info.clone() {
                    ui.add_space(10.0);
                    ui.horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing.x = 16.0;
                        let (qr_rect, _) =
                            ui.allocate_exact_size(vec2(176.0, 176.0), Sense::hover());
                        draw_qr_svg(ui.painter(), qr_rect, &info.qr_svg);
                        ui.painter().rect_stroke(
                            qr_rect,
                            CornerRadius::same(8),
                            Stroke::new(1.0, palette.border),
                            StrokeKind::Inside,
                        );

                        ui.vertical(|ui| {
                            ui.label(
                                RichText::new(env.tr("Sync code"))
                                    .size(12.0)
                                    .color(palette.text_secondary),
                            );
                            ui.label(
                                RichText::new(&info.sync_uri)
                                    .font(FontId::monospace(12.5))
                                    .color(palette.text_primary),
                            );
                            ui.add_space(8.0);
                            ui.label(
                                RichText::new(env.tr("PIN"))
                                    .size(12.0)
                                    .color(palette.text_secondary),
                            );
                            ui.label(
                                RichText::new(&info.pin)
                                    .font(FontId::monospace(18.0))
                                    .strong()
                                    .color(palette.text_primary),
                            );
                            ui.add_space(8.0);
                            let (ic, lbl) = if self.lan_host_copied_until.is_some() {
                                (Icon::Check, env.tr("Copied"))
                            } else {
                                (Icon::Copy, env.tr("Copy code"))
                            };
                            if shared::icon_text_button(ui, ic, lbl, false, palette).clicked() {
                                copy_uri = Some(info.sync_uri.clone());
                            }
                        });
                    });
                }

                if let Some((is_err, msg)) = &self.lan_host_status {
                    ui.add_space(8.0);
                    status_box(ui, msg, *is_err, palette);
                }

                row_divider(ui, palette);

                ui.label(
                    RichText::new(env.tr("Connect to another device"))
                        .size(13.5)
                        .strong()
                        .color(palette.text_primary),
                );
                ui.add_space(8.0);

                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
                    let target_w = (ui.available_width() - 280.0).clamp(200.0, 420.0);
                    let r_target = ui.add(
                        TextEdit::singleline(&mut self.lan_client_target)
                            .desired_width(target_w)
                            .interactive(!self.lan_client_syncing)
                            .hint_text(env.tr("Enter sync code (yt-sync://... or ip:port)")),
                    );
                    if r_target.changed() {
                        self.lan_client_status = None;
                    }
                    if r_target.lost_focus()
                        && ui.input(|i| i.key_pressed(Key::Enter))
                        && !self.lan_client_syncing
                        && !self.lan_client_target.trim().is_empty()
                    {
                        trigger_client_sync = true;
                    }

                    let r_pin = ui.add(
                        TextEdit::singleline(&mut self.lan_client_pin)
                            .desired_width(130.0)
                            .char_limit(12)
                            .interactive(!self.lan_client_syncing)
                            .hint_text(env.tr("PIN (optional if in code)")),
                    );
                    if r_pin.changed() {
                        self.lan_client_status = None;
                    }
                    if r_pin.lost_focus()
                        && ui.input(|i| i.key_pressed(Key::Enter))
                        && !self.lan_client_syncing
                        && !self.lan_client_target.trim().is_empty()
                    {
                        trigger_client_sync = true;
                    }

                    let can_sync =
                        !self.lan_client_syncing && !self.lan_client_target.trim().is_empty();
                    let sync_lbl = if self.lan_client_syncing {
                        env.tr("Syncing...")
                    } else {
                        env.tr("Sync Now")
                    };
                    let clicked = ui
                        .add_enabled_ui(can_sync, |ui| {
                            shared::primary_button(ui, sync_lbl, palette).clicked()
                        })
                        .inner;
                    if clicked {
                        trigger_client_sync = true;
                    }
                });

                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    toggle_switch(
                        ui,
                        &mut self.lan_client_include_auth,
                        !self.lan_client_syncing,
                        palette,
                    );
                    ui.label(
                        RichText::new(env.tr("Include / receive YouTube sign-in session"))
                            .size(12.5)
                            .color(palette.text_secondary),
                    );
                });

                if let Some((is_err, msg)) = &self.lan_client_status {
                    ui.add_space(8.0);
                    status_box(ui, msg, *is_err, palette);
                }
            },
        );

        if let Some(uri) = copy_uri {
            env.copy_text(ui.ctx(), &uri);
            self.lan_host_copied_until = Some(Instant::now() + Duration::from_millis(1600));
        }
        if stop_host {
            self.stop_lan_host();
        } else if start_host {
            self.start_lan_host(env);
        }
        if trigger_client_sync {
            self.start_lan_client_sync(env);
        }
    }

    fn stop_lan_host(&mut self) {
        self.lan_host_epoch = self.lan_host_epoch.wrapping_add(1);
        if let Some(mut host) = self.lan_host.take() {
            host.stop();
        }
        self.lan_host_info = None;
        self.lan_host_starting = false;
    }

    fn start_lan_host(&mut self, env: &UiEnv<'_>) {
        if self.lan_host_starting {
            return;
        }
        self.lan_host_epoch = self.lan_host_epoch.wrapping_add(1);
        let epoch = self.lan_host_epoch;
        self.lan_host_starting = true;
        self.lan_host_status = None;

        let include_auth = self.lan_host_include_auth;
        let svc = env.svc.clone();
        let svc_cb = env.svc.clone();
        let alive = Arc::clone(&self.alive);
        let alive_cb = Arc::clone(&self.alive);

        svc.rt.clone().spawn(async move {
            let store = Arc::clone(&svc.store);
            let res = LanSyncHost::start(
                store,
                include_auth,
                Arc::new(move |stats, auth_updated| {
                    if alive_cb.load(Ordering::SeqCst) {
                        svc_cb.emit(AppEvent::Custom(Box::new(SettingsEvent::LanHostSynced {
                            epoch,
                            stats,
                            auth_updated,
                        })));
                    }
                }),
            )
            .await;

            if !alive.load(Ordering::SeqCst) {
                if let Ok(mut host) = res {
                    host.stop();
                }
                return;
            }
            svc.emit(AppEvent::Custom(Box::new(SettingsEvent::LanHostStarted {
                epoch,
                res: res.map(LanHostHolder::new).map_err(|e| e.to_string()),
            })));
        });
    }

    fn start_lan_client_sync(&mut self, env: &UiEnv<'_>) {
        let target = self.lan_client_target.trim().to_string();
        if target.is_empty() || self.lan_client_syncing {
            return;
        }
        let pin_raw = self.lan_client_pin.trim().to_string();
        let pin_opt = (!pin_raw.is_empty()).then_some(pin_raw);
        let include_auth = self.lan_client_include_auth;

        self.lan_client_syncing = true;
        self.lan_client_status = None;

        let svc = env.svc.clone();
        let alive = Arc::clone(&self.alive);
        svc.rt.clone().spawn(async move {
            let http = svc.yt.http_client();
            let res =
                lan_sync_exchange(&http, &svc.store, &target, pin_opt.as_deref(), include_auth)
                    .await
                    .map_err(|e| e.to_string());
            if alive.load(Ordering::SeqCst) {
                svc.emit(AppEvent::Custom(Box::new(SettingsEvent::LanClientDone {
                    res,
                })));
            }
        });
    }
}

fn validate_proxy_url(raw: &str) -> Result<(), &'static str> {
    if raw.is_empty() {
        return Ok(());
    }
    if raw.chars().any(char::is_whitespace) {
        return Err("Proxy URL cannot contain spaces");
    }
    let lower = raw.to_ascii_lowercase();
    let rest = lower
        .strip_prefix("http://")
        .or_else(|| lower.strip_prefix("https://"))
        .or_else(|| lower.strip_prefix("socks5://"))
        .or_else(|| lower.strip_prefix("socks5h://"))
        .ok_or("Proxy URL must start with http://, https://, socks5://, or socks5h://")?;
    if rest.is_empty() || rest.starts_with('/') {
        return Err("Proxy URL must include a host");
    }
    Ok(())
}

fn validate_http_url(raw: &str) -> Result<(), &'static str> {
    if raw.is_empty() || raw.chars().any(char::is_whitespace) {
        return Err("Enter a valid http:// or https:// server URL");
    }
    let lower = raw.to_ascii_lowercase();
    let rest = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))
        .ok_or("Server URL must start with http:// or https://")?;
    if rest.is_empty() || rest.starts_with('/') {
        return Err("Server URL must include a host");
    }
    Ok(())
}

fn sb_category_label(lang: &str, cat: &str, default_label: &'static str) -> &'static str {
    if lang == "vi" {
        match cat {
            "sponsor" => crate::i18n::tr(lang, "Sponsor"),
            "selfpromo" => crate::i18n::tr(lang, "Self-promo"),
            "interaction" => crate::i18n::tr(lang, "Interaction"),
            "intro" => crate::i18n::tr(lang, "Intro"),
            "outro" => crate::i18n::tr(lang, "Outro"),
            "preview" => crate::i18n::tr(lang, "Preview"),
            "music_offtopic" => crate::i18n::tr(lang, "Music Off-topic"),
            "filler" => crate::i18n::tr(lang, "Filler"),
            _ => crate::i18n::tr(lang, default_label),
        }
    } else {
        crate::i18n::tr(lang, default_label)
    }
}

fn sb_action_label(act: &str, lang: &str) -> &'static str {
    match act {
        "skip" => crate::i18n::tr(lang, "Skip"),
        "mute" => crate::i18n::tr(lang, "Mute"),
        "off" => crate::i18n::tr(lang, "Off"),
        _ => crate::i18n::tr(lang, "Show on seekbar"),
    }
}

fn format_sync_summary(lang: &str, stats: &SyncMergeStats, auth_updated: bool) -> String {
    if !stats.settings_updated && !auth_updated {
        return if lang == "vi" {
            "Không có thay đổi cài đặt".to_string()
        } else {
            "No settings changes".to_string()
        };
    }
    let base = if lang == "vi" {
        "Đã đồng bộ cài đặt"
    } else {
        "Settings synced"
    };
    if auth_updated {
        if lang == "vi" {
            format!("{base} · Đã cập nhật đăng nhập")
        } else {
            format!("{base} · Sign-in updated")
        }
    } else {
        base.to_string()
    }
}

fn format_unix_local_time(ts: i64) -> Option<String> {
    let dt = DateTime::from_timestamp(ts, 0)?;
    Some(dt.with_timezone(&Local).format("%H:%M:%S").to_string())
}

fn color_from_rgb_u32(rgb: u32) -> Color32 {
    Color32::from_rgb(
        ((rgb >> 16) & 0xFF) as u8,
        ((rgb >> 8) & 0xFF) as u8,
        (rgb & 0xFF) as u8,
    )
}

fn section_card(ui: &mut Ui, title: &str, palette: Palette, body: impl FnOnce(&mut Ui)) {
    shared::surface_frame(palette).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(
            RichText::new(title)
                .size(15.5)
                .strong()
                .color(palette.text_primary),
        );
        ui.add_space(10.0);
        body(ui);
    });
}

fn setting_row(ui: &mut Ui, label: &str, palette: Palette, right: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(label).size(13.0).color(palette.text_primary));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            right(ui);
        });
    });
}

fn row_divider(ui: &mut Ui, palette: Palette) {
    ui.add_space(6.0);
    let rect = ui.allocate_space(vec2(ui.available_width(), 1.0)).1;
    ui.painter().hline(
        rect.x_range(),
        rect.center().y,
        Stroke::new(1.0, palette.border.gamma_multiply(0.55)),
    );
    ui.add_space(6.0);
}

fn status_box(ui: &mut Ui, msg: &str, is_err: bool, palette: Palette) {
    let (fill, border, ic, ic_col) = if is_err {
        (
            palette.danger.gamma_multiply(0.14),
            palette.danger.gamma_multiply(0.45),
            Icon::Warning,
            palette.danger,
        )
    } else {
        (
            palette.success.gamma_multiply(0.12),
            palette.success.gamma_multiply(0.40),
            Icon::Check,
            palette.success,
        )
    };
    Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0, border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
                draw_icon(ui.painter(), r, ic, ic_col);
                ui.label(RichText::new(msg).size(12.5).color(palette.text_primary));
            });
        });
}

fn draw_update_bar(ui: &mut Ui, width: f32, frac: Option<f32>, palette: Palette) {
    let (rect, _) = ui.allocate_exact_size(vec2(width.max(60.0), 6.0), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    ui.painter()
        .rect_filled(rect, CornerRadius::same(3), palette.bg_card);
    if let Some(f) = frac {
        let fill_w = (rect.width() * f.clamp(0.0, 1.0)).max(if f > 0.0 { 4.0 } else { 0.0 });
        if fill_w > 0.0 {
            let fill_rect = Rect::from_min_size(rect.min, vec2(fill_w, rect.height()));
            ui.painter()
                .rect_filled(fill_rect, CornerRadius::same(3), palette.accent_blue);
        }
    } else {
        let t = (ui.input(|i| i.time) as f32 * 0.9) % 1.0;
        let seg_w = rect.width() * 0.35;
        let x0 = rect.left() + (rect.width() + seg_w) * t - seg_w;
        let seg = Rect::from_min_max(
            pos2(x0.max(rect.left()), rect.top()),
            pos2((x0 + seg_w).min(rect.right()), rect.bottom()),
        );
        if seg.width() > 0.0 {
            ui.painter()
                .rect_filled(seg, CornerRadius::same(3), palette.accent_blue);
        }
        ui.ctx().request_repaint_after(Duration::from_millis(32));
    }
}

fn toggle_switch(ui: &mut Ui, on: &mut bool, enabled: bool, palette: Palette) {
    let size = vec2(38.0, 21.0);
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, mut resp) = ui.allocate_exact_size(size, sense);
    if enabled && resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    if ui.is_rect_visible(rect) {
        let how_on = ui.ctx().animate_bool_responsive(resp.id, *on);
        let radius = rect.height() * 0.5;
        let track_col = if *on {
            palette.accent_red
        } else {
            palette.bg_card_hover
        };
        let track_col = if enabled {
            track_col
        } else {
            track_col.gamma_multiply(0.55)
        };
        ui.painter().rect(
            rect,
            CornerRadius::same(radius.round() as u8),
            track_col,
            Stroke::new(1.0, if *on { track_col } else { palette.border }),
            StrokeKind::Inside,
        );
        let knob_r = radius - 3.0;
        let knob_x = egui::lerp((rect.left() + radius)..=(rect.right() - radius), how_on);
        ui.painter().circle_filled(
            pos2(knob_x, rect.center().y),
            knob_r,
            if enabled {
                Color32::WHITE
            } else {
                Color32::WHITE.gamma_multiply(0.75)
            },
        );
    }
    if enabled {
        let _ = resp.on_hover_cursor(CursorIcon::PointingHand);
    }
}
