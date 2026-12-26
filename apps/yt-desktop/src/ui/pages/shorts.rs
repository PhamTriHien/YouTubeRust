use std::any::Any;
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, CursorIcon, FontId, Layout, Margin, Rect, RichText,
    ScrollArea, Sense, Shape, Stroke, Ui, UiBuilder, Vec2, epaint::PathShape, pos2, vec2,
};
use yt_core::innertube::default_thumb;
use yt_core::json::{compact_number, is_valid_video_id};
use yt_core::{ChannelItem, Item, SearchFilter, VideoItem, WatchInfo};

use crate::icons::{Icon, draw_icon, icon_button};
use crate::state::{AppEvent, Route};
use crate::theme::Palette;
use crate::ui::comments::CommentsState;
use crate::ui::shared::{self, UiEnv};

const SHORTS_WINDOW_MAX: usize = 80;
const SHORTS_KEEP_BEHIND: usize = 40;
const WHEEL_COOLDOWN: Duration = Duration::from_millis(350);
const PREFETCH_DELAY: Duration = Duration::from_millis(250);
const LIKE_FLASH_DURATION: Duration = Duration::from_millis(650);
const WATCH_WAIT_TIMEOUT: Duration = Duration::from_millis(1200);

enum ShortsEvent {
    FeedLoaded {
        seq: u64,
        seed: Option<String>,
        items: Vec<VideoItem>,
        continuation: Option<String>,
        search_cont: Option<String>,
        err: Option<String>,
    },
    MoreLoaded {
        seq: u64,
        items: Vec<VideoItem>,
        next_cont: Option<String>,
        is_search: bool,
    },
    WatchMetaRefreshed {
        video_id: String,
        epoch: u64,
        auth_ver: u64,
        res: Result<Arc<WatchInfo>, String>,
    },
    SubscribedDone {
        video_id: String,
        channel: ChannelItem,
        prev: bool,
        auth_ver: u64,
        res: Result<(), String>,
    },
    RatingDone {
        video_id: String,
        prev: i8,
        auth_ver: u64,
        res: Result<(), String>,
    },
}

pub struct ShortsPageState {
    list: Vec<VideoItem>,
    cur_idx: usize,
    continuation: Option<String>,
    search_cont: Option<String>,
    loading_feed: bool,
    loading_more: bool,
    feed_error: Option<String>,
    feed_seq: u64,
    initialized: bool,
    last_route_seed: Option<String>,
    last_nav_id: u64,

    comments: CommentsState,
    show_comments_drawer: bool,

    subscribed: bool,
    sub_busy: bool,
    base_rating: i8,
    rating: i8,
    rating_busy: bool,
    synced_vid: Option<(String, u64)>,
    last_auth_ver: u64,

    prefetched_next_id: Option<String>,
    prefetch_pending: Option<(String, String, Instant)>,
    last_wheel_at: Option<Instant>,
    like_flash_until: Option<Instant>,
    watch_wait_started: Option<(String, Instant)>,
}

impl Default for ShortsPageState {
    fn default() -> Self {
        Self::new()
    }
}

impl ShortsPageState {
    pub fn new() -> Self {
        Self {
            list: Vec::new(),
            cur_idx: 0,
            continuation: None,
            search_cont: None,
            loading_feed: false,
            loading_more: false,
            feed_error: None,
            feed_seq: 0,
            initialized: false,
            last_route_seed: None,
            last_nav_id: 0,

            comments: CommentsState::new(),
            show_comments_drawer: false,

            subscribed: false,
            sub_busy: false,
            base_rating: 0,
            rating: 0,
            rating_busy: false,
            synced_vid: None,
            last_auth_ver: u64::MAX,

            prefetched_next_id: None,
            prefetch_pending: None,
            last_wheel_at: None,
            like_flash_until: None,
            watch_wait_started: None,
        }
    }

    pub fn dismiss_popovers(&mut self) -> bool {
        if self.show_comments_drawer {
            self.show_comments_drawer = false;
            true
        } else {
            false
        }
    }

    pub fn handle_custom_event(&mut self, ev: &dyn Any, env: &mut UiEnv<'_>) -> bool {
        if self.comments.handle_custom_event(ev, env) {
            return true;
        }
        let Some(shorts_ev) = ev.downcast_ref::<ShortsEvent>() else {
            return false;
        };

        match shorts_ev {
            ShortsEvent::FeedLoaded {
                seq,
                seed,
                items,
                continuation,
                search_cont,
                err,
            } => {
                if self.feed_seq != *seq {
                    return true;
                }
                self.loading_feed = false;
                if items.is_empty() {
                    if self.list.is_empty() {
                        self.feed_error = err
                            .clone()
                            .or_else(|| Some("No Shorts available.".to_string()));
                    }
                    return true;
                }

                let mut next_list = items.clone();
                if let Some(req_id) = seed {
                    if let Some(pos) = next_list.iter().position(|v| v.id == *req_id) {
                        if pos > 0 {
                            let picked = next_list.remove(pos);
                            next_list.insert(0, picked);
                        }
                    } else {
                        next_list.insert(
                            0,
                            VideoItem {
                                id: req_id.clone(),
                                thumbnail: default_thumb(req_id),
                                is_short: true,
                                ..Default::default()
                            },
                        );
                    }
                }

                self.list = next_list;
                self.cur_idx = self.cur_idx.min(self.list.len().saturating_sub(1));
                self.continuation = continuation.clone();
                self.search_cont = search_cont.clone();
                self.feed_error = None;
            }
            ShortsEvent::MoreLoaded {
                seq,
                items,
                next_cont,
                is_search,
            } => {
                if self.feed_seq != *seq {
                    return true;
                }
                self.loading_more = false;
                for v in items {
                    if !self.list.iter().any(|x| x.id == v.id) {
                        self.list.push(v.clone());
                    }
                }
                trim_shorts_window(&mut self.list, &mut self.cur_idx);
                if *is_search {
                    self.search_cont = next_cont.clone();
                } else {
                    self.continuation = next_cont.clone();
                }
            }
            ShortsEvent::WatchMetaRefreshed {
                video_id,
                epoch,
                auth_ver,
                res,
            } => {
                if *epoch != env.queue.load_epoch || *auth_ver != env.auth.version {
                    return true;
                }
                if let Ok(fresh) = res
                    && let Some(active) = env.queue.active.as_mut()
                    && active.video.id == *video_id
                {
                    active.watch = Some(Arc::clone(fresh));
                    self.synced_vid = None;
                }
            }
            ShortsEvent::SubscribedDone {
                video_id,
                channel,
                prev,
                auth_ver,
                res,
            } => {
                self.sub_busy = false;
                if *auth_ver != env.auth.version {
                    return true;
                }
                let cur_id = self
                    .list
                    .get(self.cur_idx)
                    .map(|v| v.id.as_str())
                    .unwrap_or("");
                if cur_id != video_id {
                    return true;
                }
                if let Err(err) = res {
                    self.subscribed = *prev;
                    env.auth.set_channel_subscribed(channel.clone(), *prev);
                    env.nav.bump_subs();
                    env.toast_err(err.clone());
                }
            }
            ShortsEvent::RatingDone {
                video_id,
                prev,
                auth_ver,
                res,
            } => {
                self.rating_busy = false;
                if *auth_ver != env.auth.version {
                    return true;
                }
                let cur_id = self
                    .list
                    .get(self.cur_idx)
                    .map(|v| v.id.as_str())
                    .unwrap_or("");
                if cur_id != video_id {
                    return true;
                }
                if let Err(err) = res {
                    self.rating = *prev;
                    env.toast_err(err.clone());
                }
            }
        }
        true
    }

