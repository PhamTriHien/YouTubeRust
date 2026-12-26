use crate::icons::{Icon, draw_icon, icon_button};
use crate::state::{AppEvent, Route};
use crate::theme::Palette;
use crate::ui::shared::{self, UiEnv};
use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, CursorIcon, FontId, Id, Layout, Margin, Order,
    Pos2, Rect, RichText, ScrollArea, Sense, Stroke, StrokeKind, TextFormat, Vec2,
    load::SizedTexture, pos2, text::LayoutJob, vec2,
};
use std::any::Any;
use std::collections::{HashMap, HashSet};
use yt_core::{ChannelItem, PlaylistItem, PostItem, VideoItem};
use yt_services::{DeArrowBranding, dearrow_thumbnail_url};
use yt_store::downloads::DownloadRequest;

const MAX_DEARROW_TRACKED: usize = 2000;
const CONTEXT_MENU_WIDTH: f32 = 240.0;

enum CardsEvent {
    DeArrowReady,
    MembershipsLoaded {
        video_id: String,
        auth_ver: u64,
        res: Result<Vec<(String, String, bool)>, String>,
    },
    WatchLaterToggled {
        video_id: String,
        auth_ver: u64,
        target_in: bool,
        res: Result<(), String>,
    },
    PlaylistMembershipToggled {
        video_id: String,
        playlist_id: String,
        playlist_name: String,
        auth_ver: u64,
        prev_selected: bool,
        next_selected: bool,
        res: Result<(), String>,
    },
    SubscribeDone {
        channel: ChannelItem,
        auth_gen: u64,
        prev_subscribed: bool,
        res: Result<(), String>,
    },
    PostLikeDone {
        post_id: String,
        auth_ver: u64,
        prev_liked: bool,
        prev_text: Option<String>,
        res: Result<(), String>,
    },
    PostPollVoteDone {
        post_id: String,
        auth_ver: u64,
        prev_choice: Option<Option<usize>>,
        res: Result<(), String>,
    },
}

#[derive(Default)]
pub struct CardsState {
    menu_video_id: Option<String>,
    menu_pos: Pos2,
    menu_video: Option<VideoItem>,
    menu_opened_this_frame: bool,
    memberships: Option<Vec<(String, String, bool)>>,
    memberships_error: Option<String>,
    memberships_loading: bool,
    show_playlist_submenu: bool,
    wl_state: HashMap<String, bool>,
    wl_busy: HashSet<String>,
    pl_busy: HashSet<(String, String)>,
    dearrow_requested: HashSet<String>,
    post_likes: HashMap<String, bool>,
    post_likes_text: HashMap<String, Option<String>>,
    post_like_busy: HashSet<String>,
    post_polls: HashMap<String, Option<usize>>,
    post_poll_busy: HashSet<String>,
    pub open_post_comments: HashSet<String>,
    sub_busy: HashSet<String>,
    last_auth_ver: u64,
}

impl CardsState {
    fn sync_auth_version(&mut self, auth_ver: u64) {
        if self.last_auth_ver != auth_ver {
            self.last_auth_ver = auth_ver;
            self.memberships = None;
            self.memberships_error = None;
            self.memberships_loading = false;
            self.show_playlist_submenu = false;
            self.wl_state.clear();
            self.wl_busy.clear();
            self.pl_busy.clear();
            self.post_likes.clear();
            self.post_likes_text.clear();
            self.post_like_busy.clear();
            self.post_polls.clear();
            self.post_poll_busy.clear();
            self.sub_busy.clear();
        }
    }

    pub fn dismiss_menus(&mut self) -> bool {
        if self.menu_video_id.is_some() || self.menu_video.is_some() {
            self.menu_video_id = None;
            self.menu_video = None;
            self.menu_opened_this_frame = false;
            self.memberships = None;
            self.memberships_error = None;
            self.memberships_loading = false;
            self.show_playlist_submenu = false;
            true
        } else {
            false
        }
    }

    pub fn handle_custom_event(&mut self, ev: &dyn Any, env: &mut UiEnv<'_>) -> bool {
        let Some(card_ev) = ev.downcast_ref::<CardsEvent>() else {
            return false;
        };
        match card_ev {
            CardsEvent::DeArrowReady => {}
            CardsEvent::MembershipsLoaded {
                video_id,
                auth_ver,
                res,
            } => {
                if self.menu_video_id.as_deref() != Some(video_id.as_str())
                    || *auth_ver != env.auth.version
                {
                    return true;
                }
                self.memberships_loading = false;
                match res {
                    Ok(items) => {
                        let mut filtered = Vec::with_capacity(items.len());
                        for (pid, pname, sel) in items {
                            if pid == "WL" {
                                self.wl_state.insert(video_id.clone(), *sel);
                            } else if pid != "LL" && !pid.is_empty() {
                                filtered.push((pid.clone(), pname.clone(), *sel));
                            }
                        }
                        self.memberships = Some(filtered);
                        self.memberships_error = None;
                    }
                    Err(err) => {
                        self.memberships_error = Some(err.clone());
                    }
                }
            }
            CardsEvent::WatchLaterToggled {
                video_id,
                auth_ver,
                target_in,
                res,
            } => {
                self.wl_busy.remove(video_id);
                if *auth_ver != env.auth.version {
                    return true;
                }
                match res {
                    Ok(()) => {
                        self.wl_state.insert(video_id.clone(), *target_in);
                        let msg = if *target_in {
                            env.tr("Saved to Watch Later")
                        } else {
                            env.tr("Removed from playlist")
                        };
                        env.toast(msg);
                    }
                    Err(err) => {
                        env.toast_err(err.clone());
                    }
                }
            }
            CardsEvent::PlaylistMembershipToggled {
                video_id,
                playlist_id,
                playlist_name,
                auth_ver,
                prev_selected,
                next_selected,
                res,
            } => {
                self.pl_busy
                    .remove(&(video_id.clone(), playlist_id.clone()));
                if *auth_ver != env.auth.version {
                    return true;
                }
                match res {
                    Ok(()) => {
                        let prefix = if *next_selected {
                            env.tr("Saved to YouTube playlist")
                        } else {
                            env.tr("Removed from playlist")
                        };
                        env.toast(format!("{prefix}: {playlist_name}"));
                    }
                    Err(err) => {
                        if self.menu_video_id.as_deref() == Some(video_id.as_str())
                            && let Some(list) = self.memberships.as_mut()
                        {
                            for (pid, _, sel) in list.iter_mut() {
                                if pid == playlist_id {
                                    *sel = *prev_selected;
                                }
                            }
                        }
                        env.toast_err(err.clone());
                    }
                }
            }
            CardsEvent::SubscribeDone {
                channel,
                auth_gen,
                prev_subscribed,
                res,
            } => {
                self.sub_busy.remove(&channel.id);
                if let Err(err) = res
                    && env.svc.yt.auth_generation() == *auth_gen
                {
                    env.auth
                        .set_channel_subscribed(channel.clone(), *prev_subscribed);
                    env.nav.bump_subs();
                    env.toast_err(err.clone());
                }
            }
            CardsEvent::PostLikeDone {
                post_id,
                auth_ver,
                prev_liked,
                prev_text,
                res,
            } => {
                self.post_like_busy.remove(post_id);
                if let Err(err) = res
                    && *auth_ver == env.auth.version
                {
                    self.post_likes.insert(post_id.clone(), *prev_liked);
                    self.post_likes_text
                        .insert(post_id.clone(), prev_text.clone());
                    env.toast_err(err.clone());
                }
            }
            CardsEvent::PostPollVoteDone {
                post_id,
                auth_ver,
                prev_choice,
                res,
            } => {
                self.post_poll_busy.remove(post_id);
                if let Err(err) = res
                    && *auth_ver == env.auth.version
                {
                    match prev_choice {
                        Some(choice) => {
                            self.post_polls.insert(post_id.clone(), *choice);
                        }
                        None => {
                            self.post_polls.remove(post_id);
                        }
                    }
                    env.toast_err(err.clone());
                }
            }
        }
        true
    }

    fn resolve_dearrow(&mut self, video_id: &str, env: &UiEnv<'_>) -> Option<DeArrowBranding> {
        if video_id.is_empty() || (!env.settings.dearrow_titles && !env.settings.dearrow_thumbnails)
        {
            return None;
        }
        if let Some(cached) = env.svc.services.branding_cached(video_id) {
            return cached;
        }
        if self.dearrow_requested.len() >= MAX_DEARROW_TRACKED {
            self.dearrow_requested.clear();
        }
        if self.dearrow_requested.insert(video_id.to_string()) {
            let svc = env.svc.clone();
            let vid = video_id.to_string();
            svc.rt.clone().spawn(async move {
                let _ = svc.services.dearrow_branding(&vid).await;
                svc.emit(AppEvent::Custom(Box::new(CardsEvent::DeArrowReady)));
            });
        }
        None
    }

    fn open_context_menu(&mut self, video: &VideoItem, pos: Pos2) {
        let same_video = self.menu_video_id.as_deref() == Some(video.id.as_str());
        self.menu_video_id = Some(video.id.clone());
        self.menu_video = Some(video.clone());
        self.menu_pos = pos;
        self.menu_opened_this_frame = true;
        if !same_video {
            self.memberships = None;
            self.memberships_error = None;
            self.memberships_loading = false;
            self.show_playlist_submenu = false;
        }
    }

