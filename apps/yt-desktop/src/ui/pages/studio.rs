use crate::icons::{Icon, draw_icon, icon_button};
use crate::platform;
use crate::state::{AppEvent, AuthState, Route};
use crate::theme::Palette;
use crate::ui::shared::{self, UiEnv};
use chrono::{DateTime, Local, NaiveDateTime, SecondsFormat, TimeZone, Utc};
use eframe::egui::{
    self, Align, Color32, ComboBox, CornerRadius, CursorIcon, FontId, Frame, Id, Key, Layout,
    Margin, Rect, Response, RichText, ScrollArea, Sense, Stroke, StrokeKind, TextEdit, Ui, Vec2,
    load::SizedTexture, pos2, vec2,
};
use std::any::Any;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use yt_core::json::compact_number;
use yt_core::studio::{DEFAULT_VIDEO_CATEGORIES, MAX_THUMBNAIL_BYTES, guess_media_mime_from_ext};
use yt_core::{
    StudioBackend, StudioOAuthConfig, StudioPrivacy, StudioVideoCategory, StudioVideoItem,
    StudioVideoListPage, StudioVideoMetadataUpdate, YtClient,
};
use yt_store::{UploadJobSnapshot, UploadRequest, UploadStatus};

const VIDEO_EXTS: &[&str] = &[
    "mp4", "mov", "mkv", "webm", "avi", "m4v", "flv", "wmv", "3gp",
];
const IMAGE_EXTS: &[&str] = &["jpg", "jpeg", "png", "webp"];
const DEFAULT_CATEGORY_ID: &str = "22";

#[derive(Clone, Debug)]
struct PickedFile {
    path: PathBuf,
    name: String,
    mime: String,
    size: u64,
}

#[derive(Clone, Debug)]
struct PickedThumbnail {
    file: PickedFile,
    bytes: Vec<u8>,
    cache_key: String,
}

enum StudioEvent {
    CategoriesLoaded {
        cats: Vec<StudioVideoCategory>,
    },
    OAuthFinished {
        seq: u64,
        res: Result<(), String>,
    },
    Disconnected {
        seq: u64,
    },
    UploadVideoPicked {
        seq: u64,
        res: Option<Result<PickedFile, String>>,
    },
    UploadThumbPicked {
        seq: u64,
        res: Option<Result<PickedThumbnail, String>>,
    },
    VideosLoaded {
        seq: u64,
        res: Result<StudioVideoListPage, String>,
    },
    VideosMoreLoaded {
        seq: u64,
        res: Result<StudioVideoListPage, String>,
    },
    VideoDeleted {
        video_id: String,
        res: Result<(), String>,
    },
    EditVideoLoaded {
        seq: u64,
        video_id: String,
        video_res: Result<StudioVideoItem, String>,
        cats_res: Result<Vec<StudioVideoCategory>, String>,
    },
    EditThumbPicked {
        seq: u64,
        res: Option<Result<PickedThumbnail, String>>,
    },
    EditVideoSaved {
        seq: u64,
        res: Result<StudioVideoItem, String>,
    },
}

struct EditModalState {
    open: bool,
    video_id: Option<String>,
    load_seq: u64,
    thumb_seq: u64,
    loading: bool,
    saving: bool,
    picking_thumb: bool,
    err: Option<String>,
    title: String,
    description: String,
    privacy: StudioPrivacy,
    schedule_input: String,
    had_publish_at: bool,
    is_draft: bool,
    tags_text: String,
    category_id: String,
    made_for_kids: bool,
    allow_comments: bool,
    backend: StudioBackend,
    existing_thumb: Option<String>,
    picked_thumb: Option<PickedThumbnail>,
}

impl Default for EditModalState {
    fn default() -> Self {
        Self {
            open: false,
            video_id: None,
            load_seq: 0,
            thumb_seq: 0,
            loading: false,
            saving: false,
            picking_thumb: false,
            err: None,
            title: String::new(),
            description: String::new(),
            privacy: StudioPrivacy::Private,
            schedule_input: String::new(),
            had_publish_at: false,
            is_draft: false,
            tags_text: String::new(),
            category_id: DEFAULT_CATEGORY_ID.to_string(),
            made_for_kids: false,
            allow_comments: true,
            backend: StudioBackend::DataApiV3,
            existing_thumb: None,
            picked_thumb: None,
        }
    }
}

impl EditModalState {
    fn close(&mut self) {
        self.open = false;
        self.video_id = None;
        self.loading = false;
        self.saving = false;
        self.picking_thumb = false;
        self.err = None;
        self.picked_thumb = None;
    }

    fn apply_item(&mut self, item: &StudioVideoItem) {
        self.title = item.title.clone();
        self.description = item.description.clone();
        self.privacy = item.privacy;
        self.schedule_input = rfc3339_to_local_input(item.publish_at.as_deref());
        self.had_publish_at = item.publish_at.is_some();
        self.is_draft = item.is_draft;
        self.tags_text = item.tags.join(", ");
        self.category_id = item
            .category_id
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_CATEGORY_ID.to_string());
        self.made_for_kids = item.made_for_kids.unwrap_or(false);
        self.allow_comments = item.allow_comments.unwrap_or(true);
        self.backend = item.backend;
        self.existing_thumb = item.thumbnail.clone();
    }

    fn reset_blank(&mut self) {
        self.title.clear();
        self.description.clear();
        self.privacy = StudioPrivacy::Private;
        self.schedule_input.clear();
        self.had_publish_at = false;
        self.is_draft = false;
        self.tags_text.clear();
        self.category_id = DEFAULT_CATEGORY_ID.to_string();
        self.made_for_kids = false;
        self.allow_comments = true;
        self.backend = StudioBackend::DataApiV3;
        self.existing_thumb = None;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum VisibilityFilter {
    #[default]
    All,
    Public,
    Unlisted,
    Private,
    Draft,
}

pub struct StudioPageState {
    alive: Arc<AtomicBool>,
    categories: Vec<StudioVideoCategory>,
    prev_cat_oauth: bool,
    studio_banner: Option<(bool, String)>,

    oauth_client_id: String,
    oauth_client_secret: String,
    oauth_waiting: bool,
    oauth_err: Option<String>,
    oauth_cancel_flag: Option<Arc<AtomicBool>>,
    oauth_seq: u64,
    disconnecting: bool,
    disconnect_seq: u64,

    upload_video: Option<PickedFile>,
    upload_thumb: Option<PickedThumbnail>,
    picking_video: bool,
    picking_thumb: bool,
    video_pick_seq: u64,
    thumb_pick_seq: u64,
    upload_title: String,
    upload_description: String,
    upload_privacy: StudioPrivacy,
    upload_schedule: String,
    upload_tags: String,
    upload_category_id: String,
    upload_made_for_kids: bool,
    upload_form_err: Option<String>,

    uploads_initialized: bool,
    completed_upload_ids: HashSet<String>,

    videos: Vec<StudioVideoItem>,
    videos_next_token: Option<String>,
    videos_loading: bool,
    videos_loading_more: bool,
    videos_err: Option<String>,
    videos_more_err: Option<String>,
    videos_reload_tick: u64,
    videos_load_seq: u64,
    last_videos_key: Option<(u64, u64, bool, bool)>,
    search_query: String,
    visibility_filter: VisibilityFilter,
    confirm_delete_id: Option<String>,
    deleting_id: Option<String>,
    copied_video: Option<(String, Instant)>,

    edit_modal: EditModalState,
}

impl Default for StudioPageState {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for StudioPageState {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::SeqCst);
        if let Some(flag) = self.oauth_cancel_flag.take() {
            flag.store(true, Ordering::SeqCst);
        }
    }
}

impl StudioPageState {
    pub fn new() -> Self {
        Self {
            alive: Arc::new(AtomicBool::new(true)),
            categories: default_categories(),
            prev_cat_oauth: false,
            studio_banner: None,
            oauth_client_id: String::new(),
            oauth_client_secret: String::new(),
            oauth_waiting: false,
            oauth_err: None,
            oauth_cancel_flag: None,
            oauth_seq: 0,
            disconnecting: false,
            disconnect_seq: 0,
            upload_video: None,
            upload_thumb: None,
            picking_video: false,
            picking_thumb: false,
            video_pick_seq: 0,
            thumb_pick_seq: 0,
            upload_title: String::new(),
            upload_description: String::new(),
            upload_privacy: StudioPrivacy::Private,
            upload_schedule: String::new(),
            upload_tags: String::new(),
            upload_category_id: DEFAULT_CATEGORY_ID.to_string(),
            upload_made_for_kids: false,
            upload_form_err: None,
            uploads_initialized: false,
            completed_upload_ids: HashSet::new(),
            videos: Vec::new(),
            videos_next_token: None,
            videos_loading: false,
            videos_loading_more: false,
            videos_err: None,
            videos_more_err: None,
            videos_reload_tick: 0,
            videos_load_seq: 0,
            last_videos_key: None,
            search_query: String::new(),
            visibility_filter: VisibilityFilter::All,
            confirm_delete_id: None,
            deleting_id: None,
            copied_video: None,
            edit_modal: EditModalState::default(),
        }
    }

    pub fn dismiss_popovers(&mut self) -> bool {
        if self.edit_modal.open {
            if !self.edit_modal.saving {
                self.edit_modal.close();
            }
            return true;
        }
        false
    }

