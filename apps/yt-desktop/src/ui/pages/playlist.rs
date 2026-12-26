use crate::actions::refresh_cloud_playlists;
use crate::i18n::tr;
use crate::icons::{Icon, draw_icon, icon_button};
use crate::state::{AppEvent, Route};
use crate::theme::Palette;
use crate::ui::cards::CardsState;
use crate::ui::shared::{self, UiEnv};
use eframe::egui::{
    self, Align, Align2, Color32, ComboBox, CornerRadius, CursorIcon, FontId, Frame, Key, Layout,
    Margin, Rect, RichText, ScrollArea, Sense, TextEdit, Vec2, pos2, vec2,
};
use std::any::Any;
use std::collections::HashSet;
use yt_core::{
    Item, Page, PlaylistItem, PlaylistPage as RemotePlaylist, PlaylistPrivacy, VideoItem,
};

const MAX_PLAYLIST_ITEMS: usize = 400;

fn clean_playlist_id(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed
        .strip_prefix("VL")
        .filter(|rest| !rest.is_empty())
        .unwrap_or(trimmed)
}

fn format_video_count(n: usize) -> String {
    if n == 1 {
        "1 video".to_string()
    } else {
        format!("{n} videos")
    }
}

fn decrement_video_count_text(
    existing: Option<&str>,
    remaining_loaded: usize,
    has_more: bool,
) -> Option<String> {
    if !has_more {
        return None;
    }
    let raw = existing?.trim();
    let mut digits = String::new();
    let mut started = false;
    for ch in raw.chars() {
        if ch.is_ascii_digit() {
            digits.push(ch);
            started = true;
        } else if started && matches!(ch, ',' | '.' | ' ' | '\u{00a0}') {
            continue;
        } else if started {
            break;
        }
    }
    let parsed = digits.parse::<usize>().ok()?;
    let next = parsed.saturating_sub(1).max(remaining_loaded);
    Some(format_video_count(next))
}

fn privacy_option_label(p: Option<PlaylistPrivacy>, lang: &str) -> &'static str {
    match p {
        None => tr(lang, "Keep existing"),
        Some(PlaylistPrivacy::Public) => tr(lang, "Public"),
        Some(PlaylistPrivacy::Unlisted) => tr(lang, "Unlisted"),
        Some(PlaylistPrivacy::Private) => tr(lang, "Private"),
    }
}

enum PlaylistEvent {
    Loaded {
        seq: u64,
        pid: String,
        res: Result<RemotePlaylist, String>,
    },
    MoreLoaded {
        seq: u64,
        res: Result<Page, String>,
    },
    SaveToLibraryDone {
        seq: u64,
        previously_saved: bool,
        res: Result<(), String>,
    },
    DeleteDone {
        seq: u64,
        res: Result<(), String>,
    },
    RenameDone {
        seq: u64,
        new_name: String,
        res: Result<(), String>,
    },
    MetaUpdated {
        seq: u64,
        desc: String,
        res: Result<(), String>,
    },
    MoveDone {
        seq: u64,
        svid: String,
        delta: isize,
        res: Result<(), String>,
    },
    RemoveDone {
        seq: u64,
        svid: String,
        res: Result<(), String>,
    },
}

enum PlaylistAction {
    Retry,
    PlayAll,
    Shuffle,
    AddToQueue,
    ToggleSaveLibrary,
    ConfirmDelete,
    SubmitRename,
    SubmitMeta,
    MoveItem {
        svid: String,
        pred: Option<String>,
        delta: isize,
    },
    RemoveItem(String),
    LoadMore(String),
}

pub struct PlaylistPageState {
    loaded_pid: String,
    synced_auth_ver: u64,
    title: String,
    subtitle: Option<String>,
    playlist_info: Option<PlaylistItem>,
    remote_editable: bool,

    videos: Vec<VideoItem>,
    continuation: Option<String>,
    loading: bool,
    loading_more: bool,
    error: Option<String>,
    load_more_error: Option<String>,
    action_msg: Option<(bool, String)>,

    renaming: bool,
    rename_draft: String,
    saving_rename: bool,

    desc_draft: String,
    privacy_draft: Option<PlaylistPrivacy>,
    saving_meta: bool,
    saving_library: bool,

    confirm_delete: bool,
    deleting: bool,
    reordering_remote: bool,
    removing_svid: Option<String>,

