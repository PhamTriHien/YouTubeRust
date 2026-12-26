use crate::icons::{Icon, draw_icon};
use crate::state::{AppEvent, FeedSnapshot, Route};
use crate::theme::Palette;
use crate::ui::cards::CardsState;
use crate::ui::comments::CommentsState;
use crate::ui::shared::{self, UiEnv};
use eframe::egui::{
    self, ComboBox, CornerRadius, CursorIcon, Frame, Margin, RichText, ScrollArea, Sense, Vec2,
    vec2,
};
use std::any::Any;
use std::collections::{HashMap, HashSet};
use std::time::Instant;
use yt_core::{
    ChannelItem, Item, Page, PostItem, REGION_ALL, SearchFilter, VideoItem, WORLD_REGIONS,
};
use yt_store::is_filtered;

const MAX_SEARCH_ITEMS: usize = 240;
const GRID_MIN_CARD_W: f32 = 280.0;
const GRID_GAP: f32 = 14.0;
const SHORTS_MIN_CARD_W: f32 = 165.0;
const SHORTS_GAP: f32 = 12.0;
const INFINITE_SCROLL_THRESHOLD: f32 = 320.0;

#[derive(Clone, Debug, PartialEq, Eq)]
struct SearchFetchKey {
    query: String,
    filter: SearchFilter,
    region: String,
    auth_ver: u64,
    reload_tick: u64,
    language: String,
}

enum SearchEvent {
    InitialLoaded {
        seq: u64,
        auth_ver: u64,
        query: String,
        filter: SearchFilter,
        region: String,
        res: Result<Page, String>,
    },
    MoreLoaded {
        seq: u64,
        auth_ver: u64,
        res: Result<Page, String>,
    },
}

enum ResultRun {
    Channels(Vec<ChannelItem>),
    Grid(Vec<Item>),
    Shorts(Vec<VideoItem>),
    Posts(Vec<PostItem>),
}