    pub fn handle_custom_event(&mut self, ev: &dyn Any, env: &mut UiEnv<'_>) -> bool {
        let Some(studio_ev) = ev.downcast_ref::<StudioEvent>() else {
            return false;
        };
        match studio_ev {
            StudioEvent::CategoriesLoaded { cats } => {
                if !cats.is_empty() {
                    self.categories = cats.clone();
                }
            }
            StudioEvent::OAuthFinished { seq, res } => {
                if *seq != self.oauth_seq {
                    return true;
                }
                self.oauth_cancel_flag = None;
                self.oauth_waiting = false;
                match res {
                    Ok(()) => {
                        self.oauth_err = None;
                        env.auth.sync_from_client(&env.svc.yt, &env.svc.store);
                    }
                    Err(err) => {
                        self.oauth_err = Some(err.clone());
                    }
                }
            }
            StudioEvent::Disconnected { seq } => {
                if *seq != self.disconnect_seq {
                    return true;
                }
                self.disconnecting = false;
                self.upload_video = None;
                self.upload_thumb = None;
                env.auth.active_uploads = env.svc.uploads.active_count();
                env.auth.sync_from_client(&env.svc.yt, &env.svc.store);
            }
            StudioEvent::UploadVideoPicked { seq, res } => {
                if *seq != self.video_pick_seq {
                    return true;
                }
                self.picking_video = false;
                match res {
                    None => {}
                    Some(Ok(file)) => {
                        if file.size == 0 {
                            self.upload_form_err = Some("Selected video file is empty".to_string());
                        } else {
                            if self.upload_title.trim().is_empty() {
                                let suggested = file_stem_title(&file.name);
                                if !suggested.is_empty() {
                                    self.upload_title = suggested;
                                }
                            }
                            self.upload_video = Some(file.clone());
                            self.upload_form_err = None;
                        }
                    }
                    Some(Err(err)) => {
                        self.upload_form_err = Some(err.clone());
                    }
                }
            }
            StudioEvent::UploadThumbPicked { seq, res } => {
                if *seq != self.thumb_pick_seq {
                    return true;
                }
                self.picking_thumb = false;
                match res {
                    None => {}
                    Some(Ok(thumb)) => {
                        self.upload_thumb = Some(thumb.clone());
                        self.upload_form_err = None;
                    }
                    Some(Err(err)) => {
                        self.upload_form_err = Some(err.clone());
                    }
                }
            }
            StudioEvent::VideosLoaded { seq, res } => {
                if *seq != self.videos_load_seq {
                    return true;
                }
                self.videos_loading = false;
                match res {
                    Ok(page) => {
                        self.videos = page.items.clone();
                        self.videos_next_token = page.next_page_token.clone();
                        self.videos_err = None;
                    }
                    Err(err) => {
                        self.videos_err = Some(err.clone());
                    }
                }
            }
            StudioEvent::VideosMoreLoaded { seq, res } => {
                if *seq != self.videos_load_seq {
                    return true;
                }
                self.videos_loading_more = false;
                match res {
                    Ok(page) => {
                        let seen: HashSet<String> =
                            self.videos.iter().map(|v| v.video_id.clone()).collect();
                        for item in &page.items {
                            if !seen.contains(&item.video_id) {
                                self.videos.push(item.clone());
                            }
                        }
                        self.videos_next_token = page.next_page_token.clone();
                        self.videos_more_err = None;
                    }
                    Err(err) => {
                        self.videos_more_err = Some(err.clone());
                    }
                }
            }
            StudioEvent::VideoDeleted { video_id, res } => {
                if self.deleting_id.as_deref() == Some(video_id.as_str()) {
                    self.deleting_id = None;
                }
                match res {
                    Ok(()) => {
                        self.videos.retain(|v| v.video_id != *video_id);
                        if self.confirm_delete_id.as_deref() == Some(video_id.as_str()) {
                            self.confirm_delete_id = None;
                        }
                        let msg = env.tr("Video deleted").to_string();
                        self.studio_banner = Some((false, msg));
                    }
                    Err(err) => {
                        self.studio_banner = Some((true, err.clone()));
                    }
                }
            }
            StudioEvent::EditVideoLoaded {
                seq,
                video_id,
                video_res,
                cats_res,
            } => {
                if !self.edit_modal.open
                    || *seq != self.edit_modal.load_seq
                    || self.edit_modal.video_id.as_deref() != Some(video_id.as_str())
                {
                    return true;
                }
                if let Ok(cats) = cats_res
                    && !cats.is_empty()
                {
                    self.categories = cats.clone();
                }
                match video_res {
                    Ok(item) => {
                        self.edit_modal.apply_item(item);
                        self.edit_modal.err = None;
                    }
                    Err(err) => {
                        self.edit_modal.err = Some(err.clone());
                    }
                }
                self.edit_modal.loading = false;
            }
            StudioEvent::EditThumbPicked { seq, res } => {
                if *seq != self.edit_modal.thumb_seq {
                    return true;
                }
                self.edit_modal.picking_thumb = false;
                if !self.edit_modal.open {
                    return true;
                }
                match res {
                    None => {}
                    Some(Ok(thumb)) => {
                        self.edit_modal.picked_thumb = Some(thumb.clone());
                        self.edit_modal.err = None;
                    }
                    Some(Err(err)) => {
                        self.edit_modal.err = Some(err.clone());
                    }
                }
            }
            StudioEvent::EditVideoSaved { seq, res } => {
                if *seq != self.edit_modal.load_seq {
                    return true;
                }
                self.edit_modal.saving = false;
                match res {
                    Ok(updated) => {
                        if let Some(slot) = self
                            .videos
                            .iter_mut()
                            .find(|v| v.video_id == updated.video_id)
                        {
                            *slot = updated.clone();
                        }
                        self.edit_modal.close();
                        let msg = env.tr("Video updated").to_string();
                        self.studio_banner = Some((false, msg));
                    }
                    Err(err) => {
                        self.edit_modal.err = Some(err.clone());
                    }
                }
            }
        }
        true
    }

    pub fn show(&mut self, ui: &mut egui::Ui, tab: &str, env: &mut UiEnv<'_>) {
        self.sync_effects(ui.ctx(), env);

        let cur_tab = normalize_tab(tab);
        let palette = env.palette;

        ScrollArea::vertical()
            .id_salt("studio_page_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                Frame::new()
                    .inner_margin(Margin::symmetric(20, 16))
                    .show(ui, |ui| {
                        let max_w = ui.available_width().min(1080.0);
                        ui.set_max_width(max_w);

                        self.show_header(ui, cur_tab, env, palette);
                        ui.add_space(12.0);

                        if let Some((is_err, msg)) = self.studio_banner.clone() {
                            if show_dismissible_banner(ui, is_err, &msg, env.tr("Close"), palette) {
                                self.studio_banner = None;
                            }
                            ui.add_space(12.0);
                        }

                        match cur_tab {
                            "upload" => self.show_upload_tab(ui, env, palette),
                            "queue" => self.show_queue_tab(ui, env, palette),
                            _ => self.show_videos_tab(ui, env, palette),
                        }

                        ui.add_space(24.0);
                    });
            });