    fn trigger_memberships_fetch(&mut self, video_id: &str, env: &UiEnv<'_>) {
        if self.memberships_loading || !env.auth.has_web {
            return;
        }
        self.memberships_loading = true;
        self.memberships_error = None;
        let svc = env.svc.clone();
        let vid = video_id.to_string();
        let auth_ver = env.auth.version;
        svc.rt.clone().spawn(async move {
            let res = svc
                .yt
                .video_playlist_memberships(&vid)
                .await
                .map_err(|e| e.to_string());
            svc.emit(AppEvent::Custom(Box::new(CardsEvent::MembershipsLoaded {
                video_id: vid,
                auth_ver,
                res,
            })));
        });
    }

    fn toggle_watch_later(&mut self, video_id: &str, env: &mut UiEnv<'_>) {
        if !env.auth.has_web {
            if env.auth.signed_in {
                env.auth.open_connect_method();
            } else {
                env.auth.open_add_account();
            }
            return;
        }
        if self.wl_busy.contains(video_id) {
            return;
        }
        let currently_in = self.wl_state.get(video_id).copied().unwrap_or(false);
        let target_in = !currently_in;
        self.wl_busy.insert(video_id.to_string());
        let svc = env.svc.clone();
        let vid = video_id.to_string();
        let auth_ver = env.auth.version;
        svc.rt.clone().spawn(async move {
            let res = if currently_in {
                svc.yt.playlist_remove_video_by_id("WL", &vid).await
            } else {
                svc.yt.playlist_add_videos("WL", &[vid.as_str()]).await
            }
            .map_err(|e| e.to_string());
            svc.emit(AppEvent::Custom(Box::new(CardsEvent::WatchLaterToggled {
                video_id: vid,
                auth_ver,
                target_in,
                res,
            })));
        });
    }

    pub fn video_card(
        &mut self,
        ui: &mut egui::Ui,
        video: &VideoItem,
        card_width: f32,
        env: &mut UiEnv<'_>,
    ) {
        self.sync_auth_version(env.auth.version);
        let palette = env.palette;
        let width = card_width.max(180.0);
        let thumb_h = (width * 9.0 / 16.0).round();

        let branding = self.resolve_dearrow(&video.id, env);
        let display_title = if env.settings.dearrow_titles {
            branding
                .as_ref()
                .and_then(|b| b.title.as_deref())
                .filter(|t| !t.trim().is_empty())
                .unwrap_or(&video.title)
                .to_string()
        } else {
            video.title.clone()
        };
        let display_thumb = if env.settings.dearrow_thumbnails {
            branding
                .as_ref()
                .and_then(|b| b.thumbnail_time)
                .map(|t| dearrow_thumbnail_url(&video.id, t))
                .unwrap_or_else(|| video.thumbnail.clone())
        } else {
            video.thumbnail.clone()
        };

        let mut open_requested = false;
        let mut channel_requested: Option<String> = None;

        ui.allocate_ui_with_layout(vec2(width, 0.0), Layout::top_down(Align::LEFT), |ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing.y = 8.0;

            let (thumb_rect, thumb_resp) =
                ui.allocate_exact_size(vec2(width, thumb_h), Sense::click());
            let pointer_on_thumb = ui.rect_contains_pointer(thumb_rect);

            if ui.is_rect_visible(thumb_rect) {
                let preview_url = pointer_on_thumb
                    .then_some(video.preview_thumb.as_deref())
                    .flatten()
                    .filter(|s| !s.trim().is_empty());
                let px_w = (width * ui.ctx().pixels_per_point()).ceil() as u32;
                let tex = preview_url
                    .and_then(|u| env.images.get_or_load(ui.ctx(), u, px_w))
                    .or_else(|| env.images.get_or_load(ui.ctx(), &display_thumb, px_w));

                paint_rounded_thumb(
                    ui,
                    thumb_rect,
                    tex,
                    CornerRadius::same(10),
                    env.tr("No thumbnail"),
                    palette,
                );

                let has_progress = video.watched_percent.is_some_and(|p| p >= 2);
                let badge_anchor =
                    thumb_rect.right_bottom() - vec2(6.0, if has_progress { 9.0 } else { 6.0 });
                paint_video_badge(ui.painter(), badge_anchor, video, env, palette);

                if let Some(pct) = video.watched_percent.filter(|&p| p >= 2) {
                    paint_progress_bar(ui.painter(), thumb_rect, pct, palette);
                }
            }

            let mut quick_clicked = false;
            if pointer_on_thumb {
                let in_wl =
                    env.auth.has_web && self.wl_state.get(&video.id).copied().unwrap_or(false);
                let wl_busy = self.wl_busy.contains(&video.id);
                let btn_sz = 26.0;
                let gap = 4.0;
                let top_y = thumb_rect.top() + 6.0;
                let right_x = thumb_rect.right() - 6.0;

                let queue_rect =
                    Rect::from_min_size(pos2(right_x - btn_sz, top_y), Vec2::splat(btn_sz));
                let next_rect = Rect::from_min_size(
                    pos2(queue_rect.left() - gap - btn_sz, top_y),
                    Vec2::splat(btn_sz),
                );
                let wl_rect = Rect::from_min_size(
                    pos2(next_rect.left() - gap - btn_sz, top_y),
                    Vec2::splat(btn_sz),
                );

                let wl_tip = if in_wl {
                    env.tr("Remove from Watch Later")
                } else {
                    env.tr("Watch Later")
                };
                if thumb_overlay_button(
                    ui,
                    wl_rect,
                    ui.scope_id().with(("wl", &video.id)),
                    if in_wl { Icon::Check } else { Icon::WatchLater },
                    !wl_busy,
                    wl_tip,
                    palette,
                ) {
                    quick_clicked = true;
                    self.toggle_watch_later(&video.id, env);
                }

                if thumb_overlay_button(
                    ui,
                    next_rect,
                    ui.scope_id().with(("next", &video.id)),
                    Icon::SkipNext,
                    true,
                    env.tr("Play Next"),
                    palette,
                ) {
                    quick_clicked = true;
                    env.queue.enqueue_next(video.clone());
                    let msg = env.tr("Play Next").to_string();
                    env.toast(msg);
                }

                if thumb_overlay_button(
                    ui,
                    queue_rect,
                    ui.scope_id().with(("queue", &video.id)),
                    Icon::Queue,
                    true,
                    env.tr("Add to Queue"),
                    palette,
                ) {
                    quick_clicked = true;
                    env.queue.enqueue_end(video.clone());
                    let msg = env.tr("Added to queue").to_string();
                    env.toast(msg);
                }
            }

            if thumb_resp.secondary_clicked()
                && let Some(pos) = ui.ctx().pointer_interact_pos()
            {
                self.open_context_menu(video, pos);
            } else if !quick_clicked && thumb_resp.clicked() {
                open_requested = true;
            }
            if pointer_on_thumb && !quick_clicked {
                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            }

            let show_avatar = !video.channel_name.trim().is_empty() || video.channel_id.is_some();
            let avatar_diam = 34.0;
            let menu_col_w = 28.0;
            let avatar_col_w = if show_avatar { avatar_diam + 10.0 } else { 0.0 };
            let text_col_w = (width - avatar_col_w - menu_col_w - 6.0).max(80.0);

            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;

                if show_avatar {
                    let av_resp = shared::draw_avatar(
                        ui,
                        video.channel_avatar.as_deref(),
                        &video.channel_name,
                        avatar_diam,
                        env.images,
                        palette,
                    );
                    if video.channel_id.is_some() {
                        let av_resp = av_resp.on_hover_cursor(CursorIcon::PointingHand);
                        if av_resp.clicked() {
                            channel_requested = video.channel_id.clone();
                        }
                    }
                }

                ui.allocate_ui_with_layout(
                    vec2(text_col_w, 0.0),
                    Layout::top_down(Align::LEFT),
                    |ui| {
                        ui.set_width(text_col_w);
                        ui.spacing_mut().item_spacing.y = 3.0;

                        let title_resp = clamped_text_label(
                            ui,
                            &display_title,
                            13.5,
                            palette.text_primary,
                            text_col_w,
                            2,
                            Sense::click(),
                        )
                        .on_hover_cursor(CursorIcon::PointingHand);
                        if title_resp.clicked() {
                            open_requested = true;
                        }
                        if title_resp.secondary_clicked()
                            && let Some(pos) = ui.ctx().pointer_interact_pos()
                        {
                            self.open_context_menu(video, pos);
                        }

                        if !video.channel_name.trim().is_empty() {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 4.0;
                                let max_ch_w = if video.is_verified {
                                    text_col_w - 18.0
                                } else {
                                    text_col_w
                                };
                                let ch_resp = clamped_text_label(
                                    ui,
                                    &video.channel_name,
                                    12.0,
                                    palette.text_secondary,
                                    max_ch_w.max(40.0),
                                    1,
                                    if video.channel_id.is_some() {
                                        Sense::click()
                                    } else {
                                        Sense::hover()
                                    },
                                );
                                if video.channel_id.is_some() {
                                    let ch_resp = ch_resp.on_hover_cursor(CursorIcon::PointingHand);
                                    if ch_resp.clicked() {
                                        channel_requested = video.channel_id.clone();
                                    }
                                }
                                if video.is_verified {
                                    let (v_rect, v_resp) =
                                        ui.allocate_exact_size(Vec2::splat(13.0), Sense::hover());
                                    draw_icon(
                                        ui.painter(),
                                        v_rect,
                                        Icon::Verified,
                                        palette.text_muted,
                                    );
                                    v_resp.on_hover_text(env.tr("Verified"));
                                }
                            });
                        }

                        let meta =
                            join_meta(video.views_text.as_deref(), video.published_text.as_deref());
                        if !meta.is_empty() {
                            clamped_text_label(
                                ui,
                                &meta,
                                11.5,
                                palette.text_muted,
                                text_col_w,
                                1,
                                Sense::hover(),
                            );
                        }
                    },
                );

