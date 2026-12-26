use crate::icons::{Icon, draw_icon, icon_button};
use crate::state::{AppEvent, FeedSnapshot};
use crate::theme::Palette;
use crate::ui::cards::CardsState;
use crate::ui::shared::{self, UiEnv};
use eframe::egui::{self, CornerRadius, Frame, Margin, RichText, ScrollArea, Sense, Vec2, vec2};
use std::any::Any;
use std::collections::HashSet;
use std::time::Instant;
use yt_core::{HomeChip, HomeFeedPage, Item, Page, VideoItem, explore_categories};
use yt_store::is_filtered;

const TAB_YT_HOME: &str = "__yt_home__";
const MAX_FEED_ITEMS: usize = 240;
const GRID_MIN_CARD_W: f32 = 280.0;
const GRID_GAP: f32 = 14.0;
const SHORTS_MIN_CARD_W: f32 = 165.0;
const SHORTS_GAP: f32 = 12.0;
const INFINITE_SCROLL_THRESHOLD: f32 = 320.0;

type ChipSelection = Option<(Option<String>, Option<String>)>;

#[derive(Clone, Debug, PartialEq, Eq)]
struct HomeFetchKey {
    tab: String,
    chip: ChipSelection,
    signed: bool,
    auth_ver: u64,
    reload_tick: u64,
    home_tick: u64,
    region: String,
    language: String,
}

enum HomeEvent {
    Primary {
        seq: u64,
        auth_ver: u64,
        signed: bool,
        tab: String,
        chip: ChipSelection,
        res: Result<HomeFeedPage, String>,
    },
    Explore {
        seq: u64,
        auth_ver: u64,
        tab: String,
        res: Result<Page, String>,
    },
    Continuation {
        seq: u64,
        auth_ver: u64,
        res: Result<Page, String>,
    },
}

fn item_dedup_key(it: &Item) -> String {
    match it {
        Item::Video(v) => format!("v:{}", v.id),
        Item::Playlist(p) => format!("p:{}", p.id),
        Item::Channel(c) => format!("c:{}", c.id),
        Item::Post(post) => format!("post:{}", post.id),
    }
}

fn dedup_and_cap(raw: Vec<Item>, limit: usize) -> Vec<Item> {
    let mut seen = HashSet::with_capacity(raw.len().min(limit));
    let mut out = Vec::with_capacity(raw.len().min(limit));
    for item in raw {
        if out.len() >= limit {
            break;
        }
        if seen.insert(item_dedup_key(&item)) {
            out.push(item);
        }
    }
    out
}

pub struct HomePageState {
    initialized: bool,
    selected_tab: String,
    selected_chip: ChipSelection,
    active_chip_title: Option<String>,
    home_chips: Vec<HomeChip>,
    items: Vec<Item>,
    continuation: Option<String>,
    loading: bool,
    loading_more: bool,
    error: Option<String>,
    load_more_error: Option<String>,
    reload_tick: u64,
    anon_home_fallback: bool,
    prev_signed: bool,
    prev_auth_ver: u64,
    prev_home_tick: u64,
    prev_region: String,
    prev_language: String,
    load_seq: u64,
    inf_triggered: Option<String>,
    last_fetch: Option<HomeFetchKey>,
}

impl Default for HomePageState {
    fn default() -> Self {
        Self::new()
    }
}

impl HomePageState {
    pub fn new() -> Self {
        Self {
            initialized: false,
            selected_tab: TAB_YT_HOME.to_string(),
            selected_chip: None,
            active_chip_title: None,
            home_chips: Vec::new(),
            items: Vec::new(),
            continuation: None,
            loading: false,
            loading_more: false,
            error: None,
            load_more_error: None,
            reload_tick: 0,
            anon_home_fallback: false,
            prev_signed: false,
            prev_auth_ver: 0,
            prev_home_tick: 0,
            prev_region: String::new(),
            prev_language: String::new(),
            load_seq: 0,
            inf_triggered: None,
            last_fetch: None,
        }
    }