        self.show_edit_modal(ui.ctx(), env);
    }

    fn sync_effects(&mut self, ctx: &egui::Context, env: &UiEnv<'_>) {
        if let Some((_, until)) = &self.copied_video {
            if Instant::now() >= *until {
                self.copied_video = None;
            } else {
                ctx.request_repaint_after(Duration::from_millis(120));
            }
        }

        let current_completed: HashSet<String> = env
            .uploads
            .iter()
            .filter(|j| j.status == UploadStatus::Completed)
            .map(|j| j.id.clone())
            .collect();
        if !self.uploads_initialized {
            self.uploads_initialized = true;
            self.completed_upload_ids = current_completed;
        } else {
            let newly_completed = current_completed
                .iter()
                .any(|id| !self.completed_upload_ids.contains(id));
            self.completed_upload_ids = current_completed;
            if newly_completed {
                self.videos_reload_tick = self.videos_reload_tick.wrapping_add(1);
            }
        }

        if env.auth.has_studio_oauth && !self.prev_cat_oauth {
            self.prev_cat_oauth = true;
            let svc = env.svc.clone();
            let alive = Arc::clone(&self.alive);
            svc.rt.clone().spawn(async move {
                if let Ok(cats) = svc.yt.studio_categories().await
                    && alive.load(Ordering::SeqCst)
                    && !cats.is_empty()
                {
                    svc.emit(AppEvent::Custom(Box::new(StudioEvent::CategoriesLoaded {
                        cats,
                    })));
                }
            });
        } else if !env.auth.has_studio_oauth {
            self.prev_cat_oauth = false;
        }

        let videos_key = (
            env.auth.version,
            self.videos_reload_tick,
            env.auth.has_studio_oauth,
            env.auth.has_web,
        );
        if self.last_videos_key.as_ref() != Some(&videos_key) {
            self.last_videos_key = Some(videos_key);
            self.videos_load_seq = self.videos_load_seq.wrapping_add(1);
            let seq = self.videos_load_seq;
            self.videos_loading_more = false;
            self.videos_more_err = None;
            self.confirm_delete_id = None;

            if !env.auth.has_studio_oauth && !env.auth.has_web {
                self.videos.clear();
                self.videos_next_token = None;
                self.videos_err = None;
                self.videos_loading = false;
            } else {
                self.videos_loading = true;
                self.videos_err = None;
                let svc = env.svc.clone();
                let alive = Arc::clone(&self.alive);
                svc.rt.clone().spawn(async move {
                    let res = svc
                        .yt
                        .studio_list_videos(None)
                        .await
                        .map_err(|e| e.to_string());
                    if alive.load(Ordering::SeqCst) {
                        svc.emit(AppEvent::Custom(Box::new(StudioEvent::VideosLoaded {
                            seq,
                            res,
                        })));
                    }
                });
            }
        }
    }

    fn show_header(&mut self, ui: &mut Ui, cur_tab: &str, env: &mut UiEnv<'_>, palette: Palette) {
        let upload_url = env.svc.yt.studio_web_upload_url();
        let channel_badge = connected_channel_display(&env.svc.yt, env.auth);

        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing = vec2(10.0, 8.0);
            let (icon_rect, _) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::hover());
            draw_icon(ui.painter(), icon_rect, Icon::Studio, palette.accent_red);

            ui.label(
                RichText::new(env.tr("Studio"))
                    .size(20.0)
                    .strong()
                    .color(palette.text_primary),
            );

            if let Some((ch_label, ch_avatar)) = channel_badge {
                Frame::new()
                    .fill(palette.bg_card)
                    .stroke(Stroke::new(1.0, palette.border))
                    .corner_radius(CornerRadius::same(14))
                    .inner_margin(Margin::symmetric(10, 4))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            if let Some(av) = ch_avatar.as_deref() {
                                shared::draw_avatar(
                                    ui,
                                    Some(av),
                                    &ch_label,
                                    18.0,
                                    env.images,
                                    palette,
                                );
                            }
                            ui.label(
                                RichText::new(&ch_label)
                                    .size(12.0)
                                    .color(palette.text_secondary),
                            );
                        });
                    });
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if shared::icon_text_button(
                    ui,
                    Icon::ExternalLink,
                    env.tr("Open browser uploader"),
                    false,
                    palette,
                )
                .clicked()
                {
                    platform::open_external_url(upload_url);
                }
            });
        });

        ui.add_space(10.0);

        let mut next_tab: Option<&'static str> = None;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
            if shared::pill_chip(ui, env.tr("My videos"), cur_tab == "videos", palette).clicked() {
                next_tab = Some("videos");
            }
            if shared::pill_chip(ui, env.tr("Upload video"), cur_tab == "upload", palette).clicked()
            {
                next_tab = Some("upload");
            }
            if queue_tab_chip(
                ui,
                env.tr("Upload queue"),
                env.auth.active_uploads,
                cur_tab == "queue",
                palette,
            )
            .clicked()
            {
                next_tab = Some("queue");
            }
        });

        if let Some(target) = next_tab
            && target != cur_tab
        {
            env.navigate(Route::studio(target));
        }
    }

    fn show_upload_tab(&mut self, ui: &mut Ui, env: &mut UiEnv<'_>, palette: Palette) {
        if !env.auth.has_studio_oauth {
            self.show_oauth_connect_card(ui, env, palette);
            return;
        }

        let connected_label = env
            .svc
            .yt
            .studio_oauth()
            .and_then(|t| {
                t.channel_title
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| t.channel_id.filter(|s| !s.trim().is_empty()))
            })
            .unwrap_or_else(|| env.tr("Signed in").to_string());

        ui.horizontal(|ui| {
            status_pill(
                ui,
                &connected_label,
                Some(Icon::Check),
                palette.success,
                palette,
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let disconnect_clicked = ui
                    .add_enabled_ui(!self.disconnecting, |ui| {
                        shared::icon_text_button(
                            ui,
                            Icon::Close,
                            env.tr("Disconnect upload account"),
                            false,
                            palette,
                        )
                        .clicked()
                    })
                    .inner;
                if disconnect_clicked {
                    self.start_disconnect_oauth(env);
                }
            });
        });

        ui.add_space(12.0);
        self.show_upload_composer(ui, env, palette);
    }

    fn show_oauth_connect_card(&mut self, ui: &mut Ui, env: &mut UiEnv<'_>, palette: Palette) {
        let upload_url = env.svc.yt.studio_web_upload_url();
        let hint = if env.lang() == "vi" {
            "Kết nối Google Desktop Client ID để tải video trực tiếp trong ứng dụng, hoặc mở trình tải lên trên web."
        } else {
            "Connect a Google Desktop Client ID to upload videos directly inside the app, or use the browser uploader."
        };

        let mut trigger_connect = false;
        let mut trigger_cancel = false;

        shared::surface_frame(palette).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new(env.tr("Connect YouTube upload"))
                    .size(16.5)
                    .strong()
                    .color(palette.text_primary),
            );
            ui.add_space(4.0);
            ui.label(RichText::new(hint).size(13.0).color(palette.text_secondary));
            ui.add_space(12.0);

            let two_col = ui.available_width() >= 600.0;
            if two_col {
                ui.columns(2, |cols| {
                    cols[0].label(
                        RichText::new(env.tr("Client ID"))
                            .size(12.5)
                            .strong()
                            .color(palette.text_secondary),
                    );
                    cols[0].add_space(4.0);
                    let r1 = cols[0].add(
                        TextEdit::singleline(&mut self.oauth_client_id)
                            .desired_width(f32::INFINITY)
                            .interactive(!self.oauth_waiting)
                            .hint_text("1234567890-xxxx.apps.googleusercontent.com"),
                    );
                    if r1.changed() {
                        self.oauth_err = None;
                    }
                    if r1.lost_focus()
                        && cols[0].input(|i| i.key_pressed(Key::Enter))
                        && !self.oauth_waiting
                    {
                        trigger_connect = true;
                    }

                    cols[1].label(
                        RichText::new(env.tr("Client Secret (optional)"))
                            .size(12.5)
                            .strong()
                            .color(palette.text_secondary),
                    );
                    cols[1].add_space(4.0);
                    let r2 = cols[1].add(
                        TextEdit::singleline(&mut self.oauth_client_secret)
                            .desired_width(f32::INFINITY)
                            .password(true)
                            .interactive(!self.oauth_waiting),
                    );
                    if r2.changed() {
                        self.oauth_err = None;
                    }
                    if r2.lost_focus()
                        && cols[1].input(|i| i.key_pressed(Key::Enter))
                        && !self.oauth_waiting
                    {
                        trigger_connect = true;
                    }
                });
            } else {
                ui.label(
                    RichText::new(env.tr("Client ID"))
                        .size(12.5)
                        .strong()
                        .color(palette.text_secondary),
                );
                ui.add_space(4.0);
                let r1 = ui.add(
                    TextEdit::singleline(&mut self.oauth_client_id)
                        .desired_width(f32::INFINITY)
                        .interactive(!self.oauth_waiting)
                        .hint_text("1234567890-xxxx.apps.googleusercontent.com"),
                );
                if r1.changed() {
                    self.oauth_err = None;
                }
                if r1.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) && !self.oauth_waiting
                {
                    trigger_connect = true;
                }

                ui.add_space(8.0);
                ui.label(
                    RichText::new(env.tr("Client Secret (optional)"))
                        .size(12.5)
                        .strong()
                        .color(palette.text_secondary),
                );
                ui.add_space(4.0);
                let r2 = ui.add(
                    TextEdit::singleline(&mut self.oauth_client_secret)
                        .desired_width(f32::INFINITY)
                        .password(true)
                        .interactive(!self.oauth_waiting),
                );
                if r2.changed() {
                    self.oauth_err = None;
                }
                if r2.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) && !self.oauth_waiting
                {
                    trigger_connect = true;
                }
            }

            if self.oauth_waiting {
                ui.add_space(10.0);
                info_box(ui, env.tr("Waiting for Google sign-in..."), false, palette);
            }

            if let Some(err) = &self.oauth_err {
                ui.add_space(10.0);
                info_box(ui, err, true, palette);
            }

            ui.add_space(12.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
                if self.oauth_waiting {
                    if shared::icon_text_button(ui, Icon::Close, env.tr("Cancel"), false, palette)
                        .clicked()
                    {
                        trigger_cancel = true;
                    }
                } else if shared::primary_button(ui, env.tr("Connect with Google"), palette)
                    .clicked()
                {
                    trigger_connect = true;
                }

                if shared::icon_text_button(
                    ui,
                    Icon::ExternalLink,
                    env.tr("Open browser uploader"),
                    false,
                    palette,
                )
                .clicked()
                {
                    platform::open_external_url(upload_url);
                }
            });
        });

        if trigger_cancel {
            self.cancel_studio_oauth();
        } else if trigger_connect {
            self.start_studio_oauth(env);
        }
    }

    fn start_studio_oauth(&mut self, env: &UiEnv<'_>) {
        if self.oauth_waiting {
            return;
        }
        let cid = self.oauth_client_id.trim().to_string();
        if cid.is_empty() {
            self.oauth_err = Some(
                env.tr("Enter a Google Desktop Client ID first.")
                    .to_string(),
            );
            return;
        }
        let csec = self.oauth_client_secret.trim().to_string();

        let cancel = Arc::new(AtomicBool::new(false));
        if let Some(prev) = self.oauth_cancel_flag.replace(Arc::clone(&cancel)) {
            prev.store(true, Ordering::SeqCst);
        }
        self.oauth_seq = self.oauth_seq.wrapping_add(1);
        let seq = self.oauth_seq;
        self.oauth_err = None;
        self.oauth_waiting = true;

        let svc = env.svc.clone();
        let alive = Arc::clone(&self.alive);
        svc.rt.clone().spawn(async move {
            let pending = match svc
                .yt
                .start_studio_oauth(StudioOAuthConfig {
                    client_id: cid,
                    client_secret: csec,
                })
                .await
            {
                Ok(p) => p,
                Err(err) => {
                    if alive.load(Ordering::SeqCst) {
                        svc.emit(AppEvent::Custom(Box::new(StudioEvent::OAuthFinished {
                            seq,
                            res: Err(err.to_string()),
                        })));
                    }
                    return;
                }
            };
            if cancel.load(Ordering::SeqCst) || !alive.load(Ordering::SeqCst) {
                return;
            }
            platform::open_external_url(&pending.auth_url);
            let res = svc
                .yt
                .finish_studio_oauth(pending, Arc::clone(&cancel))
                .await;
            if !alive.load(Ordering::SeqCst) || cancel.load(Ordering::SeqCst) {
                return;
            }
            svc.emit(AppEvent::Custom(Box::new(StudioEvent::OAuthFinished {
                seq,
                res: res.map(|_| ()).map_err(|e| e.to_string()),
            })));
        });
    }

    fn cancel_studio_oauth(&mut self) {
        if let Some(flag) = self.oauth_cancel_flag.take() {
            flag.store(true, Ordering::SeqCst);
        }
        self.oauth_seq = self.oauth_seq.wrapping_add(1);
        self.oauth_waiting = false;
    }

    fn start_disconnect_oauth(&mut self, env: &UiEnv<'_>) {
        if self.disconnecting {
            return;
        }
        self.disconnecting = true;
        self.disconnect_seq = self.disconnect_seq.wrapping_add(1);
        let seq = self.disconnect_seq;
        let svc = env.svc.clone();
        let alive = Arc::clone(&self.alive);
        svc.rt.clone().spawn(async move {
            for job in svc.uploads.snapshot() {
                if matches!(job.status, UploadStatus::Queued | UploadStatus::Uploading) {
                    svc.uploads.pause(&job.id);
                }
            }
            svc.yt.disconnect_studio_oauth().await;
            if alive.load(Ordering::SeqCst) {
                svc.emit(AppEvent::Custom(Box::new(StudioEvent::Disconnected {
                    seq,
                })));
            }
        });
    }

    fn show_upload_composer(&mut self, ui: &mut Ui, env: &mut UiEnv<'_>, palette: Palette) {
        let mut pick_video = false;
        let mut remove_video = false;
        let mut pick_thumb = false;
        let mut remove_thumb = false;
        let mut submit_upload = false;

        shared::surface_frame(palette).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new(env.tr("Create & Upload"))
                    .size(16.5)
                    .strong()
                    .color(palette.text_primary),
            );
            ui.add_space(10.0);

            let file_border = if self.upload_video.is_some() {
                palette.accent_blue.gamma_multiply(0.65)
            } else {
                palette.border
            };
            Frame::new()
                .fill(palette.bg_card)
                .stroke(Stroke::new(1.0, file_border))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::same(12))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            if let Some(v) = &self.upload_video {
                                ui.label(
                                    RichText::new(&v.name)
                                        .size(13.5)
                                        .strong()
                                        .color(palette.text_primary),
                                );
                                ui.label(
                                    RichText::new(format!(
                                        "{} · {}",
                                        shared::format_bytes(v.size),
                                        v.mime
                                    ))
                                    .size(12.0)
                                    .color(palette.text_secondary),
                                );
                            } else {
                                ui.label(
                                    RichText::new(env.tr("No file selected"))
                                        .size(13.0)
                                        .color(palette.text_secondary),
                                );
                            }
                        });

                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if self.upload_video.is_some()
                                && shared::icon_text_button(
                                    ui,
                                    Icon::Close,
                                    env.tr("Remove"),
                                    false,
                                    palette,
                                )
                                .clicked()
                            {
                                remove_video = true;
                            }

                            let btn_lbl = if self.upload_video.is_some() {
                                env.tr("Change file")
                            } else {
                                env.tr("Select video file")
                            };
                            let clicked = ui
                                .add_enabled_ui(!self.picking_video, |ui| {
                                    shared::primary_button(ui, btn_lbl, palette).clicked()
                                })
                                .inner;
                            if clicked {
                                pick_video = true;
                            }
                        });
                    });
                });

            ui.add_space(12.0);

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(12.0, 8.0);
                if let Some(thumb) = &self.upload_thumb {
                    let (rect, _) = ui.allocate_exact_size(vec2(160.0, 90.0), Sense::hover());
                    let tex =
                        env.images
                            .load_local_image(ui.ctx(), &thumb.cache_key, &thumb.bytes, 320);
                    paint_thumb_box(ui, rect, tex, palette);
                }
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new(env.tr("Custom thumbnail"))
                            .size(13.0)
                            .strong()
                            .color(palette.text_primary),
                    );
                    ui.label(
                        RichText::new(env.tr("Max 2 MB"))
                            .size(12.0)
                            .color(palette.text_secondary),
                    );
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        let sel_clicked = ui
                            .add_enabled_ui(!self.picking_thumb, |ui| {
                                shared::secondary_button(ui, env.tr("Select image"), palette)
                                    .clicked()
                            })
                            .inner;
                        if sel_clicked {
                            pick_thumb = true;
                        }
                        if self.upload_thumb.is_some()
                            && shared::icon_text_button(
                                ui,
                                Icon::Trash,
                                env.tr("Remove"),
                                false,
                                palette,
                            )
                            .clicked()
                        {
                            remove_thumb = true;
                        }
                    });
                });
            });

            ui.add_space(12.0);

            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(env.tr("Title"))
                        .size(12.5)
                        .strong()
                        .color(palette.text_secondary),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let len = self.upload_title.chars().count();
                    ui.label(
                        RichText::new(format!("{len} / 100"))
                            .size(11.5)
                            .color(palette.text_muted),
                    );
                });
            });
            ui.add_space(3.0);
            if ui
                .add(
                    TextEdit::singleline(&mut self.upload_title)
                        .desired_width(f32::INFINITY)
                        .char_limit(100),
                )
                .changed()
            {
                self.upload_form_err = None;
            }

            ui.add_space(10.0);

            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(env.tr("Description"))
                        .size(12.5)
                        .strong()
                        .color(palette.text_secondary),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let len = self.upload_description.chars().count();
                    ui.label(
                        RichText::new(format!("{len} / 5000"))
                            .size(11.5)
                            .color(palette.text_muted),
                    );
                });
            });
            ui.add_space(3.0);
            ui.add(
                TextEdit::multiline(&mut self.upload_description)
                    .desired_width(f32::INFINITY)
                    .desired_rows(4)
                    .char_limit(5000),
            );

            ui.add_space(10.0);

            let two_col = ui.available_width() >= 620.0;
            let cats = self.categories.clone();
            let lang = env.lang().to_string();
            if two_col {
                ui.columns(2, |cols| {
                    cols[0].label(
                        RichText::new(env.tr("Visibility"))
                            .size(12.5)
                            .strong()
                            .color(palette.text_secondary),
                    );
                    cols[0].add_space(3.0);
                    let col0_w = cols[0].available_width();
                    privacy_combo(
                        &mut cols[0],
                        "studio_upload_privacy",
                        &mut self.upload_privacy,
                        &lang,
                        col0_w,
                    );

                    cols[1].label(
                        RichText::new(env.tr("Schedule publish"))
                            .size(12.5)
                            .strong()
                            .color(palette.text_secondary),
                    );
                    cols[1].add_space(3.0);
                    if cols[1]
                        .add(
                            TextEdit::singleline(&mut self.upload_schedule)
                                .desired_width(f32::INFINITY)
                                .hint_text("YYYY-MM-DD HH:MM"),
                        )
                        .changed()
                    {
                        self.upload_form_err = None;
                    }
                    cols[1].label(
                        RichText::new(
                            env.tr("Scheduled videos stay Private until the publish time."),
                        )
                        .size(11.5)
                        .color(palette.text_muted),
                    );
                });

                ui.add_space(8.0);

                ui.columns(2, |cols| {
                    cols[0].label(
                        RichText::new(env.tr("Tags (comma-separated)"))
                            .size(12.5)
                            .strong()
                            .color(palette.text_secondary),
                    );
                    cols[0].add_space(3.0);
                    cols[0].add(
                        TextEdit::singleline(&mut self.upload_tags).desired_width(f32::INFINITY),
                    );

                    cols[1].label(
                        RichText::new(env.tr("Category"))
                            .size(12.5)
                            .strong()
                            .color(palette.text_secondary),
                    );
                    cols[1].add_space(3.0);
                    let col1_w = cols[1].available_width();
                    category_combo(
                        &mut cols[1],
                        "studio_upload_category",
                        &mut self.upload_category_id,
                        &cats,
                        col1_w,
                    );
                });
            } else {
                ui.label(
                    RichText::new(env.tr("Visibility"))
                        .size(12.5)
                        .strong()
                        .color(palette.text_secondary),
                );
                ui.add_space(3.0);
                privacy_combo(
                    ui,
                    "studio_upload_privacy",
                    &mut self.upload_privacy,
                    &lang,
                    ui.available_width(),
                );

                ui.add_space(8.0);
                ui.label(
                    RichText::new(env.tr("Schedule publish"))
                        .size(12.5)
                        .strong()
                        .color(palette.text_secondary),
                );
                ui.add_space(3.0);
                if ui
                    .add(
                        TextEdit::singleline(&mut self.upload_schedule)
                            .desired_width(f32::INFINITY)
                            .hint_text("YYYY-MM-DD HH:MM"),
                    )
                    .changed()
                {
                    self.upload_form_err = None;
                }
                ui.label(
                    RichText::new(env.tr("Scheduled videos stay Private until the publish time."))
                        .size(11.5)
                        .color(palette.text_muted),
                );

                ui.add_space(8.0);
                ui.label(
                    RichText::new(env.tr("Tags (comma-separated)"))
                        .size(12.5)
                        .strong()
                        .color(palette.text_secondary),
                );
                ui.add_space(3.0);
                ui.add(TextEdit::singleline(&mut self.upload_tags).desired_width(f32::INFINITY));

                ui.add_space(8.0);
                ui.label(
                    RichText::new(env.tr("Category"))
                        .size(12.5)
                        .strong()
                        .color(palette.text_secondary),
                );
                ui.add_space(3.0);
                category_combo(
                    ui,
                    "studio_upload_category",
                    &mut self.upload_category_id,
                    &cats,
                    ui.available_width(),
                );
            }

            ui.add_space(10.0);
            ui.horizontal(|ui| {
                toggle_switch(ui, &mut self.upload_made_for_kids, true, palette);
                ui.label(
                    RichText::new(env.tr("Made for kids"))
                        .size(13.0)
                        .color(palette.text_primary),
                );
            });

            if let Some(err) = &self.upload_form_err {
                ui.add_space(10.0);
                info_box(ui, err, true, palette);
            }

            ui.add_space(14.0);
            let can_start = self.upload_video.is_some() && !self.upload_title.trim().is_empty();
            let clicked = ui
                .add_enabled_ui(can_start, |ui| {
                    shared::primary_button(ui, env.tr("Start upload"), palette).clicked()
                })
                .inner;
            if clicked {
                submit_upload = true;
            }
        });

        if remove_video {
            self.upload_video = None;
        }
        if pick_video {
            self.start_pick_upload_video(env);
        }
        if remove_thumb {
            self.upload_thumb = None;
        }
        if pick_thumb {
            self.start_pick_upload_thumb(env);
        }
        if submit_upload {
            self.enqueue_upload(env);
        }
    }

    fn start_pick_upload_video(&mut self, env: &UiEnv<'_>) {
        if self.picking_video {
            return;
        }
        self.picking_video = true;
        self.upload_form_err = None;
        self.video_pick_seq = self.video_pick_seq.wrapping_add(1);
        let seq = self.video_pick_seq;
        let svc = env.svc.clone();
        let alive = Arc::clone(&self.alive);
        svc.rt.clone().spawn_blocking(move || {
            let res = pick_video_file_sync();
            if alive.load(Ordering::SeqCst) {
                svc.emit(AppEvent::Custom(Box::new(StudioEvent::UploadVideoPicked {
                    seq,
                    res,
                })));
            }
        });
    }

    fn start_pick_upload_thumb(&mut self, env: &UiEnv<'_>) {
        if self.picking_thumb {
            return;
        }
        self.picking_thumb = true;
        self.upload_form_err = None;
        self.thumb_pick_seq = self.thumb_pick_seq.wrapping_add(1);
        let seq = self.thumb_pick_seq;
        let svc = env.svc.clone();
        let alive = Arc::clone(&self.alive);
        let max_msg = env.tr("Max 2 MB").to_string();
        svc.rt.clone().spawn_blocking(move || {
            let key = format!("studio_up_thumb_{seq}");
            let res = pick_thumbnail_file_sync(&key, &max_msg);
            if alive.load(Ordering::SeqCst) {
                svc.emit(AppEvent::Custom(Box::new(StudioEvent::UploadThumbPicked {
                    seq,
                    res,
                })));
            }
        });
    }

    fn enqueue_upload(&mut self, env: &mut UiEnv<'_>) {
        let Some(video) = self.upload_video.clone() else {
            return;
        };
        let clean_title = self.upload_title.trim().to_string();
        if clean_title.is_empty() {
            return;
        }
        let publish_at = match parse_schedule_input(&self.upload_schedule) {
            Ok(pa) => pa,
            Err(err) => {
                self.upload_form_err = Some(err);
                return;
            }
        };
        let thumb_path = self.upload_thumb.as_ref().map(|t| t.file.path.clone());
        let req = UploadRequest {
            file_path: video.path,
            staged_file: false,
            file_name: video.name,
            mime_type: video.mime,
            thumbnail_path: thumb_path,
            thumbnail_staged: false,
            title: clean_title,
            description: self.upload_description.clone(),
            tags: parse_tags(&self.upload_tags),
            category_id: self.upload_category_id.clone(),
            privacy: self.upload_privacy,
            made_for_kids: self.upload_made_for_kids,
            publish_at,
        };
        let res = {
            let _guard = env.svc.rt.enter();
            env.svc.uploads.enqueue(req)
        };
        match res {
            Ok(_) => {
                self.upload_video = None;
                self.upload_thumb = None;
                self.upload_title.clear();
                self.upload_description.clear();
                self.upload_privacy = StudioPrivacy::Private;
                self.upload_schedule.clear();
                self.upload_tags.clear();
                self.upload_category_id = DEFAULT_CATEGORY_ID.to_string();
                self.upload_made_for_kids = false;
                self.upload_form_err = None;
                env.auth.active_uploads = env.svc.uploads.active_count();
                let queued_msg = env.tr("Upload queued").to_string();
                self.studio_banner = Some((false, queued_msg));
                env.navigate(Route::studio("queue"));
            }
            Err(err) => {
                self.upload_form_err = Some(err);
            }
        }
    }

    fn show_queue_tab(&mut self, ui: &mut Ui, env: &mut UiEnv<'_>, palette: Palette) {
        let has_clearable = env
            .uploads
            .iter()
            .any(|j| matches!(j.status, UploadStatus::Failed | UploadStatus::Cancelled));

        let mut clear_failed = false;
        let mut go_upload = false;

        ui.horizontal(|ui| {
            ui.label(
                RichText::new(env.tr("Upload queue"))
                    .size(16.5)
                    .strong()
                    .color(palette.text_primary),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if shared::primary_button(ui, env.tr("Upload video"), palette).clicked() {
                    go_upload = true;
                }
                if has_clearable
                    && shared::icon_text_button(
                        ui,
                        Icon::Trash,
                        env.tr("Clear failed"),
                        false,
                        palette,
                    )
                    .clicked()
                {
                    clear_failed = true;
                }
            });
        });

        if clear_failed {
            env.svc.uploads.clear_finished_errors();
            env.auth.active_uploads = env.svc.uploads.active_count();
        }
        if go_upload {
            env.navigate(Route::studio("upload"));
            return;
        }

        ui.add_space(10.0);

        if env.uploads.is_empty() {
            shared::empty_state(ui, Icon::Upload, env.tr("No uploads yet"), None, palette);
            return;
        }

        let jobs: Vec<UploadJobSnapshot> = env.uploads.to_vec();
        let has_oauth = env.auth.has_studio_oauth;
        let lang = env.lang().to_string();

        enum QueueAction {
            Pause(String),
            Resume(String),
            Retry(String),
            Cancel(String),
            Watch(String),
            Edit(String),
            Remove(String),
        }

        let mut action: Option<QueueAction> = None;

        for job in &jobs {
            let pct = (job.progress * 100.0).clamp(0.0, 100.0);
            let (badge_color, status_text) = upload_status_badge(job.status, &lang, palette);
            let job_title = if job.title.trim().is_empty() {
                job.file_name.as_str()
            } else {
                job.title.as_str()
            };
            let uploaded_str = shared::format_bytes(job.uploaded_bytes);
            let total_str = shared::format_bytes(job.file_size);
            let mut stats_line = format!("{uploaded_str} / {total_str} · {pct:.0}%");
            if job.status == UploadStatus::Uploading && job.speed_bps > 0 {
                stats_line.push_str(&format!(" · {}/s", shared::format_bytes(job.speed_bps)));
            }

            let can_pause = matches!(job.status, UploadStatus::Queued | UploadStatus::Uploading);
            let can_cancel = matches!(
                job.status,
                UploadStatus::Queued
                    | UploadStatus::Uploading
                    | UploadStatus::Paused
                    | UploadStatus::Finalizing
            );
            let can_retry = matches!(job.status, UploadStatus::Failed | UploadStatus::Cancelled);
            let can_remove = matches!(
                job.status,
                UploadStatus::Paused
                    | UploadStatus::Completed
                    | UploadStatus::Cancelled
                    | UploadStatus::Failed
            );
            let can_edit = job.status == UploadStatus::Completed && job.video_id.is_some();

            shared::card_frame(palette).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(job_title)
                            .size(14.0)
                            .strong()
                            .color(palette.text_primary),
                    );
                    status_pill(ui, status_text, None, badge_color, palette);
                });
                ui.label(
                    RichText::new(&job.file_name)
                        .size(12.0)
                        .color(palette.text_secondary),
                );
                ui.add_space(6.0);

                draw_progress_bar(ui, ui.available_width(), pct / 100.0, badge_color, palette);
                ui.add_space(4.0);
                ui.label(
                    RichText::new(stats_line)
                        .size(12.0)
                        .color(palette.text_secondary),
                );

                if let Some(err) = job.error.as_deref().filter(|s| !s.is_empty()) {
                    ui.add_space(6.0);
                    info_box(ui, err, true, palette);
                }

                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
                    if can_pause
                        && shared::icon_text_button(
                            ui,
                            Icon::Pause,
                            env.tr("Pause"),
                            false,
                            palette,
                        )
                        .clicked()
                    {
                        action = Some(QueueAction::Pause(job.id.clone()));
                    }
                    if job.can_resume {
                        let clicked = ui
                            .add_enabled_ui(has_oauth, |ui| {
                                shared::primary_button(ui, env.tr("Resume"), palette).clicked()
                            })
                            .inner;
                        if clicked {
                            action = Some(QueueAction::Resume(job.id.clone()));
                        }
                    }
                    if can_retry {
                        let clicked = ui
                            .add_enabled_ui(has_oauth, |ui| {
                                shared::primary_button(ui, env.tr("Retry"), palette).clicked()
                            })
                            .inner;
                        if clicked {
                            action = Some(QueueAction::Retry(job.id.clone()));
                        }
                    }
                    if can_cancel
                        && shared::icon_text_button(
                            ui,
                            Icon::Close,
                            env.tr("Cancel"),
                            false,
                            palette,
                        )
                        .clicked()
                    {
                        action = Some(QueueAction::Cancel(job.id.clone()));
                    }
                    if let Some(vid) = &job.video_id {
                        if shared::icon_text_button(ui, Icon::Play, env.tr("Watch"), false, palette)
                            .clicked()
                        {
                            action = Some(QueueAction::Watch(vid.clone()));
                        }
                        if can_edit
                            && shared::primary_button(ui, env.tr("Edit video"), palette).clicked()
                        {
                            action = Some(QueueAction::Edit(vid.clone()));
                        }
                    }
                    if can_remove
                        && shared::icon_text_button(
                            ui,
                            Icon::Trash,
                            env.tr("Remove"),
                            false,
                            palette,
                        )
                        .clicked()
                    {
                        action = Some(QueueAction::Remove(job.id.clone()));
                    }
                });
            });
            ui.add_space(8.0);
        }

        if let Some(act) = action {
            match act {
                QueueAction::Pause(id) => {
                    let _g = env.svc.rt.enter();
                    env.svc.uploads.pause(&id);
                    env.auth.active_uploads = env.svc.uploads.active_count();
                }
                QueueAction::Resume(id) => {
                    let res = {
                        let _g = env.svc.rt.enter();
                        env.svc.uploads.resume_checked(&id)
                    };
                    match res {
                        Ok(()) => self.studio_banner = None,
                        Err(err) => self.studio_banner = Some((true, err)),
                    }
                    env.auth.active_uploads = env.svc.uploads.active_count();
                }
                QueueAction::Retry(id) => {
                    let res = {
                        let _g = env.svc.rt.enter();
                        env.svc.uploads.retry_checked(&id)
                    };
                    match res {
                        Ok(()) => self.studio_banner = None,
                        Err(err) => self.studio_banner = Some((true, err)),
                    }
                    env.auth.active_uploads = env.svc.uploads.active_count();
                }
                QueueAction::Cancel(id) => {
                    let _g = env.svc.rt.enter();
                    env.svc.uploads.cancel(&id);
                    env.auth.active_uploads = env.svc.uploads.active_count();
                }
                QueueAction::Watch(vid) => {
                    env.navigate(Route::watch(vid, None));
                }
                QueueAction::Edit(vid) => {
                    self.open_edit_modal(vid, env);
                }
                QueueAction::Remove(id) => {
                    env.svc.uploads.remove(&id);
                    env.auth.active_uploads = env.svc.uploads.active_count();
                }
            }
        }
    }

    fn show_videos_tab(&mut self, ui: &mut Ui, env: &mut UiEnv<'_>, palette: Palette) {
        if !env.auth.has_studio_oauth && !env.auth.has_web {
            shared::surface_frame(palette).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new(env.tr(
                        "Sign in to manage and edit your channel videos, or connect an upload account to upload directly.",
                    ))
                    .size(13.5)
                    .color(palette.text_primary),
                );
                ui.add_space(12.0);
                ui.horizontal_wrapped(|ui| {
                    if shared::primary_button(ui, env.tr("Sign in"), palette).clicked() {
                        env.auth.open_add_account();
                    }
                    if shared::secondary_button(
                        ui,
                        env.tr("Connect YouTube upload"),
                        palette,
                    )
                    .clicked()
                    {
                        env.navigate(Route::studio("upload"));
                    }
                });
            });
            return;
        }

        let mut trigger_refresh = false;
        let mut go_upload = false;

        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
            let search_w = (ui.available_width() - 280.0).clamp(180.0, 360.0);
            ui.add(
                TextEdit::singleline(&mut self.search_query)
                    .desired_width(search_w)
                    .hint_text(env.tr("Search your videos...")),
            );
            if !self.search_query.is_empty()
                && icon_button(
                    ui,
                    Icon::Close,
                    14.0,
                    palette.text_secondary,
                    env.tr("Clear"),
                )
                .clicked()
            {
                self.search_query.clear();
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if shared::primary_button(ui, env.tr("Upload video"), palette).clicked() {
                    go_upload = true;
                }
                let refresh_lbl = if self.videos_loading {
                    env.tr("Refreshing...")
                } else {
                    env.tr("Refresh")
                };
                let busy = self.videos_loading || self.videos_loading_more;
                let clicked = ui
                    .add_enabled_ui(!busy, |ui| {
                        shared::icon_text_button(ui, Icon::Refresh, refresh_lbl, false, palette)
                            .clicked()
                    })
                    .inner;
                if clicked {
                    trigger_refresh = true;
                }
            });
        });

        if go_upload {
            env.navigate(Route::studio("upload"));
            return;
        }
        if trigger_refresh {
            self.videos_reload_tick = self.videos_reload_tick.wrapping_add(1);
        }

        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
            for (filt, label_key) in [
                (VisibilityFilter::All, "All"),
                (VisibilityFilter::Public, "Public"),
                (VisibilityFilter::Unlisted, "Unlisted"),
                (VisibilityFilter::Private, "Private"),
                (VisibilityFilter::Draft, "Draft"),
            ] {
                if shared::pill_chip(
                    ui,
                    env.tr(label_key),
                    self.visibility_filter == filt,
                    palette,
                )
                .clicked()
                {
                    self.visibility_filter = filt;
                }
            }
        });

        ui.add_space(10.0);

        if let Some(err) = self.videos_err.clone() {
            if shared::error_banner(ui, &err, Some(env.tr("Retry")), palette) {
                self.videos_reload_tick = self.videos_reload_tick.wrapping_add(1);
            }
            ui.add_space(10.0);
        }

        if self.videos_loading && self.videos.is_empty() {
            shared::loading_spinner(ui, env.tr("Loading..."), palette);
            return;
        }

        let q_lower = self.search_query.trim().to_lowercase();
        let filtered: Vec<StudioVideoItem> = self
            .videos
            .iter()
            .filter(|v| {
                let vis_ok = match self.visibility_filter {
                    VisibilityFilter::All => true,
                    VisibilityFilter::Public => v.privacy == StudioPrivacy::Public && !v.is_draft,
                    VisibilityFilter::Unlisted => {
                        v.privacy == StudioPrivacy::Unlisted && !v.is_draft
                    }
                    VisibilityFilter::Private => v.privacy == StudioPrivacy::Private && !v.is_draft,
                    VisibilityFilter::Draft => v.is_draft,
                };
                if !vis_ok {
                    return false;
                }
                q_lower.is_empty()
                    || v.title.to_lowercase().contains(&q_lower)
                    || v.video_id.to_lowercase().contains(&q_lower)
                    || v.tags.iter().any(|t| t.to_lowercase().contains(&q_lower))
            })
            .cloned()
            .collect();

        if filtered.is_empty() {
            if self.videos.is_empty() && self.videos_err.is_none() {
                shared::empty_state(
                    ui,
                    Icon::Studio,
                    env.tr("No videos uploaded yet"),
                    None,
                    palette,
                );
            } else if !self.videos.is_empty() {
                shared::empty_state(
                    ui,
                    Icon::Search,
                    env.tr("No matching videos."),
                    None,
                    palette,
                );
            }
        } else {
            let lang = env.lang().to_string();
            let views_unit = if lang == "vi" { "lượt xem" } else { "views" };

            enum VideoRowAction {
                Watch(String),
                Edit(String),
                Copy(String),
                AskDelete(String),
                CancelDelete,
                ConfirmDelete(String),
            }

            let mut row_action: Option<VideoRowAction> = None;

            for item in &filtered {
                let vid = &item.video_id;
                let display_title = if item.title.trim().is_empty() {
                    vid.as_str()
                } else {
                    item.title.as_str()
                };
                let is_confirming = self.confirm_delete_id.as_deref() == Some(vid.as_str());
                let is_deleting_this = self.deleting_id.as_deref() == Some(vid.as_str());
                let any_deleting = self.deleting_id.is_some();
                let is_copied = self.copied_video.as_ref().is_some_and(|(id, _)| id == vid);
                let extra_status = item
                    .status_label
                    .as_deref()
                    .filter(|lbl| *lbl != "Draft" && *lbl != "Scheduled");

                shared::card_frame(palette).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing.x = 12.0;

                        let (thumb_rect, _) =
                            ui.allocate_exact_size(vec2(160.0, 90.0), Sense::hover());
                        let tex = item
                            .thumbnail
                            .as_deref()
                            .filter(|s| !s.is_empty())
                            .and_then(|u| env.images.get_or_load(ui.ctx(), u, 320));
                        paint_thumb_box(ui, thumb_rect, tex, palette);

                        ui.vertical(|ui| {
                            ui.label(
                                RichText::new(display_title)
                                    .size(14.5)
                                    .strong()
                                    .color(palette.text_primary),
                            );
                            ui.add_space(4.0);

                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
                                status_pill(
                                    ui,
                                    privacy_label(item.privacy, &lang),
                                    None,
                                    palette.text_secondary,
                                    palette,
                                );
                                if item.is_draft {
                                    status_pill(
                                        ui,
                                        env.tr("Draft"),
                                        None,
                                        palette.warning,
                                        palette,
                                    );
                                } else if item.publish_at.is_some() {
                                    status_pill(
                                        ui,
                                        env.tr("Scheduled"),
                                        None,
                                        palette.accent_blue,
                                        palette,
                                    );
                                }
                                if let Some(status) = extra_status {
                                    let col = video_status_color(status, palette);
                                    status_pill(ui, status, None, col, palette);
                                }
                            });

                            ui.add_space(4.0);

                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = vec2(10.0, 4.0);
                                ui.label(
                                    RichText::new(format!(
                                        "{} {views_unit}",
                                        compact_number(item.views)
                                    ))
                                    .size(12.0)
                                    .color(palette.text_secondary),
                                );
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 3.0;
                                    let (ir, _) =
                                        ui.allocate_exact_size(Vec2::splat(13.0), Sense::hover());
                                    draw_icon(
                                        ui.painter(),
                                        ir,
                                        Icon::ThumbUp,
                                        palette.text_secondary,
                                    );
                                    ui.label(
                                        RichText::new(compact_number(item.likes))
                                            .size(12.0)
                                            .color(palette.text_secondary),
                                    );
                                });
                                ui.label(
                                    RichText::new(format!(
                                        "{} {}",
                                        compact_number(item.comments),
                                        env.tr("Comments")
                                    ))
                                    .size(12.0)
                                    .color(palette.text_secondary),
                                );
                                if let Some(dur) = item.duration_text.as_deref() {
                                    ui.label(
                                        RichText::new(dur).size(12.0).color(palette.text_secondary),
                                    );
                                }
                                if let Some(pub_txt) = item.published_text.as_deref() {
                                    ui.label(
                                        RichText::new(pub_txt).size(12.0).color(palette.text_muted),
                                    );
                                }
                            });

                            ui.add_space(8.0);

                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
                                if shared::icon_text_button(
                                    ui,
                                    Icon::Play,
                                    env.tr("Watch"),
                                    false,
                                    palette,
                                )
                                .clicked()
                                {
                                    row_action = Some(VideoRowAction::Watch(vid.clone()));
                                }
                                if shared::primary_button(ui, env.tr("Edit video"), palette)
                                    .clicked()
                                {
                                    row_action = Some(VideoRowAction::Edit(vid.clone()));
                                }
                                let (copy_icon, copy_lbl) = if is_copied {
                                    (Icon::Check, env.tr("Copied"))
                                } else {
                                    (Icon::Copy, env.tr("Copy link"))
                                };
                                if shared::icon_text_button(ui, copy_icon, copy_lbl, false, palette)
                                    .clicked()
                                {
                                    row_action = Some(VideoRowAction::Copy(vid.clone()));
                                }

                                if is_confirming {
                                    let del_lbl = if is_deleting_this {
                                        env.tr("Deleting...")
                                    } else {
                                        env.tr("Confirm delete")
                                    };
                                    let confirm_clicked = ui
                                        .add_enabled_ui(!is_deleting_this, |ui| {
                                            shared::danger_button(ui, del_lbl, palette).clicked()
                                        })
                                        .inner;
                                    if confirm_clicked {
                                        row_action =
                                            Some(VideoRowAction::ConfirmDelete(vid.clone()));
                                    }
                                    let cancel_clicked = ui
                                        .add_enabled_ui(!is_deleting_this, |ui| {
                                            shared::secondary_button(ui, env.tr("Cancel"), palette)
                                                .clicked()
                                        })
                                        .inner;
                                    if cancel_clicked {
                                        row_action = Some(VideoRowAction::CancelDelete);
                                    }
                                } else {
                                    let del_clicked = ui
                                        .add_enabled_ui(!any_deleting, |ui| {
                                            shared::icon_text_button(
                                                ui,
                                                Icon::Trash,
                                                env.tr("Delete forever"),
                                                false,
                                                palette,
                                            )
                                            .clicked()
                                        })
                                        .inner;
                                    if del_clicked {
                                        row_action = Some(VideoRowAction::AskDelete(vid.clone()));
                                    }
                                }
                            });
                        });
                    });
                });
                ui.add_space(8.0);
            }

            if let Some(act) = row_action {
                match act {
                    VideoRowAction::Watch(vid) => {
                        env.navigate(Route::watch(vid, None));
                    }
                    VideoRowAction::Edit(vid) => {
                        self.open_edit_modal(vid, env);
                    }
                    VideoRowAction::Copy(vid) => {
                        let url = format!("https://www.youtube.com/watch?v={vid}");
                        env.copy_text(ui.ctx(), &url);
                        self.copied_video =
                            Some((vid, Instant::now() + Duration::from_millis(1600)));
                    }
                    VideoRowAction::AskDelete(vid) => {
                        self.confirm_delete_id = Some(vid);
                    }
                    VideoRowAction::CancelDelete => {
                        self.confirm_delete_id = None;
                    }
                    VideoRowAction::ConfirmDelete(vid) => {
                        self.start_delete_video(vid, env);
                    }
                }
            }
        }

        if let Some(err) = self.videos_more_err.clone() {
            ui.add_space(6.0);
            info_box(ui, &err, true, palette);
        }

        if let Some(token) = self.videos_next_token.clone() {
            ui.add_space(8.0);
            let busy = self.videos_loading || self.videos_loading_more;
            let lbl = if self.videos_loading_more {
                env.tr("Loading more...")
            } else {
                env.tr("Load more")
            };
            let load_more_clicked = ui
                .vertical_centered(|ui| {
                    ui.add_enabled_ui(!busy, |ui| {
                        shared::secondary_button(ui, lbl, palette).clicked()
                    })
                    .inner
                })
                .inner;
            if load_more_clicked {
                self.start_load_more_videos(token, env);
            }
        }
    }

    fn start_delete_video(&mut self, vid: String, env: &UiEnv<'_>) {
        if self.deleting_id.is_some() {
            return;
        }
        self.deleting_id = Some(vid.clone());
        self.studio_banner = None;
        let svc = env.svc.clone();
        let alive = Arc::clone(&self.alive);
        svc.rt.clone().spawn(async move {
            let res = svc
                .yt
                .studio_delete_video(&vid)
                .await
                .map_err(|e| e.to_string());
            if alive.load(Ordering::SeqCst) {
                svc.emit(AppEvent::Custom(Box::new(StudioEvent::VideoDeleted {
                    video_id: vid,
                    res,
                })));
            }
        });
    }

    fn start_load_more_videos(&mut self, token: String, env: &UiEnv<'_>) {
        if self.videos_loading || self.videos_loading_more {
            return;
        }
        self.videos_loading_more = true;
        self.videos_more_err = None;
        let seq = self.videos_load_seq;
        let svc = env.svc.clone();
        let alive = Arc::clone(&self.alive);
        svc.rt.clone().spawn(async move {
            let res = svc
                .yt
                .studio_list_videos(Some(&token))
                .await
                .map_err(|e| e.to_string());
            if alive.load(Ordering::SeqCst) {
                svc.emit(AppEvent::Custom(Box::new(StudioEvent::VideosMoreLoaded {
                    seq,
                    res,
                })));
            }
        });
    }

    fn open_edit_modal(&mut self, vid: String, env: &UiEnv<'_>) {
        self.edit_modal.load_seq = self.edit_modal.load_seq.wrapping_add(1);
        let seq = self.edit_modal.load_seq;
        self.edit_modal.open = true;
        self.edit_modal.video_id = Some(vid.clone());
        self.edit_modal.loading = true;
        self.edit_modal.saving = false;
        self.edit_modal.picking_thumb = false;
        self.edit_modal.err = None;
        self.edit_modal.picked_thumb = None;

        if let Some(cached) = self.videos.iter().find(|v| v.video_id == vid).cloned() {
            self.edit_modal.apply_item(&cached);
        } else {
            self.edit_modal.reset_blank();
        }

        let svc = env.svc.clone();
        let alive = Arc::clone(&self.alive);
        svc.rt.clone().spawn(async move {
            let (video_res, cats_res) =
                tokio::join!(svc.yt.studio_get_video(&vid), svc.yt.studio_categories(),);
            if alive.load(Ordering::SeqCst) {
                svc.emit(AppEvent::Custom(Box::new(StudioEvent::EditVideoLoaded {
                    seq,
                    video_id: vid,
                    video_res: video_res.map_err(|e| e.to_string()),
                    cats_res: cats_res.map_err(|e| e.to_string()),
                })));
            }
        });
    }

    fn show_edit_modal(&mut self, ctx: &egui::Context, env: &mut UiEnv<'_>) {
        if !self.edit_modal.open {
            return;
        }
        let Some(vid) = self.edit_modal.video_id.clone() else {
            self.edit_modal.close();
            return;
        };

        let palette = env.palette;
        let modal_w = (ctx.content_rect().width() - 40.0).clamp(320.0, 720.0);
        let max_body_h = (ctx.content_rect().height() - 180.0).clamp(220.0, 640.0);

        let frame = Frame::new()
            .fill(palette.bg_elevated)
            .stroke(Stroke::new(1.0, palette.border))
            .corner_radius(CornerRadius::same(14))
            .inner_margin(Margin::same(18))
            .shadow(ctx.global_style().visuals.window_shadow);

        let mut close_clicked = false;
        let mut pick_thumb = false;
        let mut remove_thumb = false;
        let mut save_clicked = false;

        let is_loading = self.edit_modal.loading;
        let is_saving = self.edit_modal.saving;
        let cats = self.categories.clone();
        let lang = env.lang().to_string();

        let modal_id = Id::unique("studio_edit_video_modal");
        let modal_resp = egui::Modal::new(modal_id)
            .area(egui::Modal::default_area(modal_id).order(egui::Order::Middle))
            .backdrop_color(palette.overlay_scrim)
            .frame(frame)
            .show(ctx, |ui| {
                ui.set_width(modal_w);

                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(env.tr("Edit video"))
                            .size(18.0)
                            .strong()
                            .color(palette.text_primary),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let clicked = ui
                            .add_enabled_ui(!is_saving, |ui| {
                                icon_button(
                                    ui,
                                    Icon::Close,
                                    16.0,
                                    palette.text_secondary,
                                    env.tr("Close"),
                                )
                                .clicked()
                            })
                            .inner;
                        if clicked {
                            close_clicked = true;
                        }
                    });
                });

                ui.add_space(10.0);

                ScrollArea::vertical()
                    .id_salt("studio_edit_modal_scroll")
                    .max_height(max_body_h)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        if is_loading {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(
                                    RichText::new(env.tr("Loading..."))
                                        .size(13.0)
                                        .color(palette.text_secondary),
                                );
                            });
                            ui.add_space(8.0);
                        }

                        if let Some(err) = &self.edit_modal.err {
                            info_box(ui, err, true, palette);
                            ui.add_space(10.0);
                        }

                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(12.0, 8.0);
                            let tex = if let Some(thumb) = &self.edit_modal.picked_thumb {
                                env.images.load_local_image(
                                    ui.ctx(),
                                    &thumb.cache_key,
                                    &thumb.bytes,
                                    320,
                                )
                            } else {
                                self.edit_modal
                                    .existing_thumb
                                    .as_deref()
                                    .filter(|s| !s.is_empty())
                                    .and_then(|u| env.images.get_or_load(ui.ctx(), u, 320))
                            };
                            let has_thumb_preview = self.edit_modal.picked_thumb.is_some()
                                || self
                                    .edit_modal
                                    .existing_thumb
                                    .as_deref()
                                    .is_some_and(|s| !s.is_empty());
                            if has_thumb_preview {
                                let (rect, _) =
                                    ui.allocate_exact_size(vec2(160.0, 90.0), Sense::hover());
                                paint_thumb_box(ui, rect, tex, palette);
                            }

                            ui.vertical(|ui| {
                                ui.label(
                                    RichText::new(env.tr("Custom thumbnail"))
                                        .size(13.0)
                                        .strong()
                                        .color(palette.text_primary),
                                );
                                ui.label(
                                    RichText::new(env.tr("Max 2 MB"))
                                        .size(12.0)
                                        .color(palette.text_secondary),
                                );
                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    let sel_clicked = ui
                                        .add_enabled_ui(
                                            !is_saving && !self.edit_modal.picking_thumb,
                                            |ui| {
                                                shared::secondary_button(
                                                    ui,
                                                    env.tr("Select image"),
                                                    palette,
                                                )
                                                .clicked()
                                            },
                                        )
                                        .inner;
                                    if sel_clicked {
                                        pick_thumb = true;
                                    }
                                    if self.edit_modal.picked_thumb.is_some() {
                                        let rm_clicked = ui
                                            .add_enabled_ui(!is_saving, |ui| {
                                                shared::icon_text_button(
                                                    ui,
                                                    Icon::Trash,
                                                    env.tr("Remove"),
                                                    false,
                                                    palette,
                                                )
                                                .clicked()
                                            })
                                            .inner;
                                        if rm_clicked {
                                            remove_thumb = true;
                                        }
                                    }
                                });
                            });
                        });

                        ui.add_space(12.0);

                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(env.tr("Title"))
                                    .size(12.5)
                                    .strong()
                                    .color(palette.text_secondary),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let len = self.edit_modal.title.chars().count();
                                ui.label(
                                    RichText::new(format!("{len} / 100"))
                                        .size(11.5)
                                        .color(palette.text_muted),
                                );
                            });
                        });
                        ui.add_space(3.0);
                        if ui
                            .add(
                                TextEdit::singleline(&mut self.edit_modal.title)
                                    .desired_width(f32::INFINITY)
                                    .char_limit(100)
                                    .interactive(!is_saving),
                            )
                            .changed()
                        {
                            self.edit_modal.err = None;
                        }

                        ui.add_space(10.0);

                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(env.tr("Description"))
                                    .size(12.5)
                                    .strong()
                                    .color(palette.text_secondary),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let len = self.edit_modal.description.chars().count();
                                ui.label(
                                    RichText::new(format!("{len} / 5000"))
                                        .size(11.5)
                                        .color(palette.text_muted),
                                );
                            });
                        });
                        ui.add_space(3.0);
                        ui.add(
                            TextEdit::multiline(&mut self.edit_modal.description)
                                .desired_width(f32::INFINITY)
                                .desired_rows(4)
                                .char_limit(5000)
                                .interactive(!is_saving),
                        );

                        ui.add_space(10.0);

                        let two_col = ui.available_width() >= 520.0;
                        if two_col {
                            ui.columns(2, |cols| {
                                cols[0].label(
                                    RichText::new(env.tr("Visibility"))
                                        .size(12.5)
                                        .strong()
                                        .color(palette.text_secondary),
                                );
                                cols[0].add_space(3.0);
                                cols[0].add_enabled_ui(!is_saving, |ui| {
                                    privacy_combo(
                                        ui,
                                        "studio_edit_privacy",
                                        &mut self.edit_modal.privacy,
                                        &lang,
                                        ui.available_width(),
                                    );
                                });

                                cols[1].label(
                                    RichText::new(env.tr("Schedule publish"))
                                        .size(12.5)
                                        .strong()
                                        .color(palette.text_secondary),
                                );
                                cols[1].add_space(3.0);
                                if cols[1]
                                    .add(
                                        TextEdit::singleline(&mut self.edit_modal.schedule_input)
                                            .desired_width(f32::INFINITY)
                                            .interactive(!is_saving)
                                            .hint_text("YYYY-MM-DD HH:MM"),
                                    )
                                    .changed()
                                {
                                    self.edit_modal.err = None;
                                }
                                cols[1].label(
                                    RichText::new(env.tr(
                                        "Scheduled videos stay Private until the publish time.",
                                    ))
                                    .size(11.5)
                                    .color(palette.text_muted),
                                );
                            });

                            ui.add_space(8.0);

                            ui.columns(2, |cols| {
                                cols[0].label(
                                    RichText::new(env.tr("Tags (comma-separated)"))
                                        .size(12.5)
                                        .strong()
                                        .color(palette.text_secondary),
                                );
                                cols[0].add_space(3.0);
                                cols[0].add(
                                    TextEdit::singleline(&mut self.edit_modal.tags_text)
                                        .desired_width(f32::INFINITY)
                                        .interactive(!is_saving),
                                );

                                cols[1].label(
                                    RichText::new(env.tr("Category"))
                                        .size(12.5)
                                        .strong()
                                        .color(palette.text_secondary),
                                );
                                cols[1].add_space(3.0);
                                cols[1].add_enabled_ui(!is_saving, |ui| {
                                    category_combo(
                                        ui,
                                        "studio_edit_category",
                                        &mut self.edit_modal.category_id,
                                        &cats,
                                        ui.available_width(),
                                    );
                                });
                            });
                        } else {
                            ui.label(
                                RichText::new(env.tr("Visibility"))
                                    .size(12.5)
                                    .strong()
                                    .color(palette.text_secondary),
                            );
                            ui.add_space(3.0);
                            ui.add_enabled_ui(!is_saving, |ui| {
                                privacy_combo(
                                    ui,
                                    "studio_edit_privacy",
                                    &mut self.edit_modal.privacy,
                                    &lang,
                                    ui.available_width(),
                                );
                            });

                            ui.add_space(8.0);
                            ui.label(
                                RichText::new(env.tr("Schedule publish"))
                                    .size(12.5)
                                    .strong()
                                    .color(palette.text_secondary),
                            );
                            ui.add_space(3.0);
                            if ui
                                .add(
                                    TextEdit::singleline(&mut self.edit_modal.schedule_input)
                                        .desired_width(f32::INFINITY)
                                        .interactive(!is_saving)
                                        .hint_text("YYYY-MM-DD HH:MM"),
                                )
                                .changed()
                            {
                                self.edit_modal.err = None;
                            }
                            ui.label(
                                RichText::new(
                                    env.tr("Scheduled videos stay Private until the publish time."),
                                )
                                .size(11.5)
                                .color(palette.text_muted),
                            );

                            ui.add_space(8.0);
                            ui.label(
                                RichText::new(env.tr("Tags (comma-separated)"))
                                    .size(12.5)
                                    .strong()
                                    .color(palette.text_secondary),
                            );
                            ui.add_space(3.0);
                            ui.add(
                                TextEdit::singleline(&mut self.edit_modal.tags_text)
                                    .desired_width(f32::INFINITY)
                                    .interactive(!is_saving),
                            );

                            ui.add_space(8.0);
                            ui.label(
                                RichText::new(env.tr("Category"))
                                    .size(12.5)
                                    .strong()
                                    .color(palette.text_secondary),
                            );
                            ui.add_space(3.0);
                            ui.add_enabled_ui(!is_saving, |ui| {
                                category_combo(
                                    ui,
                                    "studio_edit_category",
                                    &mut self.edit_modal.category_id,
                                    &cats,
                                    ui.available_width(),
                                );
                            });
                        }

                        ui.add_space(10.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(16.0, 6.0);
                            ui.horizontal(|ui| {
                                toggle_switch(
                                    ui,
                                    &mut self.edit_modal.made_for_kids,
                                    !is_saving,
                                    palette,
                                );
                                ui.label(
                                    RichText::new(env.tr("Made for kids"))
                                        .size(13.0)
                                        .color(palette.text_primary),
                                );
                            });

                            if self.edit_modal.backend == StudioBackend::StudioWeb {
                                ui.horizontal(|ui| {
                                    toggle_switch(
                                        ui,
                                        &mut self.edit_modal.allow_comments,
                                        !is_saving,
                                        palette,
                                    );
                                    ui.label(
                                        RichText::new(env.tr("Allow comments"))
                                            .size(13.0)
                                            .color(palette.text_primary),
                                    );
                                });
                            }
                        });
                    });

                ui.add_space(14.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let can_save =
                        !is_loading && !is_saving && !self.edit_modal.title.trim().is_empty();
                    let save_lbl = if is_saving {
                        env.tr("Saving...")
                    } else {
                        env.tr("Save changes")
                    };
                    let clicked = ui
                        .add_enabled_ui(can_save, |ui| {
                            shared::primary_button(ui, save_lbl, palette).clicked()
                        })
                        .inner;
                    if clicked {
                        save_clicked = true;
                    }

                    let cancel_clicked = ui
                        .add_enabled_ui(!is_saving, |ui| {
                            shared::secondary_button(ui, env.tr("Cancel"), palette).clicked()
                        })
                        .inner;
                    if cancel_clicked {
                        close_clicked = true;
                    }
                });
            });

        if remove_thumb {
            self.edit_modal.picked_thumb = None;
        }
        if pick_thumb {
            self.start_pick_edit_thumb(env);
        }
        if save_clicked {
            self.save_edit_modal(vid, env);
        } else if close_clicked || (modal_resp.should_close() && !self.edit_modal.saving) {
            self.edit_modal.close();
        }
    }

    fn start_pick_edit_thumb(&mut self, env: &UiEnv<'_>) {
        if self.edit_modal.picking_thumb || self.edit_modal.saving {
            return;
        }
        self.edit_modal.picking_thumb = true;
        self.edit_modal.err = None;
        self.edit_modal.thumb_seq = self.edit_modal.thumb_seq.wrapping_add(1);
        let seq = self.edit_modal.thumb_seq;
        let svc = env.svc.clone();
        let alive = Arc::clone(&self.alive);
        let max_msg = env.tr("Max 2 MB").to_string();
        svc.rt.clone().spawn_blocking(move || {
            let key = format!("studio_edit_thumb_{seq}");
            let res = pick_thumbnail_file_sync(&key, &max_msg);
            if alive.load(Ordering::SeqCst) {
                svc.emit(AppEvent::Custom(Box::new(StudioEvent::EditThumbPicked {
                    seq,
                    res,
                })));
            }
        });
    }

    fn save_edit_modal(&mut self, vid: String, env: &UiEnv<'_>) {
        if self.edit_modal.saving || self.edit_modal.loading {
            return;
        }
        let clean_title = self.edit_modal.title.trim().to_string();
        if clean_title.is_empty() {
            return;
        }
        let publish_at = match parse_schedule_input(&self.edit_modal.schedule_input) {
            Ok(pa) => pa,
            Err(err) => {
                self.edit_modal.err = Some(err);
                return;
            }
        };
        let privacy_val = self.edit_modal.privacy;
        let clear_publish_at = publish_at.is_none() && self.edit_modal.had_publish_at;
        let clear_draft = self.edit_modal.is_draft
            && (privacy_val != StudioPrivacy::Private || publish_at.is_some());
        let cat_val = self.edit_modal.category_id.trim().to_string();
        let allow_comments = (self.edit_modal.backend == StudioBackend::StudioWeb)
            .then_some(self.edit_modal.allow_comments);

        let (thumbnail_bytes, thumbnail_mime) = match &self.edit_modal.picked_thumb {
            Some(t) => {
                let mime = if t.file.mime.starts_with("image/") {
                    t.file.mime.clone()
                } else {
                    "image/jpeg".to_string()
                };
                (Some(t.bytes.clone()), Some(mime))
            }
            None => (None, None),
        };

        let update = StudioVideoMetadataUpdate {
            title: Some(clean_title),
            description: Some(self.edit_modal.description.clone()),
            tags: Some(parse_tags(&self.edit_modal.tags_text)),
            category_id: (!cat_val.is_empty()).then_some(cat_val),
            privacy: Some(privacy_val),
            made_for_kids: Some(self.edit_modal.made_for_kids),
            publish_at,
            clear_publish_at,
            clear_draft,
            allow_comments,
            thumbnail_bytes,
            thumbnail_mime,
        };

        self.edit_modal.saving = true;
        self.edit_modal.err = None;
        let seq = self.edit_modal.load_seq;
        let svc = env.svc.clone();
        let alive = Arc::clone(&self.alive);
        svc.rt.clone().spawn(async move {
            let res = svc
                .yt
                .studio_update_video(&vid, &update)
                .await
                .map_err(|e| e.to_string());
            if alive.load(Ordering::SeqCst) {
                svc.emit(AppEvent::Custom(Box::new(StudioEvent::EditVideoSaved {
                    seq,
                    res,
                })));
            }
        });
    }
}