    pub fn show(
        &mut self,
        ui: &mut Ui,
        frame: &mut eframe::Frame,
        initial_id: Option<&str>,
        env: &mut UiEnv<'_>,
    ) {
        self.sync_route_and_feed(initial_id, env);
        self.handle_navigation_inputs(ui, env);
        self.sync_active_short_and_prefetch(ui.ctx(), env);
        self.sync_metadata_and_auth(ui.ctx(), env);

        let palette = env.palette;
        let cur_short = self.list.get(self.cur_idx).cloned();

        if self.loading_feed && cur_short.is_none() {
            shared::loading_spinner(ui, env.tr("Loading..."), palette);
            return;
        }
        if let Some(err) = self.feed_error.clone()
            && cur_short.is_none()
        {
            ui.vertical_centered(|ui| {
                ui.add_space(40.0);
                if shared::error_banner(ui, &err, Some(env.tr("Retry")), palette) {
                    let seed = initial_id
                        .filter(|id| is_valid_video_id(id))
                        .map(str::to_string);
                    self.start_initial_feed(seed, env);
                }
            });
            return;
        }

        let cur_short_id = cur_short.as_ref().map(|v| v.id.clone()).unwrap_or_default();
        let active_ref = env
            .queue
            .active
            .as_ref()
            .filter(|a| a.video.id == cur_short_id);
        let watch = active_ref.and_then(|a| a.watch.as_ref().map(Arc::clone));
        let stream = active_ref.and_then(|a| a.stream.as_ref().map(Arc::clone));
        let ryd = active_ref.and_then(|a| a.ryd.clone());

        let display_title = watch
            .as_ref()
            .map(|w| w.title.clone())
            .filter(|t| !t.is_empty())
            .or_else(|| {
                stream
                    .as_ref()
                    .map(|s| s.title.clone())
                    .filter(|t| !t.is_empty())
            })
            .or_else(|| {
                cur_short
                    .as_ref()
                    .map(|v| v.title.clone())
                    .filter(|t| !t.is_empty())
            })
            .unwrap_or_else(|| cur_short_id.clone());

        let channel_id = watch
            .as_ref()
            .map(|w| w.channel.id.clone())
            .filter(|id| !id.is_empty())
            .or_else(|| {
                stream
                    .as_ref()
                    .map(|s| s.channel_id.clone())
                    .filter(|id| !id.is_empty())
            })
            .or_else(|| cur_short.as_ref().and_then(|v| v.channel_id.clone()))
            .unwrap_or_default();

        let channel_name = watch
            .as_ref()
            .map(|w| w.channel.name.clone())
            .filter(|n| !n.is_empty())
            .or_else(|| {
                stream
                    .as_ref()
                    .map(|s| s.author.clone())
                    .filter(|n| !n.is_empty())
            })
            .or_else(|| {
                cur_short
                    .as_ref()
                    .map(|v| v.channel_name.clone())
                    .filter(|n| !n.is_empty())
            })
            .unwrap_or_default();

        let channel_avatar = watch
            .as_ref()
            .and_then(|w| w.channel.avatar.clone())
            .or_else(|| cur_short.as_ref().and_then(|v| v.channel_avatar.clone()));

        let likes_str = format_likes_display(
            watch.as_ref().and_then(|w| w.likes_text.as_deref()),
            ryd.as_ref().map(|r| r.likes),
            self.base_rating,
            self.rating,
            env.tr("Like"),
        );
        let dislikes_str = if env.settings.ryd {
            ryd.as_ref()
                .map(|r| compact_number(r.dislikes))
                .unwrap_or_else(|| env.tr("Dislike").to_string())
        } else {
            env.tr("Dislike").to_string()
        };
        let comment_cnt_str = watch
            .as_ref()
            .and_then(|w| w.comment_count_text.clone())
            .unwrap_or_else(|| env.tr("Comments").to_string());

        let total_rect = ui.available_rect_before_wrap();
        let _ = ui.allocate_rect(total_rect, Sense::hover());

        let show_drawer = self.show_comments_drawer && !cur_short_id.is_empty();
        let drawer_w = if show_drawer {
            (total_rect.width() * 0.34).clamp(310.0, 420.0)
        } else {
            0.0
        };
        let drawer_gap = if show_drawer { 16.0 } else { 0.0 };

        let stage_area = Rect::from_min_max(
            total_rect.min,
            pos2(
                (total_rect.max.x - drawer_w - drawer_gap).max(total_rect.min.x + 280.0),
                total_rect.max.y,
            ),
        );

        let rail_w = 72.0;
        let rail_gap = 14.0;
        let max_stage_h = (stage_area.height() - 28.0).clamp(320.0, 880.0);
        let max_stage_w = (stage_area.width() - rail_w - rail_gap - 24.0).max(220.0);
        let stage_w = (max_stage_h * 9.0 / 16.0).min(max_stage_w).round();
        let stage_h = (stage_w * 16.0 / 9.0).min(max_stage_h).round();

        let group_w = stage_w + rail_gap + rail_w;
        let group_left = (stage_area.center().x - group_w * 0.5)
            .max(stage_area.left() + 12.0)
            .round();
        let stage_top = (stage_area.center().y - stage_h * 0.5)
            .max(stage_area.top() + 12.0)
            .round();

        let stage_rect = Rect::from_min_size(pos2(group_left, stage_top), vec2(stage_w, stage_h));
        let rail_rect = Rect::from_min_size(
            pos2(stage_rect.right() + rail_gap, stage_rect.top()),
            vec2(rail_w, stage_h),
        );

        self.handle_wheel_over_stage(ui, stage_area);

        let mut stage_ui = ui.new_child(egui::UiBuilder::new().max_rect(stage_rect));
        env.player.paint_stage(
            &mut stage_ui,
            frame,
            stage_rect,
            16.0,
            true,
            env.svc,
            env.settings,
            env.nav,
            env.auth,
            env.queue,
            env.images,
            env.palette,
        );

        if let Some(until) = self.like_flash_until {
            if Instant::now() < until {
                ui.ctx().request_repaint_after(Duration::from_millis(50));
                let center = stage_rect.center();
                ui.painter()
                    .circle_filled(center, 34.0, Color32::from_black_alpha(150));
                let heart_rect = Rect::from_center_size(center, Vec2::splat(36.0));
                draw_icon(ui.painter(), heart_rect, Icon::Heart, palette.accent_red);
            } else {
                self.like_flash_until = None;
            }
        }

        if !cur_short_id.is_empty() {
            self.render_stage_metadata_overlay(
                ui,
                stage_rect,
                &cur_short_id,
                &display_title,
                &channel_id,
                &channel_name,
                channel_avatar.as_deref(),
                env,
            );
        }

        self.render_action_rail(
            ui,
            rail_rect,
            &cur_short_id,
            &likes_str,
            &dislikes_str,
            &comment_cnt_str,
            env,
        );

        if show_drawer {
            let drawer_rect = Rect::from_min_max(
                pos2(total_rect.max.x - drawer_w, total_rect.top() + 10.0),
                pos2(total_rect.max.x - 10.0, total_rect.bottom() - 10.0),
            );
            self.render_comments_drawer(ui, drawer_rect, &cur_short_id, watch.as_deref(), env);
        }
    }

