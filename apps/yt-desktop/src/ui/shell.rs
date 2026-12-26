use crate::actions::{
    disconnect_tv, disconnect_web, format_progress_text, refresh_all_cloud_lists,
    refresh_cloud_search_history, resolve_and_navigate, saved_account_display, sign_out_account,
    sign_out_all_accounts, switch_brand_channel, switch_to_account, trigger_install_update,
};
use crate::i18n::tr;
use crate::icons::{Icon, draw_brand_logo, draw_icon};
use crate::image_cache::ImageCache;
use crate::platform::open_external_url;
use crate::state::{
    AppEvent, AuthState, Route, TOAST_DURATION, normalize_youtube_input, resolved_url_to_route,
    should_suppress_suggestions,
};
use crate::theme::Palette;
use crate::ui::shared::{UiEnv, error_banner, initial_for, primary_button, secondary_button};
use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, CursorIcon, FontId, Frame, Id, Key, Layout, Margin,
    Modifiers, Order, Rect, Response, RichText, ScrollArea, Sense, Shadow, Shape, Stroke,
    StrokeKind, TextEdit, Ui, UiBuilder, Vec2, ViewportCommand, load::SizedTexture, pos2, vec2,
};
use std::any::Any;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use yt_core::innertube::parse_youtube_url;
use yt_core::{NotificationItem, NotificationTarget, SearchFilter};

const TOP_BAR_HEIGHT: f32 = 56.0;
const SIDEBAR_EXPANDED_WIDTH: f32 = 220.0;
const SIDEBAR_COLLAPSED_WIDTH: f32 = 64.0;
const MAX_NOTIF_ITEMS: usize = 60;
const MAX_SUGGESTIONS: usize = 8;
const SIDEBAR_INITIAL_SUBS: usize = 12;
const SUGGEST_DEBOUNCE_MS: u64 = 220;

#[derive(Debug, Clone, PartialEq, Eq)]
struct SuggestEntry {
    text: String,
    is_history: bool,
}

enum ShellEvent {
    SuggestionsLoaded {
        seq: u64,
        query: String,
        items: Vec<SuggestEntry>,
    },
    NotificationsLoaded {
        seq: u64,
        auth_gen: u64,
        res: Result<(Vec<NotificationItem>, Option<String>), String>,
    },
    NotificationsMoreLoaded {
        seq: u64,
        auth_gen: u64,
        res: Result<(Vec<NotificationItem>, Option<String>), String>,
    },
    MarkAllReadDone {
        seq: u64,
        auth_gen: u64,
        prev_unseen: u64,
        succeeded: u64,
        failed: Vec<(usize, String)>,
        last_err: Option<String>,
    },
    DismissNotificationFailed {
        seq: u64,
        auth_gen: u64,
        pos: usize,
        item: Box<NotificationItem>,
        err: String,
    },
}

enum NotifRowAction {
    Open(usize),
    MarkRead(usize),
    Dismiss(usize),
}

enum AccountMenuAction {
    SwitchAccount(String),
    SwitchChannel {
        page_id: Option<String>,
        session_index: u32,
    },
    SyncAccount,
    OpenStudio,
    OpenSettings,
    ConnectMethod,
    AddAccount,
    DisconnectWeb,
    DisconnectTv,
    SignOut,
    SignOutAll,
    CloseOnly,
}

#[derive(Debug)]
pub struct ShellState {
    request_search_focus: bool,
    suggests: Vec<SuggestEntry>,
    show_suggest: bool,
    highlighted_idx: Option<usize>,
    suggest_seq: u64,
    suggest_seq_shared: Arc<AtomicU64>,
    pending_history_suggest: bool,
    history_requested_auth_ver: Option<u64>,

    show_notifs: bool,
    notifs: Vec<NotificationItem>,
    notifs_cont: Option<String>,
    notifs_loading: bool,
    notifs_loading_more: bool,
    notifs_error: Option<String>,
    notif_req_seq: u64,

    show_account_menu: bool,
    show_all_subs: bool,

    search_pill_rect: Rect,
    notif_anchor_rect: Rect,
    account_anchor_rect: Rect,
    last_nav_id: u64,
    last_auth_version: u64,
}

impl Default for ShellState {
    fn default() -> Self {
        Self::new()
    }
}

impl ShellState {
    pub fn new() -> Self {
        Self {
            request_search_focus: false,
            suggests: Vec::new(),
            show_suggest: false,
            highlighted_idx: None,
            suggest_seq: 0,
            suggest_seq_shared: Arc::new(AtomicU64::new(0)),
            pending_history_suggest: false,
            history_requested_auth_ver: None,
            show_notifs: false,
            notifs: Vec::new(),
            notifs_cont: None,
            notifs_loading: false,
            notifs_loading_more: false,
            notifs_error: None,
            notif_req_seq: 0,
            show_account_menu: false,
            show_all_subs: false,
            search_pill_rect: Rect::NOTHING,
            notif_anchor_rect: Rect::NOTHING,
            account_anchor_rect: Rect::NOTHING,
            last_nav_id: 0,
            last_auth_version: 0,
        }
    }

    pub fn focus_search(&mut self) {
        self.request_search_focus = true;
        if self.show_notifs {
            self.close_notifs();
        }
        self.show_account_menu = false;
    }

    pub fn dismiss_popovers(&mut self) -> bool {
        let had_any = self.show_suggest || self.show_notifs || self.show_account_menu;
        if self.show_suggest {
            self.bump_suggest_seq();
            self.highlighted_idx = None;
            self.show_suggest = false;
            self.pending_history_suggest = false;
        }
        if self.show_notifs {
            self.close_notifs();
        }
        if self.show_account_menu {
            self.show_account_menu = false;
        }
        had_any
    }

    pub fn handle_custom_event(&mut self, ev: &dyn Any, env: &mut UiEnv<'_>) -> bool {
        let Some(shell_ev) = ev.downcast_ref::<ShellEvent>() else {
            return false;
        };
        match shell_ev {
            ShellEvent::SuggestionsLoaded { seq, query, items } => {
                if *seq == self.suggest_seq
                    && env.nav.search_focused
                    && env.nav.search_input.trim() == query.as_str()
                {
                    self.highlighted_idx = None;
                    self.show_suggest = !items.is_empty();
                    self.suggests = items.clone();
                }
            }
            ShellEvent::NotificationsLoaded { seq, auth_gen, res } => {
                if *seq == self.notif_req_seq
                    && self.show_notifs
                    && env.svc.yt.auth_generation() == *auth_gen
                {
                    self.notifs_loading = false;
                    match res {
                        Ok((items, cont)) => {
                            let hit_cap = items.len() >= MAX_NOTIF_ITEMS;
                            let mut capped = items.clone();
                            capped.truncate(MAX_NOTIF_ITEMS);
                            self.notifs = capped;
                            self.notifs_cont = if hit_cap { None } else { cont.clone() };
                            self.notifs_error = None;
                        }
                        Err(err) => {
                            self.notifs_error = Some(err.clone());
                        }
                    }
                }
            }
            ShellEvent::NotificationsMoreLoaded { seq, auth_gen, res } => {
                if *seq == self.notif_req_seq
                    && self.show_notifs
                    && env.svc.yt.auth_generation() == *auth_gen
                {
                    self.notifs_loading_more = false;
                    match res {
                        Ok((more, next_cont)) => {
                            let remaining = MAX_NOTIF_ITEMS.saturating_sub(self.notifs.len());
                            if remaining > 0 {
                                self.notifs.extend(more.iter().take(remaining).cloned());
                            }
                            let hit_cap = self.notifs.len() >= MAX_NOTIF_ITEMS;
                            self.notifs_cont = if hit_cap { None } else { next_cont.clone() };
                        }
                        Err(err) => {
                            self.notifs_error = Some(err.clone());
                        }
                    }
                }
            }
            ShellEvent::MarkAllReadDone {
                seq,
                auth_gen,
                prev_unseen,
                succeeded,
                failed,
                last_err,
            } => {
                if let Some(err_msg) = last_err
                    && env.svc.yt.auth_generation() == *auth_gen
                {
                    if *seq == self.notif_req_seq {
                        for (idx, id) in failed {
                            if !id.is_empty() {
                                if let Some(entry) = self.notifs.iter_mut().find(|n| n.id == *id) {
                                    entry.is_read = false;
                                }
                            } else if let Some(entry) = self.notifs.get_mut(*idx) {
                                entry.is_read = false;
                            }
                        }
                        self.notifs_error = Some(err_msg.clone());
                    }
                    let failed_count = failed.len() as u64;
                    env.auth.unseen_notifs =
                        prev_unseen.saturating_sub(*succeeded).max(failed_count);
                    env.toast_err(err_msg.clone());
                }
            }
            ShellEvent::DismissNotificationFailed {
                seq,
                auth_gen,
                pos,
                item,
                err,
            } => {
                if *seq == self.notif_req_seq
                    && self.show_notifs
                    && env.svc.yt.auth_generation() == *auth_gen
                {
                    let insert_at = (*pos).min(self.notifs.len());
                    self.notifs.insert(insert_at, (**item).clone());
                    self.notifs_error = Some(err.clone());
                }
            }
        }
        true
    }

    pub fn show_top_bar(&mut self, ui: &mut Ui, env: &mut UiEnv<'_>) {
        self.sync_external_changes(env);

        let ctx = ui.ctx().clone();
        let p = env.palette;
        let lang = env.lang().to_string();

        let panel_resp = egui::Panel::top(Id::unique("yt_top_bar"))
            .exact_size(TOP_BAR_HEIGHT)
            .resizable(false)
            .show_separator_line(false)
            .frame(
                Frame::new()
                    .fill(p.bg_surface)
                    .stroke(Stroke::NONE)
                    .inner_margin(Margin::symmetric(12, 8)),
            )
            .show(ui, |ui| {
                let (bar_rect, _) = ui.allocate_exact_size(
                    vec2(ui.available_width(), TOP_BAR_HEIGHT - 16.0),
                    Sense::hover(),
                );

                let left_end_x = self.render_top_bar_left(ui, bar_rect, env, &lang);
                let right_start_x = self.render_top_bar_right(ui, bar_rect, env, &lang);

                let gap_w = (right_start_x - left_end_x - 32.0).max(160.0);
                let pill_w = gap_w.min(560.0);
                let min_x = left_end_x + 16.0;
                let max_x = (right_start_x - 16.0 - pill_w).max(min_x);
                let pill_x = (bar_rect.center().x - pill_w * 0.5).clamp(min_x, max_x);
                let pill_rect = Rect::from_min_size(
                    pos2(pill_x, bar_rect.center().y - 18.0),
                    vec2(pill_w, 36.0),
                );
                self.search_pill_rect = pill_rect;
                self.render_search_pill(ui, pill_rect, env, &lang);
            });

        let outer = panel_resp.response.rect;
        ui.painter().hline(
            outer.x_range(),
            outer.bottom() - 0.5,
            Stroke::new(1.0, p.border),
        );

        self.show_suggestions_popover(&ctx, env);
        self.show_notifications_popover(&ctx, env, &lang);
        self.show_account_popover(&ctx, env, &lang);
    }

