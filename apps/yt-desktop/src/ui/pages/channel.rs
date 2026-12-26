use crate::i18n::tr;
use crate::icons::{Icon, draw_icon, icon_button};
use crate::state::{AppEvent, Route};
use crate::theme::Palette;
use crate::ui::cards::CardsState;
use crate::ui::comments::CommentsState;
use crate::ui::shared::{self, RichTextAction, UiEnv};
use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, CursorIcon, FontId, Frame, Id, Key, Layout, Margin,
    Modifiers, Order, Rect, RichText, ScrollArea, Sense, Stroke, StrokeKind, TextEdit, Vec2,
    load::SizedTexture, pos2, vec2,
};
use std::any::Any;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};
use yt_core::{
    ChannelItem, ChannelNotificationPref, ChannelPage as ChannelData, ChannelSortChip, Item, Page,
    PostItem, VideoItem,
};
use yt_store::is_filtered;

const MAX_CHANNEL_ITEMS: usize = 240;
const BANNER_HEIGHT: f32 = 160.0;
const AVATAR_DIAMETER: f32 = 72.0;

fn item_dedup_key(it: &Item) -> String {
    match it {
        Item::Video(v) => format!("v:{}", v.id),
        Item::Playlist(p) => format!("p:{}", p.id),
        Item::Channel(c) => format!("c:{}", c.id),
        Item::Post(post) => format!("post:{}", post.id),
    }
}

fn clamp_description_preview(desc: &str) -> String {
    let mut lines = desc.lines();
    let first = lines.next().unwrap_or("");
    let second = lines.next();
    let combined = match second {
        Some(s) if !s.trim().is_empty() => format!("{first}\n{s}"),
        _ => first.to_string(),
    };
    if combined.chars().count() > 160 {
        let mut out: String = combined.chars().take(157).collect();
        out.push_str("...");
        out
    } else if lines.next().is_some() {
        format!("{combined}...")
    } else {
        combined
    }
}

enum ChannelEvent {
    ChannelLoaded {
        seq: u64,
        res: Result<Box<ChannelData>, String>,
    },
    SearchLoaded {
        seq: u64,
        res: Result<Page, String>,
    },
    SortLoaded {
        seq: u64,
        res: Result<Page, String>,
    },
    MoreLoaded {
        seq: u64,
        res: Result<Page, String>,
    },
    SubscribeDone {
        seq: u64,
        auth_gen: u64,
        info: ChannelItem,
        prev: bool,
        next: bool,
        refreshed: Option<Box<ChannelData>>,
        res: Result<(), String>,
    },
    NotifPrefDone {
        auth_gen: u64,
        prev: Option<ChannelNotificationPref>,
        res: Result<(), String>,
    },
}

enum ChannelAction {
    RetryInitial,
    RetryTab,
    SelectTab(Option<String>),
    SelectSort {
        title: String,
        token: String,
    },
    SubmitSearch(String),
    ClearSearch,
    ToggleSubscribe(ChannelItem),
    SelectNotifPref {
        pref: ChannelNotificationPref,
        params: String,
    },
    PlayAll(Vec<VideoItem>),
    ShuffleAll(Vec<VideoItem>),
    LoadMore(String),
}

pub struct ChannelPageState {
    loaded_channel_id: String,
    synced_auth_ver: u64,
    active_params: Option<String>,
    search_draft: String,
    active_search: Option<String>,

    channel_data: Option<ChannelData>,
    sort_chips: Vec<ChannelSortChip>,
    active_sort_title: Option<String>,
    active_sort_token: Option<String>,
    items: Vec<Item>,
    continuation: Option<String>,

    loading: bool,
    loading_more: bool,
    error: Option<String>,
    load_more_error: Option<String>,
    action_err: Option<String>,

    subscribed: bool,
    sub_busy: bool,
    notif_pref: Option<ChannelNotificationPref>,
    notif_busy: bool,
    desc_expanded: bool,

    show_about_modal: bool,
    show_bell_popover: bool,
    bell_popover_opened_this_frame: bool,
    bell_anchor_rect: Rect,
    copied_until: Option<Instant>,

    load_seq: u64,
    inf_triggered: Option<String>,
    post_comments: HashMap<String, CommentsState>,
}

impl Default for ChannelPageState {
    fn default() -> Self {
        Self::new()
    }
}

impl ChannelPageState {
    pub fn new() -> Self {
        Self {
            loaded_channel_id: String::new(),
            synced_auth_ver: u64::MAX,
            active_params: None,
            search_draft: String::new(),
            active_search: None,
            channel_data: None,
            sort_chips: Vec::new(),
            active_sort_title: None,
            active_sort_token: None,
            items: Vec::new(),
            continuation: None,
            loading: false,
            loading_more: false,
            error: None,
            load_more_error: None,
            action_err: None,
            subscribed: false,
            sub_busy: false,
            notif_pref: None,
            notif_busy: false,
            desc_expanded: false,
            show_about_modal: false,
            show_bell_popover: false,
            bell_popover_opened_this_frame: false,
            bell_anchor_rect: Rect::NOTHING,
            copied_until: None,
            load_seq: 0,
            inf_triggered: None,
            post_comments: HashMap::new(),
        }
    }

    pub fn dismiss_popovers(&mut self) -> bool {
        let had = self.show_about_modal || self.show_bell_popover;
        self.show_about_modal = false;
        self.show_bell_popover = false;
        self.bell_popover_opened_this_frame = false;
        had
    }