                let menu_btn = icon_button(
                    ui,
                    Icon::MoreVert,
                    16.0,
                    palette.text_secondary,
                    env.tr("More actions"),
                );
                if menu_btn.clicked() {
                    if self.menu_video_id.as_deref() == Some(video.id.as_str()) {
                        self.dismiss_menus();
                    } else {
                        self.open_context_menu(video, menu_btn.rect.right_bottom());
                    }
                }
            });
        });

        if let Some(cid) = channel_requested {
            env.navigate(Route::Channel { channel_id: cid });
        } else if open_requested {
            open_video_item(video, env);
        }
    }

    pub fn video_row(&mut self, ui: &mut egui::Ui, video: &VideoItem, env: &mut UiEnv<'_>) {
        self.sync_auth_version(env.auth.version);
        let avail_w = ui.available_width().max(260.0);
        let thumb_w = 152.0_f32.min(avail_w * 0.42);
        let thumb_h = (thumb_w * 9.0 / 16.0).round();
        let inner_h = thumb_h.max(78.0);
        let row_h = inner_h + 10.0;

        let est_rect = Rect::from_min_size(ui.cursor().min, vec2(avail_w, row_h));
        if !ui.is_rect_visible(est_rect.expand(48.0)) {
            ui.allocate_exact_size(vec2(avail_w.max(1.0), row_h), Sense::hover());
            return;
        }

        let palette = env.palette;
        let branding = self.resolve_dearrow(&video.id, env);
        let display_title: &str = if env.settings.dearrow_titles {
            branding
                .as_ref()
                .and_then(|b| b.title.as_deref())
                .filter(|t| !t.trim().is_empty())
                .unwrap_or(&video.title)
        } else {
            &video.title
        };
        let dearrow_thumb_owned = if env.settings.dearrow_thumbnails {
            branding
                .as_ref()
                .and_then(|b| b.thumbnail_time)
                .map(|t| dearrow_thumbnail_url(&video.id, t))
        } else {
            None
        };
        let display_thumb: &str = dearrow_thumb_owned.as_deref().unwrap_or(&video.thumbnail);

        let menu_col_w = 30.0;
        let text_w = (avail_w - thumb_w - menu_col_w - 28.0).max(90.0);

        let mut open_requested = false;
        let mut channel_requested: Option<String> = None;

        let (_, row_rect) = ui.allocate_space(vec2(avail_w, row_h));
        ui.scope_builder(egui::UiBuilder::new().max_rect(row_rect), |ui| {
            ui.set_clip_rect(ui.clip_rect().intersect(row_rect));
            egui::Frame::new()
                .fill(Color32::TRANSPARENT)
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(6, 5))
                .show(ui, |ui| {
                    let inner_w = (avail_w - 12.0).max(220.0);
                    ui.set_min_size(vec2(inner_w, inner_h));
                    ui.set_width(inner_w);
                    ui.horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing.x = 10.0;

                        let (thumb_rect, thumb_resp) =
                            ui.allocate_exact_size(vec2(thumb_w, thumb_h), Sense::click());
                        if ui.is_rect_visible(thumb_rect) {
                            let px_w = (thumb_w * ui.ctx().pixels_per_point()).ceil() as u32;
                            let tex = env.images.get_or_load(ui.ctx(), display_thumb, px_w);
                            paint_rounded_thumb(
                                ui,
                                thumb_rect,
                                tex,
                                CornerRadius::same(8),
                                env.tr("No thumbnail"),
                                palette,
                            );
                            let has_progress = video.watched_percent.is_some_and(|p| p >= 2);
                            let badge_anchor = thumb_rect.right_bottom()
                                - vec2(5.0, if has_progress { 8.0 } else { 5.0 });
                            paint_video_badge(ui.painter(), badge_anchor, video, env, palette);
                            if let Some(pct) = video.watched_percent.filter(|&p| p >= 2) {
                                paint_progress_bar(ui.painter(), thumb_rect, pct, palette);
                            }
                        }
                        let thumb_resp = thumb_resp.on_hover_cursor(CursorIcon::PointingHand);
                        if thumb_resp.clicked() {
                            open_requested = true;
                        }
                        if thumb_resp.secondary_clicked()
                            && let Some(pos) = ui.ctx().pointer_interact_pos()
                        {
                            self.open_context_menu(video, pos);
                        }

                        ui.allocate_ui_with_layout(
                            vec2(text_w, inner_h),
                            Layout::top_down(Align::LEFT),
                            |ui| {
                                ui.set_width(text_w);
                                ui.spacing_mut().item_spacing.y = 4.0;

                                let title_resp = clamped_text_label(
                                    ui,
                                    display_title,
                                    13.0,
                                    palette.text_primary,
                                    text_w,
                                    2,
                                    Sense::click(),
                                )
                                .on_hover_cursor(CursorIcon::PointingHand);
                                if title_resp.clicked() {
                                    open_requested = true;
                                }
                                if title_resp.secondary_clicked()
                                    && let Some(pos) = ui.ctx().pointer_interact_pos()
                                {
                                    self.open_context_menu(video, pos);
                                }

                                if !video.channel_name.trim().is_empty() {
                                    ui.scope(|ui| {
                                        ui.spacing_mut().interact_size.y = 16.0;
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = 4.0;
                                            let max_ch_w = if video.is_verified {
                                                text_w - 18.0
                                            } else {
                                                text_w
                                            };
                                            let ch_resp = clamped_text_label(
                                                ui,
                                                &video.channel_name,
                                                12.0,
                                                palette.text_secondary,
                                                max_ch_w.max(40.0),
                                                1,
                                                if video.channel_id.is_some() {
                                                    Sense::click()
                                                } else {
                                                    Sense::hover()
                                                },
                                            );
                                            if video.channel_id.is_some() {
                                                let ch_resp = ch_resp
                                                    .on_hover_cursor(CursorIcon::PointingHand);
                                                if ch_resp.clicked() {
                                                    channel_requested = video.channel_id.clone();
                                                }
                                            }
                                            if video.is_verified {
                                                let (v_rect, v_resp) = ui.allocate_exact_size(
                                                    Vec2::splat(12.0),
                                                    Sense::hover(),
                                                );
                                                draw_icon(
                                                    ui.painter(),
                                                    v_rect,
                                                    Icon::Verified,
                                                    palette.text_muted,
                                                );
                                                v_resp.on_hover_text(env.tr("Verified"));
                                            }
                                        });
                                    });
                                }

                                let meta = join_meta(
                                    video.views_text.as_deref(),
                                    video.published_text.as_deref(),
                                );
                                if !meta.is_empty() {
                                    clamped_text_label(
                                        ui,
                                        &meta,
                                        11.5,
                                        palette.text_muted,
                                        text_w,
                                        1,
                                        Sense::hover(),
                                    );
                                }
                            },
                        );

                        let menu_btn = icon_button(
                            ui,
                            Icon::MoreVert,
                            16.0,
                            palette.text_secondary,
                            env.tr("More actions"),
                        );
                        if menu_btn.clicked() {
                            if self.menu_video_id.as_deref() == Some(video.id.as_str()) {
                                self.dismiss_menus();
                            } else {
                                self.open_context_menu(video, menu_btn.rect.right_bottom());
                            }
                        }
                    });
                });
        });

        if ui.rect_contains_pointer(row_rect) {
            ui.painter().rect_stroke(
                row_rect,
                CornerRadius::same(10),
                Stroke::new(1.0, palette.border),
                StrokeKind::Inside,
            );
        }

        if let Some(cid) = channel_requested {
            env.navigate(Route::Channel { channel_id: cid });
        } else if open_requested {
            open_video_item(video, env);
        }
    }

    pub fn short_card(
        &mut self,
        ui: &mut egui::Ui,
        video: &VideoItem,
        card_width: f32,
        env: &mut UiEnv<'_>,
    ) {
        self.sync_auth_version(env.auth.version);
        let palette = env.palette;
        let width = card_width.max(120.0);
        let thumb_h = (width * 16.0 / 9.0).round();

        let branding = if env.settings.dearrow_titles {
            self.resolve_dearrow(&video.id, env)
        } else {
            None
        };
        let display_title = if env.settings.dearrow_titles {
            branding
                .as_ref()
                .and_then(|b| b.title.as_deref())
                .filter(|t| !t.trim().is_empty())
                .unwrap_or(&video.title)
                .to_string()
        } else {
            video.title.clone()
        };

        let mut open_short = false;

        ui.allocate_ui_with_layout(vec2(width, 0.0), Layout::top_down(Align::LEFT), |ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing.y = 6.0;

            let (thumb_rect, thumb_resp) =
                ui.allocate_exact_size(vec2(width, thumb_h), Sense::click());
            if ui.is_rect_visible(thumb_rect) {
                let px_w = (width * ui.ctx().pixels_per_point()).ceil() as u32;
                let tex = env.images.get_or_load(ui.ctx(), &video.thumbnail, px_w);
                paint_rounded_thumb(
                    ui,
                    thumb_rect,
                    tex,
                    CornerRadius::same(10),
                    env.tr("Short"),
                    palette,
                );

                let badge_size = vec2(26.0, 22.0);
                let badge_rect = Rect::from_min_size(
                    thumb_rect.right_bottom() - badge_size - vec2(6.0, 6.0),
                    badge_size,
                );
                ui.painter().rect_filled(
                    badge_rect,
                    CornerRadius::same(5),
                    Color32::from_rgba_unmultiplied(15, 15, 18, 220),
                );
                draw_icon(
                    ui.painter(),
                    Rect::from_center_size(badge_rect.center(), Vec2::splat(13.0)),
                    Icon::Shorts,
                    palette.accent_red,
                );
            }

            let thumb_resp = thumb_resp.on_hover_cursor(CursorIcon::PointingHand);
            if thumb_resp.clicked() {
                open_short = true;
            }
            if thumb_resp.secondary_clicked()
                && let Some(pos) = ui.ctx().pointer_interact_pos()
            {
                self.open_context_menu(video, pos);
            }

            let title_resp = clamped_text_label(
                ui,
                &display_title,
                13.0,
                palette.text_primary,
                width,
                2,
                Sense::click(),
            )
            .on_hover_cursor(CursorIcon::PointingHand);
            if title_resp.clicked() {
                open_short = true;
            }

            if let Some(views) = video.views_text.as_deref().filter(|s| !s.trim().is_empty()) {
                clamped_text_label(
                    ui,
                    views,
                    11.5,
                    palette.text_muted,
                    width,
                    1,
                    Sense::hover(),
                );
            }
        });

        if open_short {
            env.navigate(Route::Shorts {
                video_id: Some(video.id.clone()),
            });
        }
    }

    pub fn channel_card(&mut self, ui: &mut egui::Ui, channel: &ChannelItem, env: &mut UiEnv<'_>) {
        self.sync_auth_version(env.auth.version);
        let palette = env.palette;
        let signed_in = env.auth.signed_in;
        let subscribed = signed_in && env.auth.is_channel_subscribed(&channel.id);
        let busy = self.sub_busy.contains(&channel.id);

        let mut open_channel = false;
        let mut toggle_sub = false;

        shared::card_frame(palette).show(ui, |ui| {
            let inner_w = ui.available_width().max(240.0);
            let avatar_diam = 56.0;
            let btn_reserve = 112.0;
            let text_w = (inner_w - avatar_diam - btn_reserve - 24.0).max(100.0);

            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 12.0;

                let av_resp = shared::draw_avatar(
                    ui,
                    channel.avatar.as_deref(),
                    &channel.name,
                    avatar_diam,
                    env.images,
                    palette,
                )
                .on_hover_cursor(CursorIcon::PointingHand);
                if av_resp.clicked() {
                    open_channel = true;
                }

                ui.allocate_ui_with_layout(
                    vec2(text_w, 0.0),
                    Layout::top_down(Align::LEFT),
                    |ui| {
                        ui.set_width(text_w);
                        ui.spacing_mut().item_spacing.y = 3.0;

                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 5.0;
                            let max_name_w = if channel.is_verified {
                                text_w - 20.0
                            } else {
                                text_w
                            };
                            let name_resp = clamped_text_label(
                                ui,
                                &channel.name,
                                15.0,
                                palette.text_primary,
                                max_name_w.max(40.0),
                                1,
                                Sense::click(),
                            )
                            .on_hover_cursor(CursorIcon::PointingHand);
                            if name_resp.clicked() {
                                open_channel = true;
                            }
                            if channel.is_verified {
                                let (v_rect, v_resp) =
                                    ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
                                draw_icon(ui.painter(), v_rect, Icon::Verified, palette.text_muted);
                                v_resp.on_hover_text(env.tr("Verified"));
                            }
                        });

                        let sub_meta = join_meta(
                            channel.handle.as_deref(),
                            channel.subscribers_text.as_deref(),
                        );
                        if !sub_meta.is_empty() {
                            let meta_resp = clamped_text_label(
                                ui,
                                &sub_meta,
                                12.5,
                                palette.text_secondary,
                                text_w,
                                1,
                                Sense::click(),
                            )
                            .on_hover_cursor(CursorIcon::PointingHand);
                            if meta_resp.clicked() {
                                open_channel = true;
                            }
                        }

                        if let Some(desc) = channel
                            .description
                            .as_deref()
                            .filter(|s| !s.trim().is_empty())
                        {
                            let desc_resp = clamped_text_label(
                                ui,
                                desc,
                                12.0,
                                palette.text_muted,
                                text_w,
                                2,
                                Sense::click(),
                            )
                            .on_hover_cursor(CursorIcon::PointingHand);
                            if desc_resp.clicked() {
                                open_channel = true;
                            }
                        }
                    },
                );

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let lbl = if subscribed {
                        env.tr("Subscribed")
                    } else {
                        env.tr("Subscribe")
                    };
                    let clicked = ui
                        .add_enabled_ui(!busy, |ui| {
                            if subscribed {
                                shared::secondary_button(ui, lbl, palette).clicked()
                            } else {
                                shared::primary_button(ui, lbl, palette).clicked()
                            }
                        })
                        .inner;
                    if clicked {
                        toggle_sub = true;
                    }
                });
            });
        });

        if toggle_sub {
            if !env.svc.yt.is_signed_in() {
                env.auth.open_add_account();
                return;
            }
            if !self.sub_busy.contains(&channel.id) {
                let prev = env.auth.is_channel_subscribed(&channel.id);
                let next = !prev;
                self.sub_busy.insert(channel.id.clone());
                env.auth.set_channel_subscribed(channel.clone(), next);
                if !next {
                    env.svc.feed_snapshots.lock().remove("subscriptions");
                }
                env.nav.bump_subs();
                let svc = env.svc.clone();
                let ch_req = channel.clone();
                let auth_gen = svc.yt.auth_generation();
                svc.rt.clone().spawn(async move {
                    let res = svc
                        .yt
                        .set_subscribed(&ch_req.id, next)
                        .await
                        .map_err(|e| e.to_string());
                    svc.emit(AppEvent::Custom(Box::new(CardsEvent::SubscribeDone {
                        channel: ch_req,
                        auth_gen,
                        prev_subscribed: prev,
                        res,
                    })));
                });
            }
        } else if open_channel && !channel.id.is_empty() {
            env.navigate(Route::Channel {
                channel_id: channel.id.clone(),
            });
        }
    }

    pub fn playlist_card(
        &mut self,
        ui: &mut egui::Ui,
        playlist: &PlaylistItem,
        card_width: f32,
        env: &mut UiEnv<'_>,
    ) {
        let palette = env.palette;
        let width = card_width.max(180.0);
        let thumb_h = (width * 9.0 / 16.0).round();

        let is_mix = playlist_is_mix(playlist);
        let type_label = if is_mix { "Mix" } else { env.tr("Playlist") };

        let mut open_requested = false;

        ui.allocate_ui_with_layout(vec2(width, 0.0), Layout::top_down(Align::LEFT), |ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing.y = 7.0;

            let (thumb_rect, thumb_resp) =
                ui.allocate_exact_size(vec2(width, thumb_h), Sense::click());
            if ui.is_rect_visible(thumb_rect) {
                let px_w = (width * ui.ctx().pixels_per_point()).ceil() as u32;
                let tex = playlist
                    .thumbnail
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .and_then(|u| env.images.get_or_load(ui.ctx(), u, px_w));
                paint_rounded_thumb(
                    ui,
                    thumb_rect,
                    tex,
                    CornerRadius::same(10),
                    type_label,
                    palette,
                );

                let pill_bg = if is_mix {
                    palette.accent_red.gamma_multiply(0.92)
                } else {
                    Color32::from_rgba_unmultiplied(15, 15, 18, 220)
                };
                let pill_galley = ui.painter().layout_no_wrap(
                    type_label.to_string(),
                    FontId::proportional(11.0),
                    Color32::WHITE,
                );
                let pill_pad = vec2(7.0, 2.5);
                let pill_rect = Rect::from_min_size(
                    thumb_rect.left_top() + vec2(6.0, 6.0),
                    pill_galley.size() + pill_pad * 2.0,
                );
                ui.painter()
                    .rect_filled(pill_rect, CornerRadius::same(5), pill_bg);
                ui.painter()
                    .galley(pill_rect.min + pill_pad, pill_galley, Color32::WHITE);

                if let Some(cnt) = playlist
                    .video_count_text
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                {
                    let galley = ui.painter().layout_no_wrap(
                        cnt.to_string(),
                        FontId::proportional(11.0),
                        Color32::WHITE,
                    );
                    let icon_sz = 12.0;
                    let pad = vec2(6.0, 3.0);
                    let size = vec2(
                        pad.x * 2.0 + icon_sz + 4.0 + galley.size().x,
                        galley.size().y.max(icon_sz) + pad.y * 2.0,
                    );
                    let rect = Rect::from_min_size(
                        thumb_rect.right_bottom() - size - vec2(6.0, 6.0),
                        size,
                    );
                    ui.painter().rect_filled(
                        rect,
                        CornerRadius::same(5),
                        Color32::from_rgba_unmultiplied(15, 15, 18, 224),
                    );
                    let icon_rect = Rect::from_center_size(
                        pos2(rect.left() + pad.x + icon_sz * 0.5, rect.center().y),
                        Vec2::splat(icon_sz),
                    );
                    draw_icon(ui.painter(), icon_rect, Icon::Playlist, Color32::WHITE);
                    ui.painter().galley(
                        pos2(
                            icon_rect.right() + 4.0,
                            rect.center().y - galley.size().y * 0.5,
                        ),
                        galley,
                        Color32::WHITE,
                    );
                }
            }

            if thumb_resp
                .on_hover_cursor(CursorIcon::PointingHand)
                .clicked()
            {
                open_requested = true;
            }

            let title_resp = clamped_text_label(
                ui,
                &playlist.title,
                13.5,
                palette.text_primary,
                width,
                2,
                Sense::click(),
            )
            .on_hover_cursor(CursorIcon::PointingHand);
            if title_resp.clicked() {
                open_requested = true;
            }

            let sub = join_meta(playlist.channel_name.as_deref(), Some(type_label));
            clamped_text_label(
                ui,
                &sub,
                12.0,
                palette.text_secondary,
                width,
                1,
                Sense::hover(),
            );
        });

        if open_requested {
            open_playlist_item(playlist, env);
        }
    }

    pub fn post_card(
        &mut self,
        ui: &mut egui::Ui,
        post: &PostItem,
        env: &mut UiEnv<'_>,
        render_comments: impl FnOnce(&mut egui::Ui, &mut UiEnv<'_>),
    ) {
        self.sync_auth_version(env.auth.version);
        let palette = env.palette;

        let is_liked = self
            .post_likes
            .get(&post.id)
            .copied()
            .unwrap_or(post.is_liked);
        let likes_text = self
            .post_likes_text
            .get(&post.id)
            .cloned()
            .unwrap_or_else(|| post.likes_text.clone());

        let has_like_action =
            post.like_token.is_some() || post.unlike_token.is_some() || post.likes_text.is_some();
        let has_comments_btn = post.comments_token.is_some() || post.comments_text.is_some();
        let comments_open = self.open_post_comments.contains(&post.id);

        let mut rich_actions = Vec::new();
        let mut open_author: Option<String> = None;
        let mut open_att_video: Option<VideoItem> = None;
        let mut open_att_playlist: Option<PlaylistItem> = None;
        let mut vote_idx_clicked: Option<(usize, String)> = None;
        let mut like_clicked = false;
        let mut toggle_comments_clicked = false;

        shared::card_frame(palette).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 10.0;

            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                let av = shared::draw_avatar(
                    ui,
                    post.author_avatar.as_deref(),
                    &post.author,
                    34.0,
                    env.images,
                    palette,
                );
                if post.author_id.is_some()
                    && av.on_hover_cursor(CursorIcon::PointingHand).clicked()
                {
                    open_author = post.author_id.clone();
                }
                ui.horizontal_wrapped(|ui| {
                    let name_resp = ui.add(
                        egui::Label::new(
                            RichText::new(&post.author)
                                .size(13.5)
                                .strong()
                                .color(palette.text_primary),
                        )
                        .sense(if post.author_id.is_some() {
                            Sense::click()
                        } else {
                            Sense::hover()
                        }),
                    );
                    if post.author_id.is_some()
                        && name_resp
                            .on_hover_cursor(CursorIcon::PointingHand)
                            .clicked()
                    {
                        open_author = post.author_id.clone();
                    }
                    if let Some(pub_t) = post
                        .published_text
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                    {
                        ui.label(RichText::new(pub_t).size(12.0).color(palette.text_muted));
                    }
                });
            });

            if !post.content.trim().is_empty() {
                shared::render_rich_text(
                    ui,
                    &post.content,
                    None,
                    false,
                    palette,
                    &mut rich_actions,
                );
            }

            if !post.poll_choices.is_empty() {
                let override_sel = self.post_polls.get(&post.id).copied();
                let effective_selected = |idx: usize, orig: bool| -> bool {
                    match override_sel {
                        Some(Some(chosen)) => chosen == idx,
                        Some(None) => false,
                        None => orig,
                    }
                };
                let any_voted = post
                    .poll_choices
                    .iter()
                    .enumerate()
                    .any(|(i, c)| effective_selected(i, c.selected));
                let poll_busy = self.post_poll_busy.contains(&post.id);

                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 6.0;
                    let bar_w = ui.available_width().max(180.0);
                    for (idx, choice) in post.poll_choices.iter().enumerate() {
                        let selected = effective_selected(idx, choice.selected);
                        let ratio = choice.vote_ratio.map(|r| r.clamp(0.0, 1.0) as f32);
                        let right_txt = choice.votes_text.clone().or_else(|| {
                            ratio
                                .filter(|_| any_voted)
                                .map(|r| format!("{:.0}%", (r * 100.0).round()))
                        });

                        let (rect, resp) = ui.allocate_exact_size(
                            vec2(bar_w, 34.0),
                            if choice.vote_params.is_some() && !poll_busy {
                                Sense::click()
                            } else {
                                Sense::hover()
                            },
                        );

                        if ui.is_rect_visible(rect) {
                            let bg = if selected {
                                palette.accent_blue.gamma_multiply(0.14)
                            } else if resp.hovered() && choice.vote_params.is_some() {
                                palette.bg_card_hover
                            } else {
                                palette.bg_surface
                            };
                            let stroke = if selected {
                                Stroke::new(1.3, palette.accent_blue)
                            } else {
                                Stroke::new(1.0, palette.border)
                            };
                            ui.painter().rect(
                                rect,
                                CornerRadius::same(8),
                                bg,
                                stroke,
                                StrokeKind::Inside,
                            );

                            if let Some(r) = ratio
                                && r > 0.0
                            {
                                let fill_w = (rect.width() * r).max(4.0);
                                let fill_rect =
                                    Rect::from_min_size(rect.min, vec2(fill_w, rect.height()));
                                let fill_color = if selected {
                                    palette.accent_blue.gamma_multiply(0.24)
                                } else {
                                    palette.text_muted.gamma_multiply(0.16)
                                };
                                ui.painter().rect_filled(
                                    fill_rect,
                                    CornerRadius::same(8),
                                    fill_color,
                                );
                            }

                            let right_galley = right_txt.as_ref().map(|rt| {
                                ui.painter().layout_no_wrap(
                                    rt.clone(),
                                    FontId::proportional(12.0),
                                    palette.text_secondary,
                                )
                            });
                            let right_reserve = right_galley
                                .as_ref()
                                .map(|g| g.size().x + 14.0)
                                .unwrap_or(0.0);
                            let mut text_job = LayoutJob::default();
                            text_job.append(
                                &choice.text,
                                0.0,
                                TextFormat::simple(
                                    FontId::proportional(13.0),
                                    palette.text_primary,
                                ),
                            );
                            text_job.wrap.max_width =
                                (rect.width() - 24.0 - right_reserve).max(40.0);
                            text_job.wrap.max_rows = 1;
                            text_job.wrap.break_anywhere = true;
                            let left_galley = ui.fonts_mut(|f| f.layout_job(text_job));
                            ui.painter().galley(
                                pos2(
                                    rect.left() + 12.0,
                                    rect.center().y - left_galley.size().y * 0.5,
                                ),
                                left_galley,
                                palette.text_primary,
                            );
                            if let Some(rg) = right_galley {
                                ui.painter().galley(
                                    pos2(
                                        rect.right() - 12.0 - rg.size().x,
                                        rect.center().y - rg.size().y * 0.5,
                                    ),
                                    rg,
                                    palette.text_secondary,
                                );
                            }
                        }

                        if choice.vote_params.is_some() && !poll_busy {
                            let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
                            if resp.clicked()
                                && let Some(params) = choice.vote_params.clone()
                            {
                                vote_idx_clicked = Some((idx, params));
                            }
                        }
                    }

                    if let Some(total) = post
                        .poll_total_votes
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                    {
                        ui.label(RichText::new(total).size(11.5).color(palette.text_muted));
                    }
                });
            } else if !post.poll_options.is_empty() {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 5.0;
                    for opt in &post.poll_options {
                        egui::Frame::new()
                            .fill(palette.bg_surface)
                            .stroke(Stroke::new(1.0, palette.border))
                            .corner_radius(CornerRadius::same(8))
                            .inner_margin(Margin::symmetric(10, 7))
                            .show(ui, |ui| {
                                ui.set_width((ui.available_width() - 20.0).max(120.0));
                                ui.label(RichText::new(opt).size(12.5).color(palette.text_primary));
                            });
                    }
                    if let Some(total) = post
                        .poll_total_votes
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                    {
                        ui.label(RichText::new(total).size(11.5).color(palette.text_muted));
                    }
                });
            }

            if !post.images.is_empty() {
                let avail_w = ui.available_width().max(180.0);
                let single = post.images.len() == 1;
                let img_w = if single {
                    avail_w.min(440.0)
                } else {
                    ((avail_w - 8.0) * 0.5).clamp(140.0, 240.0)
                };
                let img_h = if single {
                    (img_w * 0.62).clamp(160.0, 280.0)
                } else {
                    (img_w * 0.72).clamp(110.0, 180.0)
                };
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                    for img_url in &post.images {
                        let (rect, _) = ui.allocate_exact_size(vec2(img_w, img_h), Sense::hover());
                        if ui.is_rect_visible(rect) {
                            let px_w = (img_w * ui.ctx().pixels_per_point()).ceil() as u32;
                            let tex = env.images.get_or_load(ui.ctx(), img_url, px_w);
                            paint_rounded_thumb(ui, rect, tex, CornerRadius::same(8), "", palette);
                        }
                    }
                });
            }

            if let Some(att_vid) = post.attached_video.as_deref()
                && render_attached_video(ui, att_vid, env, palette)
            {
                open_att_video = Some(att_vid.clone());
            }

            if let Some(att_pl) = post.attached_playlist.as_deref()
                && render_attached_playlist(ui, att_pl, env, palette)
            {
                open_att_playlist = Some(att_pl.clone());
            }

            if has_like_action || has_comments_btn {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    if has_like_action {
                        let label = likes_text.as_deref().unwrap_or("");
                        let like_busy = self.post_like_busy.contains(&post.id);
                        let resp = ui
                            .add_enabled_ui(!like_busy, |ui| {
                                shared::icon_text_button(
                                    ui,
                                    Icon::ThumbUp,
                                    label,
                                    is_liked,
                                    palette,
                                )
                            })
                            .inner;
                        if resp.clicked() {
                            like_clicked = true;
                        }
                    }

                    if has_comments_btn {
                        let label = match post.comments_text.as_deref().filter(|s| !s.is_empty()) {
                            Some(cnt) => format!("{} ({cnt})", env.tr("Comments")),
                            None => env.tr("Comments").to_string(),
                        };
                        if shared::icon_text_button(ui, Icon::Info, &label, comments_open, palette)
                            .clicked()
                        {
                            toggle_comments_clicked = true;
                        }
                    }
                });
            }

            if comments_open {
                ui.separator();
                if post.comments_token.is_some() {
                    render_comments(ui, env);
                } else {
                    ui.label(
                        RichText::new(env.tr("Comments are unavailable for this post."))
                            .size(12.5)
                            .color(palette.text_secondary),
                    );
                }
            }
        });

        for action in rich_actions {
            env.handle_rich_action(action);
        }

        if let Some(cid) = open_author {
            env.navigate(Route::Channel { channel_id: cid });
        }
        if let Some(att_vid) = open_att_video {
            open_video_item(&att_vid, env);
        }
        if let Some(att_pl) = open_att_playlist {
            open_playlist_item(&att_pl, env);
        }

        if let Some((idx, params)) = vote_idx_clicked {
            if !env.auth.has_web {
                if env.auth.signed_in {
                    env.auth.open_connect_method();
                } else {
                    env.auth.open_add_account();
                }
            } else if !self.post_poll_busy.contains(&post.id) {
                let prev_entry = self.post_polls.get(&post.id).copied();
                let was_selected = match prev_entry {
                    Some(Some(chosen)) => chosen == idx,
                    Some(None) => false,
                    None => post.poll_choices.get(idx).is_some_and(|c| c.selected),
                };
                let next_val = if was_selected { None } else { Some(idx) };
                self.post_polls.insert(post.id.clone(), next_val);
                self.post_poll_busy.insert(post.id.clone());
                let svc = env.svc.clone();
                let pid = post.id.clone();
                let auth_ver = env.auth.version;
                svc.rt.clone().spawn(async move {
                    let res = svc
                        .yt
                        .vote_post_poll(&params)
                        .await
                        .map_err(|e| e.to_string());
                    svc.emit(AppEvent::Custom(Box::new(CardsEvent::PostPollVoteDone {
                        post_id: pid,
                        auth_ver,
                        prev_choice: prev_entry,
                        res,
                    })));
                });
            }
        }

        if like_clicked {
            if !env.auth.has_web {
                if env.auth.signed_in {
                    env.auth.open_connect_method();
                } else {
                    env.auth.open_add_account();
                }
            } else if !self.post_like_busy.contains(&post.id) {
                let tok = if is_liked {
                    post.unlike_token.clone()
                } else {
                    post.like_token.clone()
                };
                if let Some(tok) = tok {
                    let next_liked = !is_liked;
                    let delta = if next_liked { 1 } else { -1 };
                    let next_text = adjust_post_like_text(&likes_text, delta);
                    self.post_likes.insert(post.id.clone(), next_liked);
                    self.post_likes_text.insert(post.id.clone(), next_text);
                    self.post_like_busy.insert(post.id.clone());
                    let svc = env.svc.clone();
                    let pid = post.id.clone();
                    let auth_ver = env.auth.version;
                    svc.rt.clone().spawn(async move {
                        let res = svc
                            .yt
                            .perform_post_action(&tok)
                            .await
                            .map_err(|e| e.to_string());
                        svc.emit(AppEvent::Custom(Box::new(CardsEvent::PostLikeDone {
                            post_id: pid,
                            auth_ver,
                            prev_liked: is_liked,
                            prev_text: likes_text,
                            res,
                        })));
                    });
                }
            }
        }

        if toggle_comments_clicked {
            if comments_open {
                self.open_post_comments.remove(&post.id);
            } else {
                self.open_post_comments.insert(post.id.clone());
            }
        }
    }

    pub fn show_context_menu(&mut self, ctx: &egui::Context, env: &mut UiEnv<'_>) {
        self.sync_auth_version(env.auth.version);
        let Some(video) = self.menu_video.clone() else {
            self.menu_opened_this_frame = false;
            return;
        };

        let palette = env.palette;
        let content = ctx.content_rect();
        let x = if self.menu_pos.x + CONTEXT_MENU_WIDTH > content.right() - 8.0 {
            (self.menu_pos.x - CONTEXT_MENU_WIDTH).max(content.left() + 8.0)
        } else {
            self.menu_pos.x.max(content.left() + 8.0)
        };
        let y = self.menu_pos.y.clamp(
            content.top() + 8.0,
            (content.bottom() - 48.0).max(content.top() + 8.0),
        );

        let in_wl = env.auth.has_web && self.wl_state.get(&video.id).copied().unwrap_or(false);
        let wl_busy = self.wl_busy.contains(&video.id);

        let mut should_close = false;
        let mut toggle_wl = false;
        let mut toggle_pl_sub = false;
        let mut open_auth = false;
        let mut retry_memberships = false;
        let mut toggle_playlist_entry: Option<(String, String, bool)> = None;
        let mut play_next = false;
        let mut add_queue = false;
        let mut dl_best = false;
        let mut dl_audio = false;
        let mut copy_link = false;
        let mut go_channel: Option<String> = None;

        let area_resp = egui::Area::new(Id::unique("yt_card_context_menu"))
            .order(Order::Foreground)
            .movable(false)
            .fixed_pos(pos2(x, y))
            .constrain(true)
            .show(ctx, |ui| {
                let shadow = ui.style().visuals.popup_shadow;
                egui::Frame::new()
                    .fill(palette.bg_elevated)
                    .stroke(Stroke::new(1.0, palette.border))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::same(6))
                    .shadow(shadow)
                    .show(ui, |ui| {
                        ui.set_width(CONTEXT_MENU_WIDTH);
                        ui.spacing_mut().item_spacing.y = 2.0;

                        let wl_label = if in_wl {
                            env.tr("Remove from Watch Later")
                        } else {
                            env.tr("Save to Watch Later")
                        };
                        if menu_item_row(
                            ui,
                            if in_wl { Icon::Check } else { Icon::WatchLater },
                            wl_label,
                            None,
                            !wl_busy,
                            palette,
                        ) {
                            toggle_wl = true;
                            should_close = true;
                        }

                        let chevron = if self.show_playlist_submenu {
                            Icon::ChevronUp
                        } else {
                            Icon::ChevronDown
                        };
                        if menu_item_row(
                            ui,
                            Icon::Playlist,
                            env.tr("Save to playlist"),
                            Some(chevron),
                            true,
                            palette,
                        ) {
                            toggle_pl_sub = true;
                        }

                        if self.show_playlist_submenu {
                            egui::Frame::new()
                                .fill(palette.bg_surface)
                                .stroke(Stroke::new(1.0, palette.border))
                                .corner_radius(CornerRadius::same(8))
                                .inner_margin(Margin::symmetric(6, 5))
                                .show(ui, |ui| {
                                    ui.set_width((CONTEXT_MENU_WIDTH - 24.0).max(160.0));
                                    if !env.auth.has_web {
                                        let prompt = if env.auth.signed_in {
                                            env.tr("Connect Browser or Cookies to manage playlists")
                                        } else {
                                            env.tr("Sign in")
                                        };
                                        if ui
                                            .add(
                                                egui::Button::new(
                                                    RichText::new(prompt)
                                                        .size(12.0)
                                                        .color(palette.accent_blue),
                                                )
                                                .fill(Color32::TRANSPARENT)
                                                .stroke(Stroke::NONE)
                                                .wrap(),
                                            )
                                            .on_hover_cursor(CursorIcon::PointingHand)
                                            .clicked()
                                        {
                                            open_auth = true;
                                            should_close = true;
                                        }
                                    } else if self.memberships_loading {
                                        ui.horizontal(|ui| {
                                            ui.spinner();
                                            ui.label(
                                                RichText::new(env.tr("Loading..."))
                                                    .size(12.0)
                                                    .color(palette.text_secondary),
                                            );
                                        });
                                    } else if let Some(err) = &self.memberships_error {
                                        ui.label(
                                            RichText::new(err).size(11.5).color(palette.danger),
                                        );
                                        if shared::secondary_button(ui, env.tr("Retry"), palette)
                                            .clicked()
                                        {
                                            retry_memberships = true;
                                        }
                                    } else if let Some(list) = &self.memberships {
                                        if list.is_empty() {
                                            ui.label(
                                                RichText::new(
                                                    env.tr("No YouTube playlists found."),
                                                )
                                                .size(12.0)
                                                .color(palette.text_secondary),
                                            );
                                        } else {
                                            ScrollArea::vertical()
                                                .id_salt("card_menu_playlists")
                                                .max_height(160.0)
                                                .show(ui, |ui| {
                                                    for (pid, pname, selected) in list {
                                                        let busy = self.pl_busy.contains(&(
                                                            video.id.clone(),
                                                            pid.clone(),
                                                        ));
                                                        let trailing = if *selected {
                                                            Icon::Check
                                                        } else {
                                                            Icon::Plus
                                                        };
                                                        if playlist_sub_row(
                                                            ui, pname, *selected, trailing, !busy,
                                                            palette,
                                                        ) {
                                                            toggle_playlist_entry = Some((
                                                                pid.clone(),
                                                                pname.clone(),
                                                                *selected,
                                                            ));
                                                        }
                                                    }
                                                });
                                        }
                                    }
                                });
                        }

                        ui.separator();

                        if menu_item_row(
                            ui,
                            Icon::SkipNext,
                            env.tr("Play Next"),
                            None,
                            true,
                            palette,
                        ) {
                            play_next = true;
                            should_close = true;
                        }

                        if menu_item_row(
                            ui,
                            Icon::Queue,
                            env.tr("Add to Queue"),
                            None,
                            true,
                            palette,
                        ) {
                            add_queue = true;
                            should_close = true;
                        }

                        ui.separator();

                        if menu_item_row(
                            ui,
                            Icon::Downloads,
                            env.tr("Download Best"),
                            None,
                            true,
                            palette,
                        ) {
                            dl_best = true;
                            should_close = true;
                        }

                        if menu_item_row(
                            ui,
                            Icon::VolumeHigh,
                            env.tr("Download Audio"),
                            None,
                            true,
                            palette,
                        ) {
                            dl_audio = true;
                            should_close = true;
                        }

                        ui.separator();

                        if menu_item_row(ui, Icon::Copy, env.tr("Copy link"), None, true, palette) {
                            copy_link = true;
                            should_close = true;
                        }

                        if let Some(cid) =
                            video.channel_id.as_deref().filter(|s| !s.trim().is_empty())
                            && menu_item_row(
                                ui,
                                Icon::ExternalLink,
                                env.tr("Go to channel"),
                                None,
                                true,
                                palette,
                            )
                        {
                            go_channel = Some(cid.to_string());
                            should_close = true;
                        }
                    });
            });

        if toggle_wl {
            self.toggle_watch_later(&video.id, env);
        }

        if toggle_pl_sub {
            self.show_playlist_submenu = !self.show_playlist_submenu;
            if self.show_playlist_submenu
                && env.auth.has_web
                && self.memberships.is_none()
                && !self.memberships_loading
            {
                self.trigger_memberships_fetch(&video.id, env);
            }
        }

        if retry_memberships {
            self.trigger_memberships_fetch(&video.id, env);
        }

        if open_auth {
            if env.auth.signed_in {
                env.auth.open_connect_method();
            } else {
                env.auth.open_add_account();
            }
        }

        if let Some((pid, pname, prev_selected)) = toggle_playlist_entry {
            let key = (video.id.clone(), pid.clone());
            if !self.pl_busy.contains(&key) {
                let next_selected = !prev_selected;
                self.pl_busy.insert(key);
                if let Some(list) = self.memberships.as_mut() {
                    for (id, _, sel) in list.iter_mut() {
                        if id == &pid {
                            *sel = next_selected;
                        }
                    }
                }
                let svc = env.svc.clone();
                let vid = video.id.clone();
                let pid_req = pid.clone();
                let auth_ver = env.auth.version;
                svc.rt.clone().spawn(async move {
                    let res = if prev_selected {
                        svc.yt.playlist_remove_video_by_id(&pid_req, &vid).await
                    } else {
                        svc.yt.playlist_add_videos(&pid_req, &[vid.as_str()]).await
                    }
                    .map_err(|e| e.to_string());
                    svc.emit(AppEvent::Custom(Box::new(
                        CardsEvent::PlaylistMembershipToggled {
                            video_id: vid,
                            playlist_id: pid_req,
                            playlist_name: pname,
                            auth_ver,
                            prev_selected,
                            next_selected,
                            res,
                        },
                    )));
                });
            }
        }

        if play_next {
            env.queue.enqueue_next(video.clone());
            let msg = env.tr("Play Next").to_string();
            env.toast(msg);
        }

        if add_queue {
            env.queue.enqueue_end(video.clone());
            let msg = env.tr("Added to queue").to_string();
            env.toast(msg);
        }

        if dl_best {
            enqueue_card_download(env, video.clone(), false);
        }

        if dl_audio {
            enqueue_card_download(env, video.clone(), true);
        }

        if copy_link {
            let url = if video.is_short {
                format!("https://youtube.com/shorts/{}", video.id)
            } else {
                format!("https://www.youtube.com/watch?v={}", video.id)
            };
            ctx.copy_text(url);
            let msg = env.tr("Link copied").to_string();
            env.toast(msg);
        }

        if let Some(cid) = go_channel {
            env.navigate(Route::Channel { channel_id: cid });
        }

        let esc = ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        let clicked_outside = !self.menu_opened_this_frame
            && ctx.input(|i| i.pointer.primary_clicked() || i.pointer.secondary_clicked())
            && ctx
                .pointer_interact_pos()
                .is_none_or(|p| !area_resp.response.rect.contains(p));

        if should_close || esc || clicked_outside {
            self.dismiss_menus();
        } else {
            self.menu_opened_this_frame = false;
        }
    }
}