fn pick_video_file_sync() -> Option<Result<PickedFile, String>> {
    let path = rfd::FileDialog::new()
        .add_filter("Video", VIDEO_EXTS)
        .pick_file()?;
    Some(read_picked_file_meta(path))
}

fn pick_thumbnail_file_sync(
    cache_key: &str,
    max_msg: &str,
) -> Option<Result<PickedThumbnail, String>> {
    let path = rfd::FileDialog::new()
        .add_filter("Image", IMAGE_EXTS)
        .pick_file()?;
    let file = match read_picked_file_meta(path) {
        Ok(f) => f,
        Err(err) => return Some(Err(err)),
    };
    if file.size > MAX_THUMBNAIL_BYTES as u64 {
        return Some(Err(max_msg.to_string()));
    }
    let bytes = match std::fs::read(&file.path) {
        Ok(b) => b,
        Err(err) => return Some(Err(format!("Failed to read thumbnail image: {err}"))),
    };
    if bytes.is_empty() {
        return Some(Err("Selected image file is empty".to_string()));
    }
    if bytes.len() > MAX_THUMBNAIL_BYTES {
        return Some(Err(max_msg.to_string()));
    }
    Some(Ok(PickedThumbnail {
        file,
        bytes,
        cache_key: cache_key.to_string(),
    }))
}