    load_seq: u64,
    inf_triggered: Option<String>,
}

impl Default for PlaylistPageState {
    fn default() -> Self {
        Self::new()
    }
}

impl PlaylistPageState {
    pub fn new() -> Self {
        Self {
            loaded_pid: String::new(),
            synced_auth_ver: u64::MAX,
            title: String::new(),
            subtitle: None,
            playlist_info: None,
            remote_editable: false,
            videos: Vec::new(),
            continuation: None,
            loading: false,
            loading_more: false,
            error: None,
            load_more_error: None,
            action_msg: None,
            renaming: false,
            rename_draft: String::new(),
            saving_rename: false,
            desc_draft: String::new(),
            privacy_draft: None,
            saving_meta: false,
            saving_library: false,
            confirm_delete: false,
            deleting: false,
            reordering_remote: false,
            removing_svid: None,
            load_seq: 0,
            inf_triggered: None,
        }
    }

    pub fn handle_custom_event(&mut self, ev: &dyn Any, env: &mut UiEnv<'_>) -> bool {
        let Some(pl_ev) = ev.downcast_ref::<PlaylistEvent>() else {
            return false;
        };

        match pl_ev {
            PlaylistEvent::Loaded { seq, pid, res } => {
                if *seq != self.load_seq {
                    return true;
                }
                self.loading = false;
                self.loading_more = false;
                match res {
                    Ok(RemotePlaylist {
                        info,
                        description,
                        privacy,
                        videos,
                        continuation,
                        is_editable,
                    }) => {
                        let norm_title =
                            if pid == "WL" && info.title.eq_ignore_ascii_case("Watch later") {
                                "Watch Later".to_string()
                            } else {
                                info.title.clone()
                            };
                        self.title = norm_title.clone();
                        self.rename_draft = norm_title;
                        self.desc_draft = description.clone().unwrap_or_default();
                        self.privacy_draft = *privacy;
                        self.subtitle = description
                            .clone()
                            .filter(|d| !d.trim().is_empty())
                            .or_else(|| info.channel_name.clone());
                        let mut loaded = videos.clone();
                        let hit_cap = loaded.len() >= MAX_PLAYLIST_ITEMS;
                        loaded.truncate(MAX_PLAYLIST_ITEMS);
                        self.playlist_info = Some(info.clone());
                        self.remote_editable = *is_editable;
                        self.videos = loaded;
                        self.continuation = if hit_cap { None } else { continuation.clone() };
                        self.error = None;
                    }
                    Err(err) => {
                        self.error = Some(err.clone());
                    }
                }
            }
            PlaylistEvent::MoreLoaded { seq, res } => {
                if *seq != self.load_seq {
                    return true;
                }
                self.loading_more = false;
                match res {
                    Ok(page) => {
                        let mut seen: HashSet<String> = self
                            .videos
                            .iter()
                            .map(|v| v.set_video_id.clone().unwrap_or_else(|| v.id.clone()))
                            .collect();
                        for it in &page.items {
                            if self.videos.len() >= MAX_PLAYLIST_ITEMS {
                                break;
                            }
                            if let Item::Video(v) = it {
                                let key = v.set_video_id.clone().unwrap_or_else(|| v.id.clone());
                                if seen.insert(key) {
                                    self.videos.push(v.clone());
                                }
                            }
                        }
                        let hit_cap = self.videos.len() >= MAX_PLAYLIST_ITEMS;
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
            PlaylistEvent::SaveToLibraryDone {
                seq,
                previously_saved,
                res,
            } => {
                if *seq != self.load_seq {
                    return true;
                }
                self.saving_library = false;
                match res {
                    Ok(()) => {
                        refresh_cloud_playlists(env.svc);
                        let msg = if *previously_saved {
                            env.tr("Removed from playlist").to_string()
                        } else {
                            env.tr("Saved").to_string()
                        };
                        env.toast(msg);
                    }
                    Err(err) => {
                        self.action_msg = Some((true, err.clone()));
                    }
                }
            }
            PlaylistEvent::DeleteDone { seq, res } => {
                if *seq != self.load_seq {
                    return true;
                }
                match res {
                    Ok(()) => {
                        self.deleting = false;
                        self.confirm_delete = false;
                        refresh_cloud_playlists(env.svc);
                        env.nav.bump_playlists();
                        env.nav.back();
                    }
                    Err(err) => {
                        self.deleting = false;
                        self.confirm_delete = false;
                        self.action_msg = Some((true, err.clone()));
                    }
                }
            }
            PlaylistEvent::RenameDone { seq, new_name, res } => {
                if *seq != self.load_seq {
                    return true;
                }
                self.saving_rename = false;
                match res {
                    Ok(()) => {
                        self.title = new_name.clone();
                        self.rename_draft = new_name.clone();
                        self.renaming = false;
                        refresh_cloud_playlists(env.svc);
                        env.nav.bump_playlists();
                        let msg = env.tr("Playlist renamed").to_string();
                        env.toast(msg);
                    }
                    Err(err) => {
                        self.action_msg = Some((true, err.clone()));
                    }
                }
            }
            PlaylistEvent::MetaUpdated { seq, desc, res } => {
                if *seq != self.load_seq {
                    return true;
                }
                self.saving_meta = false;
                match res {
                    Ok(()) => {
                        self.subtitle = if desc.trim().is_empty() {
                            self.playlist_info
                                .as_ref()
                                .and_then(|i| i.channel_name.clone())
                        } else {
                            Some(desc.clone())
                        };
                        let msg = env.tr("Metadata saved").to_string();
                        env.toast(msg);
                    }
                    Err(err) => {
                        self.action_msg = Some((true, err.clone()));
                    }
                }
            }
            PlaylistEvent::MoveDone {
                seq,
                svid,
                delta,
                res,
            } => {
                if *seq != self.load_seq {
                    return true;
                }
                self.reordering_remote = false;
                match res {
                    Ok(()) => {
                        if let Some(pos) = self
                            .videos
                            .iter()
                            .position(|x| x.set_video_id.as_deref() == Some(svid.as_str()))
                            && let Some(dst) = pos.checked_add_signed(*delta)
                            && dst < self.videos.len()
                        {
                            self.videos.swap(pos, dst);
                        }
                    }
                    Err(err) => {
                        self.action_msg = Some((true, err.clone()));
                    }
                }
            }
            PlaylistEvent::RemoveDone { seq, svid, res } => {
                if *seq != self.load_seq {
                    return true;
                }
                if self.removing_svid.as_deref() == Some(svid.as_str()) {
                    self.removing_svid = None;
                }
                match res {
                    Ok(()) => {
                        self.videos
                            .retain(|x| x.set_video_id.as_deref() != Some(svid.as_str()));
                        let remaining = self.videos.len();
                        let has_more = self.continuation.is_some();
                        if let Some(info) = self.playlist_info.as_mut() {
                            info.video_count_text = decrement_video_count_text(
                                info.video_count_text.as_deref(),
                                remaining,
                                has_more,
                            );
                        }
                        let msg = env.tr("Removed from playlist").to_string();
                        env.toast(msg);
                    }
                    Err(err) => {
                        self.action_msg = Some((true, err.clone()));
                    }
                }
            }
        }

        true
    }

    fn start_load(&mut self, clean_pid: &str, env: &UiEnv<'_>) {
        self.loaded_pid = clean_pid.to_string();
        self.synced_auth_ver = env.auth.version;
        let seq = self.load_seq.wrapping_add(1);
        self.load_seq = seq;

        self.loading_more = false;
        self.reordering_remote = false;
        self.removing_svid = None;
        self.saving_rename = false;
        self.saving_meta = false;
        self.saving_library = false;
        self.deleting = false;
        self.confirm_delete = false;
        self.renaming = false;
        self.action_msg = None;
        self.error = None;
        self.load_more_error = None;
        self.inf_triggered = None;

        let wl_locked = clean_pid == "WL" && !env.auth.has_web;
        let ll_locked = clean_pid == "LL" && !env.auth.signed_in;
        if wl_locked || ll_locked {
            self.videos.clear();
            self.continuation = None;
            self.playlist_info = None;
            self.remote_editable = false;
            self.loading = false;
            return;
        }

        self.loading = true;
        let svc = env.svc.clone();
        let pid = clean_pid.to_string();
        svc.rt.clone().spawn(async move {
            let res = svc.yt.playlist(&pid).await.map_err(|e| e.to_string());
            svc.emit(AppEvent::Custom(Box::new(PlaylistEvent::Loaded {
                seq,
                pid,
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
            svc.emit(AppEvent::Custom(Box::new(PlaylistEvent::MoreLoaded {
                seq,
                res,
            })));
        });
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        playlist_id: &str,
        cards: &mut CardsState,
        env: &mut UiEnv<'_>,
    ) {
        let clean_pid = clean_playlist_id(playlist_id).to_string();
        if self.loaded_pid != clean_pid || self.synced_auth_ver != env.auth.version {
            self.start_load(&clean_pid, env);
        }

        let palette = env.palette;
        let lang = env.lang().to_string();
        let signed_in = env.auth.signed_in;
        let has_web = env.auth.has_web;
        let wl_locked = clean_pid == "WL" && !has_web;
        let ll_locked = clean_pid == "LL" && !signed_in;

        let mut actions: Vec<PlaylistAction> = Vec::new();
        let mut open_auth_connect = false;
        let mut open_auth_add = false;

        ScrollArea::vertical()
            .id_salt(("yt_playlist_scroll", &clean_pid))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                Frame::new()
                    .inner_margin(Margin::symmetric(20, 16))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());

                        if wl_locked {
                            shared::empty_state(
                                ui,
                                Icon::WatchLater,
                                tr(&lang, "Watch Later requires Browser or Cookies sign-in"),
                                None,
                                palette,
                            );
                            ui.vertical_centered(|ui| {
                                let lbl = if signed_in {
                                    tr(&lang, "Connect another method")
                                } else {
                                    tr(&lang, "Sign in")
                                };
                                if shared::primary_button(ui, lbl, palette).clicked() {
                                    if signed_in {
                                        open_auth_connect = true;
                                    } else {
                                        open_auth_add = true;
                                    }
                                }
                            });
                            return;
                        }

                        if ll_locked {
                            shared::empty_state(
                                ui,
                                Icon::Liked,
                                tr(&lang, "Sign in to view Liked Videos"),
                                None,
                                palette,
                            );
                            ui.vertical_centered(|ui| {
                                if shared::primary_button(ui, tr(&lang, "Sign in"), palette)
                                    .clicked()
                                {
                                    open_auth_add = true;
                                }
                            });
                            return;
                        }

                        if let Some(err) = self.error.clone() {
                            if shared::error_banner(ui, &err, Some(tr(&lang, "Retry")), palette) {
                                actions.push(PlaylistAction::Retry);
                            }
                            return;
                        }

                        if self.loading {
                            shared::loading_spinner(ui, tr(&lang, "Loading..."), palette);
                            return;
                        }

                        let can_edit = has_web && self.remote_editable;
                        let can_manage = can_edit && clean_pid != "WL" && clean_pid != "LL";
                        let is_saved = signed_in
                            && env
                                .auth
                                .cloud_saved_playlists
                                .iter()
                                .any(|p| clean_playlist_id(&p.id) == clean_pid);

                        self.render_header(
                            ui,
                            &clean_pid,
                            &lang,
                            can_manage,
                            is_saved,
                            palette,
                            &mut actions,
                        );

                        if can_manage {
                            ui.add_space(10.0);
                            self.render_manage_forms(ui, &lang, palette, &mut actions);
                        }

                        if let Some((is_err, msg)) = self.action_msg.clone() {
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
                        self.render_video_list(
                            ui,
                            &clean_pid,
                            &lang,
                            can_edit,
                            can_manage,
                            cards,
                            env,
                            palette,
                            &mut actions,
                        );
                    });
            });

        if open_auth_connect {
            env.auth.open_connect_method();
        } else if open_auth_add {
            env.auth.open_add_account();
        }

        for action in actions {
            self.apply_action(action, &clean_pid, env);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_header(
        &mut self,
        ui: &mut egui::Ui,
        clean_pid: &str,
        lang: &str,
        can_manage: bool,
        is_saved: bool,
        palette: Palette,
        actions: &mut Vec<PlaylistAction>,
    ) {
        let display_title = if clean_pid == "WL" && self.title.eq_ignore_ascii_case("Watch later") {
            tr(lang, "Watch Later").to_string()
        } else {
            self.title.clone()
        };
        let count_display = self
            .playlist_info
            .as_ref()
            .and_then(|i| i.video_count_text.clone())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format_video_count(self.videos.len()));

        shared::surface_frame(palette).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 10.0;

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(12.0, 8.0);

                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 3.0;
                    ui.label(
                        RichText::new(&display_title)
                            .size(21.0)
                            .strong()
                            .color(palette.text_primary),
                    );
                    if let Some(sub) = self.subtitle.as_deref().filter(|s| !s.trim().is_empty()) {
                        ui.label(RichText::new(sub).size(13.0).color(palette.text_secondary));
                    }
                    ui.label(
                        RichText::new(&count_display)
                            .size(12.5)
                            .color(palette.text_muted),
                    );
                });
            });

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 8.0);