    pub fn show_sidebar(&mut self, ui: &mut Ui, env: &mut UiEnv<'_>) {
        let p = env.palette;
        let lang = env.lang().to_string();
        let collapsed = env.nav.sidebar_collapsed;
        let width = if collapsed {
            SIDEBAR_COLLAPSED_WIDTH
        } else {
            SIDEBAR_EXPANDED_WIDTH
        };
        let cur = env.nav.current().clone();

        let panel_resp = egui::Panel::left(Id::unique("yt_sidebar"))
            .exact_size(width)
            .resizable(false)
            .show_separator_line(false)
            .frame(
                Frame::new()
                    .fill(p.bg_surface)
                    .stroke(Stroke::NONE)
                    .inner_margin(Margin::symmetric(if collapsed { 8 } else { 10 }, 10)),
            )
            .show(ui, |ui| {
                ScrollArea::vertical()
                    .id_salt("yt_sidebar_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 3.0;

                        if sidebar_nav_item(
                            ui,
                            Icon::Home,
                            tr(&lang, "Home"),
                            matches!(cur, Route::Home),
                            collapsed,
                            p,
                        )
                        .clicked()
                        {
                            self.dismiss_popovers();
                            if matches!(env.nav.current(), Route::Home) {
                                refresh_home_feed(env);
                            } else {
                                env.nav.navigate(Route::Home);
                            }
                        }

                        if sidebar_nav_item(
                            ui,
                            Icon::Shorts,
                            tr(&lang, "Shorts"),
                            matches!(cur, Route::Shorts { .. }),
                            collapsed,
                            p,
                        )
                        .clicked()
                        {
                            self.dismiss_popovers();
                            env.nav.navigate(Route::Shorts { video_id: None });
                        }

                        if sidebar_nav_item(
                            ui,
                            Icon::Subscriptions,
                            tr(&lang, "Subscriptions"),
                            matches!(cur, Route::Subscriptions),
                            collapsed,
                            p,
                        )
                        .clicked()
                        {
                            self.dismiss_popovers();
                            env.nav.navigate(Route::Subscriptions);
                        }

                        sidebar_divider(ui, p);
                        if !collapsed {
                            sidebar_section_title(ui, tr(&lang, "You"), p);
                        }

                        if sidebar_nav_item(
                            ui,
                            Icon::History,
                            tr(&lang, "History"),
                            matches!(&cur, Route::Library { tab } if tab == "history"),
                            collapsed,
                            p,
                        )
                        .clicked()
                        {
                            self.dismiss_popovers();
                            env.nav.navigate(Route::library_history());
                        }

                        if sidebar_nav_item(
                            ui,
                            Icon::Playlist,
                            tr(&lang, "Playlists"),
                            matches!(&cur, Route::Library { tab } if tab == "playlists" || tab == "saved"),
                            collapsed,
                            p,
                        )
                        .clicked()
                        {
                            self.dismiss_popovers();
                            env.nav.navigate(Route::Library {
                                tab: "playlists".into(),
                            });
                        }

                        if sidebar_nav_item(
                            ui,
                            Icon::WatchLater,
                            tr(&lang, "Watch Later"),
                            matches!(&cur, Route::Playlist { playlist_id } if playlist_id == "WL"),
                            collapsed,
                            p,
                        )
                        .clicked()
                        {
                            self.dismiss_popovers();
                            env.nav.navigate(Route::Playlist {
                                playlist_id: "WL".into(),
                            });
                        }

                        if sidebar_nav_item(
                            ui,
                            Icon::Liked,
                            tr(&lang, "Liked Videos"),
                            matches!(&cur, Route::Playlist { playlist_id } if playlist_id == "LL"),
                            collapsed,
                            p,
                        )
                        .clicked()
                        {
                            self.dismiss_popovers();
                            env.nav.navigate(Route::Playlist {
                                playlist_id: "LL".into(),
                            });
                        }

                        if sidebar_nav_item(
                            ui,
                            Icon::Studio,
                            tr(&lang, "Studio"),
                            matches!(cur, Route::Studio { .. }),
                            collapsed,
                            p,
                        )
                        .clicked()
                        {
                            self.dismiss_popovers();
                            env.nav.navigate(Route::studio("videos"));
                        }

                        if sidebar_nav_item(
                            ui,
                            Icon::Downloads,
                            tr(&lang, "Downloads"),
                            matches!(cur, Route::Downloads),
                            collapsed,
                            p,
                        )
                        .clicked()
                        {
                            self.dismiss_popovers();
                            env.nav.navigate(Route::Downloads);
                        }

                        if sidebar_nav_item(
                            ui,
                            Icon::Settings,
                            tr(&lang, "Settings"),
                            matches!(cur, Route::Settings),
                            collapsed,
                            p,
                        )
                        .clicked()
                        {
                            self.dismiss_popovers();
                            env.nav.navigate(Route::Settings);
                        }

                        if !collapsed && !env.auth.cloud_subscriptions.is_empty() {
                            sidebar_divider(ui, p);
                            sidebar_section_title(ui, tr(&lang, "Subscriptions"), p);

                            let total = env.auth.cloud_subscriptions.len();
                            let limit = if self.show_all_subs {
                                total
                            } else {
                                SIDEBAR_INITIAL_SUBS.min(total)
                            };
                            let mut open_channel: Option<String> = None;

                            for sub in env.auth.cloud_subscriptions.iter().take(limit) {
                                let is_active = matches!(
                                    &cur,
                                    Route::Channel { channel_id } if channel_id == &sub.id
                                );
                                if sidebar_channel_item(
                                    ui,
                                    sub.avatar.as_deref(),
                                    &sub.name,
                                    is_active,
                                    env.images,
                                    p,
                                )
                                .clicked()
                                {
                                    open_channel = Some(sub.id.clone());
                                }
                            }

                            if let Some(cid) = open_channel {
                                self.dismiss_popovers();
                                env.nav.navigate(Route::Channel { channel_id: cid });
                            }

                            if total > SIDEBAR_INITIAL_SUBS {
                                let (icon, label) = if self.show_all_subs {
                                    (Icon::ChevronUp, tr(&lang, "Show less").to_string())
                                } else {
                                    (
                                        Icon::ChevronDown,
                                        format!(
                                            "{} ({})",
                                            tr(&lang, "Show more"),
                                            total - SIDEBAR_INITIAL_SUBS
                                        ),
                                    )
                                };
                                if sidebar_toggle_more_item(ui, icon, &label, p).clicked() {
                                    self.show_all_subs = !self.show_all_subs;
                                }
                            }
                        }
                    });
            });