fn read_picked_file_meta(path: PathBuf) -> Result<PickedFile, String> {
    let meta =
        std::fs::metadata(&path).map_err(|e| format!("Failed to read selected file: {e}"))?;
    if !meta.is_file() {
        return Err("Selected path is not a regular file".to_string());
    }
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "media".to_string());
    let by_name = guess_media_mime_from_ext(&name);
    let mime = if by_name == "application/octet-stream" {
        guess_media_mime_from_ext(&path.to_string_lossy())
    } else {
        by_name
    };
    Ok(PickedFile {
        path,
        name,
        mime,
        size: meta.len(),
    })
}

fn normalize_tab(raw: &str) -> &'static str {
    match raw.trim() {
        "upload" => "upload",
        "queue" => "queue",
        _ => "videos",
    }
}

fn file_stem_title(name: &str) -> String {
    Path::new(name)
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .unwrap_or("")
        .chars()
        .take(100)
        .collect()
}

fn parse_tags(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

fn default_categories() -> Vec<StudioVideoCategory> {
    DEFAULT_VIDEO_CATEGORIES
        .iter()
        .map(|(id, title)| StudioVideoCategory {
            id: (*id).to_string(),
            title: (*title).to_string(),
        })
        .collect()
}

fn privacy_label(p: StudioPrivacy, lang: &str) -> &'static str {
    match p {
        StudioPrivacy::Public => crate::i18n::tr(lang, "Public"),
        StudioPrivacy::Unlisted => crate::i18n::tr(lang, "Unlisted"),
        StudioPrivacy::Private => crate::i18n::tr(lang, "Private"),
    }
}