    fn sync_route_and_feed(&mut self, initial_id: Option<&str>, env: &mut UiEnv<'_>) {
        let valid_seed = initial_id
            .filter(|id| is_valid_video_id(id))
            .map(str::to_string);
        let nav_id = env.nav.current_nav_id();
        let seed_changed = self.initialized
            && valid_seed.is_some()
            && (self.last_route_seed != valid_seed || self.last_nav_id != nav_id);

        if !self.initialized || seed_changed {
            self.initialized = true;
            self.last_route_seed = valid_seed.clone();
            self.last_nav_id = nav_id;

            let auto_adv = env.settings.shorts_autoadvance;
            env.queue.loop_playback = !auto_adv;
            env.queue.force_mini = false;

            if let Some(seed_id) = valid_seed.clone() {
                if let Some(existing_pos) = self.list.iter().position(|v| v.id == seed_id) {
                    self.cur_idx = existing_pos;
                    let item = self.list[existing_pos].clone();
                    if env.queue.active_video_id().as_deref() != Some(seed_id.as_str()) {
                        env.queue.open_short(item);
                    }
                    return;
                }
                let seed_item = VideoItem {
                    id: seed_id.clone(),
                    thumbnail: default_thumb(&seed_id),
                    is_short: true,
                    ..Default::default()
                };
                self.list = vec![seed_item.clone()];
                self.cur_idx = 0;
                if env.queue.active_video_id().as_deref() != Some(seed_id.as_str()) {
                    env.queue.open_short(seed_item);
                }
            }

            self.start_initial_feed(valid_seed, env);
        } else if self.last_nav_id != nav_id {
            self.last_nav_id = nav_id;
            env.queue.loop_playback = !env.settings.shorts_autoadvance;
        }
    }

    fn start_initial_feed(&mut self, seed: Option<String>, env: &UiEnv<'_>) {
        self.feed_seq = self.feed_seq.wrapping_add(1);
        let seq = self.feed_seq;
        self.loading_feed = true;
        self.loading_more = false;
        self.feed_error = None;
        self.continuation = None;
        self.search_cont = None;

        let svc = env.svc.clone();
        svc.rt.clone().spawn(async move {
            let mut loaded: Vec<VideoItem> = Vec::new();
            let mut next_cont: Option<String> = None;
            let mut next_search_cont: Option<String> = None;
            let mut last_err: Option<String> = None;

            match svc.yt.shorts_feed(None, seed.as_deref()).await {
                Ok((items, cont)) => {
                    loaded = items;
                    next_cont = cont;
                }
                Err(e) => last_err = Some(e.to_string()),
            }

            if loaded.is_empty() {
                let filter = SearchFilter {
                    kind: 1,
                    duration: 1,
                    ..Default::default()
                };
                if let Ok(page) = svc.yt.search("#shorts", &filter).await {
                    let mut shorts_only = Vec::new();
                    let mut fallback_vids = Vec::new();
                    for it in page.items {
                        if let Item::Video(mut v) = it {
                            if v.is_short {
                                shorts_only.push(v);
                            } else if v.duration_secs.is_none_or(|d| d <= 90) {
                                v.is_short = true;
                                fallback_vids.push(v);
                            }
                        }
                    }
                    loaded = if !shorts_only.is_empty() {
                        shorts_only
                    } else {
                        fallback_vids
                    };
                    next_search_cont = page.continuation;
                }
            }

            svc.emit(AppEvent::Custom(Box::new(ShortsEvent::FeedLoaded {
                seq,
                seed,
                items: loaded,
                continuation: next_cont,
                search_cont: next_search_cont,
                err: last_err,
            })));
        });
    }