        let outer = panel_resp.response.rect;
        ui.painter().vline(
            outer.right() - 0.5,
            outer.y_range(),
            Stroke::new(1.0, p.border),
        );
    }

    pub fn show_update_banner(&mut self, ui: &mut Ui, env: &mut UiEnv<'_>) {
        if env.queue.is_fullscreen
            || matches!(env.nav.current(), Route::Shorts { .. })
            || env.update.dismissed
        {
            return;
        }
        let Some(rel) = env.update.available.clone() else {
            return;
        };

        let p = env.palette;
        let lang = env.lang().to_string();
        let downloading = env.update.downloading;
        let prog = env.update.progress.clone();
        let err_msg = env.update.error.clone();
        let status_msg = env.update.status.clone();

        let frac = prog.as_ref().and_then(|pr| {
            pr.total_bytes
                .filter(|&t| t > 0)
                .map(|t| (pr.downloaded_bytes as f32 / t as f32).clamp(0.0, 1.0))
        });
        let version_label = format!("v{}", rel.version);
        let primary_label = if downloading {
            prog.as_ref()
                .map(|pr| format_progress_text(&lang, pr))
                .unwrap_or_else(|| tr(&lang, "Downloading...").to_string())
        } else if rel.asset_url.is_some() {
            tr(&lang, "Update now").to_string()
        } else {
            tr(&lang, "Open release page").to_string()
        };

        let mut trigger_primary = false;
        let mut trigger_skip = false;

        let panel_resp = egui::Panel::top(Id::unique("yt_update_banner"))
            .resizable(false)
            .show_separator_line(false)
            .frame(
                Frame::new()
                    .fill(p.bg_elevated)
                    .stroke(Stroke::NONE)
                    .inner_margin(Margin::symmetric(16, 10)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let (icon_rect, _) = ui.allocate_exact_size(Vec2::splat(18.0), Sense::hover());
                    draw_icon(ui.painter(), icon_rect, Icon::Downloads, p.accent_blue);
                    ui.add_space(6.0);

                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 3.0;
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(tr(&lang, "Update available"))
                                    .size(13.5)
                                    .strong()
                                    .color(p.text_primary),
                            );
                            pill_tag(
                                ui,
                                &version_label,
                                p.accent_blue.gamma_multiply(0.18),
                                p.accent_blue,
                            );
                        });

                        if let Some(err) = &err_msg {
                            ui.label(RichText::new(err).size(12.0).color(p.danger));
                        } else if let Some(msg) = &status_msg {
                            ui.label(RichText::new(msg).size(12.0).color(p.text_secondary));
                        } else if let Some(pr) = &prog {
                            ui.label(
                                RichText::new(format_progress_text(&lang, pr))
                                    .size(12.0)
                                    .color(p.text_secondary),
                            );
                        }
                    });

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;

                        if !downloading && secondary_button(ui, tr(&lang, "Skip"), p).clicked() {
                            trigger_skip = true;
                        }

                        let primary_resp = ui
                            .add_enabled_ui(!downloading, |ui| {
                                primary_button(ui, &primary_label, p)
                            })
                            .inner;
                        if primary_resp.clicked() {
                            trigger_primary = true;
                        }

                        if downloading {
                            ui.add_space(8.0);
                            let bar_w = ui.available_width().clamp(0.0, 180.0);
                            if bar_w >= 48.0 {
                                draw_update_progress_bar(ui, bar_w, frac, p);
                            }
                        }
                    });
                });
            });

        let outer = panel_resp.response.rect;
        ui.painter().hline(
            outer.x_range(),
            outer.bottom() - 0.5,
            Stroke::new(1.0, p.border),
        );

        if trigger_primary {
            if rel.asset_url.is_some() {
                env.update.downloading = true;
                env.update.error = None;
                env.update.status = None;
                trigger_install_update(env.svc, rel);
            } else {
                open_external_url(&rel.html_url);
            }
        } else if trigger_skip {
            let ver = rel.version;
            env.apply_settings(|st| {
                st.skipped_update_version = Some(ver);
            });
            env.update.dismissed = true;
        }
    }

    pub fn show_toast(&self, ctx: &egui::Context, env: &UiEnv<'_>) {
        let Some(toast) = &env.nav.toast else {
            return;
        };
        let elapsed = toast.created_at.elapsed();
        if elapsed >= TOAST_DURATION {
            return;
        }

        let total_ms = TOAST_DURATION.as_millis() as f32;
        let elapsed_ms = elapsed.as_millis() as f32;
        let alpha = if elapsed_ms < 120.0 {
            (elapsed_ms / 120.0).clamp(0.0, 1.0)
        } else if elapsed_ms > total_ms - 220.0 {
            ((total_ms - elapsed_ms) / 220.0).clamp(0.0, 1.0)
        } else {
            1.0
        };

        if elapsed_ms < 120.0 || elapsed_ms >= total_ms - 240.0 {
            ctx.request_repaint_after(Duration::from_millis(16));
        } else {
            let until_fade = TOAST_DURATION
                .saturating_sub(Duration::from_millis(240))
                .saturating_sub(elapsed);
            ctx.request_repaint_after(until_fade.max(Duration::from_millis(16)));
        }

        let p = env.palette;
        let fill = if toast.is_error {
            if p.is_light {
                Color32::from_rgb(0xFE, 0xF2, 0xF2)
            } else {
                Color32::from_rgb(0x2F, 0x16, 0x1B)
            }
        } else {
            p.bg_elevated
        };
        let border = if toast.is_error {
            p.danger.gamma_multiply(0.75)
        } else {
            p.border
        };
        let text_color = if toast.is_error && p.is_light {
            p.danger
        } else {
            p.text_primary
        };
        let shadow_alpha = ((if p.is_light { 38.0 } else { 132.0 }) * alpha)
            .round()
            .clamp(0.0, 255.0) as u8;
        let max_text_w = (ctx.content_rect().width() - 64.0).clamp(200.0, 520.0);

        egui::Area::new(Id::unique("yt_global_toast"))
            .order(Order::Tooltip)
            .interactable(false)
            .movable(false)
            .anchor(Align2::CENTER_BOTTOM, vec2(0.0, -24.0))
            .show(ctx, |ui| {
                Frame::new()
                    .fill(fill.gamma_multiply(alpha))
                    .stroke(Stroke::new(1.0, border.gamma_multiply(alpha)))
                    .corner_radius(CornerRadius::same(20))
                    .inner_margin(Margin::symmetric(16, 9))
                    .shadow(Shadow {
                        offset: [0, 8],
                        blur: 24,
                        spread: 0,
                        color: Color32::from_black_alpha(shadow_alpha),
                    })
                    .show(ui, |ui| {
                        ui.set_max_width(max_text_w);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            if toast.is_error {
                                let (icon_rect, _) =
                                    ui.allocate_exact_size(Vec2::splat(15.0), Sense::hover());
                                draw_icon(
                                    ui.painter(),
                                    icon_rect,
                                    Icon::Warning,
                                    p.danger.gamma_multiply(alpha),
                                );
                            }
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&toast.text)
                                        .size(13.0)
                                        .color(text_color.gamma_multiply(alpha)),
                                )
                                .wrap(),
                            );
                        });
                    });
            });
    }

    fn sync_external_changes(&mut self, env: &mut UiEnv<'_>) {
        let nav_id = env.nav.current_nav_id();
        if nav_id != self.last_nav_id {
            self.last_nav_id = nav_id;
            let new_query = match env.nav.current() {
                Route::Search { query, .. } if env.nav.search_input != *query => {
                    Some(query.clone())
                }
                _ => None,
            };
            if let Some(query) = new_query {
                env.nav.search_input = query;
                self.suggests.clear();
            }
            self.dismiss_popovers();
        }

        if env.auth.version != self.last_auth_version {
            self.last_auth_version = env.auth.version;
            self.history_requested_auth_ver = None;
            self.close_notifs();
            if !env.auth.signed_in {
                self.show_account_menu = false;
                self.show_all_subs = false;
            }
        }

        if !env.auth.has_web && self.show_notifs {
            self.close_notifs();
        }

        if self.pending_history_suggest
            && env.nav.search_focused
            && env.nav.search_input.trim().is_empty()
            && !env.auth.cloud_search_history.is_empty()
        {
            let recent = cloud_recent_suggestions(env.auth, "", 6);
            self.highlighted_idx = None;
            self.show_suggest = !recent.is_empty();
            self.suggests = recent;
            self.pending_history_suggest = false;
        }
    }

    fn bump_suggest_seq(&mut self) -> u64 {
        self.suggest_seq = self.suggest_seq.wrapping_add(1);
        self.suggest_seq_shared
            .store(self.suggest_seq, Ordering::Release);
        self.suggest_seq
    }

    fn close_notifs(&mut self) {
        self.show_notifs = false;
        let needs_reset = !self.notifs.is_empty()
            || self.notifs_cont.is_some()
            || self.notifs_loading
            || self.notifs_loading_more
            || self.notifs_error.is_some();
        if needs_reset {
            self.notif_req_seq = self.notif_req_seq.wrapping_add(1);
            self.notifs.clear();
            self.notifs_cont = None;
            self.notifs_loading = false;
            self.notifs_loading_more = false;
            self.notifs_error = None;
        }
    }

    fn load_notifications(&mut self, env: &mut UiEnv<'_>) {
        self.notif_req_seq = self.notif_req_seq.wrapping_add(1);
        let req_seq = self.notif_req_seq;
        let auth_gen = env.svc.yt.auth_generation();
        self.notifs_loading = true;
        self.notifs_loading_more = false;
        self.notifs_error = None;

        let svc = env.svc.clone();
        svc.rt.clone().spawn(async move {
            let res = svc.yt.notifications().await.map_err(|e| e.to_string());
            svc.emit(AppEvent::Custom(Box::new(
                ShellEvent::NotificationsLoaded {
                    seq: req_seq,
                    auth_gen,
                    res,
                },
            )));
        });
    }

    fn load_more_notifications(&mut self, token: String, env: &mut UiEnv<'_>) {
        let req_seq = self.notif_req_seq;
        let auth_gen = env.svc.yt.auth_generation();
        self.notifs_loading_more = true;
        self.notifs_error = None;

        let svc = env.svc.clone();
        svc.rt.clone().spawn(async move {
            let res = svc
                .yt
                .notifications_continue(&token)
                .await
                .map_err(|e| e.to_string());
            svc.emit(AppEvent::Custom(Box::new(
                ShellEvent::NotificationsMoreLoaded {
                    seq: req_seq,
                    auth_gen,
                    res,
                },
            )));
        });
    }

    fn mark_all_notifications_read(&mut self, env: &mut UiEnv<'_>) {
        let prev_unseen = env.auth.unseen_notifs;
        let req_seq = self.notif_req_seq;
        let auth_gen = env.svc.yt.auth_generation();

        let mut targets: Vec<(usize, String, String)> = Vec::new();
        for (idx, entry) in self.notifs.iter_mut().enumerate() {
            if !entry.is_read {
                entry.is_read = true;
                if let Some(params) = entry.record_click_params.clone() {
                    targets.push((idx, entry.id.clone(), params));
                }
            }
        }
        env.auth.unseen_notifs = 0;
        self.notifs_error = None;

        if targets.is_empty() {
            return;
        }

        let svc = env.svc.clone();
        svc.rt.clone().spawn(async move {
            let mut failed: Vec<(usize, String)> = Vec::new();
            let mut succeeded = 0u64;
            let mut last_err: Option<String> = None;

            for (idx, id, params) in targets {
                match svc.yt.mark_notification_read(&params).await {
                    Ok(()) => succeeded += 1,
                    Err(err) => {
                        failed.push((idx, id));
                        last_err = Some(err.to_string());
                    }
                }
            }

            if last_err.is_some() {
                svc.emit(AppEvent::Custom(Box::new(ShellEvent::MarkAllReadDone {
                    seq: req_seq,
                    auth_gen,
                    prev_unseen,
                    succeeded,
                    failed,
                    last_err,
                })));
            }
        });
    }

    fn submit_search(&mut self, raw: String, env: &mut UiEnv<'_>) {
        let trimmed = raw.trim().to_string();
        if trimmed.is_empty() {
            return;
        }

        self.bump_suggest_seq();
        self.highlighted_idx = None;
        self.show_suggest = false;
        self.pending_history_suggest = false;
        if self.show_notifs {
            self.close_notifs();
        }
        self.show_account_menu = false;

        if normalize_youtube_input(&trimmed).is_none() {
            env.auth.record_cloud_search_query(&trimmed);
        }
        resolve_and_navigate(env.svc, trimmed, SearchFilter::default());
    }

    fn trigger_search_suggestions(&mut self, env: &UiEnv<'_>) {
        let req_seq = self.bump_suggest_seq();
        self.highlighted_idx = None;
        self.pending_history_suggest = false;

        let trimmed = env.nav.search_input.trim().to_string();
        if trimmed.is_empty() {
            let recent = cloud_recent_suggestions(env.auth, "", 6);
            self.show_suggest = !recent.is_empty();
            self.suggests = recent;
            if self.suggests.is_empty()
                && env.auth.signed_in
                && env.auth.cloud_search_history.is_empty()
            {
                self.request_history_if_needed(env);
            }
            return;
        }

        if should_suppress_suggestions(&trimmed) {
            self.suggests.clear();
            self.show_suggest = false;
            return;
        }

        let history = cloud_recent_suggestions(env.auth, &trimmed, 3);
        let svc = env.svc.clone();
        let seq_atomic = Arc::clone(&self.suggest_seq_shared);
        let query = trimmed;

        svc.rt.clone().spawn(async move {
            tokio::time::sleep(Duration::from_millis(SUGGEST_DEBOUNCE_MS)).await;
            if seq_atomic.load(Ordering::Acquire) != req_seq {
                return;
            }
            let remote = svc.yt.suggestions(&query).await.unwrap_or_default();
            if seq_atomic.load(Ordering::Acquire) != req_seq {
                return;
            }
            let items = merge_suggestions(history, remote, MAX_SUGGESTIONS);
            svc.emit(AppEvent::Custom(Box::new(ShellEvent::SuggestionsLoaded {
                seq: req_seq,
                query,
                items,
            })));
        });
    }

    fn request_history_if_needed(&mut self, env: &UiEnv<'_>) {
        self.pending_history_suggest = true;
        if self.history_requested_auth_ver != Some(env.auth.version) {
            self.history_requested_auth_ver = Some(env.auth.version);
            refresh_cloud_search_history(env.svc);
        }
    }

    fn on_search_focused(&mut self, env: &UiEnv<'_>) {
        if self.show_notifs {
            self.close_notifs();
        }
        self.show_account_menu = false;

        let trimmed = env.nav.search_input.trim();
        if trimmed.is_empty() {
            let recent = cloud_recent_suggestions(env.auth, "", 6);
            if !recent.is_empty() {
                self.highlighted_idx = None;
                self.suggests = recent;
                self.show_suggest = true;
            } else if env.auth.signed_in && env.auth.cloud_search_history.is_empty() {
                self.request_history_if_needed(env);
            }
        } else if !should_suppress_suggestions(trimmed) && !self.suggests.is_empty() {
            self.show_suggest = true;
        }
    }

    fn render_top_bar_left(
        &mut self,
        ui: &mut Ui,
        bar_rect: Rect,
        env: &mut UiEnv<'_>,
        lang: &str,
    ) -> f32 {
        let p = env.palette;
        let can_back = env.nav.can_back();
        let can_forward = env.nav.can_forward();

        let resp = ui.scope_builder(
            UiBuilder::new()
                .id_salt("yt_topbar_left")
                .max_rect(bar_rect)
                .layout(Layout::left_to_right(Align::Center)),
            |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;

                if top_bar_icon_badge_button(
                    ui,
                    Icon::Menu,
                    false,
                    0,
                    tr(lang, "Toggle sidebar"),
                    true,
                    p,
                )
                .clicked()
                {
                    env.nav.toggle_sidebar();
                }

                if top_bar_icon_badge_button(
                    ui,
                    Icon::Back,
                    false,
                    0,
                    tr(lang, "Back"),
                    can_back,
                    p,
                )
                .clicked()
                {
                    if env.queue.is_fullscreen {
                        env.queue.is_fullscreen = false;
                        ui.ctx()
                            .send_viewport_cmd(ViewportCommand::Fullscreen(false));
                    }
                    env.nav.back();
                }

                if top_bar_icon_badge_button(
                    ui,
                    Icon::Forward,
                    false,
                    0,
                    tr(lang, "Forward"),
                    can_forward,
                    p,
                )
                .clicked()
                {
                    env.nav.forward();
                }

                ui.add_space(4.0);

                if brand_button(ui, p).clicked() {
                    self.dismiss_popovers();
                    if matches!(env.nav.current(), Route::Home) {
                        refresh_home_feed(env);
                    } else {
                        env.nav.navigate(Route::Home);
                    }
                }
            },
        );
        resp.response.rect.right()
    }

    fn render_top_bar_right(
        &mut self,
        ui: &mut Ui,
        bar_rect: Rect,
        env: &mut UiEnv<'_>,
        lang: &str,
    ) -> f32 {
        let p = env.palette;
        let active_uploads = env.auth.active_uploads as u64;
        let queue_len = env.queue.queue.len() as u64;
        let queue_open = env.queue.show_queue;
        let has_web = env.auth.has_web;
        let unseen_notifs = env.auth.unseen_notifs;
        let signed_in = env.auth.signed_in;
        let show_notifs = self.show_notifs;
        let show_account = self.show_account_menu;

        let mut click_upload = false;
        let mut click_queue = false;
        let mut click_notifs = false;
        let mut click_sign_in = false;
        let mut click_account = false;
        let mut notif_rect = self.notif_anchor_rect;
        let mut account_rect = self.account_anchor_rect;

        let resp = ui.scope_builder(
            UiBuilder::new()
                .id_salt("yt_topbar_right")
                .max_rect(bar_rect)
                .layout(Layout::right_to_left(Align::Center)),
            |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;

                if signed_in {
                    let (acc_name, acc_av) = account_display_fields(env.auth);
                    let av_resp = top_bar_avatar_button(
                        ui,
                        acc_av.as_deref(),
                        &acc_name,
                        show_account,
                        tr(lang, "Account"),
                        env.images,
                        p,
                    );
                    account_rect = av_resp.rect;
                    if av_resp.clicked() {
                        click_account = true;
                    }
                } else if primary_button(ui, tr(lang, "Sign in"), p).clicked() {
                    click_sign_in = true;
                }

                if has_web {
                    let bell_resp = top_bar_icon_badge_button(
                        ui,
                        Icon::Bell,
                        show_notifs,
                        unseen_notifs,
                        tr(lang, "Notifications"),
                        true,
                        p,
                    );
                    notif_rect = bell_resp.rect;
                    if bell_resp.clicked() {
                        click_notifs = true;
                    }
                }

                if top_bar_icon_badge_button(
                    ui,
                    Icon::Queue,
                    queue_open,
                    queue_len,
                    tr(lang, "Playback queue"),
                    true,
                    p,
                )
                .clicked()
                {
                    click_queue = true;
                }

                if top_bar_icon_badge_button(
                    ui,
                    Icon::Upload,
                    matches!(env.nav.current(), Route::Studio { tab } if tab == "upload"),
                    active_uploads,
                    tr(lang, "Create"),
                    true,
                    p,
                )
                .clicked()
                {
                    click_upload = true;
                }
            },
        );

        self.notif_anchor_rect = notif_rect;
        self.account_anchor_rect = account_rect;

        if click_upload {
            self.dismiss_popovers();
            env.nav.navigate(Route::studio("upload"));
        } else if click_queue {
            self.dismiss_popovers();
            env.queue.show_queue = !env.queue.show_queue;
        } else if click_notifs {
            self.bump_suggest_seq();
            self.highlighted_idx = None;
            self.show_suggest = false;
            self.show_account_menu = false;
            if self.show_notifs {
                self.close_notifs();
            } else {
                self.show_notifs = true;
                env.auth.unseen_notifs = 0;
                self.load_notifications(env);
            }
        } else if click_sign_in {
            self.dismiss_popovers();
            env.auth.open_add_account();
        } else if click_account {
            self.bump_suggest_seq();
            self.highlighted_idx = None;
            self.show_suggest = false;
            if self.show_notifs {
                self.close_notifs();
            }
            self.show_account_menu = !self.show_account_menu;
        }

        resp.response.rect.left()
    }

    fn render_search_pill(
        &mut self,
        ui: &mut Ui,
        pill_rect: Rect,
        env: &mut UiEnv<'_>,
        lang: &str,
    ) {
        let ctx = ui.ctx().clone();
        let p = env.palette;
        let search_id = Id::unique("yt_global_search");

        let mut newly_focused_by_shortcut = false;
        if self.request_search_focus {
            self.request_search_focus = false;
            ctx.memory_mut(|m| m.request_focus(search_id));
            newly_focused_by_shortcut = true;
        }

        let has_focus_before = ctx.memory(|m| m.has_focus(search_id));
        let mut submit_query: Option<String> = None;

        if has_focus_before {
            let len = self.suggests.len();
            if len > 0 && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowDown)) {
                self.show_suggest = true;
                let next = match self.highlighted_idx {
                    None => 0,
                    Some(idx) => (idx + 1) % len,
                };
                self.highlighted_idx = Some(next);
            } else if len > 0 && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowUp)) {
                self.show_suggest = true;
                let next = match self.highlighted_idx {
                    None | Some(0) => len - 1,
                    Some(idx) => idx - 1,
                };
                self.highlighted_idx = Some(next);
            } else if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
                self.bump_suggest_seq();
                self.highlighted_idx = None;
                self.show_suggest = false;
                self.pending_history_suggest = false;
                ctx.memory_mut(|m| m.surrender_focus(search_id));
            } else if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter)) {
                if self.show_suggest
                    && let Some(idx) = self.highlighted_idx
                    && let Some(entry) = self.suggests.get(idx).cloned()
                {
                    env.nav.search_input = entry.text.clone();
                    submit_query = Some(entry.text);
                } else {
                    submit_query = Some(env.nav.search_input.clone());
                }
                ctx.memory_mut(|m| m.surrender_focus(search_id));
            }
        }

        let pill_fill = if p.is_light {
            p.bg_canvas
        } else {
            Color32::from_rgb(0x13, 0x13, 0x18)
        };
        let border_stroke = if has_focus_before || newly_focused_by_shortcut {
            Stroke::new(1.5, p.accent_blue)
        } else {
            Stroke::new(1.0, p.border)
        };

        ui.painter().rect(
            pill_rect,
            CornerRadius::same(18),
            pill_fill,
            border_stroke,
            StrokeKind::Inside,
        );

        let submit_w = 46.0;
        let has_text = !env.nav.search_input.is_empty();
        let clear_w = if has_text { 28.0 } else { 0.0 };
        let input_left = pill_rect.left() + 14.0;
        let input_right = (pill_rect.right() - submit_w - clear_w - 4.0).max(input_left + 40.0);
        let input_rect = Rect::from_min_max(
            pos2(input_left, pill_rect.top() + 3.0),
            pos2(input_right, pill_rect.bottom() - 3.0),
        );

        let text_out = ui
            .scope_builder(
                UiBuilder::new()
                    .id_salt("yt_search_input_box")
                    .max_rect(input_rect)
                    .layout(Layout::left_to_right(Align::Center)),
                |ui| {
                    TextEdit::singleline(&mut env.nav.search_input)
                        .id(search_id)
                        .frame(Frame::NONE)
                        .hint_text(
                            RichText::new(tr(lang, "Search videos or paste YouTube URL"))
                                .size(13.5)
                                .color(p.text_muted),
                        )
                        .font(FontId::proportional(13.5))
                        .text_color(p.text_primary)
                        .desired_width(input_rect.width())
                        .align(Align2::LEFT_CENTER)
                        .show(ui)
                },
            )
            .inner;

        let text_resp = text_out.response;
        env.nav.search_focused = text_resp.has_focus();

        if has_text {
            let clear_rect = Rect::from_center_size(
                pos2(pill_rect.right() - submit_w - 15.0, pill_rect.center().y),
                Vec2::splat(24.0),
            );
            let clear_resp = ui
                .interact(clear_rect, Id::unique("yt_search_clear_btn"), Sense::click())
                .on_hover_cursor(CursorIcon::PointingHand)
                .on_hover_text(tr(lang, "Clear search"));
            if clear_resp.hovered() {
                ui.painter()
                    .circle_filled(clear_rect.center(), 12.0, p.bg_card_hover);
            }
            let icon_rect = Rect::from_center_size(clear_rect.center(), Vec2::splat(13.0));
            draw_icon(ui.painter(), icon_rect, Icon::Close, p.text_secondary);

            if clear_resp.clicked() {
                env.nav.search_input.clear();
                self.bump_suggest_seq();
                self.highlighted_idx = None;
                let recent = cloud_recent_suggestions(env.auth, "", 6);
                self.show_suggest = !recent.is_empty();
                self.suggests = recent;
                if self.suggests.is_empty()
                    && env.auth.signed_in
                    && env.auth.cloud_search_history.is_empty()
                {
                    self.request_history_if_needed(env);
                }
                ctx.memory_mut(|m| m.request_focus(search_id));
                env.nav.search_focused = true;
            }
        }

        let submit_rect = Rect::from_min_max(
            pos2(pill_rect.right() - submit_w, pill_rect.top() + 1.0),
            pos2(pill_rect.right() - 1.0, pill_rect.bottom() - 1.0),
        );
        let submit_resp = ui
            .interact(submit_rect, Id::unique("yt_search_submit_btn"), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand)
            .on_hover_text(tr(lang, "Search"));
        let submit_bg = if submit_resp.hovered() {
            p.bg_card_hover
        } else {
            p.bg_card
        };
        ui.painter().rect_filled(
            submit_rect,
            CornerRadius {
                nw: 0,
                sw: 0,
                ne: 17,
                se: 17,
            },
            submit_bg,
        );
        ui.painter().vline(
            submit_rect.left(),
            pill_rect.top() + 1.0..=pill_rect.bottom() - 1.0,
            Stroke::new(1.0, p.border),
        );
        let search_icon_rect = Rect::from_center_size(submit_rect.center(), Vec2::splat(16.0));
        draw_icon(ui.painter(), search_icon_rect, Icon::Search, p.text_primary);

        if submit_resp.clicked() {
            submit_query = Some(env.nav.search_input.clone());
            ctx.memory_mut(|m| m.surrender_focus(search_id));
        }

        if submit_query.is_none()
            && text_resp.lost_focus()
            && ctx.input(|i| i.key_pressed(Key::Enter))
        {
            if self.show_suggest
                && let Some(idx) = self.highlighted_idx
                && let Some(entry) = self.suggests.get(idx).cloned()
            {
                env.nav.search_input = entry.text.clone();
                submit_query = Some(entry.text);
            } else {
                submit_query = Some(env.nav.search_input.clone());
            }
        }

        if let Some(q) = submit_query {
            self.submit_search(q, env);
            return;
        }

        if text_resp.gained_focus() || newly_focused_by_shortcut {
            self.on_search_focused(env);
        }

        if text_resp.changed() {
            self.trigger_search_suggestions(env);
        }
    }

    fn show_suggestions_popover(&mut self, ctx: &egui::Context, env: &mut UiEnv<'_>) {
        if !self.show_suggest || self.suggests.is_empty() || !self.search_pill_rect.is_positive() {
            return;
        }

        let p = env.palette;
        let width = self.search_pill_rect.width().max(180.0);
        let pos = pos2(
            self.search_pill_rect.left(),
            self.search_pill_rect.bottom() + 4.0,
        );
        let mut picked: Option<String> = None;

        let area_resp = egui::Area::new(Id::unique("yt_search_suggestions"))
            .order(Order::Foreground)
            .movable(false)
            .fixed_pos(pos)
            .show(ctx, |ui| {
                Frame::new()
                    .fill(p.bg_elevated)
                    .stroke(Stroke::new(1.0, p.border))
                    .corner_radius(CornerRadius::same(12))
                    .inner_margin(Margin::symmetric(6, 6))
                    .shadow(ui.visuals().popup_shadow)
                    .show(ui, |ui| {
                        ui.set_width((width - 12.0).max(160.0));
                        ui.spacing_mut().item_spacing.y = 2.0;

                        for (idx, entry) in self.suggests.iter().enumerate() {
                            let is_active = self.highlighted_idx == Some(idx);
                            let row_w = ui.available_width();
                            let (rect, resp) =
                                ui.allocate_exact_size(vec2(row_w, 34.0), Sense::click());
                            let hovered = resp.hovered();
                            if hovered {
                                self.highlighted_idx = Some(idx);
                            }

                            if ui.is_rect_visible(rect) {
                                if is_active || hovered {
                                    ui.painter().rect_filled(
                                        rect,
                                        CornerRadius::same(8),
                                        p.bg_card_hover,
                                    );
                                }
                                let icon = if entry.is_history {
                                    Icon::History
                                } else {
                                    Icon::Search
                                };
                                let icon_rect = Rect::from_center_size(
                                    pos2(rect.left() + 18.0, rect.center().y),
                                    Vec2::splat(15.0),
                                );
                                draw_icon(ui.painter(), icon_rect, icon, p.text_muted);

                                let text_rect = Rect::from_min_max(
                                    pos2(icon_rect.right() + 10.0, rect.top()),
                                    pos2(rect.right() - 10.0, rect.bottom()),
                                );
                                paint_truncated_text(
                                    ui.painter(),
                                    text_rect,
                                    &entry.text,
                                    FontId::proportional(13.5),
                                    p.text_primary,
                                );
                            }

                            let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
                            if resp.clicked() {
                                picked = Some(entry.text.clone());
                            }
                        }
                    });
            });

        if let Some(query) = picked {
            env.nav.search_input = query.clone();
            ctx.memory_mut(|m| m.surrender_focus(Id::unique("yt_global_search")));
            self.submit_search(query, env);
            return;
        }

        let popup_rect = area_resp.response.rect;
        if clicked_outside(ctx, &[popup_rect, self.search_pill_rect]) {
            self.bump_suggest_seq();
            self.highlighted_idx = None;
            self.show_suggest = false;
            self.pending_history_suggest = false;
        }
    }

    fn show_notifications_popover(&mut self, ctx: &egui::Context, env: &mut UiEnv<'_>, lang: &str) {
        if !self.show_notifs || !env.auth.has_web {
            return;
        }
        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.close_notifs();
            return;
        }

        let p = env.palette;
        let viewport = ctx.content_rect();
        let width = (viewport.width() - 24.0).clamp(260.0, 396.0);
        let anchor = self.notif_anchor_rect;
        let top_y = if anchor.is_positive() {
            anchor.bottom() + 6.0
        } else {
            TOP_BAR_HEIGHT + 6.0
        };
        let desired_x = if anchor.is_positive() {
            anchor.right() - width
        } else {
            viewport.right() - width - 12.0
        };
        let pos_x = desired_x.clamp(
            viewport.left() + 12.0,
            (viewport.right() - width - 12.0).max(12.0),
        );
        let max_body_h = (viewport.bottom() - top_y - 84.0).clamp(180.0, 460.0);

        let mut close_clicked = false;
        let mut mark_all_clicked = false;
        let mut retry_clicked = false;
        let mut load_more_token: Option<String> = None;
        let mut row_action: Option<NotifRowAction> = None;

        let area_resp = egui::Area::new(Id::unique("yt_notifs_popover"))
            .order(Order::Foreground)
            .movable(false)
            .fixed_pos(pos2(pos_x, top_y))
            .show(ctx, |ui| {
                Frame::new()
                    .fill(p.bg_elevated)
                    .stroke(Stroke::new(1.0, p.border))
                    .corner_radius(CornerRadius::same(12))
                    .inner_margin(Margin::same(10))
                    .shadow(ui.visuals().popup_shadow)
                    .show(ui, |ui| {
                        ui.set_width((width - 20.0).max(240.0));

                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(tr(lang, "Notifications"))
                                    .size(14.5)
                                    .strong()
                                    .color(p.text_primary),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                if compact_icon_btn(ui, Icon::Close, 14.0, tr(lang, "Close"), p)
                                    .clicked()
                                {
                                    close_clicked = true;
                                }
                                if self.notifs.iter().any(|n| !n.is_read)
                                    && compact_pill_btn(ui, tr(lang, "Mark all read"), p).clicked()
                                {
                                    mark_all_clicked = true;
                                }
                            });
                        });

                        ui.add_space(4.0);
                        let sep_w = ui.available_width();
                        let (sep_rect, _) =
                            ui.allocate_exact_size(vec2(sep_w, 1.0), Sense::hover());
                        ui.painter().hline(
                            sep_rect.x_range(),
                            sep_rect.center().y,
                            Stroke::new(1.0, p.border),
                        );
                        ui.add_space(6.0);

                        ScrollArea::vertical()
                            .id_salt("yt_notifs_scroll")
                            .max_height(max_body_h)
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                if self.notifs_loading && self.notifs.is_empty() {
                                    ui.vertical_centered(|ui| {
                                        ui.add_space(20.0);
                                        ui.spinner();
                                        ui.add_space(6.0);
                                        ui.label(
                                            RichText::new(tr(lang, "Loading..."))
                                                .size(12.5)
                                                .color(p.text_secondary),
                                        );
                                        ui.add_space(20.0);
                                    });
                                } else if let Some(err) = &self.notifs_error
                                    && self.notifs.is_empty()
                                {
                                    if error_banner(ui, err, Some(tr(lang, "Retry")), p) {
                                        retry_clicked = true;
                                    }
                                } else if self.notifs.is_empty() {
                                    ui.vertical_centered(|ui| {
                                        ui.add_space(24.0);
                                        ui.label(
                                            RichText::new(tr(lang, "No notifications."))
                                                .size(13.0)
                                                .color(p.text_secondary),
                                        );
                                        ui.add_space(24.0);
                                    });
                                } else {
                                    if let Some(err) = &self.notifs_error {
                                        error_banner(ui, err, None, p);
                                        ui.add_space(6.0);
                                    }

                                    ui.spacing_mut().item_spacing.y = 4.0;
                                    for (idx, item) in self.notifs.iter().enumerate() {
                                        if let Some(act) = render_notification_row(
                                            ui, idx, item, lang, env.images, p,
                                        ) {
                                            row_action = Some(act);
                                        }
                                    }

                                    if let Some(tok) = self.notifs_cont.clone() {
                                        ui.add_space(6.0);
                                        ui.vertical_centered(|ui| {
                                            let lbl = if self.notifs_loading_more {
                                                tr(lang, "Loading...")
                                            } else {
                                                tr(lang, "Load more")
                                            };
                                            let btn = ui
                                                .add_enabled_ui(!self.notifs_loading_more, |ui| {
                                                    secondary_button(ui, lbl, p)
                                                })
                                                .inner;
                                            if btn.clicked() {
                                                load_more_token = Some(tok);
                                            }
                                        });
                                    }
                                }
                            });
                    });
            });

        if close_clicked {
            self.close_notifs();
            return;
        }
        if mark_all_clicked {
            self.mark_all_notifications_read(env);
        }
        if retry_clicked {
            self.load_notifications(env);
        }
        if let Some(tok) = load_more_token {
            self.load_more_notifications(tok, env);
        }
        if let Some(act) = row_action {
            self.apply_notification_action(act, env);
            return;
        }

        let popup_rect = area_resp.response.rect;
        if clicked_outside(ctx, &[popup_rect, self.notif_anchor_rect]) {
            self.close_notifs();
        }
    }

    fn apply_notification_action(&mut self, action: NotifRowAction, env: &mut UiEnv<'_>) {
        match action {
            NotifRowAction::Open(idx) => {
                let Some(item) = self.notifs.get_mut(idx) else {
                    return;
                };
                let target = item.target.clone();
                let fallback_vid = item.video_id.clone();
                if !item.is_read {
                    item.is_read = true;
                    if let Some(params) = item.record_click_params.clone() {
                        let svc = env.svc.clone();
                        svc.rt.clone().spawn(async move {
                            let _ = svc.yt.mark_notification_read(&params).await;
                        });
                    }
                }
                self.close_notifs();
                navigate_notification_target(env, target, fallback_vid);
            }
            NotifRowAction::MarkRead(idx) => {
                let Some(item) = self.notifs.get_mut(idx) else {
                    return;
                };
                if !item.is_read {
                    item.is_read = true;
                    if let Some(params) = item.record_click_params.clone() {
                        let svc = env.svc.clone();
                        svc.rt.clone().spawn(async move {
                            let _ = svc.yt.mark_notification_read(&params).await;
                        });
                    }
                }
            }
            NotifRowAction::Dismiss(idx) => {
                let Some(dtok) = self.notifs.get(idx).and_then(|n| n.dismiss_token.clone()) else {
                    return;
                };
                let item_id = self
                    .notifs
                    .get(idx)
                    .map(|n| n.id.clone())
                    .unwrap_or_default();
                let removed = if !item_id.is_empty() {
                    self.notifs
                        .iter()
                        .position(|n| n.id == item_id)
                        .map(|pos| (pos, self.notifs.remove(pos)))
                } else if idx < self.notifs.len() {
                    Some((idx, self.notifs.remove(idx)))
                } else {
                    None
                };
                let Some((pos, orig)) = removed else {
                    return;
                };
                let req_seq = self.notif_req_seq;
                let auth_gen = env.svc.yt.auth_generation();
                let svc = env.svc.clone();
                svc.rt.clone().spawn(async move {
                    if let Err(err) = svc.yt.dismiss_notification(&dtok).await {
                        svc.emit(AppEvent::Custom(Box::new(
                            ShellEvent::DismissNotificationFailed {
                                seq: req_seq,
                                auth_gen,
                                pos,
                                item: Box::new(orig),
                                err: err.to_string(),
                            },
                        )));
                    }
                });
            }
        }
    }

    fn show_account_popover(&mut self, ctx: &egui::Context, env: &mut UiEnv<'_>, lang: &str) {
        if !self.show_account_menu || !env.auth.signed_in {
            return;
        }
        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.show_account_menu = false;
            return;
        }

        let p = env.palette;
        let viewport = ctx.content_rect();
        let width = (viewport.width() - 24.0).clamp(260.0, 316.0);
        let anchor = self.account_anchor_rect;
        let top_y = if anchor.is_positive() {
            anchor.bottom() + 6.0
        } else {
            TOP_BAR_HEIGHT + 6.0
        };
        let desired_x = if anchor.is_positive() {
            anchor.right() - width
        } else {
            viewport.right() - width - 12.0
        };
        let pos_x = desired_x.clamp(
            viewport.left() + 12.0,
            (viewport.right() - width - 12.0).max(12.0),
        );
        let max_h = (viewport.bottom() - top_y - 36.0).clamp(220.0, 560.0);

        let (account_name, account_avatar) = account_display_fields(env.auth);
        let account_handle = env
            .auth
            .account
            .as_ref()
            .and_then(|a| a.handle.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let account_email = env
            .auth
            .account
            .as_ref()
            .and_then(|a| a.email.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let has_web = env.auth.has_web;
        let has_tv = env.auth.has_tv;
        let has_multi_accounts = env.auth.accounts.len() > 1;
        let has_multi_channels = env.auth.channels.len() > 1 && has_web;

        let mut action: Option<AccountMenuAction> = None;

        let area_resp = egui::Area::new(Id::unique("yt_account_popover"))
            .order(Order::Foreground)
            .movable(false)
            .fixed_pos(pos2(pos_x, top_y))
            .show(ctx, |ui| {
                Frame::new()
                    .fill(p.bg_elevated)
                    .stroke(Stroke::new(1.0, p.border))
                    .corner_radius(CornerRadius::same(12))
                    .inner_margin(Margin::same(10))
                    .shadow(ui.visuals().popup_shadow)
                    .show(ui, |ui| {
                        ui.set_width((width - 20.0).max(240.0));

                        ScrollArea::vertical()
                            .id_salt("yt_account_popover_scroll")
                            .max_height(max_h)
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                ui.spacing_mut().item_spacing.y = 3.0;

                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 10.0;
                                    let (av_rect, _) =
                                        ui.allocate_exact_size(Vec2::splat(42.0), Sense::hover());
                                    paint_circular_avatar(
                                        ui,
                                        av_rect,
                                        account_avatar.as_deref(),
                                        &account_name,
                                        env.images,
                                        p,
                                    );
                                    ui.vertical(|ui| {
                                        ui.spacing_mut().item_spacing.y = 2.0;
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(&account_name)
                                                    .size(14.0)
                                                    .strong()
                                                    .color(p.text_primary),
                                            )
                                            .truncate(),
                                        );
                                        if let Some(handle) = &account_handle {
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(handle)
                                                        .size(12.0)
                                                        .color(p.text_secondary),
                                                )
                                                .truncate(),
                                            );
                                        }
                                        if let Some(email) = &account_email {
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(email)
                                                        .size(12.0)
                                                        .color(p.text_secondary),
                                                )
                                                .truncate(),
                                            );
                                        }
                                        if has_web || has_tv {
                                            ui.add_space(2.0);
                                            ui.horizontal_wrapped(|ui| {
                                                ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
                                                if has_web {
                                                    pill_tag(
                                                        ui,
                                                        tr(lang, "Browser session"),
                                                        p.bg_card,
                                                        p.text_secondary,
                                                    );
                                                }
                                                if has_tv {
                                                    pill_tag(
                                                        ui,
                                                        tr(lang, "Device link"),
                                                        p.bg_card,
                                                        p.text_secondary,
                                                    );
                                                }
                                            });
                                        }
                                    });
                                });

                                if has_multi_accounts {
                                    sidebar_divider(ui, p);
                                    sidebar_section_title(ui, tr(lang, "Switch account"), p);
                                    for acc in &env.auth.accounts {
                                        let (disp_name, disp_sub, disp_av) =
                                            saved_account_display(acc);
                                        let is_current = env.auth.active_account_id.as_deref()
                                            == Some(acc.id.as_str());
                                        let sub_opt =
                                            (!disp_sub.is_empty()).then_some(disp_sub.as_str());
                                        if popover_avatar_row(
                                            ui,
                                            disp_av.as_deref(),
                                            &disp_name,
                                            sub_opt,
                                            is_current,
                                            env.images,
                                            p,
                                        )
                                        .clicked()
                                        {
                                            action = Some(if is_current {
                                                AccountMenuAction::CloseOnly
                                            } else {
                                                AccountMenuAction::SwitchAccount(acc.id.clone())
                                            });
                                        }
                                    }
                                }

                                if has_multi_channels {
                                    sidebar_divider(ui, p);
                                    sidebar_section_title(ui, tr(lang, "Switch channel"), p);
                                    for ch in &env.auth.channels {
                                        let sub_opt = ch
                                            .subscriber_text
                                            .as_deref()
                                            .or(ch.handle.as_deref())
                                            .filter(|s| !s.trim().is_empty());
                                        if popover_avatar_row(
                                            ui,
                                            ch.avatar.as_deref(),
                                            &ch.name,
                                            sub_opt,
                                            ch.selected,
                                            env.images,
                                            p,
                                        )
                                        .clicked()
                                        {
                                            action = Some(if ch.selected {
                                                AccountMenuAction::CloseOnly
                                            } else {
                                                AccountMenuAction::SwitchChannel {
                                                    page_id: ch.page_id.clone(),
                                                    session_index: ch.session_index,
                                                }
                                            });
                                        }
                                    }
                                }

                                sidebar_divider(ui, p);

                                if popover_action_row(
                                    ui,
                                    Icon::Refresh,
                                    tr(lang, "Sync account"),
                                    p.text_primary,
                                    p,
                                )
                                .clicked()
                                {
                                    action = Some(AccountMenuAction::SyncAccount);
                                }

                                if popover_action_row(
                                    ui,
                                    Icon::Studio,
                                    tr(lang, "Studio"),
                                    p.text_primary,
                                    p,
                                )
                                .clicked()
                                {
                                    action = Some(AccountMenuAction::OpenStudio);
                                }

                                if popover_action_row(
                                    ui,
                                    Icon::Settings,
                                    tr(lang, "Settings"),
                                    p.text_primary,
                                    p,
                                )
                                .clicked()
                                {
                                    action = Some(AccountMenuAction::OpenSettings);
                                }

                                if (!has_web || !has_tv)
                                    && popover_action_row(
                                        ui,
                                        Icon::ExternalLink,
                                        tr(lang, "Connect another method"),
                                        p.text_primary,
                                        p,
                                    )
                                    .clicked()
                                {
                                    action = Some(AccountMenuAction::ConnectMethod);
                                }

                                if popover_action_row(
                                    ui,
                                    Icon::Plus,
                                    tr(lang, "Add account"),
                                    p.text_primary,
                                    p,
                                )
                                .clicked()
                                {
                                    action = Some(AccountMenuAction::AddAccount);
                                }

                                if has_web && has_tv {
                                    sidebar_divider(ui, p);
                                    if popover_action_row(
                                        ui,
                                        Icon::Close,
                                        tr(lang, "Disconnect Browser"),
                                        p.text_secondary,
                                        p,
                                    )
                                    .clicked()
                                    {
                                        action = Some(AccountMenuAction::DisconnectWeb);
                                    }
                                    if popover_action_row(
                                        ui,
                                        Icon::Close,
                                        tr(lang, "Disconnect TV"),
                                        p.text_secondary,
                                        p,
                                    )
                                    .clicked()
                                    {
                                        action = Some(AccountMenuAction::DisconnectTv);
                                    }
                                }

                                sidebar_divider(ui, p);
                                if popover_action_row(
                                    ui,
                                    Icon::Close,
                                    tr(lang, "Sign out"),
                                    p.danger,
                                    p,
                                )
                                .clicked()
                                {
                                    action = Some(AccountMenuAction::SignOut);
                                }

                                if has_multi_accounts
                                    && popover_action_row(
                                        ui,
                                        Icon::Trash,
                                        tr(lang, "Sign out all"),
                                        p.danger,
                                        p,
                                    )
                                    .clicked()
                                {
                                    action = Some(AccountMenuAction::SignOutAll);
                                }
                            });
                    });
            });

        if let Some(act) = action {
            self.show_account_menu = false;
            match act {
                AccountMenuAction::SwitchAccount(id) => {
                    self.close_notifs();
                    switch_to_account(env.svc, id);
                }
                AccountMenuAction::SwitchChannel {
                    page_id,
                    session_index,
                } => {
                    self.close_notifs();
                    switch_brand_channel(env.svc, page_id, session_index);
                }
                AccountMenuAction::SyncAccount => {
                    refresh_all_cloud_lists(env.svc);
                    env.nav.bump_subs();
                    env.nav.bump_playlists();
                    let msg = tr(lang, "Syncing...").to_string();
                    env.toast(msg);
                }
                AccountMenuAction::OpenStudio => {
                    env.nav.navigate(Route::studio("videos"));
                }
                AccountMenuAction::OpenSettings => {
                    env.nav.navigate(Route::Settings);
                }
                AccountMenuAction::ConnectMethod => {
                    env.auth.open_connect_method();
                }
                AccountMenuAction::AddAccount => {
                    env.auth.open_add_account();
                }
                AccountMenuAction::DisconnectWeb => {
                    self.close_notifs();
                    disconnect_web(env.svc);
                }
                AccountMenuAction::DisconnectTv => {
                    disconnect_tv(env.svc);
                }
                AccountMenuAction::SignOut => {
                    self.close_notifs();
                    if let Some(id) = env.auth.active_account_id.clone() {
                        sign_out_account(env.svc, id);
                    } else {
                        sign_out_all_accounts(env.svc);
                    }
                }
                AccountMenuAction::SignOutAll => {
                    self.close_notifs();
                    sign_out_all_accounts(env.svc);
                }
                AccountMenuAction::CloseOnly => {}
            }
            return;
        }

        let popup_rect = area_resp.response.rect;
        if clicked_outside(ctx, &[popup_rect, self.account_anchor_rect]) {
            self.show_account_menu = false;
        }
    }
}