    pub fn handle_custom_event(&mut self, ev: &dyn Any, env: &mut UiEnv<'_>) -> bool {
        let Some(home_ev) = ev.downcast_ref::<HomeEvent>() else {
            return false;
        };

        match home_ev {
            HomeEvent::Primary {
                seq,
                auth_ver,
                signed,
                tab,
                chip,
                res,
            } => {
                if *seq != self.load_seq {
                    return true;
                }
                match res {
                    Ok(feed) => {
                        if !*signed
                            && chip.is_none()
                            && feed.page.items.is_empty()
                            && feed.chips.is_empty()
                            && let Some(&(_, fallback_id)) = explore_categories().first()
                        {
                            self.anon_home_fallback = true;
                            self.selected_tab = fallback_id.to_string();
                            self.selected_chip = None;
                            self.active_chip_title = None;
                            self.home_chips.clear();
                            self.loading = false;
                            self.sync_and_load_if_needed(env);
                            return true;
                        }

                        if !feed.chips.is_empty() {
                            if self.active_chip_title.is_none()
                                && let Some(sel) = feed.chips.iter().find(|c| c.selected)
                            {
                                self.active_chip_title = Some(sel.title.clone());
                            }
                            self.home_chips = feed.chips.clone();
                        }

                        let loaded = dedup_and_cap(feed.page.items.clone(), MAX_FEED_ITEMS);
                        let hit_cap = loaded.len() >= MAX_FEED_ITEMS;
                        let next_cont = if hit_cap {
                            None
                        } else {
                            feed.page.continuation.clone()
                        };

                        if !loaded.is_empty() {
                            env.svc.put_feed_snapshot(
                                "home".to_string(),
                                FeedSnapshot {
                                    auth_ver: *auth_ver,
                                    selected_tab: tab.clone(),
                                    active_chip_title: self.active_chip_title.clone(),
                                    selected_chip: chip.clone(),
                                    home_chips: self.home_chips.clone(),
                                    items: loaded.clone(),
                                    continuation: next_cont.clone(),
                                    updated_at: Instant::now(),
                                },
                            );
                        }

                        self.items = loaded;
                        self.continuation = next_cont;
                        self.error = None;
                        self.loading = false;
                    }
                    Err(err) => {
                        self.error = Some(err.clone());
                        self.loading = false;
                    }
                }
            }
            HomeEvent::Explore {
                seq,
                auth_ver,
                tab,
                res,
            } => {
                if *seq != self.load_seq {
                    return true;
                }
                match res {
                    Ok(page) => {
                        let loaded = dedup_and_cap(page.items.clone(), MAX_FEED_ITEMS);
                        let hit_cap = loaded.len() >= MAX_FEED_ITEMS;
                        let next_cont = if hit_cap {
                            None
                        } else {
                            page.continuation.clone()
                        };

                        if !loaded.is_empty() {
                            env.svc.put_feed_snapshot(
                                "home".to_string(),
                                FeedSnapshot {
                                    auth_ver: *auth_ver,
                                    selected_tab: tab.clone(),
                                    active_chip_title: None,
                                    selected_chip: None,
                                    home_chips: Vec::new(),
                                    items: loaded.clone(),
                                    continuation: next_cont.clone(),
                                    updated_at: Instant::now(),
                                },
                            );
                        }

                        self.items = loaded;
                        self.continuation = next_cont;
                        self.error = None;
                        self.loading = false;
                    }
                    Err(err) => {
                        self.error = Some(err.clone());
                        self.loading = false;
                    }
                }
            }
            HomeEvent::Continuation { seq, auth_ver, res } => {
                if *seq != self.load_seq {
                    return true;
                }
                self.loading_more = false;
                match res {
                    Ok(page) => {
                        let mut seen: HashSet<String> =
                            self.items.iter().map(item_dedup_key).collect();
                        for it in &page.items {
                            if self.items.len() >= MAX_FEED_ITEMS {
                                break;
                            }
                            if seen.insert(item_dedup_key(it)) {
                                self.items.push(it.clone());
                            }
                        }
                        let hit_cap = self.items.len() >= MAX_FEED_ITEMS;
                        let next_cont = if hit_cap {
                            None
                        } else {
                            page.continuation.clone()
                        };
                        if !self.items.is_empty() {
                            env.svc.put_feed_snapshot(
                                "home".to_string(),
                                FeedSnapshot {
                                    auth_ver: *auth_ver,
                                    selected_tab: self.selected_tab.clone(),
                                    active_chip_title: self.active_chip_title.clone(),
                                    selected_chip: self.selected_chip.clone(),
                                    home_chips: self.home_chips.clone(),
                                    items: self.items.clone(),
                                    continuation: next_cont.clone(),
                                    updated_at: Instant::now(),
                                },
                            );
                        }
                        self.continuation = next_cont;
                        self.load_more_error = None;
                    }
                    Err(err) => {
                        self.load_more_error = Some(err.clone());
                    }
                }
            }
        }

        true
    }