                if !self.videos.is_empty() {
                    if primary_icon_button(ui, Icon::Play, tr(lang, "Play All"), palette).clicked()
                    {
                        actions.push(PlaylistAction::PlayAll);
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
                        actions.push(PlaylistAction::Shuffle);
                    }
                    if shared::icon_text_button(
                        ui,
                        Icon::Queue,
                        tr(lang, "Add to Queue"),
                        false,
                        palette,
                    )
                    .clicked()
                    {
                        actions.push(PlaylistAction::AddToQueue);
                    }
                }

                if clean_pid != "WL" && clean_pid != "LL" && !can_manage {
                    let (icon, lbl) = if is_saved {
                        (Icon::Check, tr(lang, "Saved"))
                    } else {
                        (Icon::Playlist, tr(lang, "Save playlist"))
                    };
                    let clicked = ui
                        .add_enabled_ui(!self.saving_library, |ui| {
                            shared::icon_text_button(ui, icon, lbl, is_saved, palette).clicked()
                        })
                        .inner;
                    if clicked {
                        actions.push(PlaylistAction::ToggleSaveLibrary);
                    }
                }

                if can_manage {
                    if self.confirm_delete {
                        ui.label(
                            RichText::new(tr(lang, "Delete?"))
                                .size(13.0)
                                .color(palette.danger),
                        );
                        let confirm_lbl = if self.deleting {
                            tr(lang, "Deleting...")
                        } else {
                            tr(lang, "Confirm")
                        };
                        let confirm_clicked = ui
                            .add_enabled_ui(!self.deleting, |ui| {
                                shared::danger_button(ui, confirm_lbl, palette).clicked()
                            })
                            .inner;
                        if confirm_clicked {
                            actions.push(PlaylistAction::ConfirmDelete);
                        }
                        let cancel_clicked = ui
                            .add_enabled_ui(!self.deleting, |ui| {
                                shared::secondary_button(ui, tr(lang, "Cancel"), palette).clicked()
                            })
                            .inner;
                        if cancel_clicked {
                            self.confirm_delete = false;
                        }
                    } else if shared::icon_text_button(
                        ui,
                        Icon::Trash,
                        tr(lang, "Delete"),
                        false,
                        palette,
                    )
                    .clicked()
                    {
                        self.confirm_delete = true;
                    }
                }
            });
        });
    }

    fn render_manage_forms(
        &mut self,
        ui: &mut egui::Ui,
        lang: &str,
        palette: Palette,
        actions: &mut Vec<PlaylistAction>,
    ) {
        shared::card_frame(palette).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 10.0;

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
                if self.renaming {
                    let input_resp = ui.add(
                        TextEdit::singleline(&mut self.rename_draft)
                            .desired_width(260.0)
                            .interactive(!self.saving_rename),
                    );
                    let enter =
                        input_resp.lost_focus() && ui.ctx().input(|i| i.key_pressed(Key::Enter));
                    let can_save = !self.saving_rename && !self.rename_draft.trim().is_empty();
                    let save_clicked = ui
                        .add_enabled_ui(can_save, |ui| {
                            shared::primary_button(ui, tr(lang, "Save"), palette).clicked()
                        })
                        .inner;
                    if (save_clicked || enter) && can_save {
                        actions.push(PlaylistAction::SubmitRename);
                    }
                    let cancel_clicked = ui
                        .add_enabled_ui(!self.saving_rename, |ui| {
                            shared::secondary_button(ui, tr(lang, "Cancel"), palette).clicked()
                        })
                        .inner;
                    if cancel_clicked {
                        self.renaming = false;
                    }
                } else if shared::icon_text_button(
                    ui,
                    Icon::Edit,
                    tr(lang, "Rename"),
                    false,
                    palette,
                )
                .clicked()
                {
                    self.rename_draft = self.title.clone();
                    self.renaming = true;
                }
            });

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
                ui.label(
                    RichText::new(tr(lang, "Privacy"))
                        .size(12.5)
                        .color(palette.text_secondary),
                );
                ui.add_enabled_ui(!self.saving_meta, |ui| {
                    ComboBox::from_id_salt("yt_playlist_meta_privacy")
                        .width(135.0)
                        .selected_text(privacy_option_label(self.privacy_draft, lang))
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut self.privacy_draft,
                                None,
                                tr(lang, "Keep existing"),
                            );
                            ui.selectable_value(
                                &mut self.privacy_draft,
                                Some(PlaylistPrivacy::Public),
                                tr(lang, "Public"),
                            );
                            ui.selectable_value(
                                &mut self.privacy_draft,
                                Some(PlaylistPrivacy::Unlisted),
                                tr(lang, "Unlisted"),
                            );
                            ui.selectable_value(
                                &mut self.privacy_draft,
                                Some(PlaylistPrivacy::Private),
                                tr(lang, "Private"),
                            );
                        });
                });

                let desc_w = (ui.available_width() - 180.0).clamp(180.0, 420.0);
                let desc_resp = ui.add(
                    TextEdit::singleline(&mut self.desc_draft)
                        .desired_width(desc_w)
                        .interactive(!self.saving_meta)
                        .hint_text(tr(lang, "Edit description")),
                );
                let enter = desc_resp.lost_focus() && ui.ctx().input(|i| i.key_pressed(Key::Enter));

                let save_clicked = ui
                    .add_enabled_ui(!self.saving_meta, |ui| {
                        shared::icon_text_button(
                            ui,
                            Icon::Check,
                            tr(lang, "Save metadata"),
                            false,
                            palette,
                        )
                        .clicked()
                    })
                    .inner;
                if (save_clicked || enter) && !self.saving_meta {
                    actions.push(PlaylistAction::SubmitMeta);
                }
            });
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn render_video_list(
        &mut self,
        ui: &mut egui::Ui,
        clean_pid: &str,
        lang: &str,
        can_edit: bool,
        can_manage: bool,
        cards: &mut CardsState,
        env: &mut UiEnv<'_>,
        palette: Palette,
        actions: &mut Vec<PlaylistAction>,
    ) {
        if self.videos.is_empty() {
            shared::empty_state(
                ui,
                Icon::Playlist,
                tr(lang, "No videos in this playlist."),
                None,
                palette,
            );
            return;
        }

        let total_w = ui.available_width().max(320.0);
        let list_len = self.videos.len();
        let videos_snapshot = self.videos.clone();

        for (vidx, video) in videos_snapshot.iter().enumerate() {
            let set_vid = video.set_video_id.clone();
            let has_edit_controls = can_edit && set_vid.is_some();
            let controls_w = if has_edit_controls {
                if can_manage { 104.0 } else { 36.0 }
            } else {
                0.0
            };
            let index_w = 32.0;
            let row_w = (total_w - index_w - controls_w - 20.0).max(240.0);

            ui.push_id(("pl_row", vidx, &video.id), |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;

                    let (idx_rect, _) = ui.allocate_exact_size(vec2(index_w, 24.0), Sense::hover());
                    ui.painter().text(
                        idx_rect.center(),
                        Align2::CENTER_CENTER,
                        format!("{}", vidx + 1),
                        FontId::proportional(13.0),
                        palette.text_muted,
                    );

                    let prev_route = env.nav.current();
                    ui.allocate_ui_with_layout(
                        vec2(row_w, 0.0),
                        Layout::top_down(Align::LEFT),
                        |ui| {
                            ui.set_width(row_w);
                            cards.video_row(ui, video, env);
                        },
                    );

                    let cur_route = env.nav.current();
                    let opened_this_video = cur_route != prev_route
                        && match &cur_route {
                            Route::Watch { video_id, .. } => video_id == &video.id,
                            Route::Shorts {
                                video_id: Some(sid),
                            } => sid == &video.id,
                            _ => false,
                        };
                    if opened_this_video {
                        let pl_arg = Some(clean_pid.to_string());
                        env.queue
                            .set_queue_and_play(self.videos.clone(), vidx, pl_arg.clone());
                        if let Some(slot) = env.nav.history.get_mut(env.nav.index) {
                            *slot = Route::watch(video.id.clone(), pl_arg);
                        }
                    }

                    if let Some(svid) = set_vid
                        && can_edit
                    {
                        if can_manage {
                            let pred_up = if vidx >= 2 {
                                videos_snapshot
                                    .get(vidx - 2)
                                    .and_then(|x| x.set_video_id.clone())
                            } else {
                                None
                            };
                            let can_move_up = vidx > 0 && (vidx == 1 || pred_up.is_some());
                            let pred_down = videos_snapshot
                                .get(vidx + 1)
                                .and_then(|x| x.set_video_id.clone());
                            let can_move_down = vidx + 1 < list_len && pred_down.is_some();

                            let up_clicked = ui
                                .add_enabled_ui(can_move_up && !self.reordering_remote, |ui| {
                                    icon_button(
                                        ui,
                                        Icon::ChevronUp,
                                        15.0,
                                        palette.text_secondary,
                                        tr(lang, "Move up"),
                                    )
                                    .clicked()
                                })
                                .inner;
                            if up_clicked {
                                actions.push(PlaylistAction::MoveItem {
                                    svid: svid.clone(),
                                    pred: pred_up,
                                    delta: -1,
                                });
                            }

                            let down_clicked = ui
                                .add_enabled_ui(can_move_down && !self.reordering_remote, |ui| {
                                    icon_button(
                                        ui,
                                        Icon::ChevronDown,
                                        15.0,
                                        palette.text_secondary,
                                        tr(lang, "Move down"),
                                    )
                                    .clicked()
                                })
                                .inner;
                            if down_clicked {
                                actions.push(PlaylistAction::MoveItem {
                                    svid: svid.clone(),
                                    pred: pred_down,
                                    delta: 1,
                                });
                            }
                        }

                        let removing_this = self.removing_svid.as_deref() == Some(svid.as_str());
                        let rm_clicked = ui
                            .add_enabled_ui(!removing_this, |ui| {
                                icon_button(
                                    ui,
                                    Icon::Trash,
                                    15.0,
                                    palette.text_secondary,
                                    tr(lang, "Remove"),
                                )
                                .clicked()
                            })
                            .inner;
                        if rm_clicked {
                            actions.push(PlaylistAction::RemoveItem(svid));
                        }
                    }
                });
            });
            ui.add_space(4.0);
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
                && self.videos.len() < MAX_PLAYLIST_ITEMS
                && self.inf_triggered.as_deref() != Some(tok.as_str());
            if can_auto {
                let (sentinel_rect, _) = ui
                    .allocate_exact_size(vec2(ui.available_width().max(1.0), 1.0), Sense::hover());
                if ui.clip_rect().bottom() + 260.0 >= sentinel_rect.top() {
                    actions.push(PlaylistAction::LoadMore(tok.clone()));
                }
            }

            ui.add_space(12.0);
            ui.vertical_centered(|ui| {
                let lbl = if self.loading_more {
                    tr(lang, "Loading...")
                } else if self.load_more_error.is_some() {
                    tr(lang, "Retry")
                } else {
                    tr(lang, "Load more")
                };
                let clicked = ui
                    .add_enabled_ui(!self.loading_more, |ui| {
                        shared::secondary_button(ui, lbl, palette).clicked()
                    })
                    .inner;
                if clicked {
                    actions.push(PlaylistAction::LoadMore(tok));
                }
            });
            ui.add_space(16.0);
        }
    }

    fn apply_action(&mut self, action: PlaylistAction, clean_pid: &str, env: &mut UiEnv<'_>) {
        match action {
            PlaylistAction::Retry => {
                self.start_load(clean_pid, env);
            }
            PlaylistAction::PlayAll => {
                if let Some(first) = self.videos.first() {
                    let first_id = first.id.clone();
                    let pl_arg = Some(clean_pid.to_string());
                    env.queue
                        .set_queue_and_play(self.videos.clone(), 0, pl_arg.clone());
                    env.navigate(Route::watch(first_id, pl_arg));
                }
            }
            PlaylistAction::Shuffle => {
                let pl_arg = Some(clean_pid.to_string());
                if let Some(first_vid) = env
                    .queue
                    .start_shuffled_queue(self.videos.clone(), pl_arg.clone())
                {
                    env.navigate(Route::watch(first_vid.id, pl_arg));
                }
            }
            PlaylistAction::AddToQueue => {
                let count = self.videos.len();
                for v in self.videos.iter().cloned() {
                    env.queue.enqueue_end(v);
                }
                let lbl = env.tr("Added to queue").to_string();
                env.toast(format!("{lbl}: {count}"));
            }
            PlaylistAction::ToggleSaveLibrary => {
                if !env.auth.signed_in {
                    env.auth.open_add_account();
                    return;
                }
                if self.saving_library {
                    return;
                }
                let currently_saved = env
                    .auth
                    .cloud_saved_playlists
                    .iter()
                    .any(|p| clean_playlist_id(&p.id) == clean_pid);
                self.saving_library = true;
                self.action_msg = None;
                let seq = self.load_seq;
                let svc = env.svc.clone();
                let pid = clean_pid.to_string();
                svc.rt.clone().spawn(async move {
                    let res = svc
                        .yt
                        .playlist_save_to_library(&pid, !currently_saved)
                        .await
                        .map_err(|e| e.to_string());
                    svc.emit(AppEvent::Custom(Box::new(
                        PlaylistEvent::SaveToLibraryDone {
                            seq,
                            previously_saved: currently_saved,
                            res,
                        },
                    )));
                });
            }
            PlaylistAction::ConfirmDelete => {
                if self.deleting {
                    return;
                }
                self.deleting = true;
                self.action_msg = None;
                let seq = self.load_seq;
                let svc = env.svc.clone();
                let pid = clean_pid.to_string();
                svc.rt.clone().spawn(async move {
                    let res = svc
                        .yt
                        .playlist_delete(&pid)
                        .await
                        .map_err(|e| e.to_string());
                    svc.emit(AppEvent::Custom(Box::new(PlaylistEvent::DeleteDone {
                        seq,
                        res,
                    })));
                });
            }
            PlaylistAction::SubmitRename => {
                if self.saving_rename {
                    return;
                }
                let new_name = self.rename_draft.trim().to_string();
                if new_name.is_empty() {
                    return;
                }
                self.saving_rename = true;
                self.action_msg = None;
                let seq = self.load_seq;
                let svc = env.svc.clone();
                let pid = clean_pid.to_string();
                svc.rt.clone().spawn(async move {
                    let res = svc
                        .yt
                        .playlist_rename(&pid, &new_name)
                        .await
                        .map_err(|e| e.to_string());
                    svc.emit(AppEvent::Custom(Box::new(PlaylistEvent::RenameDone {
                        seq,
                        new_name,
                        res,
                    })));
                });
            }
            PlaylistAction::SubmitMeta => {
                if self.saving_meta {
                    return;
                }
                self.saving_meta = true;
                self.action_msg = None;
                let seq = self.load_seq;
                let svc = env.svc.clone();
                let pid = clean_pid.to_string();
                let desc = self.desc_draft.clone();
                let priv_val = self.privacy_draft;
                svc.rt.clone().spawn(async move {
                    let res = svc
                        .yt
                        .playlist_update_meta(&pid, Some(&desc), priv_val)
                        .await
                        .map_err(|e| e.to_string());
                    svc.emit(AppEvent::Custom(Box::new(PlaylistEvent::MetaUpdated {
                        seq,
                        desc,
                        res,
                    })));
                });
            }
            PlaylistAction::MoveItem { svid, pred, delta } => {
                if self.reordering_remote {
                    return;
                }
                self.reordering_remote = true;
                self.action_msg = None;
                let seq = self.load_seq;
                let svc = env.svc.clone();
                let pid = clean_pid.to_string();
                svc.rt.clone().spawn(async move {
                    let res = svc
                        .yt
                        .playlist_move_video(&pid, &svid, pred.as_deref())
                        .await
                        .map_err(|e| e.to_string());
                    svc.emit(AppEvent::Custom(Box::new(PlaylistEvent::MoveDone {
                        seq,
                        svid,
                        delta,
                        res,
                    })));
                });
            }
            PlaylistAction::RemoveItem(svid) => {
                if self.removing_svid.as_deref() == Some(svid.as_str()) {
                    return;
                }
                self.removing_svid = Some(svid.clone());
                self.action_msg = None;
                let seq = self.load_seq;
                let svc = env.svc.clone();
                let pid = clean_pid.to_string();
                svc.rt.clone().spawn(async move {
                    let res = svc
                        .yt
                        .playlist_remove_videos(&pid, &[svid.as_str()])
                        .await
                        .map_err(|e| e.to_string());
                    svc.emit(AppEvent::Custom(Box::new(PlaylistEvent::RemoveDone {
                        seq,
                        svid,
                        res,
                    })));
                });
            }
            PlaylistAction::LoadMore(token) => {
                self.start_load_more(token, env);
            }
        }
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