fn refresh_home_feed(env: &mut UiEnv<'_>) {
    env.svc.yt.clear_page_cache();
    env.svc.store.clear_caches();
    env.svc.clear_feed_snapshots();
    env.nav.bump_home_refresh();
}

fn cloud_recent_suggestions(auth: &AuthState, filter: &str, limit: usize) -> Vec<SuggestEntry> {
    if !auth.signed_in {
        return Vec::new();
    }
    let needle = filter.trim().to_lowercase();
    auth.cloud_search_history
        .iter()
        .filter(|q| needle.is_empty() || q.to_lowercase().contains(&needle))
        .take(limit)
        .cloned()
        .map(|text| SuggestEntry {
            text,
            is_history: true,
        })
        .collect()
}

fn merge_suggestions(
    mut history: Vec<SuggestEntry>,
    remote: Vec<String>,
    max_total: usize,
) -> Vec<SuggestEntry> {
    history.truncate(max_total);
    for entry in remote {
        if history.len() >= max_total {
            break;
        }
        if !history.iter().any(|x| x.text.eq_ignore_ascii_case(&entry)) {
            history.push(SuggestEntry {
                text: entry,
                is_history: false,
            });
        }
    }
    history
}

fn navigate_notification_target(
    env: &mut UiEnv<'_>,
    target: Option<NotificationTarget>,
    fallback_vid: Option<String>,
) {
    match target {
        Some(NotificationTarget::Video(vid)) => {
            env.nav.navigate(Route::watch(vid, None));
        }
        Some(NotificationTarget::Short(sid)) => {
            env.nav.navigate(Route::Shorts {
                video_id: Some(sid),
            });
        }
        Some(NotificationTarget::Channel(cid)) => {
            env.nav.navigate(Route::Channel { channel_id: cid });
        }
        Some(NotificationTarget::Playlist(pid)) => {
            env.nav.navigate(Route::Playlist { playlist_id: pid });
        }
        Some(NotificationTarget::Url(url)) => {
            if let Some(resolved) = parse_youtube_url(&url) {
                env.nav.navigate(resolved_url_to_route(resolved));
            } else {
                open_external_url(&url);
            }
        }
        None => {
            if let Some(vid) = fallback_vid {
                env.nav.navigate(Route::watch(vid, None));
            }
        }
    }
}