    fn sync_and_load_if_needed(&mut self, env: &UiEnv<'_>) {
        let signed = env.auth.signed_in;
        let auth_ver = env.auth.version;
        let home_tick = env.nav.home_refresh_tick;
        let region = env.settings.region.clone();
        let language = env.settings.language.clone();

        if !self.initialized {
            self.initialized = true;
            self.prev_signed = signed;
            self.prev_auth_ver = auth_ver;
            self.prev_home_tick = home_tick;
            self.prev_region = region.clone();
            self.prev_language = language.clone();

            if let Some(snap) = env
                .svc
                .get_feed_snapshot("home", auth_ver)
                .filter(|s| !s.items.is_empty())
            {
                self.selected_tab = snap.selected_tab.clone();
                self.selected_chip = snap.selected_chip.clone();
                self.active_chip_title = snap.active_chip_title.clone();
                self.home_chips = snap.home_chips;
                self.items = dedup_and_cap(snap.items, MAX_FEED_ITEMS);
                self.continuation = snap.continuation;
                self.last_fetch = Some(HomeFetchKey {
                    tab: self.selected_tab.clone(),
                    chip: self.selected_chip.clone(),
                    signed,
                    auth_ver,
                    reload_tick: self.reload_tick,
                    home_tick,
                    region: region.clone(),
                    language: language.clone(),
                });
                return;
            }
        }

        if home_tick != self.prev_home_tick {
            self.prev_home_tick = home_tick;
            env.svc.yt.clear_page_cache();
            env.svc.clear_feed_snapshots();
        }

        if region != self.prev_region || language != self.prev_language {
            self.prev_region = region.clone();
            self.prev_language = language.clone();
        }

        if signed != self.prev_signed || auth_ver != self.prev_auth_ver {
            self.prev_signed = signed;
            self.prev_auth_ver = auth_ver;
            self.anon_home_fallback = false;
            self.selected_tab = TAB_YT_HOME.to_string();
            self.selected_chip = None;
            self.active_chip_title = None;
            self.home_chips.clear();
        }

        let key = HomeFetchKey {
            tab: self.selected_tab.clone(),
            chip: self.selected_chip.clone(),
            signed,
            auth_ver,
            reload_tick: self.reload_tick,
            home_tick,
            region,
            language,
        };
        if self.last_fetch.as_ref() == Some(&key) {
            return;
        }
        self.last_fetch = Some(key);

        self.load_seq = self.load_seq.wrapping_add(1);
        let seq = self.load_seq;
        self.loading = true;
        self.loading_more = false;
        self.error = None;
        self.load_more_error = None;
        self.items.clear();
        self.continuation = None;
        self.inf_triggered = None;

        let tab = self.selected_tab.clone();
        let chip = self.selected_chip.clone();
        if tab != TAB_YT_HOME {
            self.home_chips.clear();
        }

        let svc = env.svc.clone();
        svc.rt.clone().spawn(async move {
            if tab == TAB_YT_HOME {
                let (c_params, c_cont) = match &chip {
                    Some((p, c)) => (p.as_deref(), c.as_deref()),
                    None => (None, None),
                };
                let res = svc
                    .yt
                    .home_feed(c_params, c_cont)
                    .await
                    .map_err(|e| e.to_string());
                svc.emit(AppEvent::Custom(Box::new(HomeEvent::Primary {
                    seq,
                    auth_ver,
                    signed,
                    tab,
                    chip,
                    res,
                })));
            } else {
                let res = svc.yt.explore(&tab).await.map_err(|e| e.to_string());
                svc.emit(AppEvent::Custom(Box::new(HomeEvent::Explore {
                    seq,
                    auth_ver,
                    tab,
                    res,
                })));
            }
        });
    }