    pub fn handle_custom_event(&mut self, ev: &dyn Any, env: &mut UiEnv<'_>) -> bool {
        for comments in self.post_comments.values_mut() {
            if comments.handle_custom_event(ev, env) {
                return true;
            }
        }

        let Some(ch_ev) = ev.downcast_ref::<ChannelEvent>() else {
            return false;
        };

        match ch_ev {
            ChannelEvent::ChannelLoaded { seq, res } => {
                if *seq != self.load_seq {
                    return true;
                }
                self.loading = false;
                self.loading_more = false;
                match res {
                    Ok(ch) => {
                        if env.auth.signed_in {
                            self.subscribed = ch.is_subscribed;
                            env.auth
                                .set_channel_subscribed(ch.info.clone(), ch.is_subscribed);
                        } else {
                            self.subscribed = false;
                        }
                        self.notif_pref = ch.notification_pref;
                        self.sort_chips = ch.sort_chips.clone();
                        self.active_sort_title = ch
                            .sort_chips
                            .iter()
                            .find(|s| s.selected)
                            .map(|s| s.title.clone());
                        let mut loaded = ch.page.items.clone();
                        let hit_cap = loaded.len() >= MAX_CHANNEL_ITEMS;
                        loaded.truncate(MAX_CHANNEL_ITEMS);
                        self.items = loaded;
                        self.continuation = if hit_cap {
                            None
                        } else {
                            ch.page.continuation.clone()
                        };
                        self.channel_data = Some(ch.as_ref().clone());
                        self.error = None;
                    }
                    Err(err) => {
                        self.error = Some(err.clone());
                    }
                }
            }
            ChannelEvent::SearchLoaded { seq, res } | ChannelEvent::SortLoaded { seq, res } => {
                if *seq != self.load_seq {
                    return true;
                }
                self.loading = false;
                self.loading_more = false;
                match res {
                    Ok(page) => {
                        let mut items = page.items.clone();
                        if let Some(ch) = self.channel_data.as_ref() {
                            yt_core::backfill_items_channel_meta(&mut items, &ch.info);
                        }
                        let hit_cap = items.len() >= MAX_CHANNEL_ITEMS;
                        items.truncate(MAX_CHANNEL_ITEMS);
                        self.items = items;
                        self.continuation = if hit_cap {
                            None
                        } else {
                            page.continuation.clone()
                        };
                        self.error = None;
                    }
                    Err(err) => {
                        self.error = Some(err.clone());
                    }
                }
            }
            ChannelEvent::MoreLoaded { seq, res } => {
                if *seq != self.load_seq {
                    return true;
                }
                self.loading_more = false;
                match res {
                    Ok(page) => {
                        let mut incoming = page.items.clone();
                        if let Some(ch) = self.channel_data.as_ref() {
                            yt_core::backfill_items_channel_meta(&mut incoming, &ch.info);
                        }
                        let mut seen: HashSet<String> =
                            self.items.iter().map(item_dedup_key).collect();
                        for it in incoming {
                            if self.items.len() >= MAX_CHANNEL_ITEMS {
                                break;
                            }
                            if seen.insert(item_dedup_key(&it)) {
                                self.items.push(it);
                            }
                        }
                        let hit_cap = self.items.len() >= MAX_CHANNEL_ITEMS;
                        self.continuation = if hit_cap {
                            None
                        } else {
                            page.continuation.clone()
                        };
                        self.load_more_error = None;
                    }
                    Err(err) => {
                        self.load_more_error = Some(err.clone());
                    }
                }
            }
            ChannelEvent::SubscribeDone {
                seq,
                auth_gen,
                info,
                prev,
                next,
                refreshed,
                res,
            } => {
                self.sub_busy = false;
                match res {
                    Ok(()) => {
                        if *next
                            && env.svc.yt.auth_generation() == *auth_gen
                            && *seq == self.load_seq
                            && let Some(fresh) = refreshed
                        {
                            self.notif_pref = fresh.notification_pref;
                            if let Some(cur_ch) = self.channel_data.as_mut() {
                                cur_ch.is_subscribed = true;
                                cur_ch.notification_pref = fresh.notification_pref;
                                cur_ch.notification_pref_all_params =
                                    fresh.notification_pref_all_params.clone();
                                cur_ch.notification_pref_personalized_params =
                                    fresh.notification_pref_personalized_params.clone();
                                cur_ch.notification_pref_none_params =
                                    fresh.notification_pref_none_params.clone();
                            }
                        }
                    }
                    Err(err) => {
                        if env.svc.yt.auth_generation() == *auth_gen {
                            self.subscribed = *prev;
                            env.auth.set_channel_subscribed(info.clone(), *prev);
                            env.nav.bump_subs();
                            self.action_err = Some(err.clone());
                            env.toast_err(err.clone());
                        }
                    }
                }
            }
            ChannelEvent::NotifPrefDone {
                auth_gen,
                prev,
                res,
            } => {
                self.notif_busy = false;
                if let Err(err) = res
                    && env.svc.yt.auth_generation() == *auth_gen
                {
                    self.notif_pref = *prev;
                    self.action_err = Some(err.clone());
                    env.toast_err(err.clone());
                }
            }
        }

        true
    }

    fn reset_for_channel(&mut self, channel_id: &str, env: &UiEnv<'_>) {
        self.loaded_channel_id = channel_id.to_string();
        self.synced_auth_ver = env.auth.version;
        self.active_params = None;
        self.search_draft.clear();
        self.active_search = None;
        self.channel_data = None;
        self.sort_chips.clear();
        self.active_sort_title = None;
        self.active_sort_token = None;
        self.items.clear();
        self.continuation = None;
        self.loading = true;
        self.loading_more = false;
        self.error = None;
        self.load_more_error = None;
        self.action_err = None;
        self.subscribed = env.auth.signed_in && env.auth.is_channel_subscribed(channel_id);
        self.sub_busy = false;
        self.notif_pref = None;
        self.notif_busy = false;
        self.desc_expanded = false;
        self.show_about_modal = false;
        self.show_bell_popover = false;
        self.bell_popover_opened_this_frame = false;
        self.copied_until = None;
        self.inf_triggered = None;
        self.post_comments.clear();
    }

    fn start_load_channel(&mut self, env: &UiEnv<'_>) {
        let seq = self.load_seq.wrapping_add(1);
        self.load_seq = seq;
        self.loading = true;
        self.loading_more = false;
        self.error = None;
        self.load_more_error = None;
        self.inf_triggered = None;
        self.active_sort_title = None;
        self.active_sort_token = None;
        self.show_bell_popover = false;

        let svc = env.svc.clone();
        let cid = self.loaded_channel_id.clone();
        let params = self.active_params.clone();
        svc.rt.clone().spawn(async move {
            let res = svc
                .yt
                .channel(&cid, params.as_deref())
                .await
                .map(Box::new)
                .map_err(|e| e.to_string());
            svc.emit(AppEvent::Custom(Box::new(ChannelEvent::ChannelLoaded {
                seq,
                res,
            })));
        });
    }

    fn start_channel_search(&mut self, query: String, env: &UiEnv<'_>) {
        let seq = self.load_seq.wrapping_add(1);
        self.load_seq = seq;
        self.active_search = Some(query.clone());
        self.sort_chips.clear();
        self.active_sort_title = None;
        self.active_sort_token = None;
        self.loading = true;
        self.loading_more = false;
        self.error = None;
        self.load_more_error = None;
        self.inf_triggered = None;
        self.show_bell_popover = false;

        let svc = env.svc.clone();
        let cid = self.loaded_channel_id.clone();
        svc.rt.clone().spawn(async move {
            let res = svc
                .yt
                .channel_search(&cid, &query)
                .await
                .map_err(|e| e.to_string());
            svc.emit(AppEvent::Custom(Box::new(ChannelEvent::SearchLoaded {
                seq,
                res,
            })));
        });
    }

