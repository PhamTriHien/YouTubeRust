use crate::i18n::tr;
use crate::icons::{Icon, draw_icon, icon_button};
use crate::state::{AppEvent, Route};
use crate::theme::Palette;
use crate::ui::cards::CardsState;
use crate::ui::shared::{self, UiEnv};
use eframe::egui::{
    self, Align, Color32, ComboBox, CornerRadius, CursorIcon, FontId, Frame, Key, Layout, Margin,
    Rect, RichText, ScrollArea, Sense, Stroke, TextEdit, Vec2, pos2, vec2,
};
use std::any::Any;
use std::collections::HashSet;
use yt_core::{Item, Page, PlaylistItem, PlaylistPrivacy, VideoItem};

const MAX_HISTORY_ITEMS: usize = 240;

fn normalize_tab(raw: &str) -> &'static str {
    match raw {
        "playlists" => "playlists",
        "saved" => "saved",
        _ => "history",
    }
}

fn privacy_label(p: PlaylistPrivacy, lang: &str) -> &'static str {
    match p {
        PlaylistPrivacy::Private => tr(lang, "Private"),
        PlaylistPrivacy::Unlisted => tr(lang, "Unlisted"),
        PlaylistPrivacy::Public => tr(lang, "Public"),
    }
}

enum LibraryEvent {
    HistoryLoaded {
        seq: u64,
        res: Result<Page, String>,
    },
    HistoryMoreLoaded {
        seq: u64,
        res: Result<Page, String>,
    },
    HistoryItemRemoved {
        seq: u64,
        video_id: String,
        res: Result<(), String>,
    },
    HistoryCleared {
        res: Result<(), String>,
    },
    PlaylistsRefreshed {
        seq: u64,
        auth_ver: u64,
        res: Result<(), String>,
    },
    PlaylistCreated {
        res: Result<String, String>,
    },
    PlaylistRenamed {
        res: Result<(), String>,
    },
    PlaylistDeleted {
        res: Result<(), String>,
    },
    SavedPlaylistRemoved {
        res: Result<(), String>,
    },
}

enum LibraryAction {
    SearchHistory(String),
    ClearHistorySearch,
    ToggleHistoryEnabled,
    ConfirmClearHistory,
    RefreshHistory,
    RetryHistory,
    RemoveHistoryItem(String),
    LoadMoreHistory(String),
    CreatePlaylist,
    RefreshPlaylists,
    SubmitRenamePlaylist { pid: String, new_name: String },
    ConfirmDeletePlaylist(String),
    RemoveSavedPlaylist(String),
}

pub struct LibraryPageState {
    active_tab: &'static str,
    prev_prop_tab: String,

    filter_q: String,
    remote_hist_items: Vec<VideoItem>,
    remote_hist_cont: Option<String>,
    remote_hist_loading: bool,
    remote_hist_loading_more: bool,
    remote_hist_err: Option<String>,
    remote_hist_more_err: Option<String>,
    remote_hist_seq: u64,
    remote_hist_search_q: Option<String>,
    removing_ids: HashSet<String>,
    last_hist_auth_ver: Option<u64>,
    inf_triggered: Option<String>,
    confirm_clear_remote: bool,
    clearing_remote: bool,

    new_playlist_name: String,
    new_pl_privacy: PlaylistPrivacy,
    creating_pl: bool,

    playlists_loading: bool,
    playlists_err: Option<String>,
    playlists_seq: u64,
    last_pl_auth_ver: Option<u64>,

    renaming_id: Option<String>,
    rename_draft: String,
    confirm_delete_id: Option<String>,
    busy_pl_id: Option<String>,

    status_msg: Option<(bool, String)>,
}

impl Default for LibraryPageState {
    fn default() -> Self {
        Self::new()
    }
}

impl LibraryPageState {
    pub fn new() -> Self {
        Self {
            active_tab: "history",
            prev_prop_tab: String::new(),
            filter_q: String::new(),
            remote_hist_items: Vec::new(),
            remote_hist_cont: None,
            remote_hist_loading: false,
            remote_hist_loading_more: false,
            remote_hist_err: None,
            remote_hist_more_err: None,
            remote_hist_seq: 0,
            remote_hist_search_q: None,
            removing_ids: HashSet::new(),
            last_hist_auth_ver: None,
            inf_triggered: None,
            confirm_clear_remote: false,
            clearing_remote: false,
            new_playlist_name: String::new(),
            new_pl_privacy: PlaylistPrivacy::Private,
            creating_pl: false,
            playlists_loading: false,
            playlists_err: None,
            playlists_seq: 0,
            last_pl_auth_ver: None,
            renaming_id: None,
            rename_draft: String::new(),
            confirm_delete_id: None,
            busy_pl_id: None,
            status_msg: None,
        }
    }

