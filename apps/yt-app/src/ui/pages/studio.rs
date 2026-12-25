use crate::i18n::tr;
use crate::state::{AppContext, AuthState, NavState, Route};
use crate::ui::icons::*;
use crate::ui::pages::copy_to_clipboard;
use crate::ui::shell::open_external_url;
use base64::Engine;
use chrono::{DateTime, Local, NaiveDateTime, SecondsFormat, TimeZone, Utc};
use dioxus::prelude::*;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use yt_core::json::compact_number;
#[cfg(any(feature = "desktop", target_os = "android"))]
use yt_core::studio::guess_media_mime_from_ext;
use yt_core::studio::{DEFAULT_VIDEO_CATEGORIES, MAX_THUMBNAIL_BYTES};
use yt_core::{
    StudioBackend, StudioOAuthConfig, StudioPrivacy, StudioVideoCategory, StudioVideoItem,
    StudioVideoMetadataUpdate, YtClient,
};
use yt_store::uploads::{UploadJobSnapshot, UploadRequest, UploadStatus};

#[derive(Clone, Debug, PartialEq, Eq)]
struct PickedFile {
    path: PathBuf,
    staged: bool,
    name: String,
    mime: String,
    size: u64,
}

struct StagedFilesState {
    staging_dir: PathBuf,
    upload_video: Option<PickedFile>,
    upload_thumb: Option<PickedFile>,
    edit_thumb: Option<PickedFile>,
}

impl Drop for StagedFilesState {
    fn drop(&mut self) {
        cleanup_staged_file(&self.staging_dir, self.upload_video.take());
        cleanup_staged_file(&self.staging_dir, self.upload_thumb.take());
        cleanup_staged_file(&self.staging_dir, self.edit_thumb.take());
    }
}

#[derive(Clone)]
struct StagedFilesTracker(Arc<Mutex<StagedFilesState>>);

impl PartialEq for StagedFilesTracker {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

struct ArcProp<T: ?Sized>(Arc<T>);

impl<T: ?Sized> Clone for ArcProp<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T: ?Sized> PartialEq for ArcProp<T> {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl<T: ?Sized> std::ops::Deref for ArcProp<T> {
    type Target = Arc<T>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl StagedFilesTracker {
    fn new(staging_dir: PathBuf) -> Self {
        Self(Arc::new(Mutex::new(StagedFilesState {
            staging_dir,
            upload_video: None,
            upload_thumb: None,
            edit_thumb: None,
        })))
    }

    fn staging_dir(&self) -> PathBuf {
        self.0
            .lock()
            .map(|g| g.staging_dir.clone())
            .unwrap_or_default()
    }

    fn set_upload_video(&self, next: Option<PickedFile>) {
        if let Ok(mut g) = self.0.lock() {
            let prev = std::mem::replace(&mut g.upload_video, next);
            cleanup_staged_file(&g.staging_dir, prev);
        }
    }

    fn set_upload_thumb(&self, next: Option<PickedFile>) {
        if let Ok(mut g) = self.0.lock() {
            let prev = std::mem::replace(&mut g.upload_thumb, next);
            cleanup_staged_file(&g.staging_dir, prev);
        }
    }

    fn release_upload_files_to_manager(&self) {
        if let Ok(mut g) = self.0.lock() {
            g.upload_video = None;
            g.upload_thumb = None;
        }
    }

    fn set_edit_thumb(&self, next: Option<PickedFile>) {
        if let Ok(mut g) = self.0.lock() {
            let prev = std::mem::replace(&mut g.edit_thumb, next);
            cleanup_staged_file(&g.staging_dir, prev);
        }
    }

    fn cleanup_all(&self) {
        if let Ok(mut g) = self.0.lock() {
            let dir = g.staging_dir.clone();
            let v = g.upload_video.take();
            let t = g.upload_thumb.take();
            let e = g.edit_thumb.take();
            cleanup_staged_file(&dir, v);
            cleanup_staged_file(&dir, t);
            cleanup_staged_file(&dir, e);
        }
    }
}

fn cleanup_staged_file(staging_dir: &Path, file: Option<PickedFile>) {
    let Some(file) = file else {
        return;
    };
    if !file.staged {
        return;
    }
    let canon_staging =
        std::fs::canonicalize(staging_dir).unwrap_or_else(|_| staging_dir.to_path_buf());
    let canon_file = std::fs::canonicalize(&file.path).unwrap_or_else(|_| file.path.clone());
    if canon_file.starts_with(&canon_staging) || file.path.starts_with(staging_dir) {
        let _ = std::fs::remove_file(&file.path);
    }
}

async fn pick_media_file(is_image: bool) -> Result<Option<PickedFile>, String> {
    #[cfg(feature = "desktop")]
    {
        let dialog = if is_image {
            rfd::AsyncFileDialog::new().add_filter("Image", &["jpg", "jpeg", "png", "webp"])
        } else {
            rfd::AsyncFileDialog::new().add_filter(
                "Video",
                &[
                    "mp4", "mov", "mkv", "webm", "avi", "m4v", "flv", "wmv", "3gp",
                ],
            )
        };
        let Some(handle) = dialog.pick_file().await else {
            return Ok(None);
        };
        let path = handle.path().to_path_buf();
        let meta = tokio::fs::metadata(&path)
            .await
            .map_err(|e| format!("Failed to read selected file: {e}"))?;
        if !meta.is_file() {
            return Err("Selected path is not a regular file".to_string());
        }
        let name = {
            let raw = handle.file_name();
            if raw.trim().is_empty() {
                path.file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "media".to_string())
            } else {
                raw
            }
        };
        let mime = infer_media_mime(&name, &path);
        Ok(Some(PickedFile {
            path,
            staged: false,
            name,
            mime,
            size: meta.len(),
        }))
    }
    #[cfg(all(target_os = "android", not(feature = "desktop")))]
    {
        let rx = crate::android::pick_media_file(if is_image { "image/*" } else { "video/*" });
        match rx.await {
            Ok(Ok(f)) => {
                let path = PathBuf::from(&f.path);
                let name = if f.name.trim().is_empty() {
                    path.file_name()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "media".to_string())
                } else {
                    f.name
                };
                let mime = if f.mime.trim().is_empty() {
                    infer_media_mime(&name, &path)
                } else {
                    f.mime
                };
                let size = if f.size > 0 {
                    f.size
                } else {
                    tokio::fs::metadata(&path)
                        .await
                        .map(|m| m.len())
                        .unwrap_or(0)
                };
                Ok(Some(PickedFile {
                    path,
                    staged: true,
                    name,
                    mime,
                    size,
                }))
            }
            Ok(Err(reason)) => {
                if reason.trim().eq_ignore_ascii_case("cancelled") {
                    Ok(None)
                } else {
                    Err(reason)
                }
            }
            Err(_) => Err("File picker closed unexpectedly".to_string()),
        }
    }
    #[cfg(all(not(feature = "desktop"), not(target_os = "android")))]
    {
        let _ = is_image;
        Err("File picking is not supported on this platform".to_string())
    }
}

#[cfg(any(feature = "desktop", target_os = "android"))]
fn infer_media_mime(name: &str, path: &Path) -> String {
    let by_name = guess_media_mime_from_ext(name);
    if by_name == "application/octet-stream" {
        guess_media_mime_from_ext(&path.to_string_lossy())
    } else {
        by_name
    }
}

async fn read_thumbnail_bytes_and_preview(
    file: &PickedFile,
    ui_lang: &str,
) -> Result<(Vec<u8>, String), String> {
    if file.size > MAX_THUMBNAIL_BYTES as u64 {
        return Err(tr(ui_lang, "Max 2 MB").to_string());
    }
    let bytes = tokio::fs::read(&file.path)
        .await
        .map_err(|e| format!("Failed to read thumbnail image: {e}"))?;
    if bytes.is_empty() {
        return Err("Selected image file is empty".to_string());
    }
    if bytes.len() > MAX_THUMBNAIL_BYTES {
        return Err(tr(ui_lang, "Max 2 MB").to_string());
    }
    let mime = if file.mime.starts_with("image/") {
        file.mime.as_str()
    } else {
        "image/jpeg"
    };
    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
    let data_uri = format!("data:{mime};base64,{b64}");
    Ok((bytes, data_uri))
}

fn normalize_tab(raw: &str) -> &'static str {
    match raw.trim() {
        "upload" => "upload",
        "queue" => "queue",
        _ => "videos",
    }
}

fn format_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 * 1024 {
        format!("{:.2} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    } else if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.0} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

fn file_stem_title(name: &str) -> String {
    let stem = Path::new(name)
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .unwrap_or("");
    stem.chars().take(100).collect()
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

fn privacy_to_value(p: StudioPrivacy) -> &'static str {
    match p {
        StudioPrivacy::Public => "public",
        StudioPrivacy::Unlisted => "unlisted",
        StudioPrivacy::Private => "private",
    }
}

fn privacy_from_value(raw: &str) -> StudioPrivacy {
    match raw {
        "public" => StudioPrivacy::Public,
        "unlisted" => StudioPrivacy::Unlisted,
        _ => StudioPrivacy::Private,
    }
}

fn privacy_label<'a>(p: StudioPrivacy, ui_lang: &str) -> &'a str {
    match p {
        StudioPrivacy::Public => tr(ui_lang, "Public"),
        StudioPrivacy::Unlisted => tr(ui_lang, "Unlisted"),
        StudioPrivacy::Private => tr(ui_lang, "Private"),
    }
}

fn rfc3339_to_local_input(raw: Option<&str>) -> String {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return String::new();
    };
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return dt
            .with_timezone(&Local)
            .format("%Y-%m-%dT%H:%M")
            .to_string();
    }
    if let Ok(ts) = trimmed.parse::<i64>()
        && let Some(dt) = DateTime::from_timestamp(ts, 0)
    {
        return dt
            .with_timezone(&Local)
            .format("%Y-%m-%dT%H:%M")
            .to_string();
    }
    String::new()
}