    fn start_channel_sort(&mut self, title: String, token: String, env: &UiEnv<'_>) {
        if token.trim().is_empty() {
            self.active_search = None;
            self.active_sort_token = None;
            self.active_sort_title = Some(title);
            self.start_load_channel(env);
            return;
        }
        let seq = self.load_seq.wrapping_add(1);
        self.load_seq = seq;
        self.active_sort_title = Some(title);
        self.active_sort_token = Some(token.clone());
        self.loading = true;
        self.loading_more = false;
        self.error = None;
        self.load_more_error = None;
        self.inf_triggered = None;

        let svc = env.svc.clone();
        svc.rt.clone().spawn(async move {
            let res = svc.yt.channel_sort(&token).await.map_err(|e| e.to_string());
            svc.emit(AppEvent::Custom(Box::new(ChannelEvent::SortLoaded {
                seq,
                res,
            })));
        });
    }

    fn start_load_more(&mut self, token: String, env: &UiEnv<'_>) {
        if self.loading_more {
            return;
        }
        let seq = self.load_seq;
        self.loading_more = true;
        self.load_more_error = None;
        self.inf_triggered = Some(token.clone());

        let svc = env.svc.clone();
        svc.rt.clone().spawn(async move {
            let res = svc
                .yt
                .browse_continue(&token)
                .await
                .map_err(|e| e.to_string());
            svc.emit(AppEvent::Custom(Box::new(ChannelEvent::MoreLoaded {
                seq,
                res,
            })));
        });
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        channel_id: &str,
        cards: &mut CardsState,
        env: &mut UiEnv<'_>,
    ) {
        if self.loaded_channel_id != channel_id {
            self.reset_for_channel(channel_id, env);
            self.start_load_channel(env);
        } else if self.synced_auth_ver != env.auth.version {
            self.synced_auth_ver = env.auth.version;
            self.show_bell_popover = false;
            if let Some(q) = self.active_search.clone() {
                self.start_channel_search(q, env);
            } else {
                self.start_load_channel(env);
            }
        }

        if let Some(until) = self.copied_until {
            if Instant::now() >= until {
                self.copied_until = None;
            } else {
                ui.ctx().request_repaint_after(Duration::from_millis(120));
            }
        }

        let palette = env.palette;
        let lang = env.lang().to_string();
        let mut actions: Vec<ChannelAction> = Vec::new();
        let mut rich_actions: Vec<RichTextAction> = Vec::new();

        ScrollArea::vertical()
            .id_salt(("yt_channel_scroll", &self.loaded_channel_id))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                Frame::new()
                    .inner_margin(Margin::symmetric(20, 16))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());

                        if let Some(err) = self.error.clone()
                            && self.channel_data.is_none()
                        {
                            if shared::error_banner(ui, &err, Some(tr(&lang, "Retry")), palette) {
                                actions.push(ChannelAction::RetryInitial);
                            }
                            return;
                        }

                        if self.loading && self.channel_data.is_none() {
                            shared::loading_spinner(ui, tr(&lang, "Loading..."), palette);
                            return;
                        }

                        let Some(ch) = self.channel_data.clone() else {
                            shared::empty_state(
                                ui,
                                Icon::Info,
                                tr(&lang, "Channel unavailable."),
                                None,
                                palette,
                            );
                            return;
                        };

                        self.render_banner(ui, &ch, env, palette);
                        self.render_header(
                            ui,
                            &ch,
                            &lang,
                            env,
                            palette,
                            &mut actions,
                            &mut rich_actions,
                        );

                        if let Some(err) = self.action_err.clone() {
                            ui.add_space(10.0);
                            shared::error_banner(ui, &err, None, palette);
                        }

                        ui.add_space(14.0);
                        self.render_tabs_and_search(ui, &ch, &lang, palette, &mut actions);
                        ui.add_space(12.0);