fn open_video_item(video: &VideoItem, env: &mut UiEnv<'_>) {
    if video.is_short {
        env.navigate(Route::Shorts {
            video_id: Some(video.id.clone()),
        });
    } else {
        env.open_video(video.clone(), None, None);
    }
}

fn playlist_is_mix(playlist: &PlaylistItem) -> bool {
    playlist.id.starts_with("RD")
        || playlist
            .video_count_text
            .as_deref()
            .is_some_and(|t| t.trim().eq_ignore_ascii_case("mix"))
}

fn open_playlist_item(playlist: &PlaylistItem, env: &mut UiEnv<'_>) {
    if playlist_is_mix(playlist)
        && let Some(first_vid) = playlist
            .first_video_id
            .as_deref()
            .filter(|v| !v.trim().is_empty())
    {
        env.navigate(Route::watch(first_vid, Some(playlist.id.clone())));
    } else {
        env.navigate(Route::Playlist {
            playlist_id: playlist.id.clone(),
        });
    }
}

fn enqueue_card_download(env: &mut UiEnv<'_>, video: VideoItem, audio_only: bool) {
    let audio_lang = (!env.settings.original_audio && !env.settings.language.is_empty())
        .then(|| env.settings.language.clone());
    let queued = env.svc.downloads.enqueue(DownloadRequest {
        video,
        audio_only,
        max_height: 0,
        audio_lang,
        codec_pref: env.settings.codec_pref.clone(),
    });
    if queued {
        let msg = env.tr("Queued").to_string();
        env.toast(msg);
    } else {
        let msg = env.tr("Already queued or downloaded").to_string();
        env.toast(msg);
    }
}