    pub fn handle_custom_event(&mut self, ev: &dyn Any, env: &mut UiEnv<'_>) -> bool {
        let Some(lib_ev) = ev.downcast_ref::<LibraryEvent>() else {
            return false;
        };

        match lib_ev {
            LibraryEvent::HistoryLoaded { seq, res } => {
                if *seq != self.remote_hist_seq {
                    return true;
                }
                self.remote_hist_loading = false;
                self.remote_hist_loading_more = false;
                match res {
                    Ok(page) => {
                        let mut vids: Vec<VideoItem> = page
                            .items
                            .iter()
                            .filter_map(|it| match it {
                                Item::Video(v) => Some(v.clone()),
                                _ => None,
                            })
                            .collect();
                        let hit_cap = vids.len() >= MAX_HISTORY_ITEMS;
                        vids.truncate(MAX_HISTORY_ITEMS);
                        self.remote_hist_items = vids;
                        self.remote_hist_cont = if hit_cap {
                            None
                        } else {
                            page.continuation.clone()
                        };
                        self.remote_hist_err = None;
                    }
                    Err(err) => {
                        self.remote_hist_err = Some(err.clone());
                    }
                }
            }
            LibraryEvent::HistoryMoreLoaded { seq, res } => {
                if *seq != self.remote_hist_seq {
                    return true;
                }
                self.remote_hist_loading_more = false;
                match res {
                    Ok(page) => {
                        let mut seen: HashSet<String> = self
                            .remote_hist_items
                            .iter()
                            .map(|v| v.id.clone())
                            .collect();
                        for it in &page.items {
                            if self.remote_hist_items.len() >= MAX_HISTORY_ITEMS {
                                break;
                            }
                            if let Item::Video(v) = it
                                && seen.insert(v.id.clone())
                            {
                                self.remote_hist_items.push(v.clone());
                            }
                        }
                        let hit_cap = self.remote_hist_items.len() >= MAX_HISTORY_ITEMS;
                        self.remote_hist_cont = if hit_cap {
                            None
                        } else {
                            page.continuation.clone()
                        };
                        self.remote_hist_more_err = None;
                    }
                    Err(err) => {
                        self.remote_hist_more_err = Some(err.clone());
                    }
                }
            }
            LibraryEvent::HistoryItemRemoved { seq, video_id, res } => {
                self.removing_ids.remove(video_id);
                if *seq != self.remote_hist_seq {
                    return true;
                }
                match res {
                    Ok(()) => {
                        self.remote_hist_items.retain(|x| x.id != *video_id);
                        let msg = if env.lang() == "vi" {
                            "Đã xóa khỏi lịch sử xem"
                        } else {
                            "Removed from watch history"
                        };
                        env.toast(msg);
                    }
                    Err(err) => {
                        self.status_msg = Some((true, err.clone()));
                        env.toast_err(err.clone());
                    }
                }
            }
            LibraryEvent::HistoryCleared { res } => {
                self.clearing_remote = false;
                self.confirm_clear_remote = false;
                match res {
                    Ok(()) => {
                        self.remote_hist_items.clear();
                        self.remote_hist_cont = None;
                        self.remote_hist_search_q = None;
                        self.status_msg =
                            Some((false, "YouTube watch history cleared".to_string()));
                    }
                    Err(err) => {
                        self.status_msg = Some((true, err.clone()));
                    }
                }
            }
            LibraryEvent::PlaylistsRefreshed { seq, auth_ver, res } => {
                if *seq != self.playlists_seq || *auth_ver != env.auth.version {
                    return true;
                }
                self.playlists_loading = false;
                match res {
                    Ok(()) => {
                        self.playlists_err = None;
                        env.nav.bump_playlists();
                    }
                    Err(err) => {
                        self.playlists_err = Some(err.clone());
                    }
                }
            }
            LibraryEvent::PlaylistCreated { res } => {
                self.creating_pl = false;
                match res {
                    Ok(_) => {
                        self.new_playlist_name.clear();
                        let msg = env.tr("Playlist created").to_string();
                        self.status_msg = Some((false, msg));
                        self.start_refresh_playlists(env);
                    }
                    Err(err) => {
                        self.status_msg = Some((true, err.clone()));
                    }
                }
            }
            LibraryEvent::PlaylistRenamed { res } => {
                self.busy_pl_id = None;
                match res {
                    Ok(()) => {
                        self.renaming_id = None;
                        let msg = env.tr("Playlist renamed").to_string();
                        self.status_msg = Some((false, msg));
                        self.start_refresh_playlists(env);
                    }
                    Err(err) => {
                        self.status_msg = Some((true, err.clone()));
                    }
                }
            }
            LibraryEvent::PlaylistDeleted { res } => {
                self.busy_pl_id = None;
                self.confirm_delete_id = None;
                match res {
                    Ok(()) => {
                        self.start_refresh_playlists(env);
                    }
                    Err(err) => {
                        self.status_msg = Some((true, err.clone()));
                    }
                }
            }
            LibraryEvent::SavedPlaylistRemoved { res } => {
                self.busy_pl_id = None;
                match res {
                    Ok(()) => {
                        self.start_refresh_playlists(env);
                    }
                    Err(err) => {
                        self.status_msg = Some((true, err.clone()));
                    }
                }
            }
        }

        true
    }

    fn clear_signed_out_state(&mut self) {
        if self.last_hist_auth_ver.is_some() || !self.remote_hist_items.is_empty() {
            self.last_hist_auth_ver = None;
            self.remote_hist_seq = self.remote_hist_seq.wrapping_add(1);
            self.remote_hist_items.clear();
            self.remote_hist_cont = None;
            self.remote_hist_search_q = None;
            self.remote_hist_loading = false;
            self.remote_hist_loading_more = false;
            self.remote_hist_err = None;
            self.remote_hist_more_err = None;
            self.inf_triggered = None;
            self.removing_ids.clear();
        }
        self.last_pl_auth_ver = None;
        self.playlists_loading = false;
        self.playlists_err = None;
    }