                        if let Some(err) = self.error.clone() {
                            if shared::error_banner(ui, &err, Some(tr(&lang, "Retry")), palette) {
                                actions.push(ChannelAction::RetryTab);
                            }
                        } else if self.loading {
                            shared::loading_spinner(ui, tr(&lang, "Loading..."), palette);
                        } else {
                            self.render_body(ui, &ch, &lang, cards, env, palette, &mut actions);
                        }
                    });
            });

        if let Some(ch) = self.channel_data.clone() {
            if self.show_bell_popover {
                self.render_bell_popover(ui.ctx(), &ch, &lang, palette, &mut actions);
            }
            if self.show_about_modal {
                self.render_about_modal(ui.ctx(), &ch, &lang, env, palette, &mut rich_actions);
            }
        }

        for act in rich_actions {
            env.handle_rich_action(act);
        }

        for action in actions {
            self.apply_action(action, env);
        }
    }

    fn render_banner(
        &self,
        ui: &mut egui::Ui,
        ch: &ChannelData,
        env: &UiEnv<'_>,
        palette: Palette,
    ) {
        let Some(banner_url) = ch.banner.as_deref().filter(|s| !s.trim().is_empty()) else {
            return;
        };
        let avail_w = ui.available_width().max(240.0);
        let (rect, _) = ui.allocate_exact_size(vec2(avail_w, BANNER_HEIGHT), Sense::hover());
        if ui.is_rect_visible(rect) {
            let radius = CornerRadius::same(12);
            ui.painter().rect_filled(rect, radius, palette.bg_card);
            let px_w = (avail_w * ui.ctx().pixels_per_point()).ceil() as u32;
            if let Some(tex) = env.images.get_or_load(ui.ctx(), banner_url, px_w) {
                egui::Image::from_texture(SizedTexture::new(tex, rect.size()))
                    .corner_radius(radius)
                    .paint_at(ui, rect);
            }
            ui.painter().rect_stroke(
                rect,
                radius,
                Stroke::new(1.0, palette.border),
                StrokeKind::Inside,
            );
        }
        ui.add_space(14.0);
    }

    #[allow(clippy::too_many_arguments)]
    fn render_header(
        &mut self,
        ui: &mut egui::Ui,
        ch: &ChannelData,
        lang: &str,
        env: &UiEnv<'_>,
        palette: Palette,
        actions: &mut Vec<ChannelAction>,
        rich_actions: &mut Vec<RichTextAction>,
    ) {
        let meta_line = build_channel_meta(&ch.info);
        let has_notif_params = ch.notification_pref_all_params.is_some()
            || ch.notification_pref_personalized_params.is_some()
            || ch.notification_pref_none_params.is_some();

        shared::surface_frame(palette).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(14.0, 10.0);

                shared::draw_avatar(
                    ui,
                    ch.info.avatar.as_deref(),
                    &ch.info.name,
                    AVATAR_DIAMETER,
                    env.images,
                    palette,
                );

                let avail_w = ui.available_width();
                let info_w = (avail_w - 280.0).clamp(240.0, 680.0);
                ui.allocate_ui_with_layout(
                    vec2(info_w, 0.0),
                    Layout::top_down(Align::LEFT),
                    |ui| {
                        ui.set_width(info_w);
                        ui.spacing_mut().item_spacing.y = 4.0;

                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            ui.label(
                                RichText::new(&ch.info.name)
                                    .size(22.0)
                                    .strong()
                                    .color(palette.text_primary),
                            );
                            if ch.info.is_verified {
                                let (v_rect, v_resp) =
                                    ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                                draw_icon(ui.painter(), v_rect, Icon::Verified, palette.text_muted);
                                v_resp.on_hover_text(tr(lang, "Verified"));
                            }
                        });

                        if !meta_line.is_empty() {
                            ui.label(
                                RichText::new(&meta_line)
                                    .size(13.0)
                                    .color(palette.text_secondary),
                            );
                        }

                        if let Some(desc) = ch
                            .info
                            .description
                            .as_deref()
                            .filter(|d| !d.trim().is_empty())
                        {
                            let needs_toggle = desc.chars().count() > 110 || desc.contains('\n');
                            ui.add_space(2.0);
                            if self.desc_expanded || !needs_toggle {
                                shared::render_rich_text(
                                    ui,
                                    desc,
                                    None,
                                    false,
                                    palette,
                                    rich_actions,
                                );
                            } else {
                                let preview = clamp_description_preview(desc);
                                shared::render_rich_text(
                                    ui,
                                    &preview,
                                    None,
                                    false,
                                    palette,
                                    rich_actions,
                                );
                            }
                            if needs_toggle {
                                let toggle_lbl = if self.desc_expanded {
                                    tr(lang, "Less")
                                } else {
                                    tr(lang, "More")
                                };
                                let resp = ui
                                    .add(
                                        egui::Label::new(
                                            RichText::new(toggle_lbl)
                                                .size(12.5)
                                                .strong()
                                                .color(palette.text_primary),
                                        )
                                        .sense(Sense::click()),
                                    )
                                    .on_hover_cursor(CursorIcon::PointingHand);
                                if resp.clicked() {
                                    self.desc_expanded = !self.desc_expanded;
                                }
                            }
                        }
                    },
                );

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;

                    if self.subscribed && env.auth.has_web && has_notif_params {
                        let pref_label = match self.notif_pref {
                            Some(ChannelNotificationPref::All) => tr(lang, "All"),
                            Some(ChannelNotificationPref::Personalized) => tr(lang, "Personalized"),
                            Some(ChannelNotificationPref::None) => tr(lang, "None"),
                            None => tr(lang, "Notifications"),
                        };
                        let bell_resp = ui
                            .add_enabled_ui(!self.notif_busy, |ui| {
                                bell_dropdown_button(
                                    ui,
                                    pref_label,
                                    self.show_bell_popover,
                                    palette,
                                )
                            })
                            .inner
                            .on_hover_text(tr(lang, "Notifications"));
                        if bell_resp.clicked() {
                            self.show_bell_popover = !self.show_bell_popover;
                            if self.show_bell_popover {
                                self.bell_anchor_rect = bell_resp.rect;
                                self.bell_popover_opened_this_frame = true;
                            }
                        }
                    }

                    let sub_lbl = if self.subscribed {
                        tr(lang, "Subscribed")
                    } else {
                        tr(lang, "Subscribe")
                    };
                    let sub_clicked = ui
                        .add_enabled_ui(!self.sub_busy, |ui| {
                            if self.subscribed {
                                shared::secondary_button(ui, sub_lbl, palette).clicked()
                            } else {
                                shared::primary_button(ui, sub_lbl, palette).clicked()
                            }
                        })
                        .inner;
                    if sub_clicked {
                        actions.push(ChannelAction::ToggleSubscribe(ch.info.clone()));
                    }

                    if shared::icon_text_button(ui, Icon::Info, tr(lang, "About"), false, palette)
                        .clicked()
                    {
                        self.copied_until = None;
                        self.show_about_modal = true;
                        self.show_bell_popover = false;
                    }
                });
            });
        });
    }

    fn render_tabs_and_search(
        &mut self,
        ui: &mut egui::Ui,
        ch: &ChannelData,
        lang: &str,
        palette: Palette,
        actions: &mut Vec<ChannelAction>,
    ) {
        if !ch.tabs.is_empty() {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 8.0);

                for (idx, tab) in ch.tabs.iter().enumerate() {
                    let active = self.active_search.is_none()
                        && match (&self.active_params, &tab.params) {
                            (Some(sel), Some(tp)) => sel == tp,
                            (None, _) => tab.selected,
                            _ => false,
                        };
                    ui.push_id(("ch_tab", idx), |ui| {
                        if shared::pill_chip(ui, &tab.title, active, palette).clicked() {
                            actions.push(ChannelAction::SelectTab(tab.params.clone()));
                        }
                    });
                }
            });
            ui.add_space(10.0);
        }

        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(8.0, 6.0);

            if self.active_search.is_none() {
                for (idx, chip) in self.sort_chips.iter().enumerate() {
                    let active = match &self.active_sort_title {
                        Some(sel) => sel == &chip.title,
                        None => chip.selected,
                    };
                    ui.push_id(("ch_sort", idx), |ui| {
                        if shared::pill_chip(ui, &chip.title, active, palette).clicked() {
                            actions.push(ChannelAction::SelectSort {
                                title: chip.title.clone(),
                                token: chip.token.clone(),
                            });
                        }
                    });
                }
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;

                if (self.active_search.is_some() || !self.search_draft.is_empty())
                    && shared::secondary_button(ui, tr(lang, "Clear"), palette).clicked()
                {
                    actions.push(ChannelAction::ClearSearch);
                }

                let can_search = !self.search_draft.trim().is_empty();
                let search_clicked = ui
                    .add_enabled_ui(can_search, |ui| {
                        shared::icon_text_button(
                            ui,
                            Icon::Search,
                            tr(lang, "Search"),
                            false,
                            palette,
                        )
                        .clicked()
                    })
                    .inner;

                let input_resp = ui.add(
                    TextEdit::singleline(&mut self.search_draft)
                        .desired_width(210.0)
                        .hint_text(tr(lang, "Search channel...")),
                );
                let enter_pressed =
                    input_resp.lost_focus() && ui.ctx().input(|i| i.key_pressed(Key::Enter));

                if (search_clicked || enter_pressed) && can_search {
                    let q = self.search_draft.trim().to_string();
                    actions.push(ChannelAction::SubmitSearch(q));
                }
            });
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn render_body(
        &mut self,
        ui: &mut egui::Ui,
        ch: &ChannelData,
        lang: &str,
        cards: &mut CardsState,
        env: &mut UiEnv<'_>,
        palette: Palette,
        actions: &mut Vec<ChannelAction>,
    ) {
        let is_default_tab = self.active_params.is_none()
            || ch
                .tabs
                .first()
                .is_some_and(|t| t.params == self.active_params && t.selected);
        let is_shorts_tab = self.active_search.is_none()
            && (ch.tabs.iter().any(|tab| {
                let is_active = match (&self.active_params, &tab.params) {
                    (Some(sel), Some(tp)) => sel == tp,
                    (None, _) => tab.selected,
                    _ => false,
                };
                if !is_active {
                    return false;
                }
                let by_params = tab
                    .params
                    .as_deref()
                    .is_some_and(|p| p.starts_with("EgZzaG9ydH"));
                let low = tab.title.to_ascii_lowercase();
                let by_title = low.contains("short")
                    || low.contains("ngắn")
                    || tab.title.contains("ショート")
                    || tab.title.contains("쇼츠")
                    || tab.title.contains("短视频")
                    || low.contains("cortos");
                by_params || by_title
            }) || (!is_default_tab
                && !self.items.is_empty()
                && self
                    .items
                    .iter()
                    .all(|it| matches!(it, Item::Video(v) if v.is_short))));

        let show_shelves = self.active_search.is_none() && is_default_tab && !ch.shelves.is_empty();

        let visible_shelves: Vec<(String, Vec<Item>)> = if show_shelves {
            ch.shelves
                .iter()
                .filter_map(|shelf| {
                    let filtered: Vec<Item> = shelf
                        .items
                        .iter()
                        .filter(|it| match it {
                            Item::Video(v) => !is_filtered(v, env.settings),
                            _ => true,
                        })
                        .cloned()
                        .collect();
                    (!filtered.is_empty()).then_some((shelf.title.clone(), filtered))
                })
                .collect()
        } else {
            Vec::new()
        };

        let shorts_items: Vec<VideoItem> = if is_shorts_tab {
            self.items
                .iter()
                .filter_map(|it| match it {
                    Item::Video(v) => Some(v.clone()),
                    _ => None,
                })
                .collect()
        } else {
            Vec::new()
        };

        let grid_items: Vec<Item> = if is_shorts_tab {
            self.items
                .iter()
                .filter(|it| matches!(it, Item::Playlist(_)))
                .cloned()
                .collect()
        } else {
            self.items
                .iter()
                .filter(|it| match it {
                    Item::Video(v) => !is_filtered(v, env.settings),
                    Item::Playlist(_) => true,
                    _ => false,
                })
                .cloned()
                .collect()
        };

        let channel_items: Vec<ChannelItem> = self
            .items
            .iter()
            .filter_map(|it| match it {
                Item::Channel(c) => Some(c.clone()),
                _ => None,
            })
            .collect();

        let post_items: Vec<PostItem> = self
            .items
            .iter()
            .filter_map(|it| match it {
                Item::Post(p) => Some(p.clone()),
                _ => None,
            })
            .collect();

        let tab_videos: Vec<VideoItem> = if !show_shelves && !is_shorts_tab {
            grid_items
                .iter()
                .filter_map(|it| match it {
                    Item::Video(v) if !v.is_short => Some(v.clone()),
                    _ => None,
                })
                .collect()
        } else {
            Vec::new()
        };

        let has_visible = if show_shelves {
            !visible_shelves.is_empty()
        } else {
            !shorts_items.is_empty()
                || !grid_items.is_empty()
                || !channel_items.is_empty()
                || !post_items.is_empty()
        };

        if !has_visible {
            let msg = if !self.items.is_empty() && env.settings.hide_shorts && !is_shorts_tab {
                tr(
                    lang,
                    "All loaded items are Shorts (hidden by your Hide Shorts setting).",
                )
            } else {
                tr(lang, "No items found.")
            };
            shared::empty_state(ui, Icon::Playlist, msg, None, palette);
        } else if show_shelves {
            for (sidx, (shelf_title, shelf_items)) in visible_shelves.into_iter().enumerate() {
                ui.push_id(("ch_shelf", sidx), |ui| {
                    if !shelf_title.trim().is_empty() {
                        ui.label(
                            RichText::new(&shelf_title)
                                .size(16.5)
                                .strong()
                                .color(palette.text_primary),
                        );
                        ui.add_space(10.0);
                    }
                    let all_shorts = !shelf_items.is_empty()
                        && shelf_items
                            .iter()
                            .all(|it| matches!(it, Item::Video(v) if v.is_short));
                    if all_shorts {
                        let vids: Vec<VideoItem> = shelf_items
                            .into_iter()
                            .filter_map(|it| match it {
                                Item::Video(v) => Some(v),
                                _ => None,
                            })
                            .collect();
                        render_shorts_grid(ui, &vids, cards, env);
                    } else {
                        let s_channels: Vec<ChannelItem> = shelf_items
                            .iter()
                            .filter_map(|it| match it {
                                Item::Channel(c) => Some(c.clone()),
                                _ => None,
                            })
                            .collect();
                        let s_grid: Vec<Item> = shelf_items
                            .iter()
                            .filter(|it| matches!(it, Item::Video(_) | Item::Playlist(_)))
                            .cloned()
                            .collect();
                        let s_posts: Vec<PostItem> = shelf_items
                            .iter()
                            .filter_map(|it| match it {
                                Item::Post(p) => Some(p.clone()),
                                _ => None,
                            })
                            .collect();

                        for c in &s_channels {
                            cards.channel_card(ui, c, env);
                            ui.add_space(10.0);
                        }
                        if !s_grid.is_empty() {
                            render_media_grid(ui, &s_grid, cards, env);
                        }
                        if !s_posts.is_empty() {
                            self.render_posts_list(ui, &s_posts, cards, env);
                        }
                    }
                    ui.add_space(18.0);
                });
            }
        } else {
            for c in &channel_items {
                cards.channel_card(ui, c, env);
                ui.add_space(10.0);
            }

            if !shorts_items.is_empty() {
                render_shorts_grid(ui, &shorts_items, cards, env);
                ui.add_space(12.0);
            }

            if !tab_videos.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    if primary_icon_button(ui, Icon::Play, tr(lang, "Play All"), palette).clicked()
                    {
                        actions.push(ChannelAction::PlayAll(tab_videos.clone()));
                    }
                    if shared::icon_text_button(
                        ui,
                        Icon::Shuffle,
                        tr(lang, "Shuffle"),
                        false,
                        palette,
                    )
                    .clicked()
                    {
                        actions.push(ChannelAction::ShuffleAll(tab_videos.clone()));
                    }
                });
                ui.add_space(12.0);
            }

            if !grid_items.is_empty() {
                render_media_grid(ui, &grid_items, cards, env);
            }

            if !post_items.is_empty() {
                self.render_posts_list(ui, &post_items, cards, env);
            }
        }

        if let Some(err) = self.load_more_error.clone() {
            ui.add_space(8.0);
            shared::error_banner(ui, &err, None, palette);
        }

        if let Some(tok) = self.continuation.clone() {
            let can_auto = env.settings.infinite_scroll
                && !self.loading
                && !self.loading_more
                && self.load_more_error.is_none()
                && self.items.len() < MAX_CHANNEL_ITEMS
                && self.inf_triggered.as_deref() != Some(tok.as_str());
            if can_auto {
                let (sentinel_rect, _) = ui
                    .allocate_exact_size(vec2(ui.available_width().max(1.0), 1.0), Sense::hover());
                if ui.clip_rect().bottom() + 260.0 >= sentinel_rect.top() {
                    actions.push(ChannelAction::LoadMore(tok.clone()));
                }
            }

            ui.add_space(12.0);
            ui.vertical_centered(|ui| {
                let btn_lbl = if self.loading_more {
                    tr(lang, "Loading...")
                } else if self.load_more_error.is_some() {
                    tr(lang, "Retry")
                } else {
                    tr(lang, "Load more")
                };
                let clicked = ui
                    .add_enabled_ui(!self.loading_more, |ui| {
                        shared::secondary_button(ui, btn_lbl, palette).clicked()
                    })
                    .inner;
                if clicked {
                    actions.push(ChannelAction::LoadMore(tok));
                }
            });
            ui.add_space(16.0);
        }
    }

    fn render_posts_list(
        &mut self,
        ui: &mut egui::Ui,
        posts: &[PostItem],
        cards: &mut CardsState,
        env: &mut UiEnv<'_>,
    ) {
        let max_w = ui.available_width().clamp(260.0, 720.0);
        ui.allocate_ui_with_layout(vec2(max_w, 0.0), Layout::top_down(Align::LEFT), |ui| {
            ui.set_width(max_w);
            for post in posts {
                let post_id = post.id.clone();
                let token = post.comments_token.clone();
                ui.push_id(("ch_post", &post_id), |ui| {
                    cards.post_card(ui, post, env, |ui, env| {
                        let cs = self.post_comments.entry(post_id.clone()).or_default();
                        cs.sync_source(&post_id, token.as_deref(), true, env);
                        cs.show(ui, None, env);
                    });
                });
                ui.add_space(12.0);
            }
        });
    }

    fn render_bell_popover(
        &mut self,
        ctx: &egui::Context,
        ch: &ChannelData,
        lang: &str,
        palette: Palette,
        actions: &mut Vec<ChannelAction>,
    ) {
        let viewport = ctx.content_rect();
        let width = 196.0_f32;
        let anchor = self.bell_anchor_rect;
        let top_y = if anchor.is_positive() {
            anchor.bottom() + 6.0
        } else {
            viewport.top() + 80.0
        };
        let desired_x = if anchor.is_positive() {
            anchor.right() - width
        } else {
            viewport.right() - width - 20.0
        };
        let pos_x = desired_x.clamp(
            viewport.left() + 12.0,
            (viewport.right() - width - 12.0).max(12.0),
        );

        let options = [
            (
                ChannelNotificationPref::All,
                "All",
                ch.notification_pref_all_params.as_deref(),
            ),
            (
                ChannelNotificationPref::Personalized,
                "Personalized",
                ch.notification_pref_personalized_params.as_deref(),
            ),
            (
                ChannelNotificationPref::None,
                "None",
                ch.notification_pref_none_params.as_deref(),
            ),
        ];

        let mut close_now = false;
        let area_resp = egui::Area::new(Id::unique("yt_channel_bell_popover"))
            .order(Order::Foreground)
            .movable(false)
            .fixed_pos(pos2(pos_x, top_y))
            .constrain(true)
            .show(ctx, |ui| {
                let shadow = ui.style().visuals.popup_shadow;
                Frame::new()
                    .fill(palette.bg_elevated)
                    .stroke(Stroke::new(1.0, palette.border))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::same(6))
                    .shadow(shadow)
                    .show(ui, |ui| {
                        ui.set_width(width);
                        ui.spacing_mut().item_spacing.y = 2.0;

                        for (kind, label_key, params_opt) in options {
                            let Some(params) = params_opt else {
                                continue;
                            };
                            let selected = self.notif_pref == Some(kind);
                            if notif_option_row(
                                ui,
                                tr(lang, label_key),
                                selected,
                                !self.notif_busy,
                                palette,
                            ) {
                                actions.push(ChannelAction::SelectNotifPref {
                                    pref: kind,
                                    params: params.to_string(),
                                });
                                close_now = true;
                            }
                        }
                    });
            });

        let esc = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
        let clicked_outside = !self.bell_popover_opened_this_frame
            && ctx.input(|i| i.pointer.primary_clicked() || i.pointer.secondary_clicked())
            && ctx
                .pointer_interact_pos()
                .is_none_or(|p| !area_resp.response.rect.contains(p));

        if close_now || esc || clicked_outside {
            self.show_bell_popover = false;
            self.bell_popover_opened_this_frame = false;
        } else {
            self.bell_popover_opened_this_frame = false;
        }
    }

    fn render_about_modal(
        &mut self,
        ctx: &egui::Context,
        ch: &ChannelData,
        lang: &str,
        env: &mut UiEnv<'_>,
        palette: Palette,
        rich_actions: &mut Vec<RichTextAction>,
    ) {
        let modal_w = (ctx.content_rect().width() - 48.0).clamp(320.0, 560.0);
        let frame = Frame::new()
            .fill(palette.bg_elevated)
            .stroke(Stroke::new(1.0, palette.border))
            .corner_radius(CornerRadius::same(14))
            .inner_margin(Margin::same(18))
            .shadow(ctx.global_style().visuals.window_shadow);

        let meta_line = build_channel_meta(&ch.info);
        let channel_url = format!("https://www.youtube.com/channel/{}", ch.info.id);
        let mut close_clicked = false;
        let mut copy_clicked = false;

        let modal_resp = egui::Modal::new(Id::unique("yt_channel_about_modal"))
            .backdrop_color(palette.overlay_scrim)
            .frame(frame)
            .show(ctx, |ui| {
                ui.set_width(modal_w);
                ui.spacing_mut().item_spacing.y = 12.0;

                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    ui.label(
                        RichText::new(&ch.info.name)
                            .size(18.0)
                            .strong()
                            .color(palette.text_primary),
                    );
                    if ch.info.is_verified {
                        let (v_rect, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                        draw_icon(ui.painter(), v_rect, Icon::Verified, palette.text_muted);
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if icon_button(
                            ui,
                            Icon::Close,
                            16.0,
                            palette.text_secondary,
                            tr(lang, "Close"),
                        )
                        .clicked()
                        {
                            close_clicked = true;
                        }
                    });
                });

                if !meta_line.is_empty() {
                    ui.label(
                        RichText::new(&meta_line)
                            .size(13.0)
                            .color(palette.text_secondary),
                    );
                }

                shared::card_frame(palette).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ScrollArea::vertical()
                        .id_salt("yt_channel_about_desc_scroll")
                        .max_height(320.0)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            if let Some(desc) = ch
                                .info
                                .description
                                .as_deref()
                                .filter(|d| !d.trim().is_empty())
                            {
                                shared::render_rich_text(
                                    ui,
                                    desc,
                                    None,
                                    false,
                                    palette,
                                    rich_actions,
                                );
                            } else {
                                ui.label(
                                    RichText::new(tr(lang, "No channel description."))
                                        .size(13.0)
                                        .color(palette.text_secondary),
                                );
                            }
                        });
                });

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let copied = self
                        .copied_until
                        .is_some_and(|until| Instant::now() < until);
                    let (icon, lbl) = if copied {
                        (Icon::Check, tr(lang, "Copied"))
                    } else {
                        (Icon::Copy, tr(lang, "Copy channel URL"))
                    };
                    if primary_icon_button(ui, icon, lbl, palette).clicked() {
                        copy_clicked = true;
                    }
                });
            });

        if copy_clicked {
            env.copy_text(ctx, &channel_url);
            self.copied_until = Some(Instant::now() + Duration::from_millis(1600));
        }

        if close_clicked || modal_resp.should_close() {
            self.show_about_modal = false;
        }
    }

    fn apply_action(&mut self, action: ChannelAction, env: &mut UiEnv<'_>) {
        match action {
            ChannelAction::RetryInitial => {
                self.start_load_channel(env);
            }
            ChannelAction::RetryTab => {
                if self.active_search.is_none()
                    && let Some(tok) = self.active_sort_token.clone()
                {
                    let title = self.active_sort_title.clone().unwrap_or_default();
                    self.start_channel_sort(title, tok, env);
                } else if let Some(q) = self.active_search.clone() {
                    self.start_channel_search(q, env);
                } else {
                    self.start_load_channel(env);
                }
            }
            ChannelAction::SelectTab(params) => {
                self.active_search = None;
                self.search_draft.clear();
                self.active_params = params;
                self.start_load_channel(env);
            }
            ChannelAction::SelectSort { title, token } => {
                self.start_channel_sort(title, token, env);
            }
            ChannelAction::SubmitSearch(q) => {
                self.start_channel_search(q, env);
            }
            ChannelAction::ClearSearch => {
                self.search_draft.clear();
                let had_search = self.active_search.take().is_some();
                if had_search {
                    self.start_load_channel(env);
                }
            }
            ChannelAction::ToggleSubscribe(info) => {
                if !env.auth.signed_in {
                    env.auth.open_add_account();
                    return;
                }
                if self.sub_busy {
                    return;
                }
                let prev = self.subscribed;
                let next = !prev;
                self.subscribed = next;
                self.sub_busy = true;
                self.action_err = None;
                if !next {
                    self.show_bell_popover = false;
                    env.svc.feed_snapshots.lock().remove("subscriptions");
                }
                env.auth.set_channel_subscribed(info.clone(), next);
                env.nav.bump_subs();

                let svc = env.svc.clone();
                let auth_gen = svc.yt.auth_generation();
                let seq = self.load_seq;
                let req_params = self.active_params.clone();
                svc.rt.clone().spawn(async move {
                    let res = svc
                        .yt
                        .set_subscribed(&info.id, next)
                        .await
                        .map_err(|e| e.to_string());
                    let refreshed = if res.is_ok()
                        && next
                        && svc.yt.has_web_auth()
                        && svc.yt.auth_generation() == auth_gen
                    {
                        svc.yt.clear_page_cache();
                        svc.yt
                            .channel(&info.id, req_params.as_deref())
                            .await
                            .ok()
                            .map(Box::new)
                    } else {
                        None
                    };
                    svc.emit(AppEvent::Custom(Box::new(ChannelEvent::SubscribeDone {
                        seq,
                        auth_gen,
                        info,
                        prev,
                        next,
                        refreshed,
                        res,
                    })));
                });
            }
            ChannelAction::SelectNotifPref { pref, params } => {
                if self.notif_busy {
                    return;
                }
                let prev = self.notif_pref;
                self.notif_pref = Some(pref);
                self.notif_busy = true;
                self.action_err = None;

                let svc = env.svc.clone();
                let auth_gen = svc.yt.auth_generation();
                svc.rt.clone().spawn(async move {
                    let res = svc
                        .yt
                        .set_channel_notification_pref(&params)
                        .await
                        .map_err(|e| e.to_string());
                    svc.emit(AppEvent::Custom(Box::new(ChannelEvent::NotifPrefDone {
                        auth_gen,
                        prev,
                        res,
                    })));
                });
            }
            ChannelAction::PlayAll(videos) => {
                if let Some(first) = videos.first() {
                    let first_id = first.id.clone();
                    env.queue.set_queue_and_play(videos, 0, None);
                    env.navigate(Route::watch(first_id, None));
                }
            }
            ChannelAction::ShuffleAll(videos) => {
                if let Some(first_vid) = env.queue.start_shuffled_queue(videos, None) {
                    env.navigate(Route::watch(first_vid.id, None));
                }
            }
            ChannelAction::LoadMore(token) => {
                self.start_load_more(token, env);
            }
        }
    }
}