    fn handle_navigation_inputs(&mut self, _ui: &Ui, env: &mut UiEnv<'_>) {
        let delta = env.player.take_shorts_nav_delta();
        if delta != 0 {
            self.step_by(delta as isize);
        }

        if env.player.take_shorts_double_clicked() {
            let cur_id = self
                .list
                .get(self.cur_idx)
                .map(|v| v.id.clone())
                .unwrap_or_default();
            self.trigger_like_only(&cur_id, env);
        }
    }

    fn handle_wheel_over_stage(&mut self, ui: &Ui, stage_area: Rect) {
        if !ui.rect_contains_pointer(stage_area) {
            return;
        }
        let dy = ui.ctx().input(|i| i.smooth_scroll_delta.y);
        if dy.abs() < 12.0 {
            return;
        }
        let now = Instant::now();
        if let Some(prev) = self.last_wheel_at
            && now.duration_since(prev) < WHEEL_COOLDOWN
        {
            return;
        }
        self.last_wheel_at = Some(now);
        self.step_by(if dy < 0.0 { 1 } else { -1 });
    }

    fn step_by(&mut self, delta: isize) {
        if let Some(next_idx) = step_short_index(&mut self.list, self.cur_idx, delta) {
            self.cur_idx = next_idx;
            self.synced_vid = None;
            self.watch_wait_started = None;
        }
    }

    fn sync_active_short_and_prefetch(&mut self, ctx: &egui::Context, env: &mut UiEnv<'_>) {
        env.queue.force_mini = false;

        let Some(cur_short) = self.list.get(self.cur_idx).cloned() else {
            return;
        };
        let cur_id = cur_short.id.clone();

        if env.queue.active_video_id().as_deref() != Some(cur_id.as_str()) {
            self.subscribed = false;
            self.sub_busy = false;
            self.rating = 0;
            self.base_rating = 0;
            self.rating_busy = false;
            self.synced_vid = None;
            self.watch_wait_started = None;
            env.queue.loop_playback = !env.settings.shorts_autoadvance;
            env.queue.open_short(cur_short);
        }

        if let Some(next_id) = self.list.get(self.cur_idx + 1).map(|v| v.id.clone())
            && !next_id.is_empty()
            && self.prefetched_next_id.as_deref() != Some(next_id.as_str())
        {
            let should_fire = match &self.prefetch_pending {
                Some((for_cur, for_next, started))
                    if for_cur == &cur_id && for_next == &next_id =>
                {
                    if started.elapsed() >= PREFETCH_DELAY {
                        true
                    } else {
                        ctx.request_repaint_after(Duration::from_millis(80));
                        false
                    }
                }
                _ => {
                    self.prefetch_pending = Some((cur_id.clone(), next_id.clone(), Instant::now()));
                    ctx.request_repaint_after(PREFETCH_DELAY);
                    false
                }
            };
            if should_fire {
                self.prefetch_pending = None;
                self.prefetched_next_id = Some(next_id.clone());
                let svc = env.svc.clone();
                svc.rt.clone().spawn(async move {
                    let _ = svc.yt.get_streams(&next_id).await;
                });
            }
        }

        if self.cur_idx + 3 >= self.list.len() && !self.loading_more {
            if let Some(tok) = self.continuation.clone() {
                self.loading_more = true;
                let seq = self.feed_seq;
                let svc = env.svc.clone();
                svc.rt.clone().spawn(async move {
                    let (items, next_cont) = match svc.yt.shorts_feed(Some(&tok), None).await {
                        Ok((more, next)) => (more, next),
                        Err(_) => (Vec::new(), Some(tok)),
                    };
                    svc.emit(AppEvent::Custom(Box::new(ShortsEvent::MoreLoaded {
                        seq,
                        items,
                        next_cont,
                        is_search: false,
                    })));
                });
            } else if let Some(stok) = self.search_cont.clone() {
                self.loading_more = true;
                let seq = self.feed_seq;
                let svc = env.svc.clone();
                svc.rt.clone().spawn(async move {
                    let (items, next_cont) = match svc.yt.search_continue(&stok).await {
                        Ok(page) => {
                            let mut shorts_only = Vec::new();
                            let mut fallback_vids = Vec::new();
                            for it in page.items {
                                if let Item::Video(mut v) = it {
                                    if v.is_short {
                                        shorts_only.push(v);
                                    } else if v.duration_secs.is_none_or(|d| d <= 90) {
                                        v.is_short = true;
                                        fallback_vids.push(v);
                                    }
                                }
                            }
                            let picked = if !shorts_only.is_empty() {
                                shorts_only
                            } else {
                                fallback_vids
                            };
                            (picked, page.continuation)
                        }
                        Err(_) => (Vec::new(), Some(stok)),
                    };
                    svc.emit(AppEvent::Custom(Box::new(ShortsEvent::MoreLoaded {
                        seq,
                        items,
                        next_cont,
                        is_search: true,
                    })));
                });
            }
        }
    }