fn local_input_to_rfc3339(raw: &str) -> Result<Option<String>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let naive = NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%dT%H:%M")
        .or_else(|_| NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%dT%H:%M:%S"))
        .map_err(|_| "Invalid schedule publish date and time".to_string())?;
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

fn upload_status_badge(status: UploadStatus, ui_lang: &str) -> (&'static str, &'static str) {
    match status {
        UploadStatus::Queued => ("sub-mgr-pill info", tr(ui_lang, "Queued")),
        UploadStatus::Uploading => (
            "sub-mgr-pill info",
            if ui_lang == "vi" {
                "Đang tải lên"
            } else {
                "Uploading"
            },
        ),
        UploadStatus::Paused => ("sub-mgr-pill warn", tr(ui_lang, "Paused")),
        UploadStatus::Finalizing => ("sub-mgr-pill info", tr(ui_lang, "Finalizing")),
        UploadStatus::Completed => ("sub-mgr-pill ok", tr(ui_lang, "Completed")),
        UploadStatus::Cancelled => ("sub-mgr-pill muted", tr(ui_lang, "Cancelled")),
        UploadStatus::Failed => ("sub-mgr-pill danger", tr(ui_lang, "Failed")),
    }
}

fn video_status_pill_class(label: &str) -> &'static str {
    let upper = label.to_ascii_uppercase();
    if upper.contains("FAIL") || upper.contains("REJECT") {
        "sub-mgr-pill danger"
    } else if upper.contains("PROCESS") {
        "sub-mgr-pill info"
    } else if upper.contains("DRAFT") {
        "sub-mgr-pill warn"
    } else {
        "sub-mgr-pill muted"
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
                .read()
                .iter()
                .find(|c| c.selected)
                .and_then(|c| c.avatar.clone())
                .or_else(|| auth.account.read().as_ref().and_then(|a| a.avatar.clone()));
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

    let channels = auth.channels.read();
    if let Some(ch) = channels
        .iter()
        .find(|c| c.selected)
        .or_else(|| channels.first())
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
    drop(channels);

    let acc = auth.account.read();
    if let Some(a) = acc.as_ref()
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

#[derive(Clone, Copy)]
struct EditModalState {
    open: Signal<bool>,
    video_id: Signal<Option<String>>,
    load_seq: Signal<u64>,
    loading: Signal<bool>,
    saving: Signal<bool>,
    err: Signal<Option<String>>,
    title: Signal<String>,
    description: Signal<String>,
    privacy: Signal<StudioPrivacy>,
    schedule_local: Signal<String>,
    had_publish_at: Signal<bool>,
    is_draft: Signal<bool>,
    tags_text: Signal<String>,
    category_id: Signal<String>,
    made_for_kids: Signal<bool>,
    allow_comments: Signal<bool>,
    backend: Signal<StudioBackend>,
    existing_thumb: Signal<Option<String>>,
    thumb_picked: Signal<Option<PickedFile>>,
    thumb_preview_uri: Signal<Option<String>>,
    picking_thumb: Signal<bool>,
}

impl PartialEq for EditModalState {
    fn eq(&self, other: &Self) -> bool {
        self.open == other.open && self.video_id == other.video_id
    }
}

impl EditModalState {
    fn close(&mut self, staged_tracker: &StagedFilesTracker) {
        self.open.set(false);
        self.err.set(None);
        self.picking_thumb.set(false);
        self.thumb_picked.set(None);
        self.thumb_preview_uri.set(None);
        staged_tracker.set_edit_thumb(None);
    }

    fn apply_item(&mut self, item: &StudioVideoItem) {
        self.title.set(item.title.clone());
        self.description.set(item.description.clone());
        self.privacy.set(item.privacy);
        self.schedule_local
            .set(rfc3339_to_local_input(item.publish_at.as_deref()));
        self.had_publish_at.set(item.publish_at.is_some());
        self.is_draft.set(item.is_draft);
        self.tags_text.set(item.tags.join(", "));
        self.category_id
            .set(item.category_id.clone().unwrap_or_else(|| "22".to_string()));
        self.made_for_kids.set(item.made_for_kids.unwrap_or(false));
        self.allow_comments.set(item.allow_comments.unwrap_or(true));
        self.backend.set(item.backend);
        self.existing_thumb.set(item.thumbnail.clone());
    }

    fn reset_blank(&mut self) {
        self.title.set(String::new());
        self.description.set(String::new());
        self.privacy.set(StudioPrivacy::Private);
        self.schedule_local.set(String::new());
        self.had_publish_at.set(false);
        self.is_draft.set(false);
        self.tags_text.set(String::new());
        self.category_id.set("22".to_string());
        self.made_for_kids.set(false);
        self.allow_comments.set(true);
        self.backend.set(StudioBackend::DataApiV3);
        self.existing_thumb.set(None);
    }
}

fn open_edit_modal(
    mut modal: EditModalState,
    videos: Signal<Vec<StudioVideoItem>>,
    mut categories: Signal<Vec<StudioVideoCategory>>,
    staged_tracker: &StagedFilesTracker,
    ctx: &AppContext,
    alive: Arc<AtomicBool>,
    vid: String,
) {
    let seq = *modal.load_seq.peek() + 1;
    modal.load_seq.set(seq);
    modal.open.set(true);
    modal.video_id.set(Some(vid.clone()));
    modal.loading.set(true);
    modal.saving.set(false);
    modal.picking_thumb.set(false);
    modal.err.set(None);
    modal.thumb_picked.set(None);
    modal.thumb_preview_uri.set(None);
    staged_tracker.set_edit_thumb(None);

    if let Some(cached) = videos.peek().iter().find(|v| v.video_id == vid).cloned() {
        modal.apply_item(&cached);
    } else {
        modal.reset_blank();
    }

    let yt = ctx.yt.clone();
    spawn(async move {
        let (video_res, cats_res) = tokio::join!(yt.studio_get_video(&vid), yt.studio_categories());
        if !alive.load(Ordering::SeqCst)
            || *modal.load_seq.peek() != seq
            || !*modal.open.peek()
            || modal.video_id.peek().as_deref() != Some(vid.as_str())
        {
            return;
        }
        if let Ok(cats) = cats_res
            && !cats.is_empty()
        {
            categories.set(cats);
        }
        match video_res {
            Ok(item) => {
                modal.apply_item(&item);
                modal.err.set(None);
            }
            Err(err) => {
                modal.err.set(Some(err.to_string()));
            }
        }
        modal.loading.set(false);
    });
}

#[component]
pub fn StudioPage(initial_tab: String) -> Element {
    let ctx = use_context::<AppContext>();
    let mut auth = use_context::<AuthState>();
    let nav = use_context::<NavState>();

    let mut active_tab = use_signal(|| normalize_tab(&initial_tab));
    let mut prev_initial_tab = use_signal(|| initial_tab.clone());
    if *prev_initial_tab.peek() != initial_tab {
        prev_initial_tab.set(initial_tab.clone());
        active_tab.set(normalize_tab(&initial_tab));
    }

    let alive = use_hook(|| Arc::new(AtomicBool::new(true)));
    let oauth_cancel_slot = use_hook(|| Arc::new(Mutex::new(None::<Arc<AtomicBool>>)));
    let staged_tracker = use_hook(|| StagedFilesTracker::new(ctx.store.upload_staging_dir()));

    {
        let alive_drop = Arc::clone(&alive);
        let cancel_drop = Arc::clone(&oauth_cancel_slot);
        let tracker_drop = staged_tracker.clone();
        use_drop(move || {
            alive_drop.store(false, Ordering::SeqCst);
            if let Ok(mut guard) = cancel_drop.lock()
                && let Some(flag) = guard.take()
            {
                flag.store(true, Ordering::SeqCst);
            }
            tracker_drop.cleanup_all();
        });
    }

    let mut upload_jobs = use_signal(|| ctx.uploads.snapshot());
    let mut categories = use_signal(default_categories);
    let mut studio_banner = use_signal(|| None::<(bool, String)>);

    let mut videos = use_signal(Vec::<StudioVideoItem>::new);
    let mut videos_next_token = use_signal(|| None::<String>);
    let mut videos_loading = use_signal(|| false);
    let mut videos_loading_more = use_signal(|| false);
    let mut videos_err = use_signal(|| None::<String>);
    let mut videos_more_err = use_signal(|| None::<String>);
    let mut videos_reload_tick = use_signal(|| 0u64);
    let mut videos_load_seq = use_signal(|| 0u64);
    let mut last_videos_key = use_signal(|| None::<(u64, u64, bool, bool)>);
    let mut confirm_delete_id = use_signal(|| None::<String>);

    let edit_modal = EditModalState {
        open: use_signal(|| false),
        video_id: use_signal(|| None::<String>),
        load_seq: use_signal(|| 0u64),
        loading: use_signal(|| false),
        saving: use_signal(|| false),
        err: use_signal(|| None::<String>),
        title: use_signal(String::new),
        description: use_signal(String::new),
        privacy: use_signal(|| StudioPrivacy::Private),
        schedule_local: use_signal(String::new),
        had_publish_at: use_signal(|| false),
        is_draft: use_signal(|| false),
        tags_text: use_signal(String::new),
        category_id: use_signal(|| "22".to_string()),
        made_for_kids: use_signal(|| false),
        allow_comments: use_signal(|| true),
        backend: use_signal(|| StudioBackend::DataApiV3),
        existing_thumb: use_signal(|| None::<String>),
        thumb_picked: use_signal(|| None::<PickedFile>),
        thumb_preview_uri: use_signal(|| None::<String>),
        picking_thumb: use_signal(|| false),
    };

    let mut edit_modal_mounted = use_signal(|| *(edit_modal.open.peek()));
    let mut edit_modal_close_seq = use_signal(|| 0u64);
    {
        let alive_em = Arc::clone(&alive);
        let mut m_em = edit_modal;
        use_effect(move || {
            let open = (m_em.open)();
            let next_seq = *edit_modal_close_seq.peek() + 1;
            edit_modal_close_seq.set(next_seq);
            if open {
                edit_modal_mounted.set(true);
            } else if *edit_modal_mounted.peek() {
                let alive_flag = Arc::clone(&alive_em);
                spawn(async move {
                    tokio::time::sleep(Duration::from_millis(165)).await;
                    if alive_flag.load(Ordering::SeqCst)
                        && *edit_modal_close_seq.peek() == next_seq
                        && !*m_em.open.peek()
                    {
                        edit_modal_mounted.set(false);
                        m_em.video_id.set(None);
                    }
                });
            }
        });
    }

    {
        let uploads_poll = Arc::clone(&ctx.uploads);
        let alive_poll = Arc::clone(&alive);
        use_hook(move || {
            spawn(async move {
                let mut rx = uploads_poll.subscribe();
                let mut completed_ids: HashSet<String> = uploads_poll
                    .snapshot()
                    .into_iter()
                    .filter(|j| j.status == UploadStatus::Completed)
                    .map(|j| j.id)
                    .collect();
                loop {
                    if !alive_poll.load(Ordering::SeqCst) {
                        break;
                    }
                    let snap = uploads_poll.snapshot();
                    let cnt = uploads_poll.active_count();
                    let newly_completed = snap.iter().any(|j| {
                        j.status == UploadStatus::Completed && !completed_ids.contains(&j.id)
                    });
                    completed_ids = snap
                        .iter()
                        .filter(|j| j.status == UploadStatus::Completed)
                        .map(|j| j.id.clone())
                        .collect();
                    if *upload_jobs.peek() != snap {
                        upload_jobs.set(snap);
                    }
                    if *auth.active_uploads.peek() != cnt {
                        auth.active_uploads.set(cnt);
                    }
                    if newly_completed {
                        let next = *videos_reload_tick.peek() + 1;
                        videos_reload_tick.set(next);
                    }
                    if rx.changed().await.is_err() {
                        break;
                    }
                }
            });
        });
    }

    {
        let mut modal_esc = edit_modal;
        let tracker_esc = staged_tracker.clone();
        let mut prev_escape = use_signal(|| *nav.escape_tick.peek());
        use_effect(move || {
            let esc = *nav.escape_tick.read();
            if esc != *prev_escape.peek() {
                prev_escape.set(esc);
                if *modal_esc.open.peek() && !*modal_esc.saving.peek() {
                    modal_esc.close(&tracker_esc);
                }
            }
        });
    }

    {
        let yt_cat = ctx.yt.clone();
        let alive_cat = Arc::clone(&alive);
        let mut prev_cat_oauth = use_signal(|| false);
        use_effect(move || {
            let has_oauth = *auth.has_studio_oauth.read();
            if has_oauth && !*prev_cat_oauth.peek() {
                prev_cat_oauth.set(true);
                let yt = yt_cat.clone();
                let alive = Arc::clone(&alive_cat);
                spawn(async move {
                    if let Ok(list) = yt.studio_categories().await
                        && alive.load(Ordering::SeqCst)
                        && !list.is_empty()
                    {
                        categories.set(list);
                    }
                });
            } else if !has_oauth {
                prev_cat_oauth.set(false);
            }
        });
    }

    {
        let yt_videos = ctx.yt.clone();
        let alive_videos = Arc::clone(&alive);
        use_effect(move || {
            let auth_ver = *auth.version.read();
            let has_oauth = *auth.has_studio_oauth.read();
            let has_web = *auth.has_web.read();
            let tick = *videos_reload_tick.read();
            let key = (auth_ver, tick, has_oauth, has_web);
            if last_videos_key.peek().as_ref() == Some(&key) {
                return;
            }
            last_videos_key.set(Some(key));

            let seq = *videos_load_seq.peek() + 1;
            videos_load_seq.set(seq);
            videos_loading_more.set(false);
            videos_more_err.set(None);
            confirm_delete_id.set(None);

            if !has_oauth && !has_web {
                videos.set(Vec::new());
                videos_next_token.set(None);
                videos_err.set(None);
                videos_loading.set(false);
                return;
            }

            videos_loading.set(true);
            videos_err.set(None);
            let yt = yt_videos.clone();
            let alive = Arc::clone(&alive_videos);
            spawn(async move {
                let res = yt.studio_list_videos(None).await;
                if !alive.load(Ordering::SeqCst) || *videos_load_seq.peek() != seq {
                    return;
                }
                match res {
                    Ok(page) => {
                        videos.set(page.items);
                        videos_next_token.set(page.next_page_token);
                        videos_err.set(None);
                    }
                    Err(err) => {
                        videos_err.set(Some(err.to_string()));
                    }
                }
                videos_loading.set(false);
            });
        });
    }

    let ui_lang = nav.settings.read().ui_language.clone();
    let cur_tab = active_tab();
    let active_uploads_count = *auth.active_uploads.read();
    let _has_oauth_watch = *auth.has_studio_oauth.read();
    let _auth_ver_watch = *auth.version.read();
    let channel_badge = connected_channel_display(&ctx.yt, &auth);
    let upload_url = ctx.yt.studio_web_upload_url();

    rsx! {
        div { class: "studio-header",
            div { class: "studio-channel-meta",
                IconStudio { size: 22 }
                h1 { style: "font-size: 20px; font-weight: 700;", {tr(&ui_lang, "Studio")} }
                if let Some((ch_label, ch_avatar)) = channel_badge {
                    span { class: "sub-mgr-pill muted", style: "gap: 6px;",
                        if let Some(av) = ch_avatar {
                            img { class: "avatar-xs", src: "{av}", alt: "{ch_label}" }
                        }
                        span { "{ch_label}" }
                    }
                }
            }
            div { class: "row-gap",
                button {
                    class: "btn",
                    r#type: "button",
                    onclick: move |_| open_external_url(upload_url),
                    IconExternalLink { size: 15 }
                    span { {tr(&ui_lang, "Open browser uploader")} }
                }
            }
        }

        div { class: "chips-row",
            button {
                class: if cur_tab == "videos" { "chip active" } else { "chip" },
                r#type: "button",
                onclick: move |_| active_tab.set("videos"),
                {tr(&ui_lang, "My videos")}
            }
            button {
                class: if cur_tab == "upload" { "chip active" } else { "chip" },
                r#type: "button",
                onclick: move |_| active_tab.set("upload"),
                {tr(&ui_lang, "Upload video")}
            }
            button {
                class: if cur_tab == "queue" { "chip active" } else { "chip" },
                r#type: "button",
                style: "display: inline-flex; align-items: center; gap: 6px;",
                onclick: move |_| active_tab.set("queue"),
                span { {tr(&ui_lang, "Upload queue")} }
                if active_uploads_count > 0 {
                    span { class: "nav-badge", style: "margin-left: 2px;", "{active_uploads_count}" }
                }
            }
        }

        if let Some((is_err, msg)) = studio_banner() {
            div {
                class: if is_err { "status-box status-err" } else { "status-box" },
                style: "padding: 10px 14px; display: flex; align-items: center; justify-content: space-between; gap: 10px;",
                span { "{msg}" }
                button {
                    class: "icon-btn",
                    r#type: "button",
                    title: tr(&ui_lang, "Close"),
                    aria_label: tr(&ui_lang, "Close"),
                    onclick: move |_| studio_banner.set(None),
                    IconClose { size: 15 }
                }
            }
        }

        for tk in std::iter::once(cur_tab) {
            div {
                key: "{tk}",
                class: "tab-panel-enter",
                match cur_tab {
                    "upload" => rsx! {
                        UploadTab {
                            active_tab,
                            upload_jobs,
                            categories,
                            studio_banner,
                            staged_tracker: staged_tracker.clone(),
                            oauth_cancel_slot: ArcProp(Arc::clone(&oauth_cancel_slot)),
                            alive: ArcProp(Arc::clone(&alive)),
                        }
                    },
                    "queue" => rsx! {
                        QueueTab {
                            active_tab,
                            upload_jobs,
                            categories,
                            videos,
                            edit_modal,
                            staged_tracker: staged_tracker.clone(),
                            studio_banner,
                            alive: ArcProp(Arc::clone(&alive)),
                        }
                    },
                    _ => rsx! {
                        VideosTab {
                            active_tab,
                            videos,
                            videos_next_token,
                            videos_loading,
                            videos_loading_more,
                            videos_err,
                            videos_more_err,
                            videos_reload_tick,
                            videos_load_seq,
                            confirm_delete_id,
                            categories,
                            edit_modal,
                            staged_tracker: staged_tracker.clone(),
                            studio_banner,
                            alive: ArcProp(Arc::clone(&alive)),
                        }
                    },
                }
            }
        }

        if edit_modal_mounted() || (edit_modal.open)() {
            EditVideoModal {
                modal: edit_modal,
                closing: !(edit_modal.open)(),
                categories,
                videos,
                studio_banner,
                staged_tracker,
                alive: ArcProp(alive),
            }
        }
    }
}

#[component]
fn UploadTab(
    mut active_tab: Signal<&'static str>,
    mut upload_jobs: Signal<Vec<UploadJobSnapshot>>,
    categories: Signal<Vec<StudioVideoCategory>>,
    mut studio_banner: Signal<Option<(bool, String)>>,
    staged_tracker: StagedFilesTracker,
    oauth_cancel_slot: ArcProp<Mutex<Option<Arc<AtomicBool>>>>,
    alive: ArcProp<AtomicBool>,
) -> Element {
    let ctx = use_context::<AppContext>();
    let mut auth = use_context::<AuthState>();
    let nav = use_context::<NavState>();
    let ui_lang = nav.settings.read().ui_language.clone();

    let mut client_id = use_signal(String::new);
    let mut client_secret = use_signal(String::new);
    let mut oauth_waiting = use_signal(|| false);
    let mut oauth_err = use_signal(|| None::<String>);
    let mut disconnecting = use_signal(|| false);

    let mut picked_video = use_signal(|| None::<PickedFile>);
    let mut picked_thumb = use_signal(|| None::<PickedFile>);
    let mut thumb_preview_uri = use_signal(|| None::<String>);
    let mut picking_video = use_signal(|| false);
    let mut picking_thumb = use_signal(|| false);

    let mut title = use_signal(String::new);
    let mut description = use_signal(String::new);
    let mut privacy = use_signal(|| StudioPrivacy::Private);
    let mut schedule_local = use_signal(String::new);
    let mut tags_text = use_signal(String::new);
    let mut category_id = use_signal(|| "22".to_string());
    let mut made_for_kids = use_signal(|| false);
    let mut upload_form_err = use_signal(|| None::<String>);

    let has_studio_oauth = *auth.has_studio_oauth.read();
    let upload_url = ctx.yt.studio_web_upload_url();

    if !has_studio_oauth {
        let connect_hint = if ui_lang == "vi" {
            "Kết nối Google Desktop Client ID để tải video trực tiếp trong ứng dụng, hoặc mở trình tải lên trên web."
        } else {
            "Connect a Google Desktop Client ID to upload videos directly inside the app, or use the browser uploader."
        };

        let mut start_oauth = {
            let yt = ctx.yt.clone();
            let store = Arc::clone(&ctx.store);
            let cancel_slot = Arc::clone(&oauth_cancel_slot);
            let alive = Arc::clone(&alive);
            let missing_msg = tr(&ui_lang, "Enter a Google Desktop Client ID first.").to_string();
            move || {
                if *oauth_waiting.peek() {
                    return;
                }
                let cid = client_id.peek().trim().to_string();
                if cid.is_empty() {
                    oauth_err.set(Some(missing_msg.clone()));
                    return;
                }
                let csec = client_secret.peek().trim().to_string();
                let cancel = Arc::new(AtomicBool::new(false));
                if let Ok(mut guard) = cancel_slot.lock()
                    && let Some(prev) = guard.replace(Arc::clone(&cancel))
                {
                    prev.store(true, Ordering::SeqCst);
                }
                oauth_err.set(None);
                oauth_waiting.set(true);

                let yt = yt.clone();
                let store = Arc::clone(&store);
                let cancel_slot = Arc::clone(&cancel_slot);
                let alive = Arc::clone(&alive);
                spawn(async move {
                    let pending_res = yt
                        .start_studio_oauth(StudioOAuthConfig {
                            client_id: cid,
                            client_secret: csec,
                        })
                        .await;
                    let pending = match pending_res {
                        Ok(p) => p,
                        Err(err) => {
                            if alive.load(Ordering::SeqCst) {
                                oauth_err.set(Some(err.to_string()));
                                oauth_waiting.set(false);
                            }
                            return;
                        }
                    };
                    if cancel.load(Ordering::SeqCst) || !alive.load(Ordering::SeqCst) {
                        return;
                    }
                    open_external_url(&pending.auth_url);
                    let res = yt.finish_studio_oauth(pending, Arc::clone(&cancel)).await;
                    if let Ok(mut guard) = cancel_slot.lock() {
                        *guard = None;
                    }
                    if !alive.load(Ordering::SeqCst) {
                        return;
                    }
                    match res {
                        Ok(_) => {
                            auth.refresh_from_client(&yt, &store);
                            oauth_err.set(None);
                            oauth_waiting.set(false);
                        }
                        Err(err) => {
                            if !cancel.load(Ordering::SeqCst) {
                                oauth_err.set(Some(err.to_string()));
                            }
                            oauth_waiting.set(false);
                        }
                    }
                });
            }
        };

        return rsx! {
            form {
                class: "studio-connect-card",
                onsubmit: move |e: FormEvent| {
                    e.prevent_default();
                    start_oauth();
                },
                h2 { style: "font-size: 17px; font-weight: 700;", {tr(&ui_lang, "Connect YouTube upload")} }
                p { class: "card-sub", "{connect_hint}" }

                div { class: "studio-form-grid",
                    div { class: "studio-field",
                        label { {tr(&ui_lang, "Client ID")} }
                        input {
                            r#type: "text",
                            placeholder: "1234567890-xxxx.apps.googleusercontent.com",
                            disabled: oauth_waiting(),
                            value: "{client_id()}",
                            oninput: move |e| {
                                client_id.set(e.value());
                                oauth_err.set(None);
                            },
                        }
                    }
                    div { class: "studio-field",
                        label { {tr(&ui_lang, "Client Secret (optional)")} }
                        input {
                            r#type: "password",
                            disabled: oauth_waiting(),
                            value: "{client_secret()}",
                            oninput: move |e| {
                                client_secret.set(e.value());
                                oauth_err.set(None);
                            },
                        }
                    }
                }

                if oauth_waiting() {
                    div { class: "status-box", style: "margin: 0;", {tr(&ui_lang, "Waiting for Google sign-in...")} }
                }

                if let Some(err) = oauth_err() {
                    div { class: "status-box status-err", style: "margin: 0;", "{err}" }
                }

                div { class: "studio-connect-actions",
                    if oauth_waiting() {
                        button {
                            class: "btn",
                            r#type: "button",
                            onclick: {
                                let cancel_slot = Arc::clone(&oauth_cancel_slot);
                                move |_| {
                                    if let Ok(mut guard) = cancel_slot.lock()
                                        && let Some(flag) = guard.take()
                                    {
                                        flag.store(true, Ordering::SeqCst);
                                    }
                                    oauth_waiting.set(false);
                                }
                            },
                            IconClose { size: 15 }
                            span { {tr(&ui_lang, "Cancel")} }
                        }
                    } else {
                        button {
                            class: "btn btn-primary",
                            r#type: "submit",
                            IconUpload { size: 15 }
                            span { {tr(&ui_lang, "Connect with Google")} }
                        }
                    }
                    button {
                        class: "btn",
                        r#type: "button",
                        onclick: move |_| open_external_url(upload_url),
                        IconExternalLink { size: 15 }
                        span { {tr(&ui_lang, "Open browser uploader")} }
                    }
                }
            }
        };
    }

    let connected_label = ctx
        .yt
        .studio_oauth()
        .and_then(|t| {
            t.channel_title
                .filter(|s| !s.trim().is_empty())
                .or_else(|| t.channel_id.filter(|s| !s.trim().is_empty()))
        })
        .unwrap_or_else(|| tr(&ui_lang, "Signed in").to_string());

    let cat_list = categories.read().clone();
    let cur_cat = category_id();
    let cur_privacy = privacy();
    let title_len = title().chars().count();
    let desc_len = description().chars().count();

    rsx! {
        div { class: "studio-header",
            div { class: "studio-channel-meta",
                span { class: "sub-mgr-pill ok", style: "gap: 6px;",
                    IconCheck { size: 14 }
                    span { "{connected_label}" }
                }
            }
            button {
                class: "btn",
                r#type: "button",
                disabled: disconnecting(),
                onclick: {
                    let yt = ctx.yt.clone();
                    let store = Arc::clone(&ctx.store);
                    let uploads = Arc::clone(&ctx.uploads);
                    let tracker = staged_tracker.clone();
                    let alive = Arc::clone(&alive);
                    move |_| {
                        if *disconnecting.peek() {
                            return;
                        }
                        disconnecting.set(true);
                        let yt = yt.clone();
                        let store = Arc::clone(&store);
                        let uploads = Arc::clone(&uploads);
                        let tracker = tracker.clone();
                        let alive = Arc::clone(&alive);
                        spawn(async move {
                            for job in uploads.snapshot() {
                                if matches!(
                                    job.status,
                                    UploadStatus::Queued | UploadStatus::Uploading
                                ) {
                                    uploads.pause(&job.id);
                                }
                            }
                            yt.disconnect_studio_oauth().await;
                            if alive.load(Ordering::SeqCst) {
                                upload_jobs.set(uploads.snapshot());
                                auth.active_uploads.set(uploads.active_count());
                                picked_video.set(None);
                                picked_thumb.set(None);
                                thumb_preview_uri.set(None);
                                tracker.set_upload_video(None);
                                tracker.set_upload_thumb(None);
                                auth.refresh_from_client(&yt, &store);
                                disconnecting.set(false);
                            }
                        });
                    }
                },
                IconClose { size: 15 }
                span { {tr(&ui_lang, "Disconnect upload account")} }
            }
        }

        div { class: "studio-composer",
            h2 { style: "font-size: 17px; font-weight: 700;", {tr(&ui_lang, "Create & Upload")} }

            div {
                class: if picked_video().is_some() { "studio-file-box selected" } else { "studio-file-box" },
                div { style: "min-width: 0; flex: 1;",
                    if let Some(v) = picked_video() {
                        div { style: "font-weight: 600; word-break: break-all;", "{v.name}" }
                        div { class: "card-sub", "{format_bytes(v.size)} · {v.mime}" }
                    } else {
                        div { class: "card-sub", {tr(&ui_lang, "No file selected")} }
                    }
                }
                div { class: "row-gap",
                    button {
                        class: "btn btn-primary",
                        r#type: "button",
                        disabled: picking_video(),
                        onclick: {
                            let tracker = staged_tracker.clone();
                            let alive = Arc::clone(&alive);
                            move |_| {
                                if *picking_video.peek() {
                                    return;
                                }
                                picking_video.set(true);
                                upload_form_err.set(None);
                                let tracker = tracker.clone();
                                let alive = Arc::clone(&alive);
                                spawn(async move {
                                    let res = pick_media_file(false).await;
                                    if !alive.load(Ordering::SeqCst) {
                                        if let Ok(Some(file)) = res {
                                            cleanup_staged_file(&tracker.staging_dir(), Some(file));
                                        }
                                        return;
                                    }
                                    match res {
                                        Ok(Some(file)) => {
                                            if file.size == 0 {
                                                cleanup_staged_file(&tracker.staging_dir(), Some(file));
                                                upload_form_err.set(Some("Selected video file is empty".to_string()));
                                            } else {
                                                if title.peek().trim().is_empty() {
                                                    let suggested = file_stem_title(&file.name);
                                                    if !suggested.is_empty() {
                                                        title.set(suggested);
                                                    }
                                                }
                                                tracker.set_upload_video(Some(file.clone()));
                                                picked_video.set(Some(file));
                                            }
                                        }
                                        Ok(None) => {}
                                        Err(err) => {
                                            upload_form_err.set(Some(err));
                                        }
                                    }
                                    picking_video.set(false);
                                });
                            }
                        },
                        IconVideoUpload { size: 16 }
                        span {
                            {if picked_video().is_some() {
                                tr(&ui_lang, "Change file")
                            } else {
                                tr(&ui_lang, "Select video file")
                            }}
                        }
                    }
                    if picked_video().is_some() {
                        button {
                            class: "btn",
                            r#type: "button",
                            onclick: {
                                let tracker = staged_tracker.clone();
                                move |_| {
                                    picked_video.set(None);
                                    tracker.set_upload_video(None);
                                }
                            },
                            IconClose { size: 15 }
                            span { {tr(&ui_lang, "Remove")} }
                        }
                    }
                }
            }

            div { class: "studio-thumb-row",
                if let Some(preview_uri) = thumb_preview_uri() {
                    img {
                        class: "studio-thumb-preview",
                        src: "{preview_uri}",
                        alt: "{tr(&ui_lang, \"Custom thumbnail\")}",
                    }
                }
                div { style: "display: flex; flex-direction: column; gap: 6px;",
                    div { style: "font-weight: 600;", {tr(&ui_lang, "Custom thumbnail")} }
                    div { class: "card-sub", {tr(&ui_lang, "Max 2 MB")} }
                    div { class: "row-gap",
                        button {
                            class: "btn",
                            r#type: "button",
                            disabled: picking_thumb(),
                            onclick: {
                                let tracker = staged_tracker.clone();
                                let alive = Arc::clone(&alive);
                                let lang = ui_lang.clone();
                                move |_| {
                                    if *picking_thumb.peek() {
                                        return;
                                    }
                                    picking_thumb.set(true);
                                    upload_form_err.set(None);
                                    let tracker = tracker.clone();
                                    let alive = Arc::clone(&alive);
                                    let lang = lang.clone();
                                    spawn(async move {
                                        let res = pick_media_file(true).await;
                                        if !alive.load(Ordering::SeqCst) {
                                            if let Ok(Some(file)) = res {
                                                cleanup_staged_file(&tracker.staging_dir(), Some(file));
                                            }
                                            return;
                                        }
                                        match res {
                                            Ok(Some(file)) => {
                                                match read_thumbnail_bytes_and_preview(&file, &lang).await {
                                                    Ok((_bytes, data_uri)) => {
                                                        tracker.set_upload_thumb(Some(file.clone()));
                                                        picked_thumb.set(Some(file));
                                                        thumb_preview_uri.set(Some(data_uri));
                                                    }
                                                    Err(err) => {
                                                        cleanup_staged_file(&tracker.staging_dir(), Some(file));
                                                        upload_form_err.set(Some(err));
                                                    }
                                                }
                                            }
                                            Ok(None) => {}
                                            Err(err) => {
                                                upload_form_err.set(Some(err));
                                            }
                                        }
                                        picking_thumb.set(false);
                                    });
                                }
                            },
                            IconImage { size: 15 }
                            span { {tr(&ui_lang, "Select image")} }
                        }
                        if picked_thumb().is_some() {
                            button {
                                class: "btn",
                                r#type: "button",
                                onclick: {
                                    let tracker = staged_tracker.clone();
                                    move |_| {
                                        picked_thumb.set(None);
                                        thumb_preview_uri.set(None);
                                        tracker.set_upload_thumb(None);
                                    }
                                },
                                IconTrash { size: 15 }
                                span { {tr(&ui_lang, "Remove")} }
                            }
                        }
                    }
                }
            }

            div { class: "studio-form-grid",
                div { class: "studio-field full",
                    label { {tr(&ui_lang, "Title")} }
                    input {
                        r#type: "text",
                        maxlength: "100",
                        value: "{title()}",
                        oninput: move |e| {
                            title.set(e.value());
                            upload_form_err.set(None);
                        },
                    }
                    div { class: "studio-char-count", "{title_len} / 100" }
                }

                div { class: "studio-field full",
                    label { {tr(&ui_lang, "Description")} }
                    textarea {
                        maxlength: "5000",
                        value: "{description()}",
                        oninput: move |e| description.set(e.value()),
                    }
                    div { class: "studio-char-count", "{desc_len} / 5000" }
                }

                div { class: "studio-field",
                    label { {tr(&ui_lang, "Visibility")} }
                    select {
                        value: "{privacy_to_value(cur_privacy)}",
                        onchange: move |e| privacy.set(privacy_from_value(&e.value())),
                        option {
                            value: "private",
                            selected: cur_privacy == StudioPrivacy::Private,
                            {tr(&ui_lang, "Private")}
                        }
                        option {
                            value: "unlisted",
                            selected: cur_privacy == StudioPrivacy::Unlisted,
                            {tr(&ui_lang, "Unlisted")}
                        }
                        option {
                            value: "public",
                            selected: cur_privacy == StudioPrivacy::Public,
                            {tr(&ui_lang, "Public")}
                        }
                    }
                }

                div { class: "studio-field",
                    label { {tr(&ui_lang, "Schedule publish")} }
                    input {
                        r#type: "datetime-local",
                        value: "{schedule_local()}",
                        oninput: move |e| {
                            schedule_local.set(e.value());
                            upload_form_err.set(None);
                        },
                    }
                    div { class: "card-sub",
                        {tr(&ui_lang, "Scheduled videos stay Private until the publish time.")}
                    }
                }

                div { class: "studio-field",
                    label { {tr(&ui_lang, "Tags (comma-separated)")} }
                    input {
                        r#type: "text",
                        value: "{tags_text()}",
                        oninput: move |e| tags_text.set(e.value()),
                    }
                }

                div { class: "studio-field",
                    label { {tr(&ui_lang, "Category")} }
                    select {
                        value: "{cur_cat}",
                        onchange: move |e| category_id.set(e.value()),
                        for cat in cat_list.iter() {
                            option {
                                key: "up-cat-{cat.id}",
                                value: "{cat.id}",
                                selected: cur_cat == cat.id,
                                "{cat.title}"
                            }
                        }
                    }
                }

                div { class: "studio-field full",
                    div { class: "studio-checkbox-row",
                        label {
                            input {
                                class: "toggle-switch",
                                r#type: "checkbox",
                                checked: made_for_kids(),
                                onchange: move |e| made_for_kids.set(e.checked()),
                            }
                            span { {tr(&ui_lang, "Made for kids")} }
                        }
                    }
                }
            }

            if let Some(err) = upload_form_err() {
                div { class: "status-box status-err", style: "margin: 0;", "{err}" }
            }

            div { class: "row-gap",
                button {
                    class: "btn btn-accent",
                    r#type: "button",
                    disabled: picked_video().is_none() || title().trim().is_empty(),
                    onclick: {
                        let uploads = Arc::clone(&ctx.uploads);
                        let rt = Arc::clone(&ctx.rt);
                        let tracker = staged_tracker.clone();
                        let queued_msg = tr(&ui_lang, "Upload queued").to_string();
                        move |_| {
                            let Some(video) = picked_video.peek().clone() else {
                                return;
                            };
                            let clean_title = title.peek().trim().to_string();
                            if clean_title.is_empty() {
                                return;
                            }
                            let publish_at = match local_input_to_rfc3339(&schedule_local.peek()) {
                                Ok(pa) => pa,
                                Err(err) => {
                                    upload_form_err.set(Some(err));
                                    return;
                                }
                            };
                            let thumb = picked_thumb.peek().clone();
                            let req = UploadRequest {
                                file_path: video.path,
                                staged_file: video.staged,
                                file_name: video.name,
                                mime_type: video.mime,
                                thumbnail_path: thumb.as_ref().map(|t| t.path.clone()),
                                thumbnail_staged: thumb.as_ref().is_some_and(|t| t.staged),
                                title: clean_title,
                                description: description.peek().clone(),
                                tags: parse_tags(&tags_text.peek()),
                                category_id: category_id.peek().clone(),
                                privacy: *privacy.peek(),
                                made_for_kids: *made_for_kids.peek(),
                                publish_at,
                            };
                            let res = {
                                let _guard = rt.enter();
                                uploads.enqueue(req)
                            };
                            match res {
                                Ok(_) => {
                                    tracker.release_upload_files_to_manager();
                                    picked_video.set(None);
                                    picked_thumb.set(None);
                                    thumb_preview_uri.set(None);
                                    title.set(String::new());
                                    description.set(String::new());
                                    privacy.set(StudioPrivacy::Private);
                                    schedule_local.set(String::new());
                                    tags_text.set(String::new());
                                    category_id.set("22".to_string());
                                    made_for_kids.set(false);
                                    upload_form_err.set(None);
                                    auth.active_uploads.set(uploads.active_count());
                                    upload_jobs.set(uploads.snapshot());
                                    studio_banner.set(Some((false, queued_msg.clone())));
                                    active_tab.set("queue");
                                }
                                Err(err) => {
                                    upload_form_err.set(Some(err));
                                }
                            }
                        }
                    },
                    IconUpload { size: 16 }
                    span { {tr(&ui_lang, "Start upload")} }
                }
            }
        }
    }
}

#[component]
fn QueueTab(
    mut active_tab: Signal<&'static str>,
    mut upload_jobs: Signal<Vec<UploadJobSnapshot>>,
    categories: Signal<Vec<StudioVideoCategory>>,
    videos: Signal<Vec<StudioVideoItem>>,
    edit_modal: EditModalState,
    staged_tracker: StagedFilesTracker,
    mut studio_banner: Signal<Option<(bool, String)>>,
    alive: ArcProp<AtomicBool>,
) -> Element {
    let ctx = use_context::<AppContext>();
    let mut auth = use_context::<AuthState>();
    let mut nav = use_context::<NavState>();
    let ui_lang = nav.settings.read().ui_language.clone();

    let jobs = upload_jobs.read().clone();
    let has_clearable = jobs
        .iter()
        .any(|j| matches!(j.status, UploadStatus::Failed | UploadStatus::Cancelled));
    let has_studio_oauth = *auth.has_studio_oauth.read();

    rsx! {
        div { class: "studio-toolbar",
            h2 { style: "font-size: 17px; font-weight: 700;", {tr(&ui_lang, "Upload queue")} }
            div { class: "row-gap",
                if has_clearable {
                    button {
                        class: "btn",
                        r#type: "button",
                        onclick: {
                            let uploads = Arc::clone(&ctx.uploads);
                            move |_| {
                                uploads.clear_finished_errors();
                                upload_jobs.set(uploads.snapshot());
                                auth.active_uploads.set(uploads.active_count());
                            }
                        },
                        IconTrash { size: 15 }
                        span { {tr(&ui_lang, "Clear failed")} }
                    }
                }
                button {
                    class: "btn btn-primary",
                    r#type: "button",
                    onclick: move |_| active_tab.set("upload"),
                    IconUpload { size: 15 }
                    span { {tr(&ui_lang, "Upload video")} }
                }
            }
        }

        if jobs.is_empty() {
            div { class: "status-box", {tr(&ui_lang, "No uploads yet")} }
        } else {
            div { class: "studio-upload-list",
                for job in jobs.into_iter() {
                    {
                        let jid = job.id.clone();
                        let pct = (job.progress * 100.0).clamp(0.0, 100.0);
                        let (pill_cls, status_text) = upload_status_badge(job.status, &ui_lang);
                        let job_title = if job.title.trim().is_empty() {
                            job.file_name.clone()
                        } else {
                            job.title.clone()
                        };
                        let uploaded_str = format_bytes(job.uploaded_bytes);
                        let total_str = format_bytes(job.file_size);
                        let speed_str = (job.status == UploadStatus::Uploading && job.speed_bps > 0)
                            .then(|| format!("{}/s", format_bytes(job.speed_bps)));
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
                        let video_id_opt = job.video_id.clone();
                        let can_edit = job.status == UploadStatus::Completed && video_id_opt.is_some();

                        rsx! {
                            div { class: "studio-upload-card", key: "up-{jid}",
                                div { class: "studio-upload-meta",
                                    div { class: "row-gap", style: "gap: 8px;",
                                        span { style: "font-weight: 600; overflow-wrap: anywhere;", "{job_title}" }
                                        span { class: "{pill_cls}", "{status_text}" }
                                    }
                                    div { class: "card-sub", "{job.file_name}" }
                                    div { class: "progress-bar-outer",
                                        div {
                                            class: "progress-bar-inner",
                                            style: "width: {pct:.1}%;",
                                        }
                                    }
                                    div { class: "card-sub",
                                        span { "{uploaded_str} / {total_str}" }
                                        span { "· {pct:.0}%" }
                                        if let Some(spd) = speed_str {
                                            span { "· {spd}" }
                                        }
                                    }
                                    if let Some(err) = job.error.as_deref().filter(|s| !s.is_empty()) {
                                        div {
                                            class: "status-box status-err",
                                            style: "padding: 6px 10px; margin: 4px 0 0; font-size: 12px;",
                                            "{err}"
                                        }
                                    }
                                }

                                div { class: "row-gap",
                                    if can_pause {
                                        button {
                                            class: "btn",
                                            r#type: "button",
                                            onclick: {
                                                let uploads = Arc::clone(&ctx.uploads);
                                                let rt = Arc::clone(&ctx.rt);
                                                let id = jid.clone();
                                                move |_| {
                                                    let _g = rt.enter();
                                                    uploads.pause(&id);
                                                    upload_jobs.set(uploads.snapshot());
                                                    auth.active_uploads.set(uploads.active_count());
                                                }
                                            },
                                            IconPause { size: 15 }
                                            span { {tr(&ui_lang, "Pause")} }
                                        }
                                    }
                                    if job.can_resume {
                                        button {
                                            class: "btn btn-primary",
                                            r#type: "button",
                                            disabled: !has_studio_oauth,
                                            onclick: {
                                                let uploads = Arc::clone(&ctx.uploads);
                                                let rt = Arc::clone(&ctx.rt);
                                                let id = jid.clone();
                                                move |_| {
                                                    let res = {
                                                        let _g = rt.enter();
                                                        uploads.resume_checked(&id)
                                                    };
                                                    match res {
                                                        Ok(()) => studio_banner.set(None),
                                                        Err(err) => studio_banner.set(Some((true, err))),
                                                    }
                                                    upload_jobs.set(uploads.snapshot());
                                                    auth.active_uploads.set(uploads.active_count());
                                                }
                                            },
                                            IconPlay { size: 15 }
                                            span { {tr(&ui_lang, "Resume")} }
                                        }
                                    }
                                    if can_retry {
                                        button {
                                            class: "btn btn-primary",
                                            r#type: "button",
                                            disabled: !has_studio_oauth,
                                            onclick: {
                                                let uploads = Arc::clone(&ctx.uploads);
                                                let rt = Arc::clone(&ctx.rt);
                                                let id = jid.clone();
                                                move |_| {
                                                    let res = {
                                                        let _g = rt.enter();
                                                        uploads.retry_checked(&id)
                                                    };
                                                    match res {
                                                        Ok(()) => studio_banner.set(None),
                                                        Err(err) => studio_banner.set(Some((true, err))),
                                                    }
                                                    upload_jobs.set(uploads.snapshot());
                                                    auth.active_uploads.set(uploads.active_count());
                                                }
                                            },
                                            IconRefresh { size: 15 }
                                            span { {tr(&ui_lang, "Retry")} }
                                        }
                                    }
                                    if can_cancel {
                                        button {
                                            class: "btn",
                                            r#type: "button",
                                            onclick: {
                                                let uploads = Arc::clone(&ctx.uploads);
                                                let rt = Arc::clone(&ctx.rt);
                                                let id = jid.clone();
                                                move |_| {
                                                    let _g = rt.enter();
                                                    uploads.cancel(&id);
                                                    upload_jobs.set(uploads.snapshot());
                                                    auth.active_uploads.set(uploads.active_count());
                                                }
                                            },
                                            IconClose { size: 15 }
                                            span { {tr(&ui_lang, "Cancel")} }
                                        }
                                    }
                                    if let Some(vid) = video_id_opt.clone() {
                                        button {
                                            class: "btn",
                                            r#type: "button",
                                            onclick: {
                                                let vid = vid.clone();
                                                move |_| nav.navigate(Route::watch(vid.clone(), None))
                                            },
                                            IconPlay { size: 15 }
                                            span { {tr(&ui_lang, "Watch")} }
                                        }
                                        if can_edit {
                                            button {
                                                class: "btn btn-primary",
                                                r#type: "button",
                                                onclick: {
                                                    let modal = edit_modal;
                                                    let tracker = staged_tracker.clone();
                                                    let ctx = ctx.clone();
                                                    let alive = Arc::clone(&alive);
                                                    let vid = vid.clone();
                                                    move |_| {
                                                        open_edit_modal(
                                                            modal,
                                                            videos,
                                                            categories,
                                                            &tracker,
                                                            &ctx,
                                                            Arc::clone(&alive),
                                                            vid.clone(),
                                                        );
                                                    }
                                                },
                                                IconEdit { size: 15 }
                                                span { {tr(&ui_lang, "Edit video")} }
                                            }
                                        }
                                    }
                                    if can_remove {
                                        button {
                                            class: "btn",
                                            r#type: "button",
                                            onclick: {
                                                let uploads = Arc::clone(&ctx.uploads);
                                                let id = jid.clone();
                                                move |_| {
                                                    uploads.remove(&id);
                                                    upload_jobs.set(uploads.snapshot());
                                                    auth.active_uploads.set(uploads.active_count());
                                                }
                                            },
                                            IconTrash { size: 15 }
                                            span { {tr(&ui_lang, "Remove")} }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
#[component]
fn VideosTab(
    mut active_tab: Signal<&'static str>,
    mut videos: Signal<Vec<StudioVideoItem>>,
    mut videos_next_token: Signal<Option<String>>,
    videos_loading: Signal<bool>,
    mut videos_loading_more: Signal<bool>,
    videos_err: Signal<Option<String>>,
    mut videos_more_err: Signal<Option<String>>,
    mut videos_reload_tick: Signal<u64>,
    videos_load_seq: Signal<u64>,
    mut confirm_delete_id: Signal<Option<String>>,
    categories: Signal<Vec<StudioVideoCategory>>,
    edit_modal: EditModalState,
    staged_tracker: StagedFilesTracker,
    mut studio_banner: Signal<Option<(bool, String)>>,
    alive: ArcProp<AtomicBool>,
) -> Element {
    let ctx = use_context::<AppContext>();
    let mut auth = use_context::<AuthState>();
    let mut nav = use_context::<NavState>();
    let ui_lang = nav.settings.read().ui_language.clone();

    let mut search_query = use_signal(String::new);
    let mut visibility_filter = use_signal(|| "all");
    let mut deleting_id = use_signal(|| None::<String>);
    let mut copied_video_id = use_signal(|| None::<String>);
    let mut copy_seq = use_signal(|| 0u64);

    let has_oauth = *auth.has_studio_oauth.read();
    let has_web = *auth.has_web.read();

    if !has_oauth && !has_web {
        return rsx! {
            div { class: "status-box",
                p { {tr(&ui_lang, "Sign in to manage and edit your channel videos, or connect an upload account to upload directly.")} }
                div { class: "row-gap", style: "margin-top: 12px;",
                    button {
                        class: "btn btn-primary",
                        r#type: "button",
                        onclick: move |_| auth.show_auth_modal.set(true),
                        {tr(&ui_lang, "Sign in")}
                    }
                    button {
                        class: "btn",
                        r#type: "button",
                        onclick: move |_| active_tab.set("upload"),
                        {tr(&ui_lang, "Connect YouTube upload")}
                    }
                }
            }
        };
    }

    let cur_filter = visibility_filter();
    let q_lower = search_query.read().trim().to_lowercase();
    let all_videos = videos.read().clone();
    let filtered: Vec<StudioVideoItem> = all_videos
        .iter()
        .filter(|v| {
            let vis_ok = match cur_filter {
                "public" => v.privacy == StudioPrivacy::Public && !v.is_draft,
                "unlisted" => v.privacy == StudioPrivacy::Unlisted && !v.is_draft,
                "private" => v.privacy == StudioPrivacy::Private && !v.is_draft,
                "draft" => v.is_draft,
                _ => true,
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

    let is_loading = videos_loading();
    let is_loading_more = videos_loading_more();
    let next_token = videos_next_token();
    let views_unit = if ui_lang == "vi" {
        "lượt xem"
    } else {
        "views"
    };

    rsx! {
        div { class: "studio-toolbar",
            input {
                class: "studio-search-input",
                r#type: "search",
                placeholder: tr(&ui_lang, "Search your videos..."),
                value: "{search_query()}",
                oninput: move |e| search_query.set(e.value()),
            }
            div { class: "row-gap",
                button {
                    class: "btn",
                    r#type: "button",
                    disabled: is_loading || is_loading_more,
                    onclick: move |_| {
                        let next = *videos_reload_tick.peek() + 1;
                        videos_reload_tick.set(next);
                    },
                    IconRefresh { size: 15 }
                    span {
                        {if is_loading {
                            tr(&ui_lang, "Refreshing...")
                        } else {
                            tr(&ui_lang, "Refresh")
                        }}
                    }
                }
                button {
                    class: "btn btn-primary",
                    r#type: "button",
                    onclick: move |_| active_tab.set("upload"),
                    IconUpload { size: 15 }
                    span { {tr(&ui_lang, "Upload video")} }
                }
            }
        }

        div { class: "chips-row",
            for (val, label_key) in [
                ("all", "All"),
                ("public", "Public"),
                ("unlisted", "Unlisted"),
                ("private", "Private"),
                ("draft", "Draft"),
            ] {
                button {
                    key: "vf-{val}",
                    class: if cur_filter == val { "chip active" } else { "chip" },
                    r#type: "button",
                    onclick: move |_| visibility_filter.set(val),
                    {tr(&ui_lang, label_key)}
                }
            }
        }

        if let Some(err) = videos_err() {
            div { class: "status-box status-err", "{err}" }
        }

        if is_loading && all_videos.is_empty() {
            div { class: "status-box", {tr(&ui_lang, "Loading...")} }
        } else if filtered.is_empty() {
            if all_videos.is_empty() && videos_err().is_none() {
                div { class: "status-box", {tr(&ui_lang, "No videos uploaded yet")} }
            } else if !all_videos.is_empty() {
                div { class: "status-box", {tr(&ui_lang, "No matching videos.")} }
            }
        } else {
            div { class: "studio-video-list",
                for item in filtered.into_iter() {
                    {
                        let vid = item.video_id.clone();
                        let display_title = if item.title.trim().is_empty() {
                            vid.clone()
                        } else {
                            item.title.clone()
                        };
                        let is_confirming_del = confirm_delete_id().as_deref() == Some(vid.as_str());
                        let is_deleting_this = deleting_id().as_deref() == Some(vid.as_str());
                        let is_copied = copied_video_id().as_deref() == Some(vid.as_str());
                        let extra_status = item
                            .status_label
                            .as_deref()
                            .filter(|lbl| *lbl != "Draft" && *lbl != "Scheduled");

                        rsx! {
                            div { class: "studio-video-row", key: "sv-{vid}",
                                if let Some(thumb) = item.thumbnail.as_deref().filter(|s| !s.is_empty()) {
                                    img {
                                        class: "studio-video-thumb",
                                        src: "{thumb}",
                                        alt: "{display_title}",
                                    }
                                } else {
                                    div {
                                        class: "studio-video-thumb",
                                        style: "display: flex; align-items: center; justify-content: center; color: var(--text-muted);",
                                        IconImage { size: 22 }
                                    }
                                }

                                div { class: "studio-video-info",
                                    div { style: "font-weight: 600; font-size: 1rem; overflow-wrap: anywhere;",
                                        "{display_title}"
                                    }
                                    div { class: "studio-video-badges",
                                        span { class: "sub-mgr-pill muted", style: "gap: 5px;",
                                            match item.privacy {
                                                StudioPrivacy::Public => rsx! { IconGlobe { size: 13 } },
                                                StudioPrivacy::Unlisted => rsx! { IconLink { size: 13 } },
                                                StudioPrivacy::Private => rsx! { IconLock { size: 13 } },
                                            }
                                            span { {privacy_label(item.privacy, &ui_lang)} }
                                        }
                                        if item.is_draft {
                                            span { class: "sub-mgr-pill warn", {tr(&ui_lang, "Draft")} }
                                        } else if item.publish_at.is_some() {
                                            span { class: "sub-mgr-pill info", {tr(&ui_lang, "Scheduled")} }
                                        }
                                        if let Some(status) = extra_status {
                                            span { class: "{video_status_pill_class(status)}", "{status}" }
                                        }
                                    }
                                    div { class: "studio-video-metrics",
                                        span { "{compact_number(item.views)} {views_unit}" }
                                        span { style: "display: inline-flex; align-items: center; gap: 4px;",
                                            IconThumbUp { size: 13 }
                                            span { "{compact_number(item.likes)}" }
                                        }
                                        span { style: "display: inline-flex; align-items: center; gap: 4px;",
                                            IconComment { size: 13 }
                                            span { "{compact_number(item.comments)}" }
                                        }
                                        if let Some(dur) = item.duration_text.as_deref() {
                                            span { "{dur}" }
                                        }
                                        if let Some(pub_txt) = item.published_text.as_deref() {
                                            span { "{pub_txt}" }
                                        }
                                    }
                                }

                                div { class: "studio-video-actions",
                                    button {
                                        class: "btn",
                                        r#type: "button",
                                        onclick: {
                                            let vid = vid.clone();
                                            move |_| nav.navigate(Route::watch(vid.clone(), None))
                                        },
                                        IconPlay { size: 15 }
                                        span { {tr(&ui_lang, "Watch")} }
                                    }
                                    button {
                                        class: "btn btn-primary",
                                        r#type: "button",
                                        onclick: {
                                            let modal = edit_modal;
                                            let tracker = staged_tracker.clone();
                                            let ctx = ctx.clone();
                                            let alive = Arc::clone(&alive);
                                            let vid = vid.clone();
                                            move |_| {
                                                open_edit_modal(
                                                    modal,
                                                    videos,
                                                    categories,
                                                    &tracker,
                                                    &ctx,
                                                    Arc::clone(&alive),
                                                    vid.clone(),
                                                );
                                            }
                                        },
                                        IconEdit { size: 15 }
                                        span { {tr(&ui_lang, "Edit video")} }
                                    }
                                    button {
                                        class: "btn",
                                        r#type: "button",
                                        onclick: {
                                            let vid = vid.clone();
                                            let alive = Arc::clone(&alive);
                                            move |_| {
                                                let url = format!("https://www.youtube.com/watch?v={vid}");
                                                copy_to_clipboard(&url);
                                                let next = *copy_seq.peek() + 1;
                                                copy_seq.set(next);
                                                copied_video_id.set(Some(vid.clone()));
                                                let alive = Arc::clone(&alive);
                                                spawn(async move {
                                                    tokio::time::sleep(Duration::from_millis(1600)).await;
                                                    if alive.load(Ordering::SeqCst)
                                                        && *copy_seq.peek() == next
                                                    {
                                                        copied_video_id.set(None);
                                                    }
                                                });
                                            }
                                        },
                                        if is_copied {
                                            IconCheck { size: 15 }
                                            span { {tr(&ui_lang, "Copied")} }
                                        } else {
                                            IconCopy { size: 15 }
                                            span { {tr(&ui_lang, "Copy link")} }
                                        }
                                    }

                                    if is_confirming_del {
                                        div { class: "confirm-inline",
                                            button {
                                                class: "btn btn-accent",
                                                r#type: "button",
                                                disabled: is_deleting_this,
                                                onclick: {
                                                    let yt = ctx.yt.clone();
                                                    let alive = Arc::clone(&alive);
                                                    let vid = vid.clone();
                                                    let deleted_msg = tr(&ui_lang, "Video deleted").to_string();
                                                    move |_| {
                                                        if deleting_id.peek().is_some() {
                                                            return;
                                                        }
                                                        deleting_id.set(Some(vid.clone()));
                                                        studio_banner.set(None);
                                                        let yt = yt.clone();
                                                        let alive = Arc::clone(&alive);
                                                        let vid = vid.clone();
                                                        let deleted_msg = deleted_msg.clone();
                                                        spawn(async move {
                                                            let res = yt.studio_delete_video(&vid).await;
                                                            if !alive.load(Ordering::SeqCst) {
                                                                return;
                                                            }
                                                            match res {
                                                                Ok(()) => {
                                                                    videos.write().retain(|v| v.video_id != vid);
                                                                    confirm_delete_id.set(None);
                                                                    studio_banner.set(Some((false, deleted_msg)));
                                                                }
                                                                Err(err) => {
                                                                    studio_banner.set(Some((true, err.to_string())));
                                                                }
                                                            }
                                                            deleting_id.set(None);
                                                        });
                                                    }
                                                },
                                                {if is_deleting_this {
                                                    tr(&ui_lang, "Deleting...")
                                                } else {
                                                    tr(&ui_lang, "Confirm delete")
                                                }}
                                            }
                                            button {
                                                class: "btn",
                                                r#type: "button",
                                                disabled: is_deleting_this,
                                                onclick: move |_| confirm_delete_id.set(None),
                                                {tr(&ui_lang, "Cancel")}
                                            }
                                        }
                                    } else {
                                        button {
                                            class: "btn",
                                            r#type: "button",
                                            disabled: deleting_id().is_some(),
                                            onclick: {
                                                let vid = vid.clone();
                                                move |_| confirm_delete_id.set(Some(vid.clone()))
                                            },
                                            IconTrash { size: 15 }
                                            span { {tr(&ui_lang, "Delete forever")} }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        if let Some(err) = videos_more_err() {
            div { class: "status-box status-err", "{err}" }
        }

        if let Some(token) = next_token {
            div { class: "center-actions",
                button {
                    class: "btn",
                    r#type: "button",
                    disabled: is_loading || is_loading_more,
                    onclick: {
                        let yt = ctx.yt.clone();
                        let alive = Arc::clone(&alive);
                        move |_| {
                            if *videos_loading_more.peek() || *videos_loading.peek() {
                                return;
                            }
                            let seq = *videos_load_seq.peek();
                            videos_loading_more.set(true);
                            videos_more_err.set(None);
                            let yt = yt.clone();
                            let alive = Arc::clone(&alive);
                            let pt = token.clone();
                            spawn(async move {
                                let res = yt.studio_list_videos(Some(&pt)).await;
                                if !alive.load(Ordering::SeqCst) || *videos_load_seq.peek() != seq {
                                    return;
                                }
                                match res {
                                    Ok(page) => {
                                        let mut list = videos.write();
                                        let seen: HashSet<String> =
                                            list.iter().map(|v| v.video_id.clone()).collect();
                                        for item in page.items {
                                            if !seen.contains(&item.video_id) {
                                                list.push(item);
                                            }
                                        }
                                        drop(list);
                                        videos_next_token.set(page.next_page_token);
                                    }
                                    Err(err) => {
                                        videos_more_err.set(Some(err.to_string()));
                                    }
                                }
                                videos_loading_more.set(false);
                            });
                        }
                    },
                    {if is_loading_more {
                        tr(&ui_lang, "Loading more...")
                    } else {
                        tr(&ui_lang, "Load more")
                    }}
                }
            }
        }
    }
}

#[component]
fn EditVideoModal(
    mut modal: EditModalState,
    closing: bool,
    categories: Signal<Vec<StudioVideoCategory>>,
    mut videos: Signal<Vec<StudioVideoItem>>,
    mut studio_banner: Signal<Option<(bool, String)>>,
    staged_tracker: StagedFilesTracker,
    alive: ArcProp<AtomicBool>,
) -> Element {
    let ctx = use_context::<AppContext>();
    let nav = use_context::<NavState>();
    let ui_lang = nav.settings.read().ui_language.clone();

    let Some(vid) = (modal.video_id)() else {
        return rsx! {};
    };
    let is_loading = (modal.loading)();
    let is_saving = (modal.saving)();
    let cur_privacy = (modal.privacy)();
    let cur_cat = (modal.category_id)();
    let cat_list = categories.read().clone();
    let has_cur_cat = cat_list.iter().any(|c| c.id == cur_cat);
    let title_len = (modal.title)().chars().count();
    let desc_len = (modal.description)().chars().count();
    let preview_src =
        (modal.thumb_preview_uri)().or_else(|| (modal.existing_thumb)().filter(|s| !s.is_empty()));

    rsx! {
        div {
            class: if closing { "modal-backdrop is-closing" } else { "modal-backdrop" },
            onclick: {
                let mut m = modal;
                let tracker = staged_tracker.clone();
                move |_| {
                    if !closing && !*m.saving.peek() {
                        m.close(&tracker);
                    }
                }
            },
            div {
                class: "modal-dialog",
                style: "max-width: 46rem; max-height: 90vh; overflow-y: auto;",
                onclick: move |e: MouseEvent| e.stop_propagation(),

                div { class: "modal-header",
                    h2 { style: "font-size: 18px; font-weight: 700;", {tr(&ui_lang, "Edit video")} }
                    button {
                        class: "icon-btn",
                        r#type: "button",
                        disabled: is_saving,
                        title: tr(&ui_lang, "Close"),
                        aria_label: tr(&ui_lang, "Close"),
                        onclick: {
                            let mut m = modal;
                            let tracker = staged_tracker.clone();
                            move |_| {
                                if !*m.saving.peek() {
                                    m.close(&tracker);
                                }
                            }
                        },
                        IconClose { size: 18 }
                    }
                }

                if is_loading {
                    div { class: "status-box", {tr(&ui_lang, "Loading...")} }
                }

                if let Some(err) = (modal.err)() {
                    div {
                        class: "status-box status-err",
                        style: "padding: 10px 12px; margin: 0 0 12px;",
                        "{err}"
                    }
                }

                div { class: "studio-thumb-row", style: "margin-bottom: 14px;",
                    if let Some(src) = preview_src {
                        img {
                            class: "studio-thumb-preview",
                            src: "{src}",
                            alt: "{tr(&ui_lang, \"Custom thumbnail\")}",
                        }
                    }
                    div { style: "display: flex; flex-direction: column; gap: 6px;",
                        div { style: "font-weight: 600;", {tr(&ui_lang, "Custom thumbnail")} }
                        div { class: "card-sub", {tr(&ui_lang, "Max 2 MB")} }
                        div { class: "row-gap",
                            button {
                                class: "btn",
                                r#type: "button",
                                disabled: is_saving || (modal.picking_thumb)(),
                                onclick: {
                                    let mut m = modal;
                                    let tracker = staged_tracker.clone();
                                    let alive = Arc::clone(&alive);
                                    let lang = ui_lang.clone();
                                    move |_| {
                                        if *m.picking_thumb.peek() {
                                            return;
                                        }
                                        m.picking_thumb.set(true);
                                        m.err.set(None);
                                        let mut m = m;
                                        let tracker = tracker.clone();
                                        let alive = Arc::clone(&alive);
                                        let lang = lang.clone();
                                        spawn(async move {
                                            let res = pick_media_file(true).await;
                                            if !alive.load(Ordering::SeqCst) {
                                                if let Ok(Some(file)) = res {
                                                    cleanup_staged_file(&tracker.staging_dir(), Some(file));
                                                }
                                                return;
                                            }
                                            if !*m.open.peek() {
                                                if let Ok(Some(file)) = res {
                                                    cleanup_staged_file(&tracker.staging_dir(), Some(file));
                                                }
                                                m.picking_thumb.set(false);
                                                return;
                                            }
                                            match res {
                                                Ok(Some(file)) => {
                                                    match read_thumbnail_bytes_and_preview(&file, &lang).await {
                                                        Ok((_bytes, data_uri)) => {
                                                            tracker.set_edit_thumb(Some(file.clone()));
                                                            m.thumb_picked.set(Some(file));
                                                            m.thumb_preview_uri.set(Some(data_uri));
                                                        }
                                                        Err(err) => {
                                                            cleanup_staged_file(&tracker.staging_dir(), Some(file));
                                                            m.err.set(Some(err));
                                                        }
                                                    }
                                                }
                                                Ok(None) => {}
                                                Err(err) => m.err.set(Some(err)),
                                            }
                                            m.picking_thumb.set(false);
                                        });
                                    }
                                },
                                IconImage { size: 15 }
                                span { {tr(&ui_lang, "Select image")} }
                            }
                            if (modal.thumb_picked)().is_some() {
                                button {
                                    class: "btn",
                                    r#type: "button",
                                    disabled: is_saving,
                                    onclick: {
                                        let mut m = modal;
                                        let tracker = staged_tracker.clone();
                                        move |_| {
                                            m.thumb_picked.set(None);
                                            m.thumb_preview_uri.set(None);
                                            tracker.set_edit_thumb(None);
                                        }
                                    },
                                    IconTrash { size: 15 }
                                    span { {tr(&ui_lang, "Remove")} }
                                }
                            }
                        }
                    }
                }

                div { class: "studio-form-grid",
                    div { class: "studio-field full",
                        label { {tr(&ui_lang, "Title")} }
                        input {
                            r#type: "text",
                            maxlength: "100",
                            disabled: is_saving,
                            value: "{(modal.title)()}",
                            oninput: move |e| {
                                modal.title.set(e.value());
                                modal.err.set(None);
                            },
                        }
                        div { class: "studio-char-count", "{title_len} / 100" }
                    }

                    div { class: "studio-field full",
                        label { {tr(&ui_lang, "Description")} }
                        textarea {
                            maxlength: "5000",
                            disabled: is_saving,
                            value: "{(modal.description)()}",
                            oninput: move |e| modal.description.set(e.value()),
                        }
                        div { class: "studio-char-count", "{desc_len} / 5000" }
                    }

                    div { class: "studio-field",
                        label { {tr(&ui_lang, "Visibility")} }
                        select {
                            disabled: is_saving,
                            value: "{privacy_to_value(cur_privacy)}",
                            onchange: move |e| modal.privacy.set(privacy_from_value(&e.value())),
                            option {
                                value: "private",
                                selected: cur_privacy == StudioPrivacy::Private,
                                {tr(&ui_lang, "Private")}
                            }
                            option {
                                value: "unlisted",
                                selected: cur_privacy == StudioPrivacy::Unlisted,
                                {tr(&ui_lang, "Unlisted")}
                            }
                            option {
                                value: "public",
                                selected: cur_privacy == StudioPrivacy::Public,
                                {tr(&ui_lang, "Public")}
                            }
                        }
                    }

                    div { class: "studio-field",
                        label { {tr(&ui_lang, "Schedule publish")} }
                        input {
                            r#type: "datetime-local",
                            disabled: is_saving,
                            value: "{(modal.schedule_local)()}",
                            oninput: move |e| {
                                modal.schedule_local.set(e.value());
                                modal.err.set(None);
                            },
                        }
                        div { class: "card-sub",
                            {tr(&ui_lang, "Scheduled videos stay Private until the publish time.")}
                        }
                    }

                    div { class: "studio-field",
                        label { {tr(&ui_lang, "Tags (comma-separated)")} }
                        input {
                            r#type: "text",
                            disabled: is_saving,
                            value: "{(modal.tags_text)()}",
                            oninput: move |e| modal.tags_text.set(e.value()),
                        }
                    }

                    div { class: "studio-field",
                        label { {tr(&ui_lang, "Category")} }
                        select {
                            disabled: is_saving,
                            value: "{cur_cat}",
                            onchange: move |e| modal.category_id.set(e.value()),
                            if !has_cur_cat && !cur_cat.is_empty() {
                                option {
                                    key: "ed-cat-cur-{cur_cat}",
                                    value: "{cur_cat}",
                                    selected: true,
                                    "{cur_cat}"
                                }
                            }
                            for cat in cat_list.iter() {
                                option {
                                    key: "ed-cat-{cat.id}",
                                    value: "{cat.id}",
                                    selected: cur_cat == cat.id,
                                    "{cat.title}"
                                }
                            }
                        }
                    }

                    div { class: "studio-field full",
                        div { class: "studio-checkbox-row",
                            label {
                                input {
                                    class: "toggle-switch",
                                    r#type: "checkbox",
                                    disabled: is_saving,
                                    checked: (modal.made_for_kids)(),
                                    onchange: move |e| modal.made_for_kids.set(e.checked()),
                                }
                                span { {tr(&ui_lang, "Made for kids")} }
                            }
                            if (modal.backend)() == StudioBackend::StudioWeb {
                                label {
                                    input {
                                        class: "toggle-switch",
                                        r#type: "checkbox",
                                        disabled: is_saving,
                                        checked: (modal.allow_comments)(),
                                        onchange: move |e| modal.allow_comments.set(e.checked()),
                                    }
                                    span { {tr(&ui_lang, "Allow comments")} }
                                }
                            }
                        }
                    }
                }

                div { class: "row-gap", style: "justify-content: flex-end; margin-top: 16px;",
                    button {
                        class: "btn",
                        r#type: "button",
                        disabled: is_saving,
                        onclick: {
                            let mut m = modal;
                            let tracker = staged_tracker.clone();
                            move |_| {
                                if !*m.saving.peek() {
                                    m.close(&tracker);
                                }
                            }
                        },
                        {tr(&ui_lang, "Cancel")}
                    }
                    button {
                        class: "btn btn-primary",
                        r#type: "button",
                        disabled: is_loading || is_saving || (modal.title)().trim().is_empty(),
                        onclick: {
                            let yt = ctx.yt.clone();
                            let tracker = staged_tracker.clone();
                            let alive = Arc::clone(&alive);
                            let vid = vid.clone();
                            let updated_msg = tr(&ui_lang, "Video updated").to_string();
                            let lang = ui_lang.clone();
                            move |_| {
                                if *modal.saving.peek() || *modal.loading.peek() {
                                    return;
                                }
                                let clean_title = modal.title.peek().trim().to_string();
                                if clean_title.is_empty() {
                                    return;
                                }
                                let publish_at = match local_input_to_rfc3339(&modal.schedule_local.peek()) {
                                    Ok(pa) => pa,
                                    Err(err) => {
                                        modal.err.set(Some(err));
                                        return;
                                    }
                                };
                                let privacy_val = *modal.privacy.peek();
                                let clear_publish_at = publish_at.is_none() && *modal.had_publish_at.peek();
                                let clear_draft = *modal.is_draft.peek()
                                    && (privacy_val != StudioPrivacy::Private || publish_at.is_some());
                                let cat_val = modal.category_id.peek().trim().to_string();
                                let allow_comments = (*modal.backend.peek() == StudioBackend::StudioWeb)
                                    .then_some(*modal.allow_comments.peek());
                                let thumb_file = modal.thumb_picked.peek().clone();

                                let mut update = StudioVideoMetadataUpdate {
                                    title: Some(clean_title),
                                    description: Some(modal.description.peek().clone()),
                                    tags: Some(parse_tags(&modal.tags_text.peek())),
                                    category_id: (!cat_val.is_empty()).then_some(cat_val),
                                    privacy: Some(privacy_val),
                                    made_for_kids: Some(*modal.made_for_kids.peek()),
                                    publish_at,
                                    clear_publish_at,
                                    clear_draft,
                                    allow_comments,
                                    thumbnail_bytes: None,
                                    thumbnail_mime: None,
                                };

                                modal.saving.set(true);
                                modal.err.set(None);
                                let yt = yt.clone();
                                let tracker = tracker.clone();
                                let alive = Arc::clone(&alive);
                                let vid = vid.clone();
                                let updated_msg = updated_msg.clone();
                                let lang = lang.clone();
                                let mut m = modal;
                                spawn(async move {
                                    if let Some(tf) = thumb_file {
                                        match read_thumbnail_bytes_and_preview(&tf, &lang).await {
                                            Ok((bytes, _)) => {
                                                let mime = if tf.mime.starts_with("image/") {
                                                    tf.mime
                                                } else {
                                                    "image/jpeg".to_string()
                                                };
                                                update.thumbnail_bytes = Some(bytes);
                                                update.thumbnail_mime = Some(mime);
                                            }
                                            Err(err) => {
                                                if alive.load(Ordering::SeqCst) {
                                                    m.err.set(Some(err));
                                                    m.saving.set(false);
                                                }
                                                return;
                                            }
                                        }
                                    }
                                    let res = yt.studio_update_video(&vid, &update).await;
                                    if !alive.load(Ordering::SeqCst) {
                                        return;
                                    }
                                    match res {
                                        Ok(updated_item) => {
                                            let mut list = videos.write();
                                            if let Some(slot) =
                                                list.iter_mut().find(|v| v.video_id == updated_item.video_id)
                                            {
                                                *slot = updated_item;
                                            }
                                            drop(list);
                                            m.saving.set(false);
                                            m.close(&tracker);
                                            studio_banner.set(Some((false, updated_msg)));
                                        }
                                        Err(err) => {
                                            m.err.set(Some(err.to_string()));
                                            m.saving.set(false);
                                        }
                                    }
                                });
                            }
                        },
                        {if is_saving {
                            tr(&ui_lang, "Saving...")
                        } else {
                            tr(&ui_lang, "Save changes")
                        }}
                    }
                }
            }
        }
    }
}