    fn start_load_more(&mut self, token: String, env: &UiEnv<'_>) {
        if self.loading_more {
            return;
        }
        let seq = self.load_seq;
        let auth_ver = env.auth.version;
        let is_yt_home = self.selected_tab == TAB_YT_HOME;
        let signed = env.auth.signed_in;

        self.loading_more = true;
        self.load_more_error = None;

        let svc = env.svc.clone();
        svc.rt.clone().spawn(async move {
            let res = if is_yt_home && signed {
                svc.yt.authed_browse_continue(&token).await
            } else {
                svc.yt.browse_continue(&token).await
            }
            .map_err(|e| e.to_string());
            svc.emit(AppEvent::Custom(Box::new(HomeEvent::Continuation {
                seq,
                auth_ver,
                res,
            })));
        });
    }

    pub fn show(&mut self, ui: &mut egui::Ui, cards: &mut CardsState, env: &mut UiEnv<'_>) {
        self.sync_and_load_if_needed(env);

        let palette = env.palette;
        let categories = explore_categories();
        let mut trigger_reload = false;
        let mut trigger_more: Option<String> = None;

        Frame::NONE
            .inner_margin(Margin {
                left: 20,
                right: 20,
                top: 12,
                bottom: 8,
            })
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let refresh_reserve = 40.0;
                    let chips_w = (ui.available_width() - refresh_reserve).max(120.0);
                    ui.allocate_ui_with_layout(
                        vec2(chips_w, 34.0),
                        egui::Layout::left_to_right(egui::Align::Center),
                        |ui| {
                            ScrollArea::horizontal()
                                .id_salt("yt_home_primary_chips")
                                .max_width(chips_w)
                                .auto_shrink([false, true])
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 8.0;
                                        if (env.auth.signed_in || !self.anon_home_fallback)
                                            && shared::pill_chip(
                                                ui,
                                                env.tr("Home"),
                                                self.selected_tab == TAB_YT_HOME,
                                                palette,
                                            )
                                            .clicked()
                                        {
                                            self.selected_tab = TAB_YT_HOME.to_string();
                                            self.selected_chip = None;
                                            self.active_chip_title = None;
                                        }

                                        for &(name, id) in categories {
                                            if shared::pill_chip(
                                                ui,
                                                env.tr(name),
                                                self.selected_tab == id,
                                                palette,
                                            )
                                            .clicked()
                                            {
                                                self.selected_tab = id.to_string();
                                                self.selected_chip = None;
                                                self.active_chip_title = None;
                                            }
                                        }
                                    });
                                });
                        },
                    );

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let tip = env.tr("Refresh");
                        if icon_button(ui, Icon::Refresh, 16.0, palette.text_secondary, tip)
                            .clicked()
                        {
                            trigger_reload = true;
                        }
                    });
                });

                if self.selected_tab == TAB_YT_HOME && !self.home_chips.is_empty() {
                    ui.add_space(6.0);
                    let chips_snapshot = self.home_chips.clone();
                    let cur_title = self.active_chip_title.clone();
                    ScrollArea::horizontal()
                        .id_salt("yt_home_topic_chips")
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                for (idx, chip) in chips_snapshot.iter().enumerate() {
                                    let active = match &cur_title {
                                        Some(sel_t) => sel_t == &chip.title,
                                        None => chip.selected,
                                    };
                                    ui.push_id(("home_chip", idx, &chip.title), |ui| {
                                        if shared::pill_chip(ui, &chip.title, active, palette)
                                            .clicked()
                                        {
                                            self.active_chip_title = Some(chip.title.clone());
                                            self.selected_chip = Some((
                                                chip.params.clone(),
                                                chip.continuation.clone(),
                                            ));
                                        }
                                    });
                                }
                            });
                        });
                }
            });

        ScrollArea::vertical()
            .id_salt("yt_home_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                Frame::NONE
                    .inner_margin(Margin {
                        left: 20,
                        right: 20,
                        top: 6,
                        bottom: 24,
                    })
                    .show(ui, |ui| {
                        if let Some(err) = self.error.clone() {
                            if shared::error_banner(ui, &err, Some(env.tr("Retry")), palette) {
                                trigger_reload = true;
                            }
                            return;
                        }

                        if self.loading {
                            render_skeleton_grid(ui, 12, palette);
                            return;
                        }

                        let mut main_items = Vec::new();
                        let mut shorts_items: Vec<VideoItem> = Vec::new();
                        for it in &self.items {
                            match it {
                                Item::Video(v) if is_filtered(v, env.settings) => {}
                                Item::Video(v) if v.is_short => shorts_items.push(v.clone()),
                                Item::Video(_) | Item::Playlist(_) => main_items.push(it.clone()),
                                _ => {}
                            }
                        }

                        if main_items.is_empty() && shorts_items.is_empty() {
                            if !self.items.is_empty() && env.settings.hide_shorts {
                                shared::empty_state(
                                    ui,
                                    Icon::Shorts,
                                    env.tr("All loaded videos are Shorts (hidden by your Hide Shorts setting)."),
                                    None,
                                    palette,
                                );
                            } else {
                                shared::empty_state(
                                    ui,
                                    Icon::Home,
                                    env.tr("No videos available."),
                                    None,
                                    palette,
                                );
                            }
                        } else {
                            let avail_w = ui.available_width().max(GRID_MIN_CARD_W);

                            if !main_items.is_empty() {
                                let cols = shared::responsive_grid_columns(
                                    avail_w,
                                    GRID_MIN_CARD_W,
                                    GRID_GAP,
                                );
                                let card_w = ((avail_w
                                    - GRID_GAP * cols.saturating_sub(1) as f32)
                                    / cols as f32)
                                    .floor()
                                    .max(180.0);

                                for (row_idx, row) in main_items.chunks(cols).enumerate() {
                                    ui.push_id(("home_row", row_idx), |ui| {
                                        ui.horizontal_top(|ui| {
                                            ui.spacing_mut().item_spacing.x = GRID_GAP;
                                            for item in row {
                                                match item {
                                                    Item::Video(v) => {
                                                        ui.push_id(("v", &v.id), |ui| {
                                                            cards.video_card(ui, v, card_w, env);
                                                        });
                                                    }
                                                    Item::Playlist(p) => {
                                                        ui.push_id(("p", &p.id), |ui| {
                                                            cards.playlist_card(ui, p, card_w, env);
                                                        });
                                                    }
                                                    _ => {}
                                                }
                                            }
                                        });
                                    });
                                    ui.add_space(16.0);
                                }
                            }

                            if !shorts_items.is_empty() {
                                ui.add_space(6.0);
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 8.0;
                                    let (icon_rect, _) =
                                        ui.allocate_exact_size(Vec2::splat(20.0), Sense::hover());
                                    draw_icon(
                                        ui.painter(),
                                        icon_rect,
                                        Icon::Shorts,
                                        palette.accent_red,
                                    );
                                    ui.label(
                                        RichText::new(env.tr("Shorts"))
                                            .size(17.0)
                                            .strong()
                                            .color(palette.text_primary),
                                    );
                                });
                                ui.add_space(10.0);

                                let short_cols = (((avail_w + SHORTS_GAP)
                                    / (SHORTS_MIN_CARD_W + SHORTS_GAP))
                                    .floor() as usize)
                                    .clamp(2, 8);
                                let short_w = ((avail_w
                                    - SHORTS_GAP * short_cols.saturating_sub(1) as f32)
                                    / short_cols as f32)
                                    .floor()
                                    .clamp(135.0, 210.0);

                                for (row_idx, row) in shorts_items.chunks(short_cols).enumerate() {
                                    ui.push_id(("home_shorts_row", row_idx), |ui| {
                                        ui.horizontal_top(|ui| {
                                            ui.spacing_mut().item_spacing.x = SHORTS_GAP;
                                            for sv in row {
                                                ui.push_id(("sh", &sv.id), |ui| {
                                                    cards.short_card(ui, sv, short_w, env);
                                                });
                                            }
                                        });
                                    });
                                    ui.add_space(14.0);
                                }
                            }
                        }

                        if let Some(err) = self.load_more_error.clone() {
                            ui.add_space(8.0);
                            shared::error_banner(ui, &err, None, palette);
                        }

                        if let Some(tok) = self.continuation.clone() {
                            let (sentinel_rect, _) =
                                ui.allocate_exact_size(vec2(1.0, 1.0), Sense::hover());
                            let near_bottom = ui.clip_rect().height() > 1.0
                                && sentinel_rect.top()
                                    <= ui.clip_rect().bottom() + INFINITE_SCROLL_THRESHOLD;
                            if near_bottom
                                && env.settings.infinite_scroll
                                && !self.loading
                                && !self.loading_more
                                && self.load_more_error.is_none()
                                && self.items.len() < MAX_FEED_ITEMS
                                && self.inf_triggered.as_deref() != Some(tok.as_str())
                            {
                                self.inf_triggered = Some(tok.clone());
                                trigger_more = Some(tok.clone());
                            }

                            ui.add_space(8.0);
                            ui.vertical_centered(|ui| {
                                let label = if self.loading_more {
                                    env.tr("Loading...")
                                } else if self.load_more_error.is_some() {
                                    env.tr("Retry")
                                } else {
                                    env.tr("Load more")
                                };
                                let clicked = ui
                                    .add_enabled_ui(!self.loading_more, |ui| {
                                        shared::secondary_button(ui, label, palette).clicked()
                                    })
                                    .inner;
                                if clicked {
                                    self.inf_triggered = Some(tok.clone());
                                    trigger_more = Some(tok);
                                }
                            });
                        }
                    });
            });

        if trigger_reload {
            env.svc.yt.clear_page_cache();
            env.svc.clear_feed_snapshots();
            self.reload_tick = self.reload_tick.wrapping_add(1);
            self.sync_and_load_if_needed(env);
        } else {
            self.sync_and_load_if_needed(env);
        }

        if let Some(tok) = trigger_more {
            self.start_load_more(tok, env);
        }
    }
}