    fn sync_metadata_and_auth(&mut self, ctx: &egui::Context, env: &mut UiEnv<'_>) {
        let Some(short_id) = self.list.get(self.cur_idx).map(|v| v.id.clone()) else {
            return;
        };
        let watch = match env
            .queue
            .active
            .as_ref()
            .filter(|a| a.video.id == short_id)
        {
            Some(a) => a.watch.as_ref().map(Arc::clone),
            None => return,
        };

        let auth_ver = env.auth.version;
        if self.last_auth_ver != auth_ver {
            let had_prev = self.last_auth_ver != u64::MAX;
            self.last_auth_ver = auth_ver;
            self.synced_vid = None;
            if !env.auth.signed_in {
                self.subscribed = false;
                self.base_rating = 0;
                self.rating = 0;
            }
            if had_prev {
                let svc = env.svc.clone();
                let vid = short_id.clone();
                let epoch = env.queue.load_epoch;
                svc.rt.clone().spawn(async move {
                    let res = svc
                        .yt
                        .watch_next(&vid, None)
                        .await
                        .map(Arc::new)
                        .map_err(|e| e.to_string());
                    svc.emit(AppEvent::Custom(Box::new(
                        ShortsEvent::WatchMetaRefreshed {
                            video_id: vid,
                            epoch,
                            auth_ver,
                            res,
                        },
                    )));
                });
                return;
            }
        }

        let sync_key = (short_id.clone(), auth_ver);
        if let Some(w) = &watch {
            if self.synced_vid.as_ref() != Some(&sync_key) {
                self.synced_vid = Some(sync_key);
                if env.auth.signed_in {
                    if !w.channel.id.is_empty() {
                        self.subscribed = w.is_subscribed;
                        env.auth
                            .set_channel_subscribed(w.channel.clone(), w.is_subscribed);
                    } else {
                        self.subscribed = false;
                    }
                    self.base_rating = w.like_status;
                    self.rating = w.like_status;
                } else {
                    self.subscribed = false;
                    self.base_rating = 0;
                    self.rating = 0;
                }
            }
            self.watch_wait_started = None;
        } else if !env.player.loading {
            match &self.watch_wait_started {
                Some((id, started)) if id == &short_id => {
                    if started.elapsed() < WATCH_WAIT_TIMEOUT {
                        ctx.request_repaint_after(Duration::from_millis(200));
                    }
                }
                _ => {
                    self.watch_wait_started = Some((short_id, Instant::now()));
                    ctx.request_repaint_after(Duration::from_millis(200));
                }
            }
        }
    }

    fn trigger_like_only(&mut self, vid: &str, env: &mut UiEnv<'_>) {
        if vid.is_empty() {
            return;
        }
        if !env.auth.signed_in {
            env.auth.open_add_account();
            return;
        }
        self.like_flash_until = Some(Instant::now() + LIKE_FLASH_DURATION);
        if self.rating == 1 || self.rating_busy {
            return;
        }
        self.trigger_rate(vid, 1, env);
    }