fn build_channel_meta(info: &ChannelItem) -> String {
    let mut parts: Vec<&str> = Vec::with_capacity(3);
    if let Some(h) = info.handle.as_deref().filter(|s| !s.trim().is_empty()) {
        parts.push(h.trim());
    }
    if let Some(subs) = info
        .subscribers_text
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        parts.push(subs.trim());
    }
    if let Some(vc) = info
        .video_count_text
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        parts.push(vc.trim());
    }
    parts.join(" · ")
}

fn render_media_grid(
    ui: &mut egui::Ui,
    items: &[Item],
    cards: &mut CardsState,
    env: &mut UiEnv<'_>,
) {
    let gap = 14.0;
    let avail_w = ui.available_width().max(240.0);
    let cols = shared::responsive_grid_columns(avail_w, 260.0, gap);
    let card_w = ((avail_w - gap * (cols.saturating_sub(1) as f32)) / (cols as f32)).max(180.0);

    for (ridx, row) in items.chunks(cols).enumerate() {
        ui.push_id(("ch_media_row", ridx), |ui| {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for item in row {
                    match item {
                        Item::Video(v) => cards.video_card(ui, v, card_w, env),
                        Item::Playlist(p) => cards.playlist_card(ui, p, card_w, env),
                        _ => {}
                    }
                }
            });
        });
        ui.add_space(16.0);
    }
}