fn render_skeleton_grid(ui: &mut egui::Ui, count: usize, palette: Palette) {
    let avail_w = ui.available_width().max(GRID_MIN_CARD_W);
    let cols = shared::responsive_grid_columns(avail_w, GRID_MIN_CARD_W, GRID_GAP);
    let card_w = ((avail_w - GRID_GAP * cols.saturating_sub(1) as f32) / cols as f32)
        .floor()
        .max(180.0);
    let thumb_h = (card_w * 9.0 / 16.0).round();
    let rows = count.div_ceil(cols);

    for row in 0..rows {
        let items_in_row = (count - row * cols).min(cols);
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = GRID_GAP;
            for _ in 0..items_in_row {
                ui.allocate_ui_with_layout(
                    vec2(card_w, 0.0),
                    egui::Layout::top_down(egui::Align::LEFT),
                    |ui| {
                        ui.set_width(card_w);
                        ui.spacing_mut().item_spacing.y = 8.0;
                        let (thumb_rect, _) =
                            ui.allocate_exact_size(vec2(card_w, thumb_h), Sense::hover());
                        ui.painter().rect_filled(
                            thumb_rect,
                            CornerRadius::same(10),
                            palette.bg_card,
                        );

                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 10.0;
                            let (av_rect, _) =
                                ui.allocate_exact_size(Vec2::splat(34.0), Sense::hover());
                            ui.painter()
                                .circle_filled(av_rect.center(), 17.0, palette.bg_card);
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 6.0;
                                let bar_w = (card_w - 48.0).max(80.0);
                                let (b1, _) =
                                    ui.allocate_exact_size(vec2(bar_w, 13.0), Sense::hover());
                                ui.painter().rect_filled(
                                    b1,
                                    CornerRadius::same(4),
                                    palette.bg_card,
                                );
                                let (b2, _) = ui
                                    .allocate_exact_size(vec2(bar_w * 0.65, 11.0), Sense::hover());
                                ui.painter().rect_filled(
                                    b2,
                                    CornerRadius::same(4),
                                    palette.bg_card,
                                );
                            });
                        });
                    },
                );
            }
        });
        ui.add_space(16.0);
    }
}