    fn trigger_rate(&mut self, vid: &str, target: i8, env: &mut UiEnv<'_>) {
        if vid.is_empty() {
            return;
        }
        if !env.auth.signed_in {
            env.auth.open_add_account();
            return;
        }
        let prev = self.rating;
        self.rating = target;
        self.rating_busy = true;
        let svc = env.svc.clone();
        let video_id = vid.to_string();
        let auth_ver = env.auth.version;
        svc.rt.clone().spawn(async move {
            let res = svc
                .yt
                .rate_video(&video_id, target)
                .await
                .map_err(|e| e.to_string());
            svc.emit(AppEvent::Custom(Box::new(ShortsEvent::RatingDone {
                video_id,
                prev,
                auth_ver,
                res,
            })));
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn render_stage_metadata_overlay(
        &mut self,
        ui: &mut Ui,
        stage_rect: Rect,
        cur_short_id: &str,
        display_title: &str,
        channel_id: &str,
        channel_name: &str,
        channel_avatar: Option<&str>,
        env: &mut UiEnv<'_>,
    ) {
        let palette = env.palette;
        let overlay_bottom = stage_rect.bottom() - 66.0;
        let overlay_h = 96.0_f32.min(stage_rect.height() * 0.30);
        let overlay_rect = Rect::from_min_max(
            pos2(
                stage_rect.left() + 10.0,
                (overlay_bottom - overlay_h).max(stage_rect.top() + 12.0),
            ),
            pos2(stage_rect.right() - 10.0, overlay_bottom),
        );

        ui.scope_builder(
            UiBuilder::new()
                .id_salt(("shorts_meta_overlay", cur_short_id))
                .max_rect(overlay_rect),
            |ui| {
                ui.with_layout(Layout::bottom_up(Align::LEFT), |ui| {
                    egui::Frame::new()
                        .fill(Color32::from_black_alpha(145))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(Margin::symmetric(10, 8))
                        .show(ui, |ui| {
                            ui.set_max_width((overlay_rect.width() - 20.0).max(120.0));
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 5.0;
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 7.0;
                                    if channel_avatar.is_some() || !channel_name.is_empty() {
                                        let av_resp = shared::draw_avatar(
                                            ui,
                                            channel_avatar,
                                            if channel_name.is_empty() {
                                                "?"
                                            } else {
                                                channel_name
                                            },
                                            28.0,
                                            env.images,
                                            palette,
                                        );
                                        if !channel_id.is_empty()
                                            && av_resp
                                                .on_hover_cursor(CursorIcon::PointingHand)
                                                .clicked()
                                        {
                                            env.navigate(Route::Channel {
                                                channel_id: channel_id.to_string(),
                                            });
                                        }
                                    }

                                    if !channel_name.is_empty() {
                                        let name_resp = ui.add(
                                            egui::Label::new(
                                                RichText::new(channel_name)
                                                    .size(13.0)
                                                    .strong()
                                                    .color(Color32::WHITE),
                                            )
                                            .truncate()
                                            .sense(Sense::click()),
                                        );
                                        if !channel_id.is_empty()
                                            && name_resp
                                                .on_hover_cursor(CursorIcon::PointingHand)
                                                .clicked()
                                        {
                                            env.navigate(Route::Channel {
                                                channel_id: channel_id.to_string(),
                                            });
                                        }
                                    }

                                    if !channel_id.is_empty() {
                                        let sub_lbl = if self.subscribed {
                                            env.tr("Subscribed")
                                        } else {
                                            env.tr("Subscribe")
                                        };
                                        let sub_btn = egui::Button::new(
                                            RichText::new(sub_lbl)
                                                .size(11.5)
                                                .strong()
                                                .color(Color32::WHITE),
                                        )
                                        .fill(if self.subscribed {
                                            Color32::from_white_alpha(46)
                                        } else {
                                            palette.accent_red
                                        })
                                        .stroke(Stroke::NONE)
                                        .corner_radius(CornerRadius::same(14))
                                        .min_size(vec2(0.0, 24.0));

                                        if ui
                                            .add_enabled(!self.sub_busy, sub_btn)
                                            .on_hover_cursor(CursorIcon::PointingHand)
                                            .clicked()
                                        {
                                            if !env.auth.signed_in {
                                                env.auth.open_add_account();
                                            } else {
                                                let prev = self.subscribed;
                                                let next = !prev;
                                                self.subscribed = next;
                                                self.sub_busy = true;
                                                let ch_item = ChannelItem {
                                                    id: channel_id.to_string(),
                                                    name: channel_name.to_string(),
                                                    avatar: channel_avatar.map(str::to_string),
                                                    ..Default::default()
                                                };
                                                env.auth
                                                    .set_channel_subscribed(ch_item.clone(), next);
                                                env.nav.bump_subs();
                                                let svc = env.svc.clone();
                                                let vid = cur_short_id.to_string();
                                                let cid = channel_id.to_string();
                                                let auth_ver = env.auth.version;
                                                svc.rt.clone().spawn(async move {
                                                    let res = svc
                                                        .yt
                                                        .set_subscribed(&cid, next)
                                                        .await
                                                        .map_err(|e| e.to_string());
                                                    svc.emit(AppEvent::Custom(Box::new(
                                                        ShortsEvent::SubscribedDone {
                                                            video_id: vid,
                                                            channel: ch_item,
                                                            prev,
                                                            auth_ver,
                                                            res,
                                                        },
                                                    )));
                                                });
                                            }
                                        }
                                    }
                                });

                                ui.add(
                                    egui::Label::new(
                                        RichText::new(display_title)
                                            .size(13.0)
                                            .color(Color32::from_white_alpha(235)),
                                    )
                                    .wrap(),
                                );
                            });
                        });
                });
            },
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn render_action_rail(
        &mut self,
        ui: &mut Ui,
        rail_rect: Rect,
        cur_short_id: &str,
        likes_str: &str,
        dislikes_str: &str,
        comment_cnt_str: &str,
        env: &mut UiEnv<'_>,
    ) {
        let palette = env.palette;
        let total_len = self.list.len();
        let is_muted = env.player.muted() || env.player.volume() <= 0.5;
        let cur_speed = env.player.selected_speed();
        let auto_adv = env.settings.shorts_autoadvance;

        ui.scope_builder(
            UiBuilder::new()
                .id_salt("shorts_action_rail")
                .max_rect(rail_rect),
            |ui| {
                ScrollArea::vertical()
                    .id_salt("shorts_rail_scroll")
                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                    .show(ui, |ui| {
                        ui.vertical_centered(|ui| {
                            ui.spacing_mut().item_spacing.y = 8.0;

                            if rail_icon_btn(
                                ui,
                                Icon::ChevronUp,
                                env.tr("Previous"),
                                false,
                                self.cur_idx > 0,
                                palette,
                            ) {
                                self.step_by(-1);
                            }

                            if rail_icon_btn(
                                ui,
                                Icon::ChevronDown,
                                env.tr("Next"),
                                false,
                                self.cur_idx + 1 < total_len,
                                palette,
                            ) {
                                self.step_by(1);
                            }

                            if rail_icon_btn(
                                ui,
                                Icon::ThumbUp,
                                likes_str,
                                self.rating == 1,
                                !cur_short_id.is_empty() && !self.rating_busy,
                                palette,
                            ) {
                                let target = if self.rating == 1 { 0 } else { 1 };
                                self.trigger_rate(cur_short_id, target, env);
                            }

                            if rail_icon_btn(
                                ui,
                                Icon::ThumbDown,
                                dislikes_str,
                                self.rating == -1,
                                !cur_short_id.is_empty() && !self.rating_busy,
                                palette,
                            ) {
                                let target = if self.rating == -1 { 0 } else { -1 };
                                self.trigger_rate(cur_short_id, target, env);
                            }

                            if rail_comment_btn(
                                ui,
                                comment_cnt_str,
                                self.show_comments_drawer,
                                !cur_short_id.is_empty(),
                                palette,
                            ) {
                                self.show_comments_drawer = !self.show_comments_drawer;
                            }

                            let vol_icon = if is_muted {
                                Icon::VolumeMute
                            } else if env.player.volume() < 50.0 {
                                Icon::VolumeLow
                            } else {
                                Icon::VolumeHigh
                            };
                            if rail_icon_btn(
                                ui,
                                vol_icon,
                                if is_muted {
                                    env.tr("Unmute")
                                } else {
                                    env.tr("Mute")
                                },
                                is_muted,
                                true,
                                palette,
                            ) {
                                env.player.toggle_mute();
                            }

                            let mut vol_val = if env.player.muted() {
                                0.0
                            } else {
                                env.player.volume()
                            };
                            ui.spacing_mut().slider_width = 58.0;
                            let slider_resp = ui
                                .add(
                                    egui::Slider::new(&mut vol_val, 0.0..=100.0)
                                        .show_value(false)
                                        .trailing_fill(true),
                                )
                                .on_hover_text(env.tr("Volume"));
                            if slider_resp.changed() || slider_resp.drag_stopped() {
                                env.player.set_volume(
                                    vol_val,
                                    env.svc,
                                    env.settings,
                                    slider_resp.drag_stopped() || slider_resp.clicked(),
                                );
                            }

                            let spd_text = format_short_speed(cur_speed);
                            if rail_text_btn(
                                ui,
                                &spd_text,
                                env.tr("Speed"),
                                (cur_speed - 1.0).abs() > 0.01,
                                palette,
                            ) {
                                let next = next_short_speed(cur_speed);
                                env.player.set_speed(next, env.svc, env.settings, false);
                            }

                            let adv_label = if auto_adv {
                                format!("{}: {}", env.tr("Auto"), env.tr("On"))
                            } else {
                                env.tr("Repeat").to_string()
                            };
                            if rail_icon_btn(
                                ui,
                                if auto_adv {
                                    Icon::SkipNext
                                } else {
                                    Icon::Repeat
                                },
                                &adv_label,
                                auto_adv,
                                true,
                                palette,
                            ) {
                                let next_val = !env.settings.shorts_autoadvance;
                                env.apply_settings(|st| st.shorts_autoadvance = next_val);
                                env.queue.loop_playback = !next_val;
                            }

                            if rail_icon_btn(
                                ui,
                                Icon::Share,
                                env.tr("Share"),
                                false,
                                !cur_short_id.is_empty(),
                                palette,
                            ) {
                                ui.ctx().copy_text(format!(
                                    "https://youtube.com/shorts/{cur_short_id}"
                                ));
                                let msg = env.tr("Link copied").to_string();
                                env.toast(msg);
                            }

                            if rail_icon_btn(
                                ui,
                                Icon::Play,
                                env.tr("Watch"),
                                false,
                                !cur_short_id.is_empty(),
                                palette,
                            ) {
                                env.navigate(Route::watch(cur_short_id.to_string(), None));
                            }
                        });
                    });
            },
        );
    }

    fn render_comments_drawer(
        &mut self,
        ui: &mut Ui,
        drawer_rect: Rect,
        cur_short_id: &str,
        watch: Option<&WatchInfo>,
        env: &mut UiEnv<'_>,
    ) {
        let palette = env.palette;
        let wait_done = self
            .watch_wait_started
            .as_ref()
            .is_some_and(|(id, at)| id == cur_short_id && at.elapsed() >= WATCH_WAIT_TIMEOUT);
        let has_error = env.player.playback_error.is_some();

        ui.scope_builder(
            UiBuilder::new()
                .id_salt(("shorts_comments_drawer", cur_short_id))
                .max_rect(drawer_rect),
            |ui| {
                egui::Frame::new()
                    .fill(palette.bg_surface)
                    .stroke(Stroke::new(1.0, palette.border))
                    .corner_radius(CornerRadius::same(14))
                    .inner_margin(Margin::same(12))
                    .show(ui, |ui| {
                        ui.set_min_size(drawer_rect.size() - vec2(24.0, 24.0));

                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(env.tr("Comments"))
                                    .size(15.0)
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
                                    self.show_comments_drawer = false;
                                }
                            });
                        });

                        ui.separator();

                        ScrollArea::vertical()
                            .id_salt(("shorts_comments_scroll", cur_short_id))
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                if let Some(w) = watch {
                                    let dur = env.player.duration(env.queue);
                                    let max_dur = (dur > 0.0).then_some(dur);
                                    self.comments.sync_source(
                                        cur_short_id,
                                        w.comments_token.as_deref(),
                                        false,
                                        env,
                                    );
                                    self.comments.show(ui, max_dur, env);
                                } else if has_error || (!env.player.loading && wait_done) {
                                    if shared::error_banner(
                                        ui,
                                        env.tr("Comments could not be loaded."),
                                        Some(env.tr("Retry")),
                                        palette,
                                    ) {
                                        env.svc.yt.invalidate_stream(cur_short_id);
                                        env.queue.reload_current();
                                        self.watch_wait_started = None;
                                    }
                                } else {
                                    shared::loading_spinner(ui, env.tr("Loading..."), palette);
                                }
                            });
                    });
            },
        );
    }
}