    fn start_load_history(&mut self, env: &UiEnv<'_>) {
        self.last_hist_auth_ver = Some(env.auth.version);
        let seq = self.remote_hist_seq.wrapping_add(1);
        self.remote_hist_seq = seq;
        self.remote_hist_loading = true;
        self.remote_hist_loading_more = false;
        self.remote_hist_err = None;
        self.remote_hist_more_err = None;
        self.inf_triggered = None;

        let svc = env.svc.clone();
        svc.rt.clone().spawn(async move {
            let res = svc.yt.remote_history().await.map_err(|e| e.to_string());
            svc.emit(AppEvent::Custom(Box::new(LibraryEvent::HistoryLoaded {
                seq,
                res,
            })));
        });
    }

    fn start_search_history(&mut self, query: String, env: &UiEnv<'_>) {
        self.last_hist_auth_ver = Some(env.auth.version);
        let seq = self.remote_hist_seq.wrapping_add(1);
        self.remote_hist_seq = seq;
        self.remote_hist_search_q = Some(query.clone());
        self.remote_hist_loading = true;
        self.remote_hist_loading_more = false;
        self.remote_hist_err = None;
        self.remote_hist_more_err = None;
        self.inf_triggered = None;

        let svc = env.svc.clone();
        svc.rt.clone().spawn(async move {
            let res = svc
                .yt
                .remote_history_search(&query)
                .await
                .map_err(|e| e.to_string());
            svc.emit(AppEvent::Custom(Box::new(LibraryEvent::HistoryLoaded {
                seq,
                res,
            })));
        });
    }

    fn start_load_more_history(&mut self, token: String, env: &UiEnv<'_>) {
        if self.remote_hist_loading_more {
            return;
        }
        let seq = self.remote_hist_seq;
        self.remote_hist_loading_more = true;
        self.remote_hist_more_err = None;
        self.inf_triggered = Some(token.clone());

        let svc = env.svc.clone();
        svc.rt.clone().spawn(async move {
            let res = svc
                .yt
                .authed_browse_continue(&token)
                .await
                .map_err(|e| e.to_string());
            svc.emit(AppEvent::Custom(Box::new(
                LibraryEvent::HistoryMoreLoaded { seq, res },
            )));
        });
    }

    fn start_refresh_playlists(&mut self, env: &UiEnv<'_>) {
        self.last_pl_auth_ver = Some(env.auth.version);
        let seq = self.playlists_seq.wrapping_add(1);
        self.playlists_seq = seq;
        self.playlists_loading = true;
        self.playlists_err = None;

        let svc = env.svc.clone();
        let auth_ver = env.auth.version;
        let expected_gen = svc.yt.auth_generation();
        svc.rt.clone().spawn(async move {
            match svc.yt.remote_playlists_detailed().await {
                Ok(snap) => {
                    if svc.yt.auth_generation() == expected_gen {
                        svc.emit(AppEvent::CloudPlaylists {
                            owned: snap.owned,
                            saved: snap.saved,
                        });
                    }
                    svc.emit(AppEvent::Custom(Box::new(
                        LibraryEvent::PlaylistsRefreshed {
                            seq,
                            auth_ver,
                            res: Ok(()),
                        },
                    )));
                }
                Err(err) => {
                    svc.emit(AppEvent::Custom(Box::new(
                        LibraryEvent::PlaylistsRefreshed {
                            seq,
                            auth_ver,
                            res: Err(err.to_string()),
                        },
                    )));
                }
            }
        });
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        tab: &str,
        cards: &mut CardsState,
        env: &mut UiEnv<'_>,
    ) {
        if self.prev_prop_tab != tab {
            self.prev_prop_tab = tab.to_string();
            self.active_tab = normalize_tab(tab);
        }

        if !env.auth.signed_in {
            self.clear_signed_out_state();
        } else {
            let auth_ver = env.auth.version;
            if self.active_tab == "history" && self.last_hist_auth_ver != Some(auth_ver) {
                self.remote_hist_search_q = None;
                self.start_load_history(env);
            } else if matches!(self.active_tab, "playlists" | "saved")
                && self.last_pl_auth_ver != Some(auth_ver)
            {
                self.start_refresh_playlists(env);
            }
        }

        let palette = env.palette;
        let lang = env.lang().to_string();
        let mut actions: Vec<LibraryAction> = Vec::new();
        let mut nav_route: Option<Route> = None;
        let mut open_auth_add = false;
        let mut open_auth_connect = false;

        ScrollArea::vertical()
            .id_salt(("yt_library_scroll", self.active_tab))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                Frame::new()
                    .inner_margin(Margin::symmetric(20, 16))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());

                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(8.0, 8.0);