fn account_display_fields(auth: &AuthState) -> (String, Option<String>) {
    let name = auth
        .account
        .as_ref()
        .map(|a| a.name.trim())
        .filter(|n| !n.is_empty())
        .unwrap_or("YouTube account")
        .to_string();
    let avatar = auth
        .account
        .as_ref()
        .and_then(|a| a.avatar.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    (name, avatar)
}

fn format_badge_count(count: u64) -> String {
    if count > 99 {
        "99+".to_string()
    } else {
        count.to_string()
    }
}

fn clicked_outside(ctx: &egui::Context, allowed_rects: &[Rect]) -> bool {
    ctx.input(|i| {
        if !i.pointer.any_pressed() {
            return false;
        }
        let Some(pos) = i.pointer.interact_pos() else {
            return false;
        };
        !allowed_rects
            .iter()
            .any(|r| r.is_positive() && r.contains(pos))
    })
}

fn paint_circular_avatar(
    ui: &Ui,
    rect: Rect,
    url: Option<&str>,
    name: &str,
    images: &ImageCache,
    palette: Palette,
) {
    if !ui.is_rect_visible(rect) {
        return;
    }
    let diameter = rect.width().min(rect.height()).max(1.0);
    let radius = (diameter * 0.5).round().clamp(1.0, 255.0) as u8;
    if let Some(u) = url.filter(|s| !s.trim().is_empty())
        && let Some(tex) = images.get_or_load(ui.ctx(), u, (diameter * 2.0) as u32)
    {
        egui::Image::from_texture(SizedTexture::new(tex, rect.size()))
            .corner_radius(CornerRadius::same(radius))
            .paint_at(ui, rect);
        ui.painter().circle_stroke(
            rect.center(),
            diameter * 0.5,
            Stroke::new(1.0, palette.border.gamma_multiply(0.75)),
        );
        return;
    }

    ui.painter().circle_filled(
        rect.center(),
        diameter * 0.5,
        palette.accent_blue.gamma_multiply(0.26),
    );
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        initial_for(name),
        FontId::proportional((diameter * 0.44).max(10.0)),
        palette.text_primary,
    );
}