fn paint_rounded_thumb(
    ui: &egui::Ui,
    rect: Rect,
    tex: Option<egui::TextureId>,
    radius: CornerRadius,
    fallback_label: &str,
    palette: Palette,
) {
    ui.painter().rect_filled(rect, radius, palette.bg_card);
    if let Some(tex_id) = tex {
        egui::Image::from_texture(SizedTexture::new(tex_id, rect.size()))
            .corner_radius(radius)
            .paint_at(ui, rect);
    } else if !fallback_label.is_empty() {
        ui.painter().text(
            rect.center(),
            Align2::CENTER_CENTER,
            fallback_label,
            FontId::proportional(11.5),
            palette.text_muted,
        );
    }
}

fn paint_video_badge(
    painter: &egui::Painter,
    anchor: Pos2,
    video: &VideoItem,
    env: &UiEnv<'_>,
    palette: Palette,
) {
    if video.is_live {
        shared::draw_badge(
            painter,
            anchor,
            env.tr("LIVE"),
            palette.accent_red,
            Color32::WHITE,
        );
    } else if video.is_upcoming {
        shared::draw_badge(
            painter,
            anchor,
            env.tr("UPCOMING"),
            Color32::from_rgba_unmultiplied(15, 15, 18, 224),
            Color32::WHITE,
        );
    } else if let Some(dur) = video
        .duration_text
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        shared::draw_badge(
            painter,
            anchor,
            dur,
            Color32::from_rgba_unmultiplied(15, 15, 18, 224),
            Color32::WHITE,
        );
    }
}