fn render_shorts_grid(
    ui: &mut egui::Ui,
    shorts: &[VideoItem],
    cards: &mut CardsState,
    env: &mut UiEnv<'_>,
) {
    let gap = 12.0;
    let avail_w = ui.available_width().max(240.0);
    let cols = shared::responsive_grid_columns(avail_w, 170.0, gap);
    let card_w = ((avail_w - gap * (cols.saturating_sub(1) as f32)) / (cols as f32)).max(130.0);

    for (ridx, row) in shorts.chunks(cols).enumerate() {
        ui.push_id(("ch_shorts_row", ridx), |ui| {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for sv in row {
                    cards.short_card(ui, sv, card_w, env);
                }
            });
        });
        ui.add_space(14.0);
    }
}

fn primary_icon_button(
    ui: &mut egui::Ui,
    icon: Icon,
    label: &str,
    palette: Palette,
) -> egui::Response {
    let galley = ui.painter().layout_no_wrap(
        label.to_string(),
        FontId::proportional(13.0),
        Color32::WHITE,
    );
    let icon_sz = 15.0;
    let gap = 6.0;
    let pad_x = 14.0;
    let total_w = pad_x * 2.0 + icon_sz + gap + galley.size().x;
    let (rect, resp) = ui.allocate_exact_size(vec2(total_w, 32.0), Sense::click());
    if ui.is_rect_visible(rect) {
        let bg = if resp.hovered() {
            palette.accent_red_hover
        } else {
            palette.accent_red
        };
        ui.painter().rect_filled(rect, CornerRadius::same(18), bg);
        let icon_rect = Rect::from_center_size(
            pos2(rect.left() + pad_x + icon_sz * 0.5, rect.center().y),
            Vec2::splat(icon_sz),
        );
        draw_icon(ui.painter(), icon_rect, icon, Color32::WHITE);
        let text_pos = pos2(
            icon_rect.right() + gap,
            rect.center().y - galley.size().y * 0.5,
        );
        ui.painter().galley(text_pos, galley, Color32::WHITE);
    }
    resp.on_hover_cursor(CursorIcon::PointingHand)
}