fn paint_truncated_text(
    painter: &egui::Painter,
    rect: Rect,
    text: &str,
    font: FontId,
    color: Color32,
) {
    let max_w = rect.width().max(1.0);
    let mut job = egui::text::LayoutJob::single_section(
        text.to_string(),
        egui::TextFormat {
            font_id: font,
            color,
            ..Default::default()
        },
    );
    job.wrap = egui::text::TextWrapping {
        max_width: max_w,
        max_rows: 1,
        break_anywhere: true,
        overflow_character: Some('…'),
    };
    let galley = painter.layout_job(job);
    let y = rect.center().y - galley.size().y * 0.5;
    painter.galley(pos2(rect.left(), y), galley, color);
}

fn brand_button(ui: &mut Ui, palette: Palette) -> Response {
    let label = "YouTubeRust";
    let galley = ui.painter().layout_no_wrap(
        label.to_string(),
        FontId::proportional(15.5),
        palette.text_primary,
    );
    let logo_w = 27.0;
    let logo_h = 19.0;
    let pad_x = 6.0;
    let gap = 7.0;
    let total_w = pad_x * 2.0 + logo_w + gap + galley.size().x;
    let (rect, resp) = ui.allocate_exact_size(vec2(total_w, 34.0), Sense::click());

    if ui.is_rect_visible(rect) {
        if resp.hovered() {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(8), palette.bg_card);
        }
        let logo_rect = Rect::from_center_size(
            pos2(rect.left() + pad_x + logo_w * 0.5, rect.center().y),
            vec2(logo_w, logo_h),
        );
        draw_brand_logo(ui.painter(), logo_rect);

        let text_pos = pos2(
            logo_rect.right() + gap,
            rect.center().y - galley.size().y * 0.5,
        );
        ui.painter().galley(text_pos, galley, palette.text_primary);
    }

    resp.on_hover_cursor(CursorIcon::PointingHand)
}