                            for (key, label_key) in [
                                ("history", "History"),
                                ("playlists", "Playlists"),
                                ("saved", "Saved Playlists"),
                            ] {
                                if shared::pill_chip(
                                    ui,
                                    tr(&lang, label_key),
                                    self.active_tab == key,
                                    palette,
                                )
                                .clicked()
                                {
                                    self.active_tab = key;
                                    self.status_msg = None;
                                    self.renaming_id = None;
                                    self.confirm_delete_id = None;
                                }
                            }

                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                if shared::icon_text_button(
                                    ui,
                                    Icon::Liked,
                                    tr(&lang, "Liked Videos"),
                                    false,
                                    palette,
                                )
                                .clicked()
                                {
                                    nav_route = Some(Route::Playlist {
                                        playlist_id: "LL".into(),
                                    });
                                }
                                if shared::icon_text_button(
                                    ui,
                                    Icon::WatchLater,
                                    tr(&lang, "Watch Later"),
                                    false,
                                    palette,
                                )
                                .clicked()
                                {
                                    nav_route = Some(Route::Playlist {
                                        playlist_id: "WL".into(),
                                    });
                                }
                            });
                        });

                        if let Some((is_err, msg)) = self.status_msg.clone() {
                            ui.add_space(10.0);
                            if is_err {
                                shared::error_banner(ui, &msg, None, palette);
                            } else {
                                shared::card_frame(palette).show(ui, |ui| {
                                    ui.label(
                                        RichText::new(&msg).size(13.0).color(palette.text_primary),
                                    );
                                });
                            }
                        }

                        ui.add_space(14.0);

                        if !env.auth.signed_in {
                            let msg_key = if self.active_tab == "history" {
                                "Sign in to sync your YouTube watch history"
                            } else {
                                "Sign in to sync your YouTube playlists"
                            };
                            let icon = if self.active_tab == "history" {
                                Icon::History
                            } else {
                                Icon::Playlist
                            };
                            shared::empty_state(ui, icon, tr(&lang, msg_key), None, palette);
                            ui.vertical_centered(|ui| {
                                if shared::primary_button(ui, tr(&lang, "Sign in"), palette)
                                    .clicked()
                                {
                                    open_auth_add = true;
                                }
                            });
                            return;
                        }

                        match self.active_tab {
                            "history" => {
                                self.render_history_tab(
                                    ui,
                                    &lang,
                                    cards,
                                    env,
                                    palette,
                                    &mut actions,
                                );
                            }
                            "playlists" => {
                                self.render_owned_playlists_tab(
                                    ui,
                                    &lang,
                                    cards,
                                    env,
                                    palette,
                                    &mut actions,
                                    &mut open_auth_connect,
                                );
                            }
                            _ => {
                                self.render_saved_playlists_tab(
                                    ui,
                                    &lang,
                                    cards,
                                    env,
                                    palette,
                                    &mut actions,
                                );
                            }
                        }
                    });
            });

        if open_auth_add {
            env.auth.open_add_account();
        } else if open_auth_connect {
            env.auth.open_connect_method();
        }

        if let Some(route) = nav_route {
            env.navigate(route);
        }

        for action in actions {
            self.apply_action(action, env);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_history_tab(
        &mut self,
        ui: &mut egui::Ui,
        lang: &str,
        cards: &mut CardsState,
        env: &mut UiEnv<'_>,
        palette: Palette,
        actions: &mut Vec<LibraryAction>,
    ) {
        if !env.settings.history_enabled {
            Frame::new()
                .fill(palette.warning.gamma_multiply(0.14))
                .stroke(Stroke::new(1.0, palette.warning.gamma_multiply(0.55)))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::same(12))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal_wrapped(|ui| {
                        let (i_rect, _) =
                            ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                        draw_icon(ui.painter(), i_rect, Icon::Warning, palette.warning);
                        ui.label(
                            RichText::new(tr(
                                lang,
                                "Watch history is paused. New videos will not be reported to YouTube.",
                            ))
                            .size(13.0)
                            .color(palette.warning),
                        );
                    });
                });
            ui.add_space(12.0);
        }

        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(8.0, 8.0);

            let input_resp = ui.add(
                TextEdit::singleline(&mut self.filter_q)
                    .desired_width(220.0)
                    .hint_text(tr(lang, "Filter watch history")),
            );
            let enter = input_resp.lost_focus() && ui.ctx().input(|i| i.key_pressed(Key::Enter));
            let trimmed = self.filter_q.trim().to_string();

            let search_clicked = ui
                .add_enabled_ui(!self.remote_hist_loading && !trimmed.is_empty(), |ui| {
                    shared::icon_text_button(ui, Icon::Search, tr(lang, "Search"), false, palette)
                        .clicked()
                })
                .inner;

            if enter {
                if trimmed.is_empty() {
                    actions.push(LibraryAction::ClearHistorySearch);
                } else {
                    actions.push(LibraryAction::SearchHistory(trimmed.clone()));
                }
            } else if search_clicked && !trimmed.is_empty() {
                actions.push(LibraryAction::SearchHistory(trimmed));
            }

            if (!self.filter_q.is_empty() || self.remote_hist_search_q.is_some())
                && icon_button(
                    ui,
                    Icon::Close,
                    15.0,
                    palette.text_secondary,
                    tr(lang, "Clear search"),
                )
                .clicked()
            {
                actions.push(LibraryAction::ClearHistorySearch);
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;

                let refresh_clicked = ui
                    .add_enabled_ui(!self.remote_hist_loading, |ui| {
                        shared::icon_text_button(
                            ui,
                            Icon::Refresh,
                            tr(lang, "Refresh"),
                            false,
                            palette,
                        )
                        .clicked()
                    })
                    .inner;
                if refresh_clicked {
                    actions.push(LibraryAction::RefreshHistory);
                }

                if env.auth.has_web {
                    if self.confirm_clear_remote {
                        let cancel_clicked = ui
                            .add_enabled_ui(!self.clearing_remote, |ui| {
                                shared::secondary_button(ui, tr(lang, "Cancel"), palette).clicked()
                            })
                            .inner;
                        if cancel_clicked {
                            self.confirm_clear_remote = false;
                        }
                        let confirm_clicked = ui
                            .add_enabled_ui(!self.clearing_remote, |ui| {
                                shared::danger_button(ui, tr(lang, "Confirm"), palette).clicked()
                            })
                            .inner;
                        if confirm_clicked {
                            actions.push(LibraryAction::ConfirmClearHistory);
                        }
                        ui.label(
                            RichText::new(tr(lang, "Clear all?"))
                                .size(13.0)
                                .color(palette.danger),
                        );
                    } else if shared::icon_text_button(
                        ui,
                        Icon::Trash,
                        tr(lang, "Clear YouTube history"),
                        false,
                        palette,
                    )
                    .clicked()
                    {
                        self.confirm_clear_remote = true;
                    }
                }

                let (hist_icon, hist_lbl) = if env.settings.history_enabled {
                    (Icon::Pause, tr(lang, "Pause watch history"))
                } else {
                    (Icon::Play, tr(lang, "Resume watch history"))
                };
                if shared::icon_text_button(ui, hist_icon, hist_lbl, false, palette).clicked() {
                    actions.push(LibraryAction::ToggleHistoryEnabled);
                }
            });
        });

        ui.add_space(14.0);

        if let Some(err) = self.remote_hist_err.clone() {
            if shared::error_banner(ui, &err, Some(tr(lang, "Retry")), palette) {
                actions.push(LibraryAction::RetryHistory);
            }
            return;
        }

        if self.remote_hist_loading {
            shared::loading_spinner(ui, tr(lang, "Loading..."), palette);
            return;
        }

        let q_lower = self.filter_q.trim().to_lowercase();
        let skip_client_filter = self
            .remote_hist_search_q
            .as_deref()
            .is_some_and(|sq| sq == self.filter_q.trim());

        let filtered: Vec<VideoItem> = self
            .remote_hist_items
            .iter()
            .filter(|v| {
                skip_client_filter
                    || q_lower.is_empty()
                    || v.title.to_lowercase().contains(&q_lower)
                    || v.channel_name.to_lowercase().contains(&q_lower)
            })
            .cloned()
            .collect();

        if filtered.is_empty() {
            let msg = if !q_lower.is_empty() {
                tr(lang, "No matching videos.")
            } else {
                tr(lang, "No remote history entries found.")
            };
            shared::empty_state(ui, Icon::History, msg, None, palette);
            return;
        }

        let gap = 14.0;
        let avail_w = ui.available_width().max(240.0);
        let cols = shared::responsive_grid_columns(avail_w, 260.0, gap);
        let card_w = ((avail_w - gap * (cols.saturating_sub(1) as f32)) / (cols as f32)).max(180.0);

        for (ridx, row) in filtered.chunks(cols).enumerate() {
            ui.push_id(("lib_hist_row", ridx), |ui| {
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    for video in row {
                        let vid_id = video.id.clone();
                        let removing = self.removing_ids.contains(&vid_id);
                        ui.allocate_ui_with_layout(
                            vec2(card_w, 0.0),
                            Layout::top_down(Align::LEFT),
                            |ui| {
                                ui.set_width(card_w);
                                cards.video_card(ui, video, card_w, env);
                                ui.add_space(4.0);
                                let clicked = ui
                                    .add_enabled_ui(!removing, |ui| {
                                        compact_action_button(
                                            ui,
                                            Icon::Trash,
                                            tr(lang, "Remove"),
                                            palette,
                                        )
                                        .clicked()
                                    })
                                    .inner;
                                if clicked {
                                    actions.push(LibraryAction::RemoveHistoryItem(vid_id));
                                }
                            },
                        );
                    }
                });
            });
            ui.add_space(16.0);
        }

        if let Some(err) = self.remote_hist_more_err.clone() {
            ui.add_space(6.0);
            shared::error_banner(ui, &err, None, palette);
        }

        if let Some(tok) = self.remote_hist_cont.clone() {
            let can_auto = env.settings.infinite_scroll
                && !self.remote_hist_loading
                && !self.remote_hist_loading_more
                && self.remote_hist_more_err.is_none()
                && self.remote_hist_items.len() < MAX_HISTORY_ITEMS
                && self.inf_triggered.as_deref() != Some(tok.as_str());
            if can_auto {
                let (sentinel_rect, _) = ui
                    .allocate_exact_size(vec2(ui.available_width().max(1.0), 1.0), Sense::hover());
                if ui.clip_rect().bottom() + 260.0 >= sentinel_rect.top() {
                    actions.push(LibraryAction::LoadMoreHistory(tok.clone()));
                }
            }

            ui.add_space(12.0);
            ui.vertical_centered(|ui| {
                let lbl = if self.remote_hist_loading_more {
                    tr(lang, "Loading...")
                } else if self.remote_hist_more_err.is_some() {
                    tr(lang, "Retry")
                } else {
                    tr(lang, "Load more")
                };
                let clicked = ui
                    .add_enabled_ui(!self.remote_hist_loading_more, |ui| {
                        shared::secondary_button(ui, lbl, palette).clicked()
                    })
                    .inner;
                if clicked {
                    actions.push(LibraryAction::LoadMoreHistory(tok));
                }
            });
            ui.add_space(16.0);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_owned_playlists_tab(
        &mut self,
        ui: &mut egui::Ui,
        lang: &str,
        cards: &mut CardsState,
        env: &mut UiEnv<'_>,
        palette: Palette,
        actions: &mut Vec<LibraryAction>,
        open_auth_connect: &mut bool,
    ) {
        if env.auth.has_web {
            shared::card_frame(palette).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(8.0, 8.0);

                    let name_resp = ui.add(
                        TextEdit::singleline(&mut self.new_playlist_name)
                            .desired_width(240.0)
                            .interactive(!self.creating_pl)
                            .hint_text(tr(lang, "New playlist name")),
                    );
                    let enter =
                        name_resp.lost_focus() && ui.ctx().input(|i| i.key_pressed(Key::Enter));

                    ui.add_enabled_ui(!self.creating_pl, |ui| {
                        ComboBox::from_id_salt("yt_lib_create_pl_privacy")
                            .width(120.0)
                            .selected_text(privacy_label(self.new_pl_privacy, lang))
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut self.new_pl_privacy,
                                    PlaylistPrivacy::Private,
                                    tr(lang, "Private"),
                                );
                                ui.selectable_value(
                                    &mut self.new_pl_privacy,
                                    PlaylistPrivacy::Unlisted,
                                    tr(lang, "Unlisted"),
                                );
                                ui.selectable_value(
                                    &mut self.new_pl_privacy,
                                    PlaylistPrivacy::Public,
                                    tr(lang, "Public"),
                                );
                            });
                    });

                    let can_create = !self.creating_pl && !self.new_playlist_name.trim().is_empty();
                    let btn_lbl = if self.creating_pl {
                        tr(lang, "Creating...")
                    } else {
                        tr(lang, "Create playlist")
                    };
                    let clicked = ui
                        .add_enabled_ui(can_create, |ui| {
                            primary_icon_button(ui, Icon::Plus, btn_lbl, palette).clicked()
                        })
                        .inner;
                    if (clicked || enter) && can_create {
                        actions.push(LibraryAction::CreatePlaylist);
                    }
                });
            });
        } else {
            shared::card_frame(palette).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(tr(lang, "Connect Browser or Cookies to manage playlists"))
                            .size(13.0)
                            .color(palette.text_secondary),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if shared::secondary_button(ui, tr(lang, "Connect another method"), palette)
                            .clicked()
                        {
                            *open_auth_connect = true;
                        }
                    });
                });
            });
        }

        ui.add_space(14.0);
        self.render_playlists_section_header(ui, tr(lang, "Playlists"), lang, palette, actions);
        ui.add_space(10.0);

        let owned: Vec<PlaylistItem> = env.auth.cloud_owned_playlists.clone();
        if let Some(err) = self.playlists_err.clone() {
            if shared::error_banner(ui, &err, Some(tr(lang, "Retry")), palette) {
                actions.push(LibraryAction::RefreshPlaylists);
            }
            return;
        }

        if self.playlists_loading && owned.is_empty() {
            shared::loading_spinner(ui, tr(lang, "Loading..."), palette);
            return;
        }

        if owned.is_empty() {
            shared::empty_state(
                ui,
                Icon::Playlist,
                tr(lang, "No YouTube playlists found."),
                None,
                palette,
            );
            return;
        }

        let has_web = env.auth.has_web;
        let gap = 14.0;
        let avail_w = ui.available_width().max(240.0);
        let cols = shared::responsive_grid_columns(avail_w, 260.0, gap);
        let card_w = ((avail_w - gap * (cols.saturating_sub(1) as f32)) / (cols as f32)).max(180.0);

        for (ridx, row) in owned.chunks(cols).enumerate() {
            ui.push_id(("lib_owned_row", ridx), |ui| {
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    for rpl in row {
                        let pid = rpl.id.clone();
                        let pl_title = rpl.title.clone();
                        let is_renaming = self.renaming_id.as_deref() == Some(pid.as_str());
                        let is_confirming_del =
                            self.confirm_delete_id.as_deref() == Some(pid.as_str());
                        let is_busy_this = self.busy_pl_id.as_deref() == Some(pid.as_str());
                        let any_busy = self.busy_pl_id.is_some();

                        ui.allocate_ui_with_layout(
                            vec2(card_w, 0.0),
                            Layout::top_down(Align::LEFT),
                            |ui| {
                                ui.set_width(card_w);
                                cards.playlist_card(ui, rpl, card_w, env);

                                if has_web {
                                    ui.add_space(6.0);
                                    if is_renaming {
                                        ui.horizontal_wrapped(|ui| {
                                            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                                            let input_resp = ui.add(
                                                TextEdit::singleline(&mut self.rename_draft)
                                                    .desired_width((card_w - 10.0).max(120.0))
                                                    .interactive(!is_busy_this),
                                            );
                                            let enter = input_resp.lost_focus()
                                                && ui.ctx().input(|i| i.key_pressed(Key::Enter));
                                            let trimmed = self.rename_draft.trim().to_string();
                                            let can_save = !is_busy_this && !trimmed.is_empty();
                                            let save_clicked = ui
                                                .add_enabled_ui(can_save, |ui| {
                                                    shared::primary_button(
                                                        ui,
                                                        tr(lang, "Save"),
                                                        palette,
                                                    )
                                                    .clicked()
                                                })
                                                .inner;
                                            if (save_clicked || enter) && can_save {
                                                actions.push(LibraryAction::SubmitRenamePlaylist {
                                                    pid: pid.clone(),
                                                    new_name: trimmed,
                                                });
                                            }
                                            let cancel_clicked = ui
                                                .add_enabled_ui(!is_busy_this, |ui| {
                                                    shared::secondary_button(
                                                        ui,
                                                        tr(lang, "Cancel"),
                                                        palette,
                                                    )
                                                    .clicked()
                                                })
                                                .inner;
                                            if cancel_clicked {
                                                self.renaming_id = None;
                                            }
                                        });
                                    } else {
                                        ui.horizontal_wrapped(|ui| {
                                            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                                            let rename_clicked = ui
                                                .add_enabled_ui(!any_busy, |ui| {
                                                    compact_action_button(
                                                        ui,
                                                        Icon::Edit,
                                                        tr(lang, "Rename"),
                                                        palette,
                                                    )
                                                    .clicked()
                                                })
                                                .inner;
                                            if rename_clicked {
                                                self.confirm_delete_id = None;
                                                self.rename_draft = pl_title.clone();
                                                self.renaming_id = Some(pid.clone());
                                            }

                                            if is_confirming_del {
                                                let lbl = if is_busy_this {
                                                    tr(lang, "Deleting...")
                                                } else {
                                                    tr(lang, "Confirm")
                                                };
                                                let conf_clicked = ui
                                                    .add_enabled_ui(!is_busy_this, |ui| {
                                                        shared::danger_button(ui, lbl, palette)
                                                            .clicked()
                                                    })
                                                    .inner;
                                                if conf_clicked {
                                                    actions.push(
                                                        LibraryAction::ConfirmDeletePlaylist(
                                                            pid.clone(),
                                                        ),
                                                    );
                                                }
                                                let cancel_clicked = ui
                                                    .add_enabled_ui(!is_busy_this, |ui| {
                                                        shared::secondary_button(
                                                            ui,
                                                            tr(lang, "Cancel"),
                                                            palette,
                                                        )
                                                        .clicked()
                                                    })
                                                    .inner;
                                                if cancel_clicked {
                                                    self.confirm_delete_id = None;
                                                }
                                            } else {
                                                let del_clicked = ui
                                                    .add_enabled_ui(!any_busy, |ui| {
                                                        compact_action_button(
                                                            ui,
                                                            Icon::Trash,
                                                            tr(lang, "Delete"),
                                                            palette,
                                                        )
                                                        .clicked()
                                                    })
                                                    .inner;
                                                if del_clicked {
                                                    self.renaming_id = None;
                                                    self.confirm_delete_id = Some(pid.clone());
                                                }
                                            }
                                        });
                                    }
                                }
                            },
                        );
                    }
                });
            });
            ui.add_space(16.0);
        }
    }

    fn render_saved_playlists_tab(
        &mut self,
        ui: &mut egui::Ui,
        lang: &str,
        cards: &mut CardsState,
        env: &mut UiEnv<'_>,
        palette: Palette,
        actions: &mut Vec<LibraryAction>,
    ) {
        self.render_playlists_section_header(
            ui,
            tr(lang, "Saved Playlists"),
            lang,
            palette,
            actions,
        );
        ui.add_space(10.0);

        let saved: Vec<PlaylistItem> = env.auth.cloud_saved_playlists.clone();
        if let Some(err) = self.playlists_err.clone() {
            if shared::error_banner(ui, &err, Some(tr(lang, "Retry")), palette) {
                actions.push(LibraryAction::RefreshPlaylists);
            }
            return;
        }

        if self.playlists_loading && saved.is_empty() {
            shared::loading_spinner(ui, tr(lang, "Loading..."), palette);
            return;
        }

        if saved.is_empty() {
            shared::empty_state(
                ui,
                Icon::Playlist,
                tr(lang, "No saved playlists yet."),
                None,
                palette,
            );
            return;
        }

        let gap = 14.0;
        let avail_w = ui.available_width().max(240.0);
        let cols = shared::responsive_grid_columns(avail_w, 260.0, gap);
        let card_w = ((avail_w - gap * (cols.saturating_sub(1) as f32)) / (cols as f32)).max(180.0);

        for (ridx, row) in saved.chunks(cols).enumerate() {
            ui.push_id(("lib_saved_row", ridx), |ui| {
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    for spl in row {
                        let pid = spl.id.clone();
                        let is_removing = self.busy_pl_id.as_deref() == Some(pid.as_str());
                        let any_busy = self.busy_pl_id.is_some();

                        ui.allocate_ui_with_layout(
                            vec2(card_w, 0.0),
                            Layout::top_down(Align::LEFT),
                            |ui| {
                                ui.set_width(card_w);
                                cards.playlist_card(ui, spl, card_w, env);
                                ui.add_space(6.0);
                                let lbl = if is_removing {
                                    tr(lang, "Loading...")
                                } else {
                                    tr(lang, "Remove")
                                };
                                let clicked = ui
                                    .add_enabled_ui(!any_busy, |ui| {
                                        compact_action_button(ui, Icon::Trash, lbl, palette)
                                            .clicked()
                                    })
                                    .inner;
                                if clicked {
                                    actions.push(LibraryAction::RemoveSavedPlaylist(pid));
                                }
                            },
                        );
                    }
                });
            });
            ui.add_space(16.0);
        }
    }

    fn render_playlists_section_header(
        &self,
        ui: &mut egui::Ui,
        title: &str,
        lang: &str,
        palette: Palette,
        actions: &mut Vec<LibraryAction>,
    ) {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(title)
                    .size(16.5)
                    .strong()
                    .color(palette.text_primary),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let lbl = if self.playlists_loading {
                    tr(lang, "Refreshing...")
                } else {
                    tr(lang, "Refresh")
                };
                let clicked = ui
                    .add_enabled_ui(!self.playlists_loading, |ui| {
                        shared::icon_text_button(ui, Icon::Refresh, lbl, false, palette).clicked()
                    })
                    .inner;
                if clicked {
                    actions.push(LibraryAction::RefreshPlaylists);
                }
            });
        });
    }

    fn apply_action(&mut self, action: LibraryAction, env: &mut UiEnv<'_>) {
        match action {
            LibraryAction::SearchHistory(q) => {
                self.start_search_history(q, env);
            }
            LibraryAction::ClearHistorySearch => {
                self.filter_q.clear();
                if self.remote_hist_search_q.take().is_some() {
                    self.start_load_history(env);
                }
            }
            LibraryAction::ToggleHistoryEnabled => {
                let cur = env.settings.history_enabled;
                env.apply_settings(|st| st.history_enabled = !cur);
            }
            LibraryAction::ConfirmClearHistory => {
                if self.clearing_remote {
                    return;
                }
                self.clearing_remote = true;
                self.status_msg = None;
                let svc = env.svc.clone();
                svc.rt.clone().spawn(async move {
                    let res = svc
                        .yt
                        .clear_remote_history()
                        .await
                        .map_err(|e| e.to_string());
                    svc.emit(AppEvent::Custom(Box::new(LibraryEvent::HistoryCleared {
                        res,
                    })));
                });
            }
            LibraryAction::RefreshHistory => {
                self.remote_hist_search_q = None;
                self.start_load_history(env);
            }
            LibraryAction::RetryHistory => {
                if let Some(q) = self
                    .remote_hist_search_q
                    .clone()
                    .filter(|q| !q.trim().is_empty())
                {
                    self.start_search_history(q, env);
                } else {
                    self.start_load_history(env);
                }
            }
            LibraryAction::RemoveHistoryItem(video_id) => {
                if self.removing_ids.contains(&video_id) {
                    return;
                }
                self.removing_ids.insert(video_id.clone());
                let seq = self.remote_hist_seq;
                let svc = env.svc.clone();
                svc.rt.clone().spawn(async move {
                    let res = svc
                        .yt
                        .remove_from_remote_history(&video_id)
                        .await
                        .map_err(|e| e.to_string());
                    svc.emit(AppEvent::Custom(Box::new(
                        LibraryEvent::HistoryItemRemoved { seq, video_id, res },
                    )));
                });
            }
            LibraryAction::LoadMoreHistory(token) => {
                self.start_load_more_history(token, env);
            }
            LibraryAction::CreatePlaylist => {
                let name = self.new_playlist_name.trim().to_string();
                if name.is_empty() || self.creating_pl {
                    return;
                }
                self.creating_pl = true;
                self.status_msg = None;
                let privacy = self.new_pl_privacy;
                let svc = env.svc.clone();
                svc.rt.clone().spawn(async move {
                    let res = svc
                        .yt
                        .playlist_create(&name, privacy, &[])
                        .await
                        .map_err(|e| e.to_string());
                    svc.emit(AppEvent::Custom(Box::new(LibraryEvent::PlaylistCreated {
                        res,
                    })));
                });
            }
            LibraryAction::RefreshPlaylists => {
                self.start_refresh_playlists(env);
            }
            LibraryAction::SubmitRenamePlaylist { pid, new_name } => {
                if self.busy_pl_id.is_some() || new_name.is_empty() {
                    return;
                }
                self.busy_pl_id = Some(pid.clone());
                self.status_msg = None;
                let svc = env.svc.clone();
                svc.rt.clone().spawn(async move {
                    let res = svc
                        .yt
                        .playlist_rename(&pid, &new_name)
                        .await
                        .map_err(|e| e.to_string());
                    svc.emit(AppEvent::Custom(Box::new(LibraryEvent::PlaylistRenamed {
                        res,
                    })));
                });
            }
            LibraryAction::ConfirmDeletePlaylist(pid) => {
                if self.busy_pl_id.is_some() {
                    return;
                }
                self.busy_pl_id = Some(pid.clone());
                self.status_msg = None;
                let svc = env.svc.clone();
                svc.rt.clone().spawn(async move {
                    let res = svc
                        .yt
                        .playlist_delete(&pid)
                        .await
                        .map_err(|e| e.to_string());
                    svc.emit(AppEvent::Custom(Box::new(LibraryEvent::PlaylistDeleted {
                        res,
                    })));
                });
            }
            LibraryAction::RemoveSavedPlaylist(pid) => {
                if self.busy_pl_id.is_some() {
                    return;
                }
                self.busy_pl_id = Some(pid.clone());
                self.status_msg = None;
                let svc = env.svc.clone();
                svc.rt.clone().spawn(async move {
                    let res = svc
                        .yt
                        .playlist_save_to_library(&pid, false)
                        .await
                        .map_err(|e| e.to_string());
                    svc.emit(AppEvent::Custom(Box::new(
                        LibraryEvent::SavedPlaylistRemoved { res },
                    )));
                });
            }
        }
    }
}