fn bell_dropdown_button(
    ui: &mut egui::Ui,
    label: &str,
    open: bool,
    palette: Palette,
) -> egui::Response {
    let fg = palette.text_primary;
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), FontId::proportional(12.5), fg);
    let icon_sz = 15.0;
    let chev_sz = 13.0;
    let gap = 6.0;
    let pad_x = 12.0;
    let total_w = pad_x * 2.0 + icon_sz + gap + galley.size().x + gap + chev_sz;
    let (rect, resp) = ui.allocate_exact_size(vec2(total_w, 32.0), Sense::click());
    if ui.is_rect_visible(rect) {
        let bg = if open || resp.hovered() {
            palette.bg_card_hover
        } else {
            palette.bg_card
        };
        ui.painter().rect(
            rect,
            CornerRadius::same(16),
            bg,
            Stroke::new(1.0, palette.border),
            StrokeKind::Inside,
        );
        let bell_rect = Rect::from_center_size(
            pos2(rect.left() + pad_x + icon_sz * 0.5, rect.center().y),
            Vec2::splat(icon_sz),
        );
        draw_icon(ui.painter(), bell_rect, Icon::Bell, fg);
        let text_pos = pos2(
            bell_rect.right() + gap,
            rect.center().y - galley.size().y * 0.5,
        );
        ui.painter().galley(text_pos, galley, fg);
        let chev_rect = Rect::from_center_size(
            pos2(rect.right() - pad_x - chev_sz * 0.5, rect.center().y),
            Vec2::splat(chev_sz),
        );
        draw_icon(
            ui.painter(),
            chev_rect,
            Icon::ChevronDown,
            palette.text_secondary,
        );
    }
    resp.on_hover_cursor(CursorIcon::PointingHand)
}

fn notif_option_row(
    ui: &mut egui::Ui,
    label: &str,
    selected: bool,
    enabled: bool,
    palette: Palette,
) -> bool {
    let w = ui.available_width().max(160.0);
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
        ui.painter().text(
            pos2(rect.left() + 10.0, rect.center().y),
            Align2::LEFT_CENTER,
            label,
            FontId::proportional(13.0),
            fg,
        );
        if selected {
            let check_rect = Rect::from_center_size(
                pos2(rect.right() - 16.0, rect.center().y),
                Vec2::splat(14.0),
            );
            draw_icon(ui.painter(), check_rect, Icon::Check, palette.accent_blue);
        }
    }
    let resp = if enabled {
        resp.on_hover_cursor(CursorIcon::PointingHand)
    } else {
        resp
    };
    enabled && resp.clicked()
}