fn top_bar_icon_badge_button(
    ui: &mut Ui,
    icon: Icon,
    active: bool,
    badge_count: u64,
    tooltip: &str,
    enabled: bool,
    palette: Palette,
) -> Response {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, mut resp) = ui.allocate_exact_size(Vec2::splat(36.0), sense);

    if ui.is_rect_visible(rect) {
        let fg = if !enabled {
            palette.text_muted.gamma_multiply(0.55)
        } else if active {
            palette.accent_red
        } else {
            palette.text_primary
        };

        if enabled {
            if active {
                ui.painter().circle_filled(
                    rect.center(),
                    18.0,
                    palette
                        .accent_red
                        .gamma_multiply(if resp.hovered() { 0.22 } else { 0.14 }),
                );
            } else if resp.is_pointer_button_down_on() {
                ui.painter()
                    .circle_filled(rect.center(), 18.0, palette.bg_card_hover);
            } else if resp.hovered() {
                ui.painter()
                    .circle_filled(rect.center(), 18.0, palette.bg_card);
            }
        }

        let icon_rect = Rect::from_center_size(rect.center(), Vec2::splat(18.0));
        draw_icon(ui.painter(), icon_rect, icon, fg);

        if badge_count > 0 {
            let text = format_badge_count(badge_count);
            let galley =
                ui.painter()
                    .layout_no_wrap(text, FontId::proportional(10.0), Color32::WHITE);
            let badge_w = (galley.size().x + 7.0).max(16.0);
            let badge_h = 15.0;
            let badge_rect = Rect::from_center_size(
                pos2(rect.right() - 6.0, rect.top() + 7.0),
                vec2(badge_w, badge_h),
            );
            ui.painter().rect(
                badge_rect,
                CornerRadius::same(8),
                palette.accent_red,
                Stroke::new(1.5, palette.bg_surface),
                StrokeKind::Middle,
            );
            ui.painter().galley(
                badge_rect.center() - galley.size() * 0.5,
                galley,
                Color32::WHITE,
            );
        }
    }

    if enabled {
        resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    }
    if !tooltip.is_empty() {
        resp = resp.on_hover_text(tooltip);
    }
    resp
}

fn top_bar_avatar_button(
    ui: &mut Ui,
    avatar_url: Option<&str>,
    name: &str,
    open: bool,
    tooltip: &str,
    images: &ImageCache,
    palette: Palette,
) -> Response {
    let (rect, mut resp) = ui.allocate_exact_size(Vec2::splat(34.0), Sense::click());
    if ui.is_rect_visible(rect) {
        paint_circular_avatar(ui, rect, avatar_url, name, images, palette);
        if open || resp.hovered() {
            let ring_color = if open {
                palette.accent_blue
            } else {
                palette.text_secondary.gamma_multiply(0.6)
            };
            ui.painter()
                .circle_stroke(rect.center(), 17.0, Stroke::new(1.5, ring_color));
        }
    }
    resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    if !tooltip.is_empty() {
        resp = resp.on_hover_text(tooltip);
    }
    resp
}

fn compact_icon_btn(
    ui: &mut Ui,
    icon: Icon,
    icon_size: f32,
    tooltip: &str,
    palette: Palette,
) -> Response {
    let side = (icon_size + 10.0).max(24.0);
    let (rect, mut resp) = ui.allocate_exact_size(Vec2::splat(side), Sense::click());
    if ui.is_rect_visible(rect) {
        if resp.hovered() {
            ui.painter()
                .circle_filled(rect.center(), side * 0.5, palette.bg_card_hover);
        }
        let icon_rect = Rect::from_center_size(rect.center(), Vec2::splat(icon_size));
        draw_icon(ui.painter(), icon_rect, icon, palette.text_secondary);
    }
    resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    if !tooltip.is_empty() {
        resp = resp.on_hover_text(tooltip);
    }
    resp
}

fn compact_pill_btn(ui: &mut Ui, label: &str, palette: Palette) -> Response {
    let btn = egui::Button::new(RichText::new(label).size(11.5).color(palette.text_primary))
        .fill(palette.bg_card)
        .stroke(Stroke::new(1.0, palette.border))
        .corner_radius(CornerRadius::same(12))
        .min_size(vec2(0.0, 24.0));
    ui.add(btn).on_hover_cursor(CursorIcon::PointingHand)
}

fn pill_tag(ui: &mut Ui, label: &str, bg: Color32, fg: Color32) {
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), FontId::proportional(11.0), fg);
    let size = galley.size() + vec2(12.0, 5.0);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    if ui.is_rect_visible(rect) {
        ui.painter().rect_filled(rect, CornerRadius::same(10), bg);
        ui.painter()
            .galley(rect.center() - galley.size() * 0.5, galley, fg);
    }
}

fn render_notification_row(
    ui: &mut Ui,
    idx: usize,
    item: &NotificationItem,
    lang: &str,
    images: &ImageCache,
    palette: Palette,
) -> Option<NotifRowAction> {
    let mut action: Option<NotifRowAction> = None;
    let bg_idx = ui.painter().add(Shape::Noop);
    let row_w = ui.available_width();

    let has_mark = !item.is_read;
    let has_dismiss = item.dismiss_token.is_some();
    let btn_count = usize::from(has_mark) + usize::from(has_dismiss);
    let actions_w = if btn_count > 0 {
        btn_count as f32 * 28.0
    } else {
        0.0
    };
    let inner_pad = 8.0;
    let body_w = (row_w - inner_pad * 2.0 - actions_w).max(120.0);

    let row_resp = Frame::new()
        .fill(Color32::TRANSPARENT)
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(inner_pad as i8, 7))
        .show(ui, |ui| {
            ui.set_width((row_w - inner_pad * 2.0).max(140.0));

            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;

                let body_resp = ui
                    .allocate_ui_with_layout(
                        vec2(body_w, 0.0),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;

                            let (dot_rect, _) =
                                ui.allocate_exact_size(vec2(6.0, 12.0), Sense::hover());
                            if !item.is_read {
                                ui.painter().circle_filled(
                                    dot_rect.center(),
                                    3.0,
                                    palette.accent_blue,
                                );
                            }

                            let mut used_w = 14.0;
                            if let Some(av) = &item.channel_avatar {
                                let (av_rect, _) =
                                    ui.allocate_exact_size(Vec2::splat(32.0), Sense::hover());
                                paint_circular_avatar(
                                    ui,
                                    av_rect,
                                    Some(av.as_str()),
                                    &item.title,
                                    images,
                                    palette,
                                );
                                used_w += 40.0;
                            }

                            let thumb_w = if item.thumbnail.is_some() { 64.0 } else { 0.0 };
                            let text_w =
                                (body_w - used_w - thumb_w - if thumb_w > 0.0 { 8.0 } else { 0.0 })
                                    .max(80.0);

                            ui.allocate_ui_with_layout(
                                vec2(text_w, 0.0),
                                Layout::top_down(Align::Min),
                                |ui| {
                                    ui.spacing_mut().item_spacing.y = 2.0;
                                    let mut title = RichText::new(&item.title)
                                        .size(12.5)
                                        .color(palette.text_primary);
                                    if !item.is_read {
                                        title = title.strong();
                                    }
                                    ui.add(egui::Label::new(title).wrap().selectable(false));
                                    if let Some(ts) = &item.sent_time {
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(ts)
                                                    .size(11.0)
                                                    .color(palette.text_secondary),
                                            )
                                            .selectable(false),
                                        );
                                    }
                                },
                            );

                            if let Some(th) = &item.thumbnail {
                                let (th_rect, _) =
                                    ui.allocate_exact_size(vec2(64.0, 36.0), Sense::hover());
                                if let Some(tex) = images.get_or_load(ui.ctx(), th, 128) {
                                    egui::Image::from_texture(SizedTexture::new(
                                        tex,
                                        th_rect.size(),
                                    ))
                                    .corner_radius(CornerRadius::same(4))
                                    .paint_at(ui, th_rect);
                                } else {
                                    ui.painter().rect_filled(
                                        th_rect,
                                        CornerRadius::same(4),
                                        palette.bg_card,
                                    );
                                }
                            }
                        },
                    )
                    .response;

                let click_resp = ui
                    .interact(
                        body_resp.rect,
                        ui.make_persistent_id(("yt_notif_open", idx, &item.id)),
                        Sense::click(),
                    )
                    .on_hover_cursor(CursorIcon::PointingHand);
                if click_resp.clicked() {
                    action = Some(NotifRowAction::Open(idx));
                }

                if has_mark
                    && compact_icon_btn(ui, Icon::Check, 13.0, tr(lang, "Mark read"), palette)
                        .clicked()
                {
                    action = Some(NotifRowAction::MarkRead(idx));
                }
                if has_dismiss
                    && compact_icon_btn(ui, Icon::Close, 12.0, tr(lang, "Dismiss"), palette)
                        .clicked()
                {
                    action = Some(NotifRowAction::Dismiss(idx));
                }

                click_resp.hovered()
            })
            .inner
        });

    let hovered = row_resp.inner;
    let bg = if hovered {
        palette.bg_card_hover
    } else if !item.is_read {
        palette
            .accent_blue
            .gamma_multiply(if palette.is_light { 0.08 } else { 0.11 })
    } else {
        Color32::TRANSPARENT
    };
    if bg != Color32::TRANSPARENT {
        ui.painter().set(
            bg_idx,
            Shape::rect_filled(row_resp.response.rect, CornerRadius::same(8), bg),
        );
    }

    action
}