fn rfc3339_to_local_input(raw: Option<&str>) -> String {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return String::new();
    };
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return dt
            .with_timezone(&Local)
            .format("%Y-%m-%d %H:%M")
            .to_string();
    }
    if let Ok(ts) = trimmed.parse::<i64>()
        && let Some(dt) = DateTime::from_timestamp(ts, 0)
    {
        return dt
            .with_timezone(&Local)
            .format("%Y-%m-%d %H:%M")
            .to_string();
    }
    String::new()
}

fn parse_schedule_input(raw: &str) -> Result<Option<String>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Ok(Some(
            dt.with_timezone(&Utc)
                .to_rfc3339_opts(SecondsFormat::Secs, true),
        ));
    }
    let naive = NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%d %H:%M")
        .or_else(|_| NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%d %H:%M:%S"))
        .or_else(|_| NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%dT%H:%M"))
        .or_else(|_| NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%dT%H:%M:%S"))
        .map_err(|_| {
            "Invalid schedule publish date and time (use YYYY-MM-DD HH:MM or RFC3339)".to_string()
        })?;
    let local_dt = Local
        .from_local_datetime(&naive)
        .earliest()
        .or_else(|| Local.from_local_datetime(&naive).latest())
        .ok_or_else(|| "Schedule time is invalid in local timezone".to_string())?;
    Ok(Some(
        local_dt
            .with_timezone(&Utc)
            .to_rfc3339_opts(SecondsFormat::Secs, true),
    ))
}

fn upload_status_badge(
    status: UploadStatus,
    lang: &str,
    palette: Palette,
) -> (Color32, &'static str) {
    match status {
        UploadStatus::Queued => (palette.accent_blue, crate::i18n::tr(lang, "Queued")),
        UploadStatus::Uploading => (
            palette.accent_blue,
            if lang == "vi" {
                "Đang tải lên"
            } else {
                "Uploading"
            },
        ),
        UploadStatus::Paused => (palette.warning, crate::i18n::tr(lang, "Paused")),
        UploadStatus::Finalizing => (palette.accent_blue, crate::i18n::tr(lang, "Finalizing")),
        UploadStatus::Completed => (palette.success, crate::i18n::tr(lang, "Completed")),
        UploadStatus::Cancelled => (palette.text_muted, crate::i18n::tr(lang, "Cancelled")),
        UploadStatus::Failed => (palette.danger, crate::i18n::tr(lang, "Failed")),
    }
}

fn video_status_color(label: &str, palette: Palette) -> Color32 {
    let upper = label.to_ascii_uppercase();
    if upper.contains("FAIL") || upper.contains("REJECT") {
        palette.danger
    } else if upper.contains("PROCESS") {
        palette.accent_blue
    } else if upper.contains("DRAFT") {
        palette.warning
    } else {
        palette.text_secondary
    }
}

fn connected_channel_display(yt: &YtClient, auth: &AuthState) -> Option<(String, Option<String>)> {
    if yt.has_studio_oauth()
        && let Some(tok) = yt.studio_oauth()
    {
        if let Some(title) = tok
            .channel_title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let avatar = auth
                .channels
                .iter()
                .find(|c| c.selected)
                .and_then(|c| c.avatar.clone())
                .or_else(|| auth.account.as_ref().and_then(|a| a.avatar.clone()));
            return Some((title.to_string(), avatar));
        }
        if let Some(cid) = tok
            .channel_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some((cid.to_string(), None));
        }
    }

    if let Some(ch) = auth
        .channels
        .iter()
        .find(|c| c.selected)
        .or_else(|| auth.channels.first())
        && !ch.name.trim().is_empty()
    {
        let label = match ch
            .handle
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(handle) => format!("{} ({handle})", ch.name.trim()),
            None => ch.name.trim().to_string(),
        };
        return Some((label, ch.avatar.clone()));
    }

    if let Some(a) = &auth.account
        && !a.name.trim().is_empty()
    {
        let label = match a.handle.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(handle) => format!("{} ({handle})", a.name.trim()),
            None => a.name.trim().to_string(),
        };
        return Some((label, a.avatar.clone()));
    }
    None
}