fn compact_action_button(
    ui: &mut egui::Ui,
    icon: Icon,
    label: &str,
    palette: Palette,
) -> egui::Response {
    let fg = palette.text_primary;
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), FontId::proportional(12.0), fg);
    let icon_sz = 13.0;
    let gap = 5.0;
    let pad_x = 10.0;
    let total_w = pad_x * 2.0 + icon_sz + gap + galley.size().x;
    let (rect, resp) = ui.allocate_exact_size(vec2(total_w, 26.0), Sense::click());
    if ui.is_rect_visible(rect) {
        let bg = if resp.hovered() {
            palette.bg_card_hover
        } else {
            palette.bg_card
        };
        ui.painter().rect(
            rect,
            CornerRadius::same(13),
            bg,
            Stroke::new(1.0, palette.border),
            egui::StrokeKind::Inside,
        );
        let icon_rect = Rect::from_center_size(
            pos2(rect.left() + pad_x + icon_sz * 0.5, rect.center().y),
            Vec2::splat(icon_sz),
        );
        draw_icon(ui.painter(), icon_rect, icon, fg);
        let text_pos = pos2(
            icon_rect.right() + gap,
            rect.center().y - galley.size().y * 0.5,
        );
        ui.painter().galley(text_pos, galley, fg);
    }
    resp.on_hover_cursor(CursorIcon::PointingHand)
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