fn popover_avatar_row(
    ui: &mut Ui,
    avatar_url: Option<&str>,
    name: &str,
    subtitle: Option<&str>,
    selected: bool,
    images: &ImageCache,
    palette: Palette,
) -> Response {
    let row_w = ui.available_width();
    let row_h = if subtitle.is_some() { 40.0 } else { 34.0 };
    let (rect, resp) = ui.allocate_exact_size(vec2(row_w, row_h), Sense::click());

    if ui.is_rect_visible(rect) {
        if resp.hovered() {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(8), palette.bg_card_hover);
        } else if selected {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(8), palette.bg_card);
        }

        let av_rect =
            Rect::from_center_size(pos2(rect.left() + 18.0, rect.center().y), Vec2::splat(24.0));
        paint_circular_avatar(ui, av_rect, avatar_url, name, images, palette);

        let right_pad = if selected { 28.0 } else { 8.0 };
        let text_left = av_rect.right() + 10.0;
        let text_right = (rect.right() - right_pad).max(text_left + 20.0);

        if let Some(sub) = subtitle {
            let name_rect = Rect::from_min_max(
                pos2(text_left, rect.top() + 4.0),
                pos2(text_right, rect.center().y + 1.0),
            );
            let sub_rect = Rect::from_min_max(
                pos2(text_left, rect.center().y),
                pos2(text_right, rect.bottom() - 3.0),
            );
            paint_truncated_text(
                ui.painter(),
                name_rect,
                name,
                FontId::proportional(13.0),
                palette.text_primary,
            );
            paint_truncated_text(
                ui.painter(),
                sub_rect,
                sub,
                FontId::proportional(11.0),
                palette.text_secondary,
            );
        } else {
            let name_rect =
                Rect::from_min_max(pos2(text_left, rect.top()), pos2(text_right, rect.bottom()));
            paint_truncated_text(
                ui.painter(),
                name_rect,
                name,
                FontId::proportional(13.0),
                palette.text_primary,
            );
        }

        if selected {
            let check_rect = Rect::from_center_size(
                pos2(rect.right() - 15.0, rect.center().y),
                Vec2::splat(15.0),
            );
            draw_icon(ui.painter(), check_rect, Icon::Check, palette.accent_blue);
        }
    }

    resp.on_hover_cursor(CursorIcon::PointingHand)
}

fn popover_action_row(
    ui: &mut Ui,
    icon: Icon,
    label: &str,
    fg: Color32,
    palette: Palette,
) -> Response {
    let row_w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(vec2(row_w, 34.0), Sense::click());

    if ui.is_rect_visible(rect) {
        if resp.hovered() {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(8), palette.bg_card_hover);
        }
        let icon_rect =
            Rect::from_center_size(pos2(rect.left() + 18.0, rect.center().y), Vec2::splat(15.0));
        draw_icon(ui.painter(), icon_rect, icon, fg);

        let text_rect = Rect::from_min_max(
            pos2(icon_rect.right() + 10.0, rect.top()),
            pos2(rect.right() - 8.0, rect.bottom()),
        );
        paint_truncated_text(
            ui.painter(),
            text_rect,
            label,
            FontId::proportional(13.0),
            fg,
        );
    }

    resp.on_hover_cursor(CursorIcon::PointingHand)
}

fn sidebar_divider(ui: &mut Ui, palette: Palette) {
    ui.add_space(6.0);
    let w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(vec2(w, 1.0), Sense::hover());
    ui.painter().hline(
        rect.x_range(),
        rect.center().y,
        Stroke::new(1.0, palette.border),
    );
    ui.add_space(6.0);
}

fn sidebar_section_title(ui: &mut Ui, title: &str, palette: Palette) {
    let w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(vec2(w, 22.0), Sense::hover());
    if ui.is_rect_visible(rect) {
        let text_rect = Rect::from_min_max(
            pos2(rect.left() + 10.0, rect.top()),
            pos2(rect.right() - 8.0, rect.bottom()),
        );
        paint_truncated_text(
            ui.painter(),
            text_rect,
            title,
            FontId::proportional(11.5),
            palette.text_muted,
        );
    }
}

fn sidebar_nav_item(
    ui: &mut Ui,
    icon: Icon,
    label: &str,
    active: bool,
    collapsed: bool,
    palette: Palette,
) -> Response {
    let avail_w = ui.available_width();
    let size = if collapsed {
        vec2(avail_w.min(48.0), 40.0)
    } else {
        vec2(avail_w, 38.0)
    };
    let (rect, mut resp) = ui.allocate_exact_size(size, Sense::click());

    if ui.is_rect_visible(rect) {
        let bg = if active {
            palette.bg_card_hover
        } else if resp.hovered() {
            palette.bg_card
        } else {
            Color32::TRANSPARENT
        };
        if bg != Color32::TRANSPARENT {
            ui.painter().rect_filled(rect, CornerRadius::same(10), bg);
        }

        let icon_color = if active {
            palette.accent_red
        } else {
            palette.text_primary
        };

        if collapsed {
            let icon_rect = Rect::from_center_size(rect.center(), Vec2::splat(19.0));
            draw_icon(ui.painter(), icon_rect, icon, icon_color);
        } else {
            if active {
                let bar = Rect::from_min_size(
                    pos2(rect.left() + 2.0, rect.center().y - 9.0),
                    vec2(3.0, 18.0),
                );
                ui.painter()
                    .rect_filled(bar, CornerRadius::same(2), palette.accent_red);
            }
            let icon_rect = Rect::from_center_size(
                pos2(rect.left() + 22.0, rect.center().y),
                Vec2::splat(18.0),
            );
            draw_icon(ui.painter(), icon_rect, icon, icon_color);

            let text_rect = Rect::from_min_max(
                pos2(icon_rect.right() + 12.0, rect.top()),
                pos2(rect.right() - 8.0, rect.bottom()),
            );
            paint_truncated_text(
                ui.painter(),
                text_rect,
                label,
                FontId::proportional(13.5),
                palette.text_primary,
            );
        }
    }

    resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    if collapsed {
        resp = resp.on_hover_text(label);
    }
    resp
}

fn sidebar_channel_item(
    ui: &mut Ui,
    avatar_url: Option<&str>,
    name: &str,
    active: bool,
    images: &ImageCache,
    palette: Palette,
) -> Response {
    let w = ui.available_width();
    let (rect, mut resp) = ui.allocate_exact_size(vec2(w, 34.0), Sense::click());

    if ui.is_rect_visible(rect) {
        let bg = if active {
            palette.bg_card_hover
        } else if resp.hovered() {
            palette.bg_card
        } else {
            Color32::TRANSPARENT
        };
        if bg != Color32::TRANSPARENT {
            ui.painter().rect_filled(rect, CornerRadius::same(8), bg);
        }

        let av_rect =
            Rect::from_center_size(pos2(rect.left() + 20.0, rect.center().y), Vec2::splat(22.0));
        paint_circular_avatar(ui, av_rect, avatar_url, name, images, palette);

        let text_rect = Rect::from_min_max(
            pos2(av_rect.right() + 10.0, rect.top()),
            pos2(rect.right() - 8.0, rect.bottom()),
        );
        paint_truncated_text(
            ui.painter(),
            text_rect,
            name,
            FontId::proportional(13.0),
            palette.text_primary,
        );
    }

    resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    resp.on_hover_text(name)
}

fn sidebar_toggle_more_item(ui: &mut Ui, icon: Icon, label: &str, palette: Palette) -> Response {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 32.0), Sense::click());

    if ui.is_rect_visible(rect) {
        if resp.hovered() {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(8), palette.bg_card);
        }
        let icon_rect =
            Rect::from_center_size(pos2(rect.left() + 20.0, rect.center().y), Vec2::splat(14.0));
        draw_icon(ui.painter(), icon_rect, icon, palette.text_muted);

        let text_rect = Rect::from_min_max(
            pos2(icon_rect.right() + 12.0, rect.top()),
            pos2(rect.right() - 8.0, rect.bottom()),
        );
        paint_truncated_text(
            ui.painter(),
            text_rect,
            label,
            FontId::proportional(12.5),
            palette.text_muted,
        );
    }

    resp.on_hover_cursor(CursorIcon::PointingHand)
}

fn draw_update_progress_bar(ui: &mut Ui, width: f32, frac: Option<f32>, palette: Palette) {
    let (rect, _) = ui.allocate_exact_size(vec2(width, 6.0), Sense::hover());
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_history_and_remote_suggestions_without_case_duplicates() {
        let history = vec![
            SuggestEntry {
                text: "Rust egui".into(),
                is_history: true,
            },
            SuggestEntry {
                text: "YouTube API".into(),
                is_history: true,
            },
        ];
        let remote = vec![
            "rust egui".into(),
            "rust egui tutorial".into(),
            "rust async".into(),
        ];
        let merged = merge_suggestions(history, remote, 4);
        assert_eq!(
            merged,
            vec![
                SuggestEntry {
                    text: "Rust egui".into(),
                    is_history: true,
                },
                SuggestEntry {
                    text: "YouTube API".into(),
                    is_history: true,
                },
                SuggestEntry {
                    text: "rust egui tutorial".into(),
                    is_history: false,
                },
                SuggestEntry {
                    text: "rust async".into(),
                    is_history: false,
                },
            ]
        );
    }

    #[test]
    fn filters_cloud_recent_suggestions_by_signed_in_and_query() {
        let mut auth = AuthState {
            signed_in: false,
            cloud_search_history: vec!["rust lang".into(), "lofi beats".into()],
            ..Default::default()
        };
        assert!(cloud_recent_suggestions(&auth, "", 6).is_empty());

        auth.signed_in = true;
        let matched = cloud_recent_suggestions(&auth, "RUST", 3);
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0].text, "rust lang");
        assert!(matched[0].is_history);
    }

    #[test]
    fn dismiss_popovers_reports_and_clears_open_state() {
        let mut shell = ShellState::new();
        assert!(!shell.dismiss_popovers());

        shell.show_suggest = true;
        shell.show_notifs = true;
        shell.show_account_menu = true;
        shell.notifs_loading = true;
        assert!(shell.dismiss_popovers());
        assert!(!shell.show_suggest);
        assert!(!shell.show_notifs);
        assert!(!shell.show_account_menu);
        assert!(!shell.notifs_loading);
        assert!(!shell.dismiss_popovers());
    }

    #[test]
    fn formats_badge_counts_with_cap() {
        assert_eq!(format_badge_count(1), "1");
        assert_eq!(format_badge_count(99), "99");
        assert_eq!(format_badge_count(100), "99+");
    }
}