fn item_dedup_key(it: &Item) -> String {
    match it {
        Item::Video(v) => format!("v:{}", v.id),
        Item::Channel(c) => format!("c:{}", c.id),
        Item::Playlist(p) => format!("p:{}", p.id),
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

pub struct SearchPageState {
    prop_query: String,
    prop_initial_filter: SearchFilter,
    filter: SearchFilter,
    search_region: String,
    last_default_region: String,
    region_initialized: bool,
    filters_open: bool,
    items: Vec<Item>,
    spelling_correction: Option<String>,
    continuation: Option<String>,
    loading: bool,
    loading_more: bool,
    error: Option<String>,
    load_more_error: Option<String>,
    load_seq: u64,
    reload_tick: u64,
    inf_triggered: Option<String>,
    last_fetch: Option<SearchFetchKey>,
    post_comments: HashMap<String, CommentsState>,
}

impl Default for SearchPageState {
    fn default() -> Self {
        Self::new()
    }
}

impl SearchPageState {
    pub fn new() -> Self {
        Self {
            prop_query: String::new(),
            prop_initial_filter: SearchFilter::default(),
            filter: SearchFilter::default(),
            search_region: String::new(),
            last_default_region: String::new(),
            region_initialized: false,
            filters_open: false,
            items: Vec::new(),
            spelling_correction: None,
            continuation: None,
            loading: false,
            loading_more: false,
            error: None,
            load_more_error: None,
            load_seq: 0,
            reload_tick: 0,
            inf_triggered: None,
            last_fetch: None,
            post_comments: HashMap::new(),
        }
    }

    pub fn handle_custom_event(&mut self, ev: &dyn Any, env: &mut UiEnv<'_>) -> bool {
        if let Some(search_ev) = ev.downcast_ref::<SearchEvent>() {
            match search_ev {
                SearchEvent::InitialLoaded {
                    seq,
                    auth_ver,
                    query,
                    filter,
                    region,
                    res,
                } => {
                    if *seq != self.load_seq {
                        return true;
                    }
                    match res {
                        Ok(page) => {
                            let loaded = dedup_and_cap(page.items.clone(), MAX_SEARCH_ITEMS);
                            let hit_cap = loaded.len() >= MAX_SEARCH_ITEMS;
                            let next_cont = if hit_cap {
                                None
                            } else {
                                page.continuation.clone()
                            };
                            if !loaded.is_empty() {
                                env.svc.put_feed_snapshot(
                                    format!("search:{}:{}", query.trim(), region),
                                    FeedSnapshot {
                                        auth_ver: *auth_ver,
                                        selected_tab: format!("{filter:?}"),
                                        active_chip_title: page.spelling_correction.clone(),
                                        selected_chip: None,
                                        home_chips: Vec::new(),
                                        items: loaded.clone(),
                                        continuation: next_cont.clone(),
                                        updated_at: Instant::now(),
                                    },
                                );
                            }
                            self.items = loaded;
                            self.spelling_correction = page.spelling_correction.clone();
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
                SearchEvent::MoreLoaded { seq, auth_ver, res } => {
                    if *seq != self.load_seq {
                        return true;
                    }
                    self.loading_more = false;
                    match res {
                        Ok(page) => {
                            let mut seen: HashSet<String> =
                                self.items.iter().map(item_dedup_key).collect();
                            for it in &page.items {
                                if self.items.len() >= MAX_SEARCH_ITEMS {
                                    break;
                                }
                                if seen.insert(item_dedup_key(it)) {
                                    self.items.push(it.clone());
                                }
                            }
                            let hit_cap = self.items.len() >= MAX_SEARCH_ITEMS;
                            let next_cont = if hit_cap {
                                None
                            } else {
                                page.continuation.clone()
                            };
                            if !self.items.is_empty() {
                                env.svc.put_feed_snapshot(
                                    format!(
                                        "search:{}:{}",
                                        self.prop_query.trim(),
                                        self.search_region
                                    ),
                                    FeedSnapshot {
                                        auth_ver: *auth_ver,
                                        selected_tab: format!("{:?}", self.filter),
                                        active_chip_title: self.spelling_correction.clone(),
                                        selected_chip: None,
                                        home_chips: Vec::new(),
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
            return true;
        }

        for comments in self.post_comments.values_mut() {
            if comments.handle_custom_event(ev, env) {
                return true;
            }
        }
        false
    }

    fn apply_filter(&mut self, next: SearchFilter, env: &mut UiEnv<'_>) {
        self.filter = next;
        self.prop_initial_filter = next;
        let idx = env.nav.index;
        if let Some(Route::Search {
            query: hq,
            filter: hf,
        }) = env.nav.history.get_mut(idx)
            && *hq == self.prop_query
        {
            *hf = next;
        }
    }

    fn sync_and_load_if_needed(
        &mut self,
        query: &str,
        route_filter: &SearchFilter,
        env: &UiEnv<'_>,
    ) {
        let default_region = env.settings.region.clone();
        if !self.region_initialized {
            self.search_region = default_region.clone();
            self.last_default_region = default_region;
            self.region_initialized = true;
        } else if self.last_default_region != default_region {
            if self.search_region == self.last_default_region {
                self.search_region = default_region.clone();
            }
            self.last_default_region = default_region;
        }

        if self.prop_query != query {
            self.prop_query = query.to_string();
        }
        if self.prop_initial_filter != *route_filter {
            self.prop_initial_filter = *route_filter;
            self.filter = *route_filter;
        }

        let auth_ver = env.auth.version;
        let language = env.settings.language.clone();
        let key = SearchFetchKey {
            query: self.prop_query.clone(),
            filter: self.filter,
            region: self.search_region.clone(),
            auth_ver,
            reload_tick: self.reload_tick,
            language,
        };
        if self.last_fetch.as_ref() == Some(&key) {
            return;
        }
        let prev_reload_tick = self.last_fetch.as_ref().map(|k| k.reload_tick);
        self.last_fetch = Some(key);

        let trimmed = self.prop_query.trim().to_string();
        if trimmed.is_empty() {
            self.load_seq = self.load_seq.wrapping_add(1);
            self.items.clear();
            self.spelling_correction = None;
            self.continuation = None;
            self.loading = false;
            self.loading_more = false;
            self.error = None;
            self.load_more_error = None;
            self.inf_triggered = None;
            self.post_comments.clear();
            return;
        }

        let is_explicit_retry = prev_reload_tick.is_some_and(|t| t != self.reload_tick);
        if !is_explicit_retry {
            let snap_key = format!("search:{}:{}", trimmed, self.search_region);
            let filter_key = format!("{:?}", self.filter);
            if let Some(snap) = env
                .svc
                .get_feed_snapshot(&snap_key, auth_ver)
                .filter(|s| !s.items.is_empty() && s.selected_tab == filter_key)
            {
                self.load_seq = self.load_seq.wrapping_add(1);
                self.items = dedup_and_cap(snap.items, MAX_SEARCH_ITEMS);
                self.spelling_correction = snap.active_chip_title;
                self.continuation = snap.continuation;
                self.loading = false;
                self.loading_more = false;
                self.error = None;
                self.load_more_error = None;
                self.inf_triggered = None;
                self.post_comments.clear();
                return;
            }
        }

        self.load_seq = self.load_seq.wrapping_add(1);
        let seq = self.load_seq;
        self.loading = true;
        self.loading_more = false;
        self.error = None;
        self.load_more_error = None;
        self.items.clear();
        self.spelling_correction = None;
        self.continuation = None;
        self.inf_triggered = None;
        self.post_comments.clear();

        let q = self.prop_query.clone();
        let f = self.filter;
        let reg = self.search_region.clone();
        let svc = env.svc.clone();
        svc.rt.clone().spawn(async move {
            let res = svc
                .yt
                .search_in_region(&q, &f, &reg)
                .await
                .map_err(|e| e.to_string());
            svc.emit(AppEvent::Custom(Box::new(SearchEvent::InitialLoaded {
                seq,
                auth_ver,
                query: q,
                filter: f,
                region: reg,
                res,
            })));
        });
    }

    fn start_load_more(&mut self, token: String, env: &UiEnv<'_>) {
        if self.loading_more {
            return;
        }
        let seq = self.load_seq;
        let auth_ver = env.auth.version;
        self.loading_more = true;
        self.load_more_error = None;

        let svc = env.svc.clone();
        svc.rt.clone().spawn(async move {
            let res = svc
                .yt
                .search_continue(&token)
                .await
                .map_err(|e| e.to_string());
            svc.emit(AppEvent::Custom(Box::new(SearchEvent::MoreLoaded {
                seq,
                auth_ver,
                res,
            })));
        });
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        query: &str,
        filter: &SearchFilter,
        cards: &mut CardsState,
        env: &mut UiEnv<'_>,
    ) {
        self.sync_and_load_if_needed(query, filter, env);

        let palette = env.palette;
        let default_region = env.settings.region.clone();
        let mut filter_changed_to: Option<SearchFilter> = None;
        let mut region_changed_to: Option<String> = None;
        let mut trigger_retry = false;
        let mut trigger_more: Option<String> = None;
        let mut nav_correction: Option<String> = None;

        let cur_filter = self.filter;
        let has_non_default = !cur_filter.is_default() || self.search_region != default_region;
        let video_filters_disabled = matches!(cur_filter.kind, 2 | 3);

        ScrollArea::vertical()
            .id_salt("yt_search_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                Frame::NONE
                    .inner_margin(Margin {
                        left: 20,
                        right: 20,
                        top: 14,
                        bottom: 24,
                    })
                    .show(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                            let filters_label = if env.lang() == "vi" {
                                "Bộ lọc"
                            } else {
                                "Filters"
                            };
                            if shared::icon_text_button(
                                ui,
                                Icon::Filter,
                                filters_label,
                                self.filters_open || has_non_default,
                                palette,
                            )
                            .clicked()
                            {
                                self.filters_open = !self.filters_open;
                            }

                            if has_non_default
                                && shared::secondary_button(
                                    ui,
                                    env.tr("Reset filters"),
                                    palette,
                                )
                                .clicked()
                            {
                                filter_changed_to = Some(SearchFilter::default());
                                region_changed_to = Some(default_region.clone());
                            }
                        });

                        if self.filters_open {
                            ui.add_space(10.0);
                            shared::surface_frame(palette).show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.spacing_mut().item_spacing.y = 10.0;

                                let mut next = cur_filter;
                                let mut next_region = self.search_region.clone();

                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing = vec2(8.0, 8.0);

                                    let sort_text = sort_label(next.sort, env);
                                    ComboBox::from_id_salt("yt_search_sort_cb")
                                        .width(175.0)
                                        .selected_text(sort_text)
                                        .show_ui(ui, |ui| {
                                            ui.selectable_value(
                                                &mut next.sort,
                                                0,
                                                env.tr("Sort: Relevance"),
                                            );
                                            ui.selectable_value(
                                                &mut next.sort,
                                                2,
                                                env.tr("Sort: Upload date"),
                                            );
                                            ui.selectable_value(
                                                &mut next.sort,
                                                3,
                                                env.tr("Sort: View count"),
                                            );
                                            ui.selectable_value(
                                                &mut next.sort,
                                                1,
                                                env.tr("Sort: Rating"),
                                            );
                                        });

                                    ui.add_enabled_ui(!video_filters_disabled, |ui| {
                                        let date_text = date_label(next.date, env);
                                        ComboBox::from_id_salt("yt_search_date_cb")
                                            .width(155.0)
                                            .selected_text(date_text)
                                            .show_ui(ui, |ui| {
                                                ui.selectable_value(
                                                    &mut next.date,
                                                    0,
                                                    env.tr("Date: Any time"),
                                                );
                                                ui.selectable_value(
                                                    &mut next.date,
                                                    1,
                                                    env.tr("Last hour"),
                                                );
                                                ui.selectable_value(
                                                    &mut next.date,
                                                    2,
                                                    env.tr("Today"),
                                                );
                                                ui.selectable_value(
                                                    &mut next.date,
                                                    3,
                                                    env.tr("This week"),
                                                );
                                                ui.selectable_value(
                                                    &mut next.date,
                                                    4,
                                                    env.tr("This month"),
                                                );
                                                ui.selectable_value(
                                                    &mut next.date,
                                                    5,
                                                    env.tr("This year"),
                                                );
                                            });
                                    });

                                    let kind_text = kind_label(next.kind, env);
                                    ComboBox::from_id_salt("yt_search_kind_cb")
                                        .width(135.0)
                                        .selected_text(kind_text)
                                        .show_ui(ui, |ui| {
                                            ui.selectable_value(
                                                &mut next.kind,
                                                0,
                                                env.tr("Type: All"),
                                            );
                                            ui.selectable_value(
                                                &mut next.kind,
                                                1,
                                                env.tr("Videos"),
                                            );
                                            ui.selectable_value(
                                                &mut next.kind,
                                                2,
                                                env.tr("Channels"),
                                            );
                                            ui.selectable_value(
                                                &mut next.kind,
                                                3,
                                                env.tr("Playlists"),
                                            );
                                            ui.selectable_value(
                                                &mut next.kind,
                                                4,
                                                env.tr("Movies"),
                                            );
                                        });

                                    ui.add_enabled_ui(!video_filters_disabled, |ui| {
                                        let dur_text = duration_label(next.duration, env);
                                        ComboBox::from_id_salt("yt_search_duration_cb")
                                            .width(145.0)
                                            .selected_text(dur_text)
                                            .show_ui(ui, |ui| {
                                                ui.selectable_value(
                                                    &mut next.duration,
                                                    0,
                                                    env.tr("Duration: Any"),
                                                );
                                                ui.selectable_value(
                                                    &mut next.duration,
                                                    1,
                                                    env.tr("Under 4 min"),
                                                );
                                                ui.selectable_value(
                                                    &mut next.duration,
                                                    3,
                                                    env.tr("4 - 20 min"),
                                                );
                                                ui.selectable_value(
                                                    &mut next.duration,
                                                    2,
                                                    env.tr("Over 20 min"),
                                                );
                                            });
                                    });

                                    let reg_text = region_label(&next_region, env);
                                    ComboBox::from_id_salt("yt_search_region_cb")
                                        .width(205.0)
                                        .selected_text(reg_text)
                                        .show_ui(ui, |ui| {
                                            ui.selectable_value(
                                                &mut next_region,
                                                REGION_ALL.to_string(),
                                                env.tr("Region: All regions"),
                                            );
                                            for &(code, label) in WORLD_REGIONS.iter().skip(1) {
                                                ui.selectable_value(
                                                    &mut next_region,
                                                    code.to_string(),
                                                    format!("{code} — {label}"),
                                                );
                                            }
                                        });
                                });

                                if next.kind != cur_filter.kind && matches!(next.kind, 2 | 3) {
                                    next.date = 0;
                                    next.duration = 0;
                                    next.hd = false;
                                    next.four_k = false;
                                    next.hdr = false;
                                    next.live = false;
                                    next.subtitles = false;
                                    next.creative_commons = false;
                                }

                                if !matches!(next.kind, 2 | 3) {
                                    ui.horizontal_wrapped(|ui| {
                                        ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                                        if shared::pill_chip(ui, "HD", next.hd, palette).clicked() {
                                            next.hd = !next.hd;
                                        }
                                        if shared::pill_chip(ui, "4K", next.four_k, palette)
                                            .clicked()
                                        {
                                            next.four_k = !next.four_k;
                                        }
                                        if shared::pill_chip(ui, env.tr("HDR"), next.hdr, palette)
                                            .clicked()
                                        {
                                            next.hdr = !next.hdr;
                                        }
                                        if shared::pill_chip(
                                            ui,
                                            env.tr("Live"),
                                            next.live,
                                            palette,
                                        )
                                        .clicked()
                                        {
                                            next.live = !next.live;
                                        }
                                        if shared::pill_chip(
                                            ui,
                                            env.tr("Subtitles"),
                                            next.subtitles,
                                            palette,
                                        )
                                        .clicked()
                                        {
                                            next.subtitles = !next.subtitles;
                                        }
                                        if shared::pill_chip(
                                            ui,
                                            env.tr("Creative Commons"),
                                            next.creative_commons,
                                            palette,
                                        )
                                        .clicked()
                                        {
                                            next.creative_commons = !next.creative_commons;
                                        }
                                    });
                                }

                                if next != cur_filter {
                                    filter_changed_to = Some(next);
                                }
                                if next_region != self.search_region {
                                    region_changed_to = Some(next_region);
                                }
                            });
                        }

                        ui.add_space(12.0);

                        if let Some(err) = self.error.clone() {
                            if shared::error_banner(ui, &err, Some(env.tr("Retry")), palette) {
                                trigger_retry = true;
                            }
                            return;
                        }

                        if self.loading {
                            render_skeleton_grid(ui, 8, palette);
                            return;
                        }

                        if let Some(corr) = self.spelling_correction.clone() {
                            shared::card_frame(palette).show(ui, |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing.x = 6.0;
                                    ui.label(
                                        RichText::new(env.tr("Showing results for"))
                                            .size(13.0)
                                            .color(palette.text_secondary),
                                    );
                                    let link = ui
                                        .add(
                                            egui::Label::new(
                                                RichText::new(&corr)
                                                    .size(13.5)
                                                    .strong()
                                                    .color(palette.accent_blue),
                                            )
                                            .sense(Sense::click()),
                                        )
                                        .on_hover_cursor(CursorIcon::PointingHand);
                                    if link.clicked() {
                                        nav_correction = Some(corr);
                                    }
                                });
                            });
                            ui.add_space(12.0);
                        }

                        let mut runs: Vec<ResultRun> = Vec::new();
                        let mut visible_count = 0usize;
                        for it in &self.items {
                            match it {
                                Item::Video(v) if is_filtered(v, env.settings) => continue,
                                Item::Video(v) if v.is_short => {
                                    visible_count += 1;
                                    if let Some(ResultRun::Shorts(list)) = runs.last_mut() {
                                        list.push(v.clone());
                                    } else {
                                        runs.push(ResultRun::Shorts(vec![v.clone()]));
                                    }
                                }
                                Item::Video(_) | Item::Playlist(_) => {
                                    visible_count += 1;
                                    if let Some(ResultRun::Grid(list)) = runs.last_mut() {
                                        list.push(it.clone());
                                    } else {
                                        runs.push(ResultRun::Grid(vec![it.clone()]));
                                    }
                                }
                                Item::Channel(c) => {
                                    visible_count += 1;
                                    if let Some(ResultRun::Channels(list)) = runs.last_mut() {
                                        list.push(c.clone());
                                    } else {
                                        runs.push(ResultRun::Channels(vec![c.clone()]));
                                    }
                                }
                                Item::Post(p) => {
                                    visible_count += 1;
                                    if let Some(ResultRun::Posts(list)) = runs.last_mut() {
                                        list.push(p.clone());
                                    } else {
                                        runs.push(ResultRun::Posts(vec![p.clone()]));
                                    }
                                }
                            }
                        }

                        if visible_count == 0 {
                            if !self.items.is_empty() && env.settings.hide_shorts {
                                shared::empty_state(
                                    ui,
                                    Icon::Shorts,
                                    env.tr("All loaded video results are Shorts (hidden by your Hide Shorts setting)."),
                                    None,
                                    palette,
                                );
                            } else {
                                shared::empty_state(
                                    ui,
                                    Icon::Search,
                                    env.tr("No matching results."),
                                    None,
                                    palette,
                                );
                            }
                        } else {
                            let avail_w = ui.available_width().max(GRID_MIN_CARD_W);
                            for (ridx, run) in runs.into_iter().enumerate() {
                                ui.push_id(("search_run", ridx), |ui| match run {
                                    ResultRun::Channels(chans) => {
                                        for c in chans {
                                            ui.push_id(("ch", &c.id), |ui| {
                                                cards.channel_card(ui, &c, env);
                                            });
                                            ui.add_space(10.0);
                                        }
                                        ui.add_space(4.0);
                                    }
                                    ResultRun::Grid(grid_items) => {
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

                                        for (row_idx, row) in grid_items.chunks(cols).enumerate() {
                                            ui.push_id(("grid_row", row_idx), |ui| {
                                                ui.horizontal_top(|ui| {
                                                    ui.spacing_mut().item_spacing.x = GRID_GAP;
                                                    for item in row {
                                                        match item {
                                                            Item::Video(v) => {
                                                                ui.push_id(("v", &v.id), |ui| {
                                                                    cards.video_card(
                                                                        ui, v, card_w, env,
                                                                    );
                                                                });
                                                            }
                                                            Item::Playlist(p) => {
                                                                ui.push_id(("p", &p.id), |ui| {
                                                                    cards.playlist_card(
                                                                        ui, p, card_w, env,
                                                                    );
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
                                    ResultRun::Shorts(shorts) => {
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = 8.0;
                                            let (icon_rect, _) = ui.allocate_exact_size(
                                                Vec2::splat(19.0),
                                                Sense::hover(),
                                            );
                                            draw_icon(
                                                ui.painter(),
                                                icon_rect,
                                                Icon::Shorts,
                                                palette.accent_red,
                                            );
                                            ui.label(
                                                RichText::new(env.tr("Shorts"))
                                                    .size(16.0)
                                                    .strong()
                                                    .color(palette.text_primary),
                                            );
                                        });
                                        ui.add_space(8.0);

                                        let short_cols = (((avail_w + SHORTS_GAP)
                                            / (SHORTS_MIN_CARD_W + SHORTS_GAP))
                                            .floor()
                                            as usize)
                                            .clamp(2, 8);
                                        let short_w = ((avail_w
                                            - SHORTS_GAP * short_cols.saturating_sub(1) as f32)
                                            / short_cols as f32)
                                            .floor()
                                            .clamp(135.0, 210.0);

                                        for (row_idx, row) in
                                            shorts.chunks(short_cols).enumerate()
                                        {
                                            ui.push_id(("shorts_row", row_idx), |ui| {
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
                                    ResultRun::Posts(posts) => {
                                        let post_w = avail_w.min(720.0);
                                        ui.allocate_ui_with_layout(
                                            vec2(post_w, 0.0),
                                            egui::Layout::top_down(egui::Align::LEFT),
                                            |ui| {
                                                ui.set_width(post_w);
                                                for post in posts {
                                                    let post_id = post.id.clone();
                                                    let comments_token =
                                                        post.comments_token.clone();
                                                    let comments_map = &mut self.post_comments;
                                                    ui.push_id(("post", &post.id), |ui| {
                                                        cards.post_card(ui, &post, env, |ui, env| {
                                                            let cs = comments_map
                                                                .entry(post_id.clone())
                                                                .or_default();
                                                            let owner_key =
                                                                format!("post:{post_id}");
                                                            cs.sync_source(
                                                                &owner_key,
                                                                comments_token.as_deref(),
                                                                true,
                                                                env,
                                                            );
                                                            cs.show(ui, None, env);
                                                        });
                                                    });
                                                    ui.add_space(12.0);
                                                }
                                            },
                                        );
                                        ui.add_space(4.0);
                                    }
                                });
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
                                && self.items.len() < MAX_SEARCH_ITEMS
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

        if let Some(next_filter) = filter_changed_to {
            self.apply_filter(next_filter, env);
        }
        if let Some(next_region) = region_changed_to {
            self.search_region = next_region;
        }
        if trigger_retry {
            env.svc.clear_feed_snapshots();
            self.reload_tick = self.reload_tick.wrapping_add(1);
        }
        if let Some(corr) = nav_correction {
            let f = self.filter;
            env.navigate(Route::Search {
                query: corr,
                filter: f,
            });
            return;
        }

        let effective_filter = self.filter;
        self.sync_and_load_if_needed(query, &effective_filter, env);

        if let Some(tok) = trigger_more {
            self.start_load_more(tok, env);
        }
    }
}

fn sort_label(sort: u8, env: &UiEnv<'_>) -> &'static str {
    match sort {
        2 => env.tr("Sort: Upload date"),
        3 => env.tr("Sort: View count"),
        1 => env.tr("Sort: Rating"),
        _ => env.tr("Sort: Relevance"),
    }
}

fn date_label(date: u8, env: &UiEnv<'_>) -> &'static str {
    match date {
        1 => env.tr("Last hour"),
        2 => env.tr("Today"),
        3 => env.tr("This week"),
        4 => env.tr("This month"),
        5 => env.tr("This year"),
        _ => env.tr("Date: Any time"),
    }
}

fn kind_label(kind: u8, env: &UiEnv<'_>) -> &'static str {
    match kind {
        1 => env.tr("Videos"),
        2 => env.tr("Channels"),
        3 => env.tr("Playlists"),
        4 => env.tr("Movies"),
        _ => env.tr("Type: All"),
    }
}

fn duration_label(duration: u8, env: &UiEnv<'_>) -> &'static str {
    match duration {
        1 => env.tr("Under 4 min"),
        3 => env.tr("4 - 20 min"),
        2 => env.tr("Over 20 min"),
        _ => env.tr("Duration: Any"),
    }
}

fn region_label(region: &str, env: &UiEnv<'_>) -> String {
    if region == REGION_ALL {
        return env.tr("Region: All regions").to_string();
    }
    if let Some(&(code, label)) = WORLD_REGIONS.iter().skip(1).find(|&&(c, _)| c == region) {
        return format!("{code} — {label}");
    }
    region.to_string()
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