fn paint_progress_bar(painter: &egui::Painter, thumb_rect: Rect, pct: u8, palette: Palette) {
    let frac = f32::from(pct.clamp(2, 100)) / 100.0;
    let bar_h = 3.5;
    let track = Rect::from_min_max(
        pos2(thumb_rect.left() + 2.0, thumb_rect.bottom() - bar_h),
        pos2(thumb_rect.right() - 2.0, thumb_rect.bottom()),
    );
    painter.rect_filled(
        track,
        CornerRadius::same(2),
        Color32::from_rgba_unmultiplied(255, 255, 255, 70),
    );
    let fill = Rect::from_min_size(track.min, vec2((track.width() * frac).max(3.0), bar_h));
    painter.rect_filled(fill, CornerRadius::same(2), palette.accent_red);
}

fn thumb_overlay_button(
    ui: &mut egui::Ui,
    rect: Rect,
    id: Id,
    icon: Icon,
    enabled: bool,
    tooltip: &str,
    palette: Palette,
) -> bool {
    let resp = ui.interact(
        rect,
        id,
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    if ui.is_rect_visible(rect) {
        let bg = if !enabled {
            Color32::from_rgba_unmultiplied(15, 15, 18, 130)
        } else if resp.hovered() {
            Color32::from_rgba_unmultiplied(15, 15, 18, 240)
        } else {
            Color32::from_rgba_unmultiplied(15, 15, 18, 195)
        };
        let fg = if !enabled {
            palette.text_muted
        } else {
            Color32::WHITE
        };
        ui.painter().rect_filled(rect, CornerRadius::same(6), bg);
        draw_icon(
            ui.painter(),
            Rect::from_center_size(rect.center(), Vec2::splat(14.0)),
            icon,
            fg,
        );
    }
    let resp = if enabled {
        resp.on_hover_cursor(CursorIcon::PointingHand)
    } else {
        resp
    };
    let resp = resp.on_hover_text(tooltip);
    enabled && resp.clicked()
}

fn clamped_text_label(
    ui: &mut egui::Ui,
    text: &str,
    size: f32,
    color: Color32,
    max_width: f32,
    max_rows: usize,
    sense: Sense,
) -> egui::Response {
    let mut job = LayoutJob::default();
    job.append(
        text,
        0.0,
        TextFormat::simple(FontId::proportional(size), color),
    );
    job.wrap.max_width = max_width.max(20.0);
    job.wrap.max_rows = max_rows.max(1);
    job.wrap.break_anywhere = max_rows == 1;
    ui.add(egui::Label::new(job).wrap().selectable(false).sense(sense))
}

fn join_meta(a: Option<&str>, b: Option<&str>) -> String {
    let a = a.map(str::trim).filter(|s| !s.is_empty());
    let b = b.map(str::trim).filter(|s| !s.is_empty());
    match (a, b) {
        (Some(x), Some(y)) => format!("{x} · {y}"),
        (Some(x), None) => x.to_string(),
        (None, Some(y)) => y.to_string(),
        (None, None) => String::new(),
    }
}

fn menu_item_row(
    ui: &mut egui::Ui,
    icon: Icon,
    label: &str,
    trailing: Option<Icon>,
    enabled: bool,
    palette: Palette,
) -> bool {
    let w = ui.available_width().max(180.0);
    let (rect, resp) = ui.allocate_exact_size(
        vec2(w, 30.0),
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    if ui.is_rect_visible(rect) {
        if enabled && resp.hovered() {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(6), palette.bg_card_hover);
        }
        let fg = if enabled {
            palette.text_primary
        } else {
            palette.text_muted
        };
        let icon_rect =
            Rect::from_center_size(pos2(rect.left() + 16.0, rect.center().y), Vec2::splat(15.0));
        draw_icon(ui.painter(), icon_rect, icon, fg);

        let right_reserve = if trailing.is_some() { 26.0 } else { 8.0 };
        let mut job = LayoutJob::default();
        job.append(
            label,
            0.0,
            TextFormat::simple(FontId::proportional(13.0), fg),
        );
        job.wrap.max_width = (rect.width() - 34.0 - right_reserve).max(40.0);
        job.wrap.max_rows = 1;
        job.wrap.break_anywhere = true;
        let galley = ui.fonts_mut(|f| f.layout_job(job));
        ui.painter().galley(
            pos2(rect.left() + 34.0, rect.center().y - galley.size().y * 0.5),
            galley,
            fg,
        );

        if let Some(tr_icon) = trailing {
            let tr_rect = Rect::from_center_size(
                pos2(rect.right() - 14.0, rect.center().y),
                Vec2::splat(14.0),
            );
            draw_icon(ui.painter(), tr_rect, tr_icon, palette.text_secondary);
        }
    }
    if enabled {
        resp.on_hover_cursor(CursorIcon::PointingHand).clicked()
    } else {
        false
    }
}

fn playlist_sub_row(
    ui: &mut egui::Ui,
    name: &str,
    selected: bool,
    trailing: Icon,
    enabled: bool,
    palette: Palette,
) -> bool {
    let w = ui.available_width().max(140.0);
    let (rect, resp) = ui.allocate_exact_size(
        vec2(w, 26.0),
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    if ui.is_rect_visible(rect) {
        if enabled && resp.hovered() {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(5), palette.bg_card_hover);
        }
        let fg = if !enabled {
            palette.text_muted
        } else if selected {
            palette.accent_blue
        } else {
            palette.text_primary
        };
        let mut job = LayoutJob::default();
        job.append(
            name,
            0.0,
            TextFormat::simple(FontId::proportional(12.0), fg),
        );
        job.wrap.max_width = (rect.width() - 30.0).max(40.0);
        job.wrap.max_rows = 1;
        job.wrap.break_anywhere = true;
        let galley = ui.fonts_mut(|f| f.layout_job(job));
        ui.painter().galley(
            pos2(rect.left() + 6.0, rect.center().y - galley.size().y * 0.5),
            galley,
            fg,
        );
        let icon_rect = Rect::from_center_size(
            pos2(rect.right() - 12.0, rect.center().y),
            Vec2::splat(13.0),
        );
        draw_icon(ui.painter(), icon_rect, trailing, fg);
    }
    if enabled {
        resp.on_hover_cursor(CursorIcon::PointingHand).clicked()
    } else {
        false
    }
}

fn render_attached_video(
    ui: &mut egui::Ui,
    video: &VideoItem,
    env: &UiEnv<'_>,
    palette: Palette,
) -> bool {
    let mut clicked = false;
    let resp = egui::Frame::new()
        .fill(palette.bg_surface)
        .stroke(Stroke::new(1.0, palette.border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(8))
        .show(ui, |ui| {
            ui.set_width((ui.available_width() - 16.0).max(160.0));
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                let (t_rect, t_resp) = ui.allocate_exact_size(vec2(120.0, 68.0), Sense::click());
                if ui.is_rect_visible(t_rect) {
                    let px_w = (120.0 * ui.ctx().pixels_per_point()).ceil() as u32;
                    let tex = env.images.get_or_load(ui.ctx(), &video.thumbnail, px_w);
                    paint_rounded_thumb(ui, t_rect, tex, CornerRadius::same(6), "", palette);
                }
                if t_resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                    clicked = true;
                }
                let text_w = (ui.available_width() - 4.0).max(80.0);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 3.0;
                    if clamped_text_label(
                        ui,
                        &video.title,
                        13.0,
                        palette.text_primary,
                        text_w,
                        2,
                        Sense::click(),
                    )
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .clicked()
                    {
                        clicked = true;
                    }
                    let meta = join_meta(
                        (!video.channel_name.trim().is_empty())
                            .then_some(video.channel_name.as_str()),
                        video.views_text.as_deref(),
                    );
                    if !meta.is_empty() {
                        clamped_text_label(
                            ui,
                            &meta,
                            11.5,
                            palette.text_secondary,
                            text_w,
                            1,
                            Sense::hover(),
                        );
                    }
                });
            });
        })
        .response;
    if ui.rect_contains_pointer(resp.rect) {
        ui.painter().rect_stroke(
            resp.rect,
            CornerRadius::same(8),
            Stroke::new(1.0, palette.accent_blue.gamma_multiply(0.5)),
            StrokeKind::Inside,
        );
    }
    clicked
}