fn rail_icon_btn(
    ui: &mut Ui,
    icon: Icon,
    label: &str,
    active: bool,
    enabled: bool,
    palette: Palette,
) -> bool {
    let mut clicked = false;
    ui.vertical_centered(|ui| {
        ui.spacing_mut().item_spacing.y = 3.0;
        let (rect, resp) = ui.allocate_exact_size(
            Vec2::splat(42.0),
            if enabled {
                Sense::click()
            } else {
                Sense::hover()
            },
        );
        if ui.is_rect_visible(rect) {
            let (fill, fg) = if !enabled {
                (palette.bg_card.gamma_multiply(0.55), palette.text_muted)
            } else if active {
                (palette.accent_red.gamma_multiply(0.24), palette.accent_red)
            } else if resp.hovered() {
                (palette.bg_card_hover, palette.text_primary)
            } else {
                (palette.bg_card, palette.text_primary)
            };
            let stroke = if active && enabled {
                Stroke::new(1.0, palette.accent_red.gamma_multiply(0.55))
            } else {
                Stroke::new(1.0, palette.border)
            };
            ui.painter()
                .circle(rect.center(), rect.width() * 0.5, fill, stroke);
            let icon_rect = Rect::from_center_size(rect.center(), Vec2::splat(18.0));
            draw_icon(ui.painter(), icon_rect, icon, fg);
        }
        if enabled && resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
            clicked = true;
        }
        ui.add(
            egui::Label::new(RichText::new(label).size(11.0).color(if enabled {
                palette.text_secondary
            } else {
                palette.text_muted
            }))
            .truncate(),
        );
    });
    clicked
}

fn rail_comment_btn(
    ui: &mut Ui,
    label: &str,
    active: bool,
    enabled: bool,
    palette: Palette,
) -> bool {
    let mut clicked = false;
    ui.vertical_centered(|ui| {
        ui.spacing_mut().item_spacing.y = 3.0;
        let (rect, resp) = ui.allocate_exact_size(
            Vec2::splat(42.0),
            if enabled {
                Sense::click()
            } else {
                Sense::hover()
            },
        );
        if ui.is_rect_visible(rect) {
            let (fill, fg) = if !enabled {
                (palette.bg_card.gamma_multiply(0.55), palette.text_muted)
            } else if active {
                (palette.accent_red.gamma_multiply(0.24), palette.accent_red)
            } else if resp.hovered() {
                (palette.bg_card_hover, palette.text_primary)
            } else {
                (palette.bg_card, palette.text_primary)
            };
            let stroke = if active && enabled {
                Stroke::new(1.0, palette.accent_red.gamma_multiply(0.55))
            } else {
                Stroke::new(1.0, palette.border)
            };
            ui.painter()
                .circle(rect.center(), rect.width() * 0.5, fill, stroke);
            let icon_rect = Rect::from_center_size(rect.center(), Vec2::splat(18.0));
            draw_comment_bubble_icon(ui.painter(), icon_rect, fg);
        }
        if enabled && resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
            clicked = true;
        }
        ui.add(
            egui::Label::new(RichText::new(label).size(11.0).color(if enabled {
                palette.text_secondary
            } else {
                palette.text_muted
            }))
            .truncate(),
        );
    });
    clicked
}