fn queue_tab_chip(
    ui: &mut Ui,
    label: &str,
    count: usize,
    selected: bool,
    palette: Palette,
) -> Response {
    if count == 0 {
        return shared::pill_chip(ui, label, selected, palette);
    }
    let (fill, text_color, stroke) = if selected {
        (palette.text_primary, palette.bg_canvas, Stroke::NONE)
    } else {
        (
            palette.bg_card,
            palette.text_primary,
            Stroke::new(1.0, palette.border),
        )
    };
    let text_galley =
        ui.painter()
            .layout_no_wrap(label.to_string(), FontId::proportional(12.5), text_color);
    let badge_text = count.to_string();
    let badge_galley =
        ui.painter()
            .layout_no_wrap(badge_text, FontId::proportional(11.0), Color32::WHITE);
    let badge_w = (badge_galley.size().x + 10.0).max(18.0);
    let badge_h = 18.0;
    let pad_x = 12.0;
    let gap = 6.0;
    let total_w = pad_x * 2.0 + text_galley.size().x + gap + badge_w;
    let (rect, resp) = ui.allocate_exact_size(vec2(total_w, 30.0), Sense::click());
    if ui.is_rect_visible(rect) {
        let bg = if resp.hovered() && !selected {
            palette.bg_card_hover
        } else {
            fill
        };
        ui.painter()
            .rect(rect, CornerRadius::same(16), bg, stroke, StrokeKind::Inside);
        let text_pos = pos2(
            rect.left() + pad_x,
            rect.center().y - text_galley.size().y * 0.5,
        );
        ui.painter().galley(text_pos, text_galley, text_color);
        let badge_rect = Rect::from_center_size(
            pos2(rect.right() - pad_x - badge_w * 0.5, rect.center().y),
            vec2(badge_w, badge_h),
        );
        ui.painter()
            .rect_filled(badge_rect, CornerRadius::same(9), palette.accent_red);
        let badge_pos = pos2(
            badge_rect.center().x - badge_galley.size().x * 0.5,
            badge_rect.center().y - badge_galley.size().y * 0.5,
        );
        ui.painter().galley(badge_pos, badge_galley, Color32::WHITE);
    }
    resp.on_hover_cursor(CursorIcon::PointingHand)
}