fn render_attached_playlist(
    ui: &mut egui::Ui,
    playlist: &PlaylistItem,
    env: &UiEnv<'_>,
    palette: Palette,
) -> bool {
    let mut clicked = false;
    let resp = egui::Frame::new()
        .fill(palette.bg_surface)
        .stroke(Stroke::new(1.0, palette.border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(8))
        .show(ui, |ui| {
            ui.set_width((ui.available_width() - 16.0).max(160.0));
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                let (t_rect, t_resp) = ui.allocate_exact_size(vec2(120.0, 68.0), Sense::click());
                if ui.is_rect_visible(t_rect) {
                    let px_w = (120.0 * ui.ctx().pixels_per_point()).ceil() as u32;
                    let tex = playlist
                        .thumbnail
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .and_then(|u| env.images.get_or_load(ui.ctx(), u, px_w));
                    if tex.is_some() {
                        paint_rounded_thumb(ui, t_rect, tex, CornerRadius::same(6), "", palette);
                    } else {
                        ui.painter()
                            .rect_filled(t_rect, CornerRadius::same(6), palette.bg_card);
                        draw_icon(
                            ui.painter(),
                            Rect::from_center_size(t_rect.center(), Vec2::splat(22.0)),
                            Icon::Playlist,
                            palette.text_muted,
                        );
                    }
                }
                if t_resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                    clicked = true;
                }
                let text_w = (ui.available_width() - 4.0).max(80.0);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 3.0;
                    if clamped_text_label(
                        ui,
                        &playlist.title,
                        13.0,
                        palette.text_primary,
                        text_w,
                        2,
                        Sense::click(),
                    )
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .clicked()
                    {
                        clicked = true;
                    }
                    let meta = join_meta(
                        playlist.channel_name.as_deref(),
                        playlist.video_count_text.as_deref(),
                    );
                    if !meta.is_empty() {
                        clamped_text_label(
                            ui,
                            &meta,
                            11.5,
                            palette.text_secondary,
                            text_w,
                            1,
                            Sense::hover(),
                        );
                    }
                });
            });
        })
        .response;
    if ui.rect_contains_pointer(resp.rect) {
        ui.painter().rect_stroke(
            resp.rect,
            CornerRadius::same(8),
            Stroke::new(1.0, palette.accent_blue.gamma_multiply(0.5)),
            StrokeKind::Inside,
        );
    }
    clicked
}

fn adjust_post_like_text(current: &Option<String>, delta: i64) -> Option<String> {
    let cur = current.as_deref().map(str::trim).unwrap_or("");
    if cur.is_empty() {
        return if delta > 0 { Some("1".into()) } else { None };
    }
    if let Ok(n) = cur.parse::<i64>() {
        let next = (n + delta).max(0);
        return if next == 0 {
            None
        } else {
            Some(next.to_string())
        };
    }
    current.clone()
}