fn rail_text_btn(
    ui: &mut Ui,
    circle_text: &str,
    label: &str,
    active: bool,
    palette: Palette,
) -> bool {
    let mut clicked = false;
    ui.vertical_centered(|ui| {
        ui.spacing_mut().item_spacing.y = 3.0;
        let (rect, resp) = ui.allocate_exact_size(Vec2::splat(42.0), Sense::click());
        if ui.is_rect_visible(rect) {
            let (fill, fg) = if active {
                (palette.accent_red.gamma_multiply(0.24), palette.accent_red)
            } else if resp.hovered() {
                (palette.bg_card_hover, palette.text_primary)
            } else {
                (palette.bg_card, palette.text_primary)
            };
            let stroke = if active {
                Stroke::new(1.0, palette.accent_red.gamma_multiply(0.55))
            } else {
                Stroke::new(1.0, palette.border)
            };
            ui.painter()
                .circle(rect.center(), rect.width() * 0.5, fill, stroke);
            ui.painter().text(
                rect.center(),
                Align2::CENTER_CENTER,
                circle_text,
                FontId::proportional(11.5),
                fg,
            );
        }
        if resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
            clicked = true;
        }
        ui.add(
            egui::Label::new(
                RichText::new(label)
                    .size(11.0)
                    .color(palette.text_secondary),
            )
            .truncate(),
        );
    });
    clicked
}

fn draw_comment_bubble_icon(painter: &egui::Painter, rect: Rect, color: Color32) {
    let side = rect.width().min(rect.height()).max(1.0);
    let ox = rect.center().x - side * 0.5;
    let oy = rect.center().y - side * 0.5;
    let pt = |x: f32, y: f32| pos2(ox + x * side / 24.0, oy + y * side / 24.0);
    let sw = (side * 0.085).clamp(1.25, 2.2);
    let stroke = Stroke::new(sw, color);

    let bubble = vec![
        pt(4.5, 5.5),
        pt(19.5, 5.5),
        pt(19.5, 16.0),
        pt(10.0, 16.0),
        pt(6.0, 19.5),
        pt(6.5, 16.0),
        pt(4.5, 16.0),
    ];
    painter.add(Shape::Path(PathShape::closed_line(bubble, stroke)));
    painter.line_segment([pt(8.0, 9.5), pt(16.0, 9.5)], stroke);
    painter.line_segment([pt(8.0, 12.5), pt(13.5, 12.5)], stroke);
}

fn trim_shorts_window(list: &mut Vec<VideoItem>, cur_idx: &mut usize) {
    let len = list.len();
    if len > SHORTS_WINDOW_MAX && *cur_idx > SHORTS_KEEP_BEHIND {
        let drop_count = (len - SHORTS_WINDOW_MAX).min(*cur_idx - SHORTS_KEEP_BEHIND);
        let actual_drop = drop_count.min(list.len()).min(*cur_idx);
        if actual_drop > 0 {
            list.drain(0..actual_drop);
            *cur_idx -= actual_drop;
        }
    }
}

fn step_short_index(list: &mut Vec<VideoItem>, cur_idx: usize, delta: isize) -> Option<usize> {
    let len = list.len();
    if len == 0 {
        return None;
    }
    let next = (cur_idx as isize + delta).clamp(0, len.saturating_sub(1) as isize) as usize;
    if next == cur_idx {
        return None;
    }
    let mut final_idx = next;
    trim_shorts_window(list, &mut final_idx);
    Some(final_idx)
}

fn next_short_speed(cur: f64) -> f64 {
    if (cur - 1.0).abs() < 0.05 {
        1.25
    } else if (cur - 1.25).abs() < 0.05 {
        1.5
    } else if (cur - 1.5).abs() < 0.05 {
        2.0
    } else {
        1.0
    }
}

fn format_short_speed(spd: f64) -> String {
    let num = format!("{spd:.2}");
    let trimmed = num.trim_end_matches('0').trim_end_matches('.');
    format!("{trimmed}x")
}

fn format_likes_display(
    base_text: Option<&str>,
    ryd_likes: Option<u64>,
    base_rating: i8,
    cur_rating: i8,
    fallback: &str,
) -> String {
    let delta = i8::from(cur_rating == 1) - i8::from(base_rating == 1);
    let formatted = shared::format_optimistic_likes(base_text, ryd_likes, delta);
    if formatted.is_empty() || (formatted == "0" && cur_rating != 1) {
        if delta > 0 {
            "1".to_string()
        } else {
            fallback.to_string()
        }
    } else {
        formatted
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_short(i: usize) -> VideoItem {
        VideoItem {
            id: format!("short_{i:05}"),
            is_short: true,
            ..Default::default()
        }
    }

    #[test]
    fn trim_shorts_window_keeps_behind_budget_and_caps_size() {
        let mut list: Vec<VideoItem> = (0..100).map(mk_short).collect();
        let mut idx = 70;
        trim_shorts_window(&mut list, &mut idx);
        assert_eq!(list.len(), SHORTS_WINDOW_MAX);
        assert_eq!(idx, 50);
        assert_eq!(list[idx].id, "short_00070");
    }

    #[test]
    fn step_short_index_clamps_bounds() {
        let mut list: Vec<VideoItem> = (0..3).map(mk_short).collect();
        assert_eq!(step_short_index(&mut list, 0, -1), None);
        assert_eq!(step_short_index(&mut list, 0, 1), Some(1));
        assert_eq!(step_short_index(&mut list, 2, 1), None);
        assert_eq!(step_short_index(&mut list, 2, -1), Some(1));
    }

    #[test]
    fn short_speed_cycle_and_format() {
        assert_eq!(next_short_speed(1.0), 1.25);
        assert_eq!(next_short_speed(1.25), 1.5);
        assert_eq!(next_short_speed(1.5), 2.0);
        assert_eq!(next_short_speed(2.0), 1.0);
        assert_eq!(format_short_speed(1.0), "1x");
        assert_eq!(format_short_speed(1.25), "1.25x");
        assert_eq!(format_short_speed(1.5), "1.5x");
    }

    #[test]
    fn dismiss_popovers_closes_comments_drawer() {
        let mut state = ShortsPageState::new();
        assert!(!state.dismiss_popovers());
        state.show_comments_drawer = true;
        assert!(state.dismiss_popovers());
        assert!(!state.dismiss_popovers());
    }
}