fn status_pill(ui: &mut Ui, label: &str, icon: Option<Icon>, accent: Color32, palette: Palette) {
    let fill = if accent == palette.text_secondary || accent == palette.text_muted {
        palette.bg_surface
    } else {
        accent.gamma_multiply(0.16)
    };
    let border = if accent == palette.text_secondary || accent == palette.text_muted {
        palette.border
    } else {
        accent.gamma_multiply(0.42)
    };
    Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0, border))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(8, 3))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 5.0;
                if let Some(ic) = icon {
                    let (r, _) = ui.allocate_exact_size(Vec2::splat(13.0), Sense::hover());
                    draw_icon(ui.painter(), r, ic, accent);
                }
                ui.label(RichText::new(label).size(11.5).strong().color(accent));
            });
        });
}

fn info_box(ui: &mut Ui, text: &str, is_err: bool, palette: Palette) {
    let (fill, border, fg) = if is_err {
        (
            palette.danger.gamma_multiply(0.14),
            palette.danger.gamma_multiply(0.45),
            palette.text_primary,
        )
    } else {
        (palette.bg_card, palette.border, palette.text_secondary)
    };
    Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0, border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(text).size(12.5).color(fg));
        });
}

fn show_dismissible_banner(
    ui: &mut Ui,
    is_err: bool,
    msg: &str,
    close_tip: &str,
    palette: Palette,
) -> bool {
    let mut dismiss = false;
    let (fill, border) = if is_err {
        (
            palette.danger.gamma_multiply(0.14),
            palette.danger.gamma_multiply(0.45),
        )
    } else {
        (
            palette.success.gamma_multiply(0.14),
            palette.success.gamma_multiply(0.45),
        )
    };
    Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0, border))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(msg).size(13.0).color(palette.text_primary));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if icon_button(ui, Icon::Close, 14.0, palette.text_secondary, close_tip)
                        .clicked()
                    {
                        dismiss = true;
                    }
                });
            });
        });
    dismiss
}

fn draw_progress_bar(ui: &mut Ui, width: f32, frac: f32, fill: Color32, palette: Palette) {
    let (rect, _) = ui.allocate_exact_size(vec2(width.max(40.0), 7.0), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    ui.painter()
        .rect_filled(rect, CornerRadius::same(4), palette.bg_surface);
    let clamped = frac.clamp(0.0, 1.0);
    if clamped > 0.0 {
        let fill_w = (rect.width() * clamped).max(4.0);
        let fill_rect = Rect::from_min_size(rect.min, vec2(fill_w, rect.height()));
        ui.painter()
            .rect_filled(fill_rect, CornerRadius::same(4), fill);
    }
}

fn paint_thumb_box(ui: &Ui, rect: Rect, tex: Option<egui::TextureId>, palette: Palette) {
    let radius = CornerRadius::same(8);
    ui.painter().rect_filled(rect, radius, palette.bg_surface);
    if let Some(tex_id) = tex {
        egui::Image::from_texture(SizedTexture::new(tex_id, rect.size()))
            .corner_radius(radius)
            .paint_at(ui, rect);
    } else {
        let icon_rect = Rect::from_center_size(rect.center(), Vec2::splat(24.0));
        draw_icon(ui.painter(), icon_rect, Icon::Studio, palette.text_muted);
    }
    ui.painter().rect_stroke(
        rect,
        radius,
        Stroke::new(1.0, palette.border),
        StrokeKind::Inside,
    );
}

fn privacy_combo(ui: &mut Ui, id_salt: &str, value: &mut StudioPrivacy, lang: &str, width: f32) {
    ComboBox::from_id_salt(id_salt)
        .width(width)
        .selected_text(privacy_label(*value, lang))
        .show_ui(ui, |ui| {
            ui.selectable_value(
                value,
                StudioPrivacy::Private,
                crate::i18n::tr(lang, "Private"),
            );
            ui.selectable_value(
                value,
                StudioPrivacy::Unlisted,
                crate::i18n::tr(lang, "Unlisted"),
            );
            ui.selectable_value(
                value,
                StudioPrivacy::Public,
                crate::i18n::tr(lang, "Public"),
            );
        });
}

fn category_combo(
    ui: &mut Ui,
    id_salt: &str,
    value: &mut String,
    cats: &[StudioVideoCategory],
    width: f32,
) {
    let selected_label = cats
        .iter()
        .find(|c| c.id == *value)
        .map(|c| c.title.as_str())
        .unwrap_or(value.as_str());
    ComboBox::from_id_salt(id_salt)
        .width(width)
        .selected_text(selected_label)
        .show_ui(ui, |ui| {
            let has_current = cats.iter().any(|c| c.id == *value);
            if !has_current && !value.is_empty() {
                let cur = value.clone();
                ui.selectable_value(value, cur.clone(), cur);
            }
            for cat in cats {
                ui.selectable_value(value, cat.id.clone(), &cat.title);
            }
        });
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
