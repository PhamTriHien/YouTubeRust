use crate::{Store, UploadRecord};
use bytes::Bytes;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::sync::{Semaphore, watch};
use yt_core::{StudioChunkResult, StudioPrivacy, StudioUploadInit, YtClient, YtError};

pub const MAX_CONCURRENT_UPLOADS: usize = 2;
pub const UPLOAD_CHUNK_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_CHUNK_RETRIES: u32 = 3;
pub const RETRY_BASE_MS: u64 = 500;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum UploadStatus {
    Queued,
    Uploading,
    Paused,
    Finalizing,
    Completed,
    Cancelled,
    Failed,
}

impl UploadStatus {
    pub fn as_db_str(&self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Uploading => "uploading",
            Self::Paused => "paused",
            Self::Finalizing => "finalizing",
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
            Self::Failed => "failed",
        }
    }

    pub fn from_db_str(s: &str) -> Self {
        match s {
            "queued" => Self::Queued,
            "uploading" => Self::Uploading,
            "paused" => Self::Paused,
            "finalizing" => Self::Finalizing,
            "completed" => Self::Completed,
            "cancelled" => Self::Cancelled,
            _ => Self::Failed,
        }
    }

    pub fn is_active(&self) -> bool {
        matches!(self, Self::Queued | Self::Uploading | Self::Finalizing)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UploadRequest {
    pub file_path: PathBuf,
    pub staged_file: bool,
    pub file_name: String,
    pub mime_type: String,
    pub thumbnail_path: Option<PathBuf>,
    pub thumbnail_staged: bool,
    pub title: String,
    pub description: String,
    pub tags: Vec<String>,
    pub category_id: String,
    pub privacy: StudioPrivacy,
    pub made_for_kids: bool,
    pub publish_at: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct UploadJobSnapshot {
    pub id: String,
    pub file_name: String,
    pub file_size: u64,
    pub title: String,
    pub description: String,
    pub tags: Vec<String>,
    pub category_id: String,
    pub privacy: StudioPrivacy,
    pub made_for_kids: bool,
    pub publish_at: Option<String>,
    pub status: UploadStatus,
    pub progress: f32,
    pub uploaded_bytes: u64,
    pub speed_bps: u64,
    pub video_id: Option<String>,
    pub error: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub can_resume: bool,
    pub staged_file: bool,
    pub thumbnail_path: Option<String>,
    #[serde(default)]
    pub account_id: String,
}

struct JobEntry {
    snapshot: UploadJobSnapshot,
    file_path: PathBuf,
    mime_type: String,
    thumbnail_path: Option<PathBuf>,
    thumbnail_staged: bool,
    session_uri: Option<String>,
    cancel: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    abort_handle: Option<tokio::task::AbortHandle>,
}

impl JobEntry {
    fn to_record(&self) -> UploadRecord {
        UploadRecord {
            id: self.snapshot.id.clone(),
            file_path: self.file_path.to_string_lossy().into_owned(),
            staged_file: self.snapshot.staged_file,
            file_name: self.snapshot.file_name.clone(),
            file_size: self.snapshot.file_size,
            mime_type: self.mime_type.clone(),
            thumbnail_path: self
                .thumbnail_path
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
            thumbnail_staged: self.thumbnail_staged,
            title: self.snapshot.title.clone(),
            description: self.snapshot.description.clone(),
            tags_json: serde_json::to_string(&self.snapshot.tags).unwrap_or_else(|_| "[]".into()),
            category_id: self.snapshot.category_id.clone(),
            privacy: self.snapshot.privacy.as_data_api_str().to_string(),
            made_for_kids: self.snapshot.made_for_kids,
            publish_at: self.snapshot.publish_at.clone(),
            session_uri: self.session_uri.clone(),
            uploaded_bytes: self.snapshot.uploaded_bytes,
            status: self.snapshot.status.as_db_str().to_string(),
            video_id: self.snapshot.video_id.clone(),
            error: self.snapshot.error.clone(),
            created_at: self.snapshot.created_at,
            updated_at: self.snapshot.updated_at,
            account_id: self.snapshot.account_id.clone(),
        }
    }

    fn to_upload_init(&self, file_size: u64) -> StudioUploadInit {
        StudioUploadInit {
            title: self.snapshot.title.clone(),
            description: self.snapshot.description.clone(),
            tags: self.snapshot.tags.clone(),
            category_id: self.snapshot.category_id.clone(),
            privacy: self.snapshot.privacy,
            made_for_kids: self.snapshot.made_for_kids,
            publish_at: self.snapshot.publish_at.clone(),
            file_size,
            mime_type: self.mime_type.clone(),
        }
    }
}

struct JobRunParams {
    file_path: PathBuf,
    file_size: u64,
    mime_type: String,
    thumbnail_path: Option<PathBuf>,
    thumbnail_staged: bool,
    staged_file: bool,
    session_uri: Option<String>,
    init: StudioUploadInit,
}

pub struct UploadManager {
    store: Arc<Store>,
    yt: YtClient,
    sem: Arc<Semaphore>,
    jobs: Arc<RwLock<HashMap<String, JobEntry>>>,
    active_account_id: RwLock<String>,
    rev_tx: watch::Sender<u64>,
    self_ref: Weak<Self>,
}

impl UploadManager {
    pub fn new(store: Arc<Store>, yt: YtClient) -> Arc<Self> {
        let mut map = HashMap::new();
        let mut keep_staged_paths = HashSet::new();
        let staging_dir = store.upload_staging_dir();
        let active_account_id = store.accounts_vault_load().active_id.unwrap_or_default();
        let now = yt_core::json::now_unix();

        for rec in store.uploads_list() {
            let parsed = UploadStatus::from_db_str(&rec.status);
            let file_path = PathBuf::from(&rec.file_path);
            let source_exists = !rec.file_path.trim().is_empty() && file_path.is_file();
            let has_session = rec
                .session_uri
                .as_deref()
                .is_some_and(|u| !u.trim().is_empty());

            let (status, error, needs_upsert) = if parsed.is_active() {
                if !source_exists {
                    (
                        UploadStatus::Failed,
                        Some("Source file is no longer available".to_string()),
                        true,
                    )
                } else if parsed == UploadStatus::Uploading && has_session {
                    (UploadStatus::Paused, None, true)
                } else {
                    (
                        UploadStatus::Failed,
                        Some("Upload interrupted before completion".to_string()),
                        true,
                    )
                }
            } else {
                (parsed, rec.error.clone(), false)
            };

            if rec.staged_file && !rec.file_path.trim().is_empty() {
                keep_staged_paths.insert(canonical_or_raw(&file_path));
                keep_staged_paths.insert(file_path.clone());
            }
            let thumb_path_buf = rec
                .thumbnail_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(PathBuf::from);
            if rec.thumbnail_staged
                && let Some(ref tp) = thumb_path_buf
            {
                keep_staged_paths.insert(canonical_or_raw(tp));
                keep_staged_paths.insert(tp.clone());
            }

            let tags: Vec<String> = serde_json::from_str(&rec.tags_json).unwrap_or_default();
            let progress = if status == UploadStatus::Completed {
                1.0
            } else {
                calc_progress(rec.uploaded_bytes, rec.file_size)
            };
            let can_resume = compute_can_resume(status, rec.session_uri.as_deref(), &file_path);
            let updated_at = if needs_upsert { now } else { rec.updated_at };
            let entry = JobEntry {
                snapshot: UploadJobSnapshot {
                    id: rec.id.clone(),
                    file_name: rec.file_name,
                    file_size: rec.file_size,
                    title: rec.title,
                    description: rec.description,
                    tags,
                    category_id: rec.category_id,
                    privacy: StudioPrivacy::from_any_str(&rec.privacy),
                    made_for_kids: rec.made_for_kids,
                    publish_at: rec.publish_at,
                    status,
                    progress,
                    uploaded_bytes: rec.uploaded_bytes,
                    speed_bps: 0,
                    video_id: rec.video_id,
                    error,
                    created_at: rec.created_at,
                    updated_at,
                    can_resume,
                    staged_file: rec.staged_file,
                    thumbnail_path: thumb_path_buf
                        .as_ref()
                        .map(|p| p.to_string_lossy().into_owned()),
                    account_id: rec.account_id,
                },
                file_path,
                mime_type: rec.mime_type,
                thumbnail_path: thumb_path_buf,
                thumbnail_staged: rec.thumbnail_staged,
                session_uri: rec.session_uri,
                cancel: Arc::new(AtomicBool::new(false)),
                paused: Arc::new(AtomicBool::new(false)),
                abort_handle: None,
            };
            if needs_upsert {
                store.upload_upsert(&entry.to_record());
            }
            map.insert(rec.id, entry);
        }

        cleanup_orphaned_staged_files(&staging_dir, &keep_staged_paths);

        let (rev_tx, _) = watch::channel(0u64);
        Arc::new_cyclic(|weak| Self {
            store,
            yt,
            sem: Arc::new(Semaphore::new(MAX_CONCURRENT_UPLOADS)),
            jobs: Arc::new(RwLock::new(map)),
            active_account_id: RwLock::new(active_account_id),
            rev_tx,
            self_ref: weak.clone(),
        })
    }

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.rev_tx.subscribe()
    }

    fn bump_rev(&self) {
        self.rev_tx.send_modify(|rev| *rev = rev.wrapping_add(1));
    }

    pub fn on_account_changed(&self, new_account_id: Option<&str>) {
        let next_id = new_account_id.unwrap_or("").trim().to_string();
        *self.active_account_id.write() = next_id.clone();

        let records_to_persist: Vec<UploadRecord> = {
            let mut jobs = self.jobs.write();
            let now = yt_core::json::now_unix();
            jobs.values_mut()
                .filter(|entry| entry.snapshot.account_id != next_id)
                .filter_map(|entry| pause_entry_locked(entry, now))
                .collect()
        };
        if !records_to_persist.is_empty() {
            self.bump_rev();
        }
        for rec in records_to_persist {
            self.store.upload_upsert(&rec);
        }
    }

    pub fn enqueue(&self, req: UploadRequest) -> std::result::Result<UploadJobSnapshot, String> {
        if !self.yt.has_studio_oauth() {
            return Err("YouTube Studio OAuth sign-in required".to_string());
        }
        let title = req.title.trim().to_string();
        if title.is_empty() {
            return Err("Video title cannot be empty".to_string());
        }
        let meta = std::fs::metadata(&req.file_path)
            .map_err(|e| format!("Source file is not accessible: {e}"))?;
        if !meta.is_file() {
            return Err("Source path is not a regular file".to_string());
        }
        let file_size = meta.len();
        if file_size == 0 {
            return Err("Source video file is empty".to_string());
        }

        let file_name = if req.file_name.trim().is_empty() {
            req.file_path
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "video".to_string())
        } else {
            req.file_name.trim().to_string()
        };
        let mime_type = if req.mime_type.trim().is_empty() {
            let guessed = yt_core::studio::guess_media_mime_from_ext(&file_name);
            if guessed == "application/octet-stream" {
                yt_core::studio::guess_media_mime_from_ext(&req.file_path.to_string_lossy())
            } else {
                guessed
            }
        } else {
            req.mime_type.trim().to_string()
        };
        let category_id = if req.category_id.trim().is_empty() {
            "22".to_string()
        } else {
            req.category_id.trim().to_string()
        };
        let publish_at = req
            .publish_at
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let thumbnail_path = req
            .thumbnail_path
            .filter(|p| !p.as_os_str().is_empty());
        let thumbnail_staged = thumbnail_path.is_some() && req.thumbnail_staged;

        let now = yt_core::json::now_unix();
        let account_id = self.active_account_id.read().clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let paused = Arc::new(AtomicBool::new(false));

        let req_canon = canonical_or_raw(&req.file_path);
        let (id, snapshot, rec) = {
            let mut jobs = self.jobs.write();
            let has_duplicate = jobs.values().any(|entry| {
                (entry.snapshot.status.is_active() || entry.snapshot.status == UploadStatus::Paused)
                    && entry.snapshot.account_id == account_id
                    && canonical_or_raw(&entry.file_path) == req_canon
            });
            if has_duplicate {
                return Err("This video file is already in the upload queue".to_string());
            }
            let id = generate_unique_upload_id(now, &jobs);
            let snapshot = UploadJobSnapshot {
                id: id.clone(),
                file_name,
                file_size,
                title,
                description: req.description,
                tags: req.tags,
                category_id,
                privacy: req.privacy,
                made_for_kids: req.made_for_kids,
                publish_at,
                status: UploadStatus::Queued,
                progress: 0.0,
                uploaded_bytes: 0,
                speed_bps: 0,
                video_id: None,
                error: None,
                created_at: now,
                updated_at: now,
                can_resume: false,
                staged_file: req.staged_file,
                thumbnail_path: thumbnail_path
                    .as_ref()
                    .map(|p| p.to_string_lossy().into_owned()),
                account_id,
            };
            let entry = JobEntry {
                snapshot: snapshot.clone(),
                file_path: req.file_path,
                mime_type,
                thumbnail_path,
                thumbnail_staged,
                session_uri: None,
                cancel: Arc::clone(&cancel),
                paused: Arc::clone(&paused),
                abort_handle: None,
            };
            let rec = entry.to_record();
            jobs.insert(id.clone(), entry);
            (id, snapshot, rec)
        };

        self.bump_rev();
        self.store.upload_upsert(&rec);
        self.spawn_worker(id, cancel, paused);
        Ok(snapshot)
    }

    pub fn pause(&self, id: &str) -> bool {
        let maybe_rec = {
            let mut jobs = self.jobs.write();
            let Some(entry) = jobs.get_mut(id) else {
                return false;
            };
            pause_entry_locked(entry, yt_core::json::now_unix())
        };
        if let Some(rec) = maybe_rec {
            self.bump_rev();
            self.store.upload_upsert(&rec);
            return true;
        }
        false
    }

    pub fn resume(&self, id: &str) -> bool {
        self.resume_checked(id).is_ok()
    }

    pub fn resume_checked(&self, id: &str) -> std::result::Result<(), String> {
        let has_oauth = self.yt.has_studio_oauth();
        let active_account = self.active_account_id.read().clone();
        let prepared = {
            let mut jobs = self.jobs.write();
            let Some(entry) = jobs.get_mut(id) else {
                return Err(
                    "Unable to resume upload; verify account connection and source file."
                        .to_string(),
                );
            };
            if !entry.snapshot.account_id.is_empty() && entry.snapshot.account_id != active_account
            {
                return Err(
                    "Switch back to the account that started this upload before resuming"
                        .to_string(),
                );
            }
            if !has_oauth {
                return Err(
                    "Unable to resume upload; verify account connection and source file."
                        .to_string(),
                );
            }
            let allowed = entry.snapshot.status == UploadStatus::Paused
                || (entry.snapshot.status == UploadStatus::Failed
                    && entry
                        .session_uri
                        .as_deref()
                        .is_some_and(|u| !u.trim().is_empty()));
            let file_ok = std::fs::metadata(&entry.file_path)
                .map(|m| m.is_file() && m.len() > 0)
                .unwrap_or(false);
            if !allowed || !file_ok {
                return Err(
                    "Unable to resume upload; verify account connection and source file."
                        .to_string(),
                );
            }

            entry.cancel.store(true, Ordering::SeqCst);
            let cancel = Arc::new(AtomicBool::new(false));
            let paused = Arc::new(AtomicBool::new(false));
            entry.cancel = Arc::clone(&cancel);
            entry.paused = Arc::clone(&paused);
            if let Some(handle) = entry.abort_handle.take() {
                handle.abort();
            }
            entry.snapshot.status = UploadStatus::Queued;
            entry.snapshot.error = None;
            entry.snapshot.speed_bps = 0;
            entry.snapshot.can_resume = false;
            entry.snapshot.updated_at = yt_core::json::now_unix();
            (entry.to_record(), cancel, paused)
        };

        let (rec, cancel, paused) = prepared;
        self.bump_rev();
        self.store.upload_upsert(&rec);
        self.spawn_worker(id.to_string(), cancel, paused);
        Ok(())
    }

    pub fn retry(&self, id: &str) -> bool {
        self.retry_checked(id).is_ok()
    }

    pub fn retry_checked(&self, id: &str) -> std::result::Result<(), String> {
        let has_oauth = self.yt.has_studio_oauth();
        let active_account = self.active_account_id.read().clone();
        let prepared = {
            let mut jobs = self.jobs.write();
            let Some(entry) = jobs.get_mut(id) else {
                return Err(
                    "Unable to retry upload; verify account connection and source file."
                        .to_string(),
                );
            };
            if !entry.snapshot.account_id.is_empty() && entry.snapshot.account_id != active_account
            {
                return Err(
                    "Switch back to the account that started this upload before resuming"
                        .to_string(),
                );
            }
            if !has_oauth {
                return Err(
                    "Unable to retry upload; verify account connection and source file."
                        .to_string(),
                );
            }
            if !matches!(
                entry.snapshot.status,
                UploadStatus::Failed | UploadStatus::Cancelled
            ) {
                return Err(
                    "Unable to retry upload; verify account connection and source file."
                        .to_string(),
                );
            }
            let Ok(meta) = std::fs::metadata(&entry.file_path) else {
                return Err(
                    "Unable to retry upload; verify account connection and source file."
                        .to_string(),
                );
            };
            if !meta.is_file() || meta.len() == 0 {
                return Err(
                    "Unable to retry upload; verify account connection and source file."
                        .to_string(),
                );
            }

            entry.cancel.store(true, Ordering::SeqCst);
            let cancel = Arc::new(AtomicBool::new(false));
            let paused = Arc::new(AtomicBool::new(false));
            entry.cancel = Arc::clone(&cancel);
            entry.paused = Arc::clone(&paused);
            if let Some(handle) = entry.abort_handle.take() {
                handle.abort();
            }
            entry.session_uri = None;
            entry.snapshot.file_size = meta.len();
            entry.snapshot.status = UploadStatus::Queued;
            entry.snapshot.progress = 0.0;
            entry.snapshot.uploaded_bytes = 0;
            entry.snapshot.speed_bps = 0;
            entry.snapshot.video_id = None;
            entry.snapshot.error = None;
            entry.snapshot.can_resume = false;
            entry.snapshot.updated_at = yt_core::json::now_unix();
            (entry.to_record(), cancel, paused)
        };

        let (rec, cancel, paused) = prepared;
        self.bump_rev();
        self.store.upload_upsert(&rec);
        self.spawn_worker(id.to_string(), cancel, paused);
        Ok(())
    }

    pub fn cancel(&self, id: &str) -> bool {
        let maybe_rec = {
            let mut jobs = self.jobs.write();
            let Some(entry) = jobs.get_mut(id) else {
                return false;
            };
            if !matches!(
                entry.snapshot.status,
                UploadStatus::Queued
                    | UploadStatus::Uploading
                    | UploadStatus::Paused
                    | UploadStatus::Finalizing
            ) {
                return false;
            }
            entry.cancel.store(true, Ordering::SeqCst);
            entry.cancel = Arc::new(AtomicBool::new(false));
            if let Some(handle) = entry.abort_handle.take() {
                handle.abort();
            }
            entry.snapshot.status = UploadStatus::Cancelled;
            entry.snapshot.speed_bps = 0;
            entry.snapshot.error = None;
            entry.snapshot.can_resume = false;
            entry.snapshot.updated_at = yt_core::json::now_unix();
            Some(entry.to_record())
        };

        if let Some(rec) = maybe_rec {
            self.bump_rev();
            self.store.upload_upsert(&rec);
            return true;
        }
        false
    }

    pub fn remove(&self, id: &str) -> bool {
        let removed = self.jobs.write().remove(id);
        if let Some(mut entry) = removed {
            self.bump_rev();
            entry.cancel.store(true, Ordering::SeqCst);
            if let Some(handle) = entry.abort_handle.take() {
                handle.abort();
            }
            self.store.upload_remove(id);
            return true;
        }
        if self.store.uploads_list().iter().any(|r| r.id == id) {
            self.store.upload_remove(id);
            return true;
        }
        false
    }

    pub fn clear_finished_errors(&self) -> usize {
        let removed_ids: Vec<String> = {
            let mut jobs = self.jobs.write();
            let ids: Vec<String> = jobs
                .iter()
                .filter(|(_, e)| {
                    matches!(
                        e.snapshot.status,
                        UploadStatus::Failed | UploadStatus::Cancelled
                    )
                })
                .map(|(k, _)| k.clone())
                .collect();
            for id in &ids {
                if let Some(mut entry) = jobs.remove(id) {
                    entry.cancel.store(true, Ordering::SeqCst);
                    if let Some(handle) = entry.abort_handle.take() {
                        handle.abort();
                    }
                }
            }
            ids
        };

        if !removed_ids.is_empty() {
            self.bump_rev();
        }
        let mut total_removed = removed_ids.len();
        let removed_set: HashSet<String> = removed_ids.iter().cloned().collect();
        for id in &removed_ids {
            self.store.upload_remove(id);
        }

        for rec in self.store.uploads_list() {
            if !removed_set.contains(&rec.id)
                && matches!(
                    UploadStatus::from_db_str(&rec.status),
                    UploadStatus::Failed | UploadStatus::Cancelled
                )
            {
                self.store.upload_remove(&rec.id);
                total_removed += 1;
            }
        }

        total_removed
    }

    pub fn snapshot(&self) -> Vec<UploadJobSnapshot> {
        let jobs = self.jobs.read();
        let mut entries: Vec<&JobEntry> = jobs.values().collect();
        entries.sort_by(|a, b| {
            let a_prio = a.snapshot.status.is_active() || a.snapshot.status == UploadStatus::Paused;
            let b_prio = b.snapshot.status.is_active() || b.snapshot.status == UploadStatus::Paused;
            b_prio
                .cmp(&a_prio)
                .then_with(|| b.snapshot.created_at.cmp(&a.snapshot.created_at))
                .then_with(|| a.snapshot.id.cmp(&b.snapshot.id))
        });
        entries
            .into_iter()
            .map(|e| {
                let mut snap = e.snapshot.clone();
                if matches!(snap.status, UploadStatus::Paused | UploadStatus::Failed) {
                    snap.can_resume = compute_can_resume(
                        snap.status,
                        e.session_uri.as_deref(),
                        &e.file_path,
                    );
                }
                snap
            })
            .collect()
    }

    pub fn active_count(&self) -> usize {
        self.jobs
            .read()
            .values()
            .filter(|e| e.snapshot.status.is_active())
            .count()
    }

    fn spawn_worker(&self, job_id: String, cancel: Arc<AtomicBool>, paused: Arc<AtomicBool>) {
        let Some(mgr) = self.self_ref.upgrade() else {
            return;
        };
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let job_id_spawn = job_id.clone();
            let cancel_spawn = Arc::clone(&cancel);
            let join = handle.spawn(async move {
                mgr.run_job(job_id_spawn, cancel_spawn, paused).await;
            });
            let abort_handle = join.abort_handle();
            let mut jobs = self.jobs.write();
            if let Some(entry) = jobs.get_mut(&job_id)
                && Arc::ptr_eq(&entry.cancel, &cancel)
                && entry.snapshot.status.is_active()
            {
                entry.abort_handle = Some(abort_handle);
            } else {
                abort_handle.abort();
            }
        }
    }

    fn job_run_params(&self, id: &str, cancel: &Arc<AtomicBool>) -> Option<JobRunParams> {
        let jobs = self.jobs.read();
        let entry = jobs.get(id)?;
        if !Arc::ptr_eq(&entry.cancel, cancel) {
            return None;
        }
        Some(JobRunParams {
            file_path: entry.file_path.clone(),
            file_size: entry.snapshot.file_size,
            mime_type: entry.mime_type.clone(),
            thumbnail_path: entry.thumbnail_path.clone(),
            thumbnail_staged: entry.thumbnail_staged,
            staged_file: entry.snapshot.staged_file,
            session_uri: entry.session_uri.clone(),
            init: entry.to_upload_init(entry.snapshot.file_size),
        })
    }

    fn update_job(&self, id: &str, cancel: &Arc<AtomicBool>, f: impl FnOnce(&mut JobEntry)) {
        let maybe_rec = {
            let mut jobs = self.jobs.write();
            if let Some(entry) = jobs.get_mut(id)
                && Arc::ptr_eq(&entry.cancel, cancel)
            {
                f(entry);
                entry.snapshot.updated_at = yt_core::json::now_unix();
                Some(entry.to_record())
            } else {
                None
            }
        };
        if let Some(rec) = maybe_rec {
            self.bump_rev();
            self.store.upload_upsert(&rec);
        }
    }

    fn finish_job(&self, id: &str, cancel: &Arc<AtomicBool>, f: impl FnOnce(&mut JobEntry)) {
        let maybe_rec = {
            let mut jobs = self.jobs.write();
            if let Some(entry) = jobs.get_mut(id)
                && Arc::ptr_eq(&entry.cancel, cancel)
            {
                f(entry);
                entry.snapshot.updated_at = yt_core::json::now_unix();
                if !entry.snapshot.status.is_active() {
                    entry.abort_handle = None;
                }
                Some(entry.to_record())
            } else {
                None
            }
        };
        if let Some(rec) = maybe_rec {
            self.bump_rev();
            self.store.upload_upsert(&rec);
        }
    }

    fn fail_job(&self, id: &str, cancel: &Arc<AtomicBool>, msg: String) {
        self.finish_job(id, cancel, |e| {
            e.snapshot.status = UploadStatus::Failed;
            e.snapshot.speed_bps = 0;
            e.snapshot.error = Some(msg);
            e.snapshot.can_resume = compute_can_resume(
                UploadStatus::Failed,
                e.session_uri.as_deref(),
                &e.file_path,
            );
        });
    }

    fn mark_cancelled_if_active(&self, id: &str, cancel: &Arc<AtomicBool>) {
        self.finish_job(id, cancel, |e| {
            e.snapshot.status = UploadStatus::Cancelled;
            e.snapshot.speed_bps = 0;
            e.snapshot.error = None;
            e.snapshot.can_resume = false;
        });
    }

    fn is_staged_path_referenced_by_other(&self, id: &str, path: &Path) -> bool {
        let target_canon = canonical_or_raw(path);
        let jobs = self.jobs.read();
        jobs.iter().any(|(other_id, entry)| {
            if other_id == id {
                return false;
            }
            let file_matches =
                entry.snapshot.staged_file && canonical_or_raw(&entry.file_path) == target_canon;
            let thumb_matches = entry.thumbnail_staged
                && entry
                    .thumbnail_path
                    .as_ref()
                    .is_some_and(|tp| canonical_or_raw(tp) == target_canon);
            file_matches || thumb_matches
        })
    }

    async fn run_job(&self, id: String, cancel: Arc<AtomicBool>, paused: Arc<AtomicBool>) {
        let Ok(_permit) = self.sem.acquire().await else {
            return;
        };
        if paused.load(Ordering::SeqCst) {
            return;
        }
        if cancel.load(Ordering::SeqCst) {
            self.mark_cancelled_if_active(&id, &cancel);
            return;
        }

        let Some(params) = self.job_run_params(&id, &cancel) else {
            return;
        };

        let mut file = match tokio::fs::File::open(&params.file_path).await {
            Ok(f) => f,
            Err(err) => {
                self.fail_job(&id, &cancel, format!("Failed to open source file: {err}"));
                return;
            }
        };
        let actual_len = match file.metadata().await {
            Ok(m) if m.is_file() => m.len(),
            Ok(_) => {
                self.fail_job(&id, &cancel, "Source path is not a regular file".to_string());
                return;
            }
            Err(err) => {
                self.fail_job(&id, &cancel, format!("Failed to read source file metadata: {err}"));
                return;
            }
        };
        if actual_len == 0 || actual_len != params.file_size {
            self.fail_job(
                &id,
                &cancel,
                format!(
                    "Source file size mismatch (expected {} bytes, found {} bytes)",
                    params.file_size, actual_len
                ),
            );
            return;
        }

        self.finish_job(&id, &cancel, |e| {
            e.snapshot.status = UploadStatus::Uploading;
            e.snapshot.error = None;
            e.snapshot.can_resume = false;
        });

        let video_id = match self
            .upload_chunks(&id, &params, &mut file, &cancel, &paused)
            .await
        {
            Ok(vid) => vid,
            Err(err_msg) => {
                if paused.load(Ordering::SeqCst) {
                    return;
                }
                if cancel.load(Ordering::SeqCst) {
                    self.mark_cancelled_if_active(&id, &cancel);
                    return;
                }
                self.fail_job(&id, &cancel, err_msg);
                return;
            }
        };

        if paused.load(Ordering::SeqCst) {
            return;
        }
        if cancel.load(Ordering::SeqCst) {
            self.mark_cancelled_if_active(&id, &cancel);
            return;
        }

        self.update_job(&id, &cancel, |e| {
            e.snapshot.status = UploadStatus::Finalizing;
            e.snapshot.progress = 1.0;
            e.snapshot.uploaded_bytes = params.file_size;
            e.snapshot.speed_bps = 0;
            e.snapshot.video_id = Some(video_id.clone());
        });

        let post_upload_note = if let Some(ref tp) = params.thumbnail_path {
            self.upload_thumbnail(&video_id, tp, &cancel, &paused).await
        } else {
            None
        };

        if paused.load(Ordering::SeqCst) {
            return;
        }
        if cancel.load(Ordering::SeqCst) {
            self.mark_cancelled_if_active(&id, &cancel);
            return;
        }

        let staging_dir = self.store.upload_staging_dir();
        if params.staged_file
            && crate::is_inside_dir(&params.file_path, &staging_dir)
            && params.file_path.is_file()
            && !self.is_staged_path_referenced_by_other(&id, &params.file_path)
        {
            let _ = tokio::fs::remove_file(&params.file_path).await;
        }
        if params.thumbnail_staged
            && let Some(ref tp) = params.thumbnail_path
            && crate::is_inside_dir(tp, &staging_dir)
            && tp.is_file()
            && !self.is_staged_path_referenced_by_other(&id, tp)
        {
            let _ = tokio::fs::remove_file(tp).await;
        }

        self.finish_job(&id, &cancel, |e| {
            e.snapshot.status = UploadStatus::Completed;
            e.snapshot.progress = 1.0;
            e.snapshot.uploaded_bytes = params.file_size;
            e.snapshot.speed_bps = 0;
            e.snapshot.video_id = Some(video_id);
            e.snapshot.error = post_upload_note;
            e.snapshot.can_resume = false;
            e.snapshot.staged_file = false;
            e.snapshot.thumbnail_path = None;
            e.thumbnail_path = None;
            e.thumbnail_staged = false;
            e.session_uri = None;
        });
    }

    async fn upload_chunks(
        &self,
        id: &str,
        params: &JobRunParams,
        file: &mut tokio::fs::File,
        cancel: &Arc<AtomicBool>,
        paused: &Arc<AtomicBool>,
    ) -> std::result::Result<String, String> {
        let file_size = params.file_size;
        let (mut session_uri, mut offset, mut completed_video_id) =
            match params.session_uri.as_deref().filter(|s| !s.trim().is_empty()) {
                Some(existing_uri) => {
                    match self
                        .yt
                        .data_api_query_upload_offset(existing_uri, file_size)
                        .await
                    {
                        Ok(StudioChunkResult::Completed { video_id }) => {
                            (existing_uri.to_string(), file_size, Some(video_id))
                        }
                        Ok(StudioChunkResult::Uploading { uploaded_bytes }) => {
                            if uploaded_bytes >= file_size {
                                return Err(
                                    "Upload offset reached file size without completion video ID"
                                        .to_string(),
                                );
                            }
                            self.update_job(id, cancel, |e| {
                                e.snapshot.uploaded_bytes = uploaded_bytes;
                                e.snapshot.progress = calc_progress(uploaded_bytes, file_size);
                            });
                            (existing_uri.to_string(), uploaded_bytes, None)
                        }
                        Err(err) if is_session_expired_error(&err) => {
                            self.update_job(id, cancel, |e| {
                                e.session_uri = None;
                                e.snapshot.uploaded_bytes = 0;
                                e.snapshot.progress = 0.0;
                            });
                            if paused.load(Ordering::SeqCst) || cancel.load(Ordering::SeqCst) {
                                return Err("Upload interrupted".to_string());
                            }
                            let fresh_uri = self
                                .yt
                                .data_api_start_resumable_upload(&params.init)
                                .await
                                .map_err(|e| e.to_string())?;
                            self.update_job(id, cancel, |e| {
                                e.session_uri = Some(fresh_uri.clone());
                            });
                            (fresh_uri, 0, None)
                        }
                        Err(err) => return Err(err.to_string()),
                    }
                }
                None => {
                    let fresh_uri = self
                        .yt
                        .data_api_start_resumable_upload(&params.init)
                        .await
                        .map_err(|e| e.to_string())?;
                    self.update_job(id, cancel, |e| {
                        e.session_uri = Some(fresh_uri.clone());
                    });
                    (fresh_uri, 0, None)
                }
            };

        let mut ewma_speed = 0.0_f64;
        let mut session_restarted = false;

        while offset < file_size && completed_video_id.is_none() {
            if paused.load(Ordering::SeqCst) || cancel.load(Ordering::SeqCst) {
                return Err("Upload interrupted".to_string());
            }
            let max_bytes = ((file_size - offset).min(UPLOAD_CHUNK_BYTES as u64)) as usize;
            let chunk = read_chunk_at(file, offset, max_bytes)
                .await
                .map_err(|e| format!("Failed to read source file chunk: {e}"))?;
            if chunk.is_empty() {
                return Err("Unexpected end of file while reading upload chunk".to_string());
            }
            let chunk = Bytes::from(chunk);

            let chunk_started = Instant::now();
            let mut chunk_result = None;
            let mut expired_err: Option<YtError> = None;
            for attempt in 0..=MAX_CHUNK_RETRIES {
                if paused.load(Ordering::SeqCst) || cancel.load(Ordering::SeqCst) {
                    return Err("Upload interrupted".to_string());
                }
                match self
                    .yt
                    .data_api_upload_chunk(
                        &session_uri,
                        chunk.clone(),
                        offset,
                        file_size,
                        &params.mime_type,
                    )
                    .await
                {
                    Ok(res) => {
                        chunk_result = Some(res);
                        break;
                    }
                    Err(err) if attempt < MAX_CHUNK_RETRIES && is_transient_error(&err) => {
                        if paused.load(Ordering::SeqCst) || cancel.load(Ordering::SeqCst) {
                            return Err("Upload interrupted".to_string());
                        }
                        match self
                            .yt
                            .data_api_query_upload_offset(&session_uri, file_size)
                            .await
                        {
                            Ok(StudioChunkResult::Completed { video_id }) => {
                                chunk_result = Some(StudioChunkResult::Completed { video_id });
                                break;
                            }
                            Ok(StudioChunkResult::Uploading { uploaded_bytes })
                                if uploaded_bytes > offset =>
                            {
                                chunk_result = Some(StudioChunkResult::Uploading { uploaded_bytes });
                                break;
                            }
                            Err(q_err) if is_session_expired_error(&q_err) => {
                                expired_err = Some(q_err);
                                break;
                            }
                            _ => {}
                        }
                        let delay_ms = RETRY_BASE_MS.saturating_mul(1u64 << attempt);
                        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                        if paused.load(Ordering::SeqCst) || cancel.load(Ordering::SeqCst) {
                            return Err("Upload interrupted".to_string());
                        }
                    }
                    Err(err) if is_session_expired_error(&err) => {
                        expired_err = Some(err);
                        break;
                    }
                    Err(err) => return Err(err.to_string()),
                }
            }

            if let Some(err) = expired_err {
                session_uri.clear();
                self.update_job(id, cancel, |e| {
                    e.session_uri = None;
                    e.snapshot.uploaded_bytes = 0;
                    e.snapshot.progress = 0.0;
                    e.snapshot.speed_bps = 0;
                });
                if session_restarted {
                    return Err(err.to_string());
                }
                if paused.load(Ordering::SeqCst) || cancel.load(Ordering::SeqCst) {
                    return Err("Upload interrupted".to_string());
                }
                session_restarted = true;
                let fresh_uri = self
                    .yt
                    .data_api_start_resumable_upload(&params.init)
                    .await
                    .map_err(|e| e.to_string())?;
                session_uri = fresh_uri;
                offset = 0;
                ewma_speed = 0.0;
                self.update_job(id, cancel, |e| {
                    e.session_uri = Some(session_uri.clone());
                });
                continue;
            }

            let Some(res) = chunk_result else {
                return Err("Chunk upload failed after retries".to_string());
            };
            match res {
                StudioChunkResult::Uploading { uploaded_bytes } => {
                    if uploaded_bytes <= offset {
                        return Err("Upload server did not advance byte offset".to_string());
                    }
                    let delta = uploaded_bytes - offset;
                    let elapsed_secs = chunk_started.elapsed().as_secs_f64().max(0.001);
                    let instant_bps = delta as f64 / elapsed_secs;
                    ewma_speed = if ewma_speed <= 0.0 {
                        instant_bps
                    } else {
                        0.3 * instant_bps + 0.7 * ewma_speed
                    };
                    offset = uploaded_bytes.min(file_size);
                    let progress = calc_progress(offset, file_size);
                    let speed_bps = ewma_speed.round().max(0.0) as u64;
                    self.update_job(id, cancel, |e| {
                        e.snapshot.uploaded_bytes = offset;
                        e.snapshot.progress = progress;
                        e.snapshot.speed_bps = speed_bps;
                    });
                }
                StudioChunkResult::Completed { video_id } => {
                    completed_video_id = Some(video_id);
                    break;
                }
            }
        }

        if let Some(vid) = completed_video_id {
            return Ok(vid);
        }

        match self
            .yt
            .data_api_query_upload_offset(&session_uri, file_size)
            .await
            .map_err(|e| e.to_string())?
        {
            StudioChunkResult::Completed { video_id } => Ok(video_id),
            StudioChunkResult::Uploading { .. } => {
                Err("Upload completed without returning a video ID".to_string())
            }
        }
    }

    async fn upload_thumbnail(
        &self,
        video_id: &str,
        thumb_path: &Path,
        cancel: &AtomicBool,
        paused: &AtomicBool,
    ) -> Option<String> {
        const THUMB_RETRY_BACKOFF_MS: [u64; 2] = [1000, 2000];
        if !thumb_path.is_file() {
            return Some("Uploaded video, thumbnail file not found".to_string());
        }
        match tokio::fs::metadata(thumb_path).await {
            Ok(meta) if meta.len() > yt_core::studio::MAX_THUMBNAIL_BYTES as u64 => {
                return Some(format!(
                    "Uploaded video, thumbnail exceeds {} bytes",
                    yt_core::studio::MAX_THUMBNAIL_BYTES
                ));
            }
            Ok(_) => {}
            Err(err) => {
                return Some(format!("Uploaded video, thumbnail failed: {err}"));
            }
        }
        let bytes = match tokio::fs::read(thumb_path).await {
            Ok(b) => b,
            Err(err) => return Some(format!("Uploaded video, thumbnail failed: {err}")),
        };
        let thumb_mime = yt_core::studio::guess_media_mime_from_ext(&thumb_path.to_string_lossy());
        let mut backoff = THUMB_RETRY_BACKOFF_MS.iter().copied();
        loop {
            if paused.load(Ordering::SeqCst) || cancel.load(Ordering::SeqCst) {
                return None;
            }
            match self
                .yt
                .data_api_set_thumbnail(video_id, bytes.clone(), &thumb_mime)
                .await
            {
                Ok(_) => return None,
                Err(err) => match backoff.next() {
                    Some(delay_ms) if is_transient_error(&err) => {
                        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                    }
                    _ => return Some(format!("Uploaded video, thumbnail failed: {err}")),
                },
            }
        }
    }
}

fn pause_entry_locked(entry: &mut JobEntry, now: i64) -> Option<UploadRecord> {
    if !matches!(
        entry.snapshot.status,
        UploadStatus::Queued | UploadStatus::Uploading
    ) {
        return None;
    }
    entry.paused.store(true, Ordering::SeqCst);
    entry.cancel.store(true, Ordering::SeqCst);
    entry.cancel = Arc::new(AtomicBool::new(false));
    if let Some(handle) = entry.abort_handle.take() {
        handle.abort();
    }
    entry.snapshot.status = UploadStatus::Paused;
    entry.snapshot.speed_bps = 0;
    entry.snapshot.error = None;
    entry.snapshot.updated_at = now;
    entry.snapshot.can_resume = compute_can_resume(
        entry.snapshot.status,
        entry.session_uri.as_deref(),
        &entry.file_path,
    );
    Some(entry.to_record())
}

async fn read_chunk_at(
    file: &mut tokio::fs::File,
    offset: u64,
    max_bytes: usize,
) -> std::io::Result<Vec<u8>> {
    file.seek(std::io::SeekFrom::Start(offset)).await?;
    let mut buf = vec![0u8; max_bytes];
    let mut filled = 0usize;
    while filled < max_bytes {
        let n = file.read(&mut buf[filled..]).await?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    buf.truncate(filled);
    Ok(buf)
}

fn calc_progress(uploaded_bytes: u64, file_size: u64) -> f32 {
    if file_size == 0 {
        return 0.0;
    }
    (uploaded_bytes as f64 / file_size as f64).clamp(0.0, 1.0) as f32
}

fn compute_can_resume(status: UploadStatus, session_uri: Option<&str>, file_path: &Path) -> bool {
    match status {
        UploadStatus::Paused => file_path.is_file(),
        UploadStatus::Failed => {
            session_uri.is_some_and(|u| !u.trim().is_empty()) && file_path.is_file()
        }
        _ => false,
    }
}

fn is_session_expired_error(err: &YtError) -> bool {
    match err {
        YtError::Api(msg) => msg.to_ascii_lowercase().contains("expired"),
        YtError::HttpStatus { status, .. } => matches!(*status, 404 | 410),
        _ => false,
    }
}

fn is_transient_error(err: &YtError) -> bool {
    match err {
        YtError::Http(_) | YtError::Timeout => true,
        YtError::HttpStatus { status, .. } => *status >= 500 || *status == 429,
        _ => false,
    }
}

fn generate_unique_upload_id(ts: i64, jobs: &HashMap<String, JobEntry>) -> String {
    use rand::Rng;
    let mut rng = rand::rng();
    loop {
        let suffix: u32 = rng.random();
        let candidate = format!("up_{ts}_{suffix:08x}");
        if !jobs.contains_key(&candidate) {
            return candidate;
        }
    }
}

fn canonical_or_raw(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn cleanup_orphaned_staged_files(staging_dir: &Path, keep_paths: &HashSet<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(staging_dir) else {
        return;
    };
    for entry in rd.filter_map(std::result::Result::ok) {
        let path = entry.path();
        if path.is_file() {
            let canon = canonical_or_raw(&path);
            if !keep_paths.contains(&canon) && !keep_paths.contains(&path) {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::TempDir;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use yt_core::StudioOAuthTokens;

    fn authed_yt_client() -> YtClient {
        let yt = YtClient::new(Default::default()).unwrap();
        yt.load_studio_oauth(Some(StudioOAuthTokens {
            client_id: "cid".into(),
            client_secret: "csec".into(),
            access_token: "test_access".into(),
            refresh_token: "test_refresh".into(),
            expires_at: yt_core::json::now_unix() + 3600,
            channel_id: Some("UC_TEST".into()),
            channel_title: Some("Test Channel".into()),
            uploads_playlist_id: None,
        }));
        yt
    }

    fn make_upload_record(id: &str, file_path: &Path, status: &str) -> UploadRecord {
        UploadRecord {
            id: id.into(),
            file_path: file_path.to_string_lossy().into_owned(),
            staged_file: false,
            file_name: file_path
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "video.mp4".into()),
            file_size: 1024,
            mime_type: "video/mp4".into(),
            thumbnail_path: None,
            thumbnail_staged: false,
            title: format!("Title {id}"),
            description: "Desc".into(),
            tags_json: r#"["rust","yt"]"#.into(),
            category_id: "22".into(),
            privacy: "private".into(),
            made_for_kids: false,
            publish_at: None,
            session_uri: None,
            uploaded_bytes: 0,
            status: status.into(),
            video_id: None,
            error: None,
            created_at: 100,
            updated_at: 100,
            account_id: String::new(),
        }
    }

    #[test]
    fn upload_manager_recovery_and_orphan_cleanup() {
        let dir = TempDir::new("upload_recovery");
        let store = Store::open(dir.path().to_path_buf()).unwrap();
        let staging = store.upload_staging_dir();
        std::fs::create_dir_all(&staging).unwrap();

        let src_dir = dir.path().join("desktop");
        std::fs::create_dir_all(&src_dir).unwrap();

        let existing_video = src_dir.join("resumable.mp4");
        std::fs::write(&existing_video, vec![1u8; 1024]).unwrap();

        let queued_video = src_dir.join("queued.mp4");
        std::fs::write(&queued_video, vec![2u8; 1024]).unwrap();

        let missing_video = src_dir.join("missing.mp4");

        let staged_video = staging.join("staged_keep.mp4");
        std::fs::write(&staged_video, vec![3u8; 512]).unwrap();
        let staged_thumb = staging.join("staged_keep.jpg");
        std::fs::write(&staged_thumb, b"jpg").unwrap();
        let orphan_staged = staging.join("orphan_dead.mp4");
        std::fs::write(&orphan_staged, b"orphan").unwrap();

        let mut rec_uploading_session =
            make_upload_record("up_resume", &existing_video, "uploading");
        rec_uploading_session.session_uri = Some("https://upload.example/session/1".into());
        rec_uploading_session.uploaded_bytes = 512;
        rec_uploading_session.created_at = 10;

        let mut rec_uploading_no_session =
            make_upload_record("up_no_sess", &queued_video, "uploading");
        rec_uploading_no_session.created_at = 20;

        let mut rec_queued = make_upload_record("up_queued", &staged_video, "queued");
        rec_queued.staged_file = true;
        rec_queued.thumbnail_path = Some(staged_thumb.to_string_lossy().into_owned());
        rec_queued.thumbnail_staged = true;
        rec_queued.created_at = 30;

        let mut rec_missing = make_upload_record("up_missing", &missing_video, "uploading");
        rec_missing.session_uri = Some("https://upload.example/session/2".into());
        rec_missing.created_at = 40;

        let mut rec_finalizing = make_upload_record("up_fin", &queued_video, "finalizing");
        rec_finalizing.created_at = 50;

        store.upload_upsert(&rec_uploading_session);
        store.upload_upsert(&rec_uploading_no_session);
        store.upload_upsert(&rec_queued);
        store.upload_upsert(&rec_missing);
        store.upload_upsert(&rec_finalizing);

        let yt = YtClient::new(Default::default()).unwrap();
        let mgr = UploadManager::new(Arc::clone(&store), yt);
        let snaps = mgr.snapshot();
        assert_eq!(snaps.len(), 5);

        let s_resume = snaps.iter().find(|s| s.id == "up_resume").unwrap();
        assert_eq!(s_resume.status, UploadStatus::Paused);
        assert!(s_resume.can_resume);
        assert_eq!(s_resume.uploaded_bytes, 512);
        assert!((s_resume.progress - 0.5).abs() < 1e-6);
        assert!(s_resume.error.is_none());

        let s_no_sess = snaps.iter().find(|s| s.id == "up_no_sess").unwrap();
        assert_eq!(s_no_sess.status, UploadStatus::Failed);
        assert_eq!(
            s_no_sess.error.as_deref(),
            Some("Upload interrupted before completion")
        );

        let s_queued = snaps.iter().find(|s| s.id == "up_queued").unwrap();
        assert_eq!(s_queued.status, UploadStatus::Failed);
        assert_eq!(
            s_queued.error.as_deref(),
            Some("Upload interrupted before completion")
        );

        let s_missing = snaps.iter().find(|s| s.id == "up_missing").unwrap();
        assert_eq!(s_missing.status, UploadStatus::Failed);
        assert_eq!(
            s_missing.error.as_deref(),
            Some("Source file is no longer available")
        );
        assert!(!s_missing.can_resume);

        let s_fin = snaps.iter().find(|s| s.id == "up_fin").unwrap();
        assert_eq!(s_fin.status, UploadStatus::Failed);
        assert_eq!(
            s_fin.error.as_deref(),
            Some("Upload interrupted before completion")
        );

        let persisted = store.uploads_list();
        assert_eq!(
            persisted
                .iter()
                .find(|r| r.id == "up_resume")
                .unwrap()
                .status,
            "paused"
        );
        assert_eq!(
            persisted
                .iter()
                .find(|r| r.id == "up_missing")
                .unwrap()
                .status,
            "failed"
        );

        assert!(staged_video.exists());
        assert!(staged_thumb.exists());
        assert!(!orphan_staged.exists());
    }

    #[test]
    fn enqueue_validation_and_clear_finished_errors() {
        let dir = TempDir::new("upload_validation");
        let store = Store::open(dir.path().to_path_buf()).unwrap();
        let desktop = dir.path().join("desktop");
        std::fs::create_dir_all(&desktop).unwrap();
        let video_file = desktop.join("clip.webm");
        std::fs::write(&video_file, b"webm-data-12345").unwrap();
        let empty_file = desktop.join("empty.mp4");
        std::fs::write(&empty_file, b"").unwrap();

        let unauthed_yt = YtClient::new(Default::default()).unwrap();
        let unauthed_mgr = UploadManager::new(Arc::clone(&store), unauthed_yt);
        let err_auth = unauthed_mgr
            .enqueue(UploadRequest {
                file_path: video_file.clone(),
                staged_file: false,
                file_name: "clip.webm".into(),
                mime_type: String::new(),
                thumbnail_path: None,
                thumbnail_staged: false,
                title: "My Clip".into(),
                description: String::new(),
                tags: vec![],
                category_id: String::new(),
                privacy: StudioPrivacy::Unlisted,
                made_for_kids: false,
                publish_at: None,
            })
            .unwrap_err();
        assert!(err_auth.contains("OAuth"));

        let yt = authed_yt_client();
        let mgr = UploadManager::new(Arc::clone(&store), yt);

        let err_title = mgr
            .enqueue(UploadRequest {
                file_path: video_file.clone(),
                staged_file: false,
                file_name: "clip.webm".into(),
                mime_type: String::new(),
                thumbnail_path: None,
                thumbnail_staged: false,
                title: "   ".into(),
                description: String::new(),
                tags: vec![],
                category_id: "22".into(),
                privacy: StudioPrivacy::Private,
                made_for_kids: false,
                publish_at: None,
            })
            .unwrap_err();
        assert!(err_title.contains("title"));

        let err_missing = mgr
            .enqueue(UploadRequest {
                file_path: desktop.join("nope.mp4"),
                staged_file: false,
                file_name: "nope.mp4".into(),
                mime_type: String::new(),
                thumbnail_path: None,
                thumbnail_staged: false,
                title: "Valid".into(),
                description: String::new(),
                tags: vec![],
                category_id: "22".into(),
                privacy: StudioPrivacy::Private,
                made_for_kids: false,
                publish_at: None,
            })
            .unwrap_err();
        assert!(err_missing.contains("accessible"));

        let err_empty = mgr
            .enqueue(UploadRequest {
                file_path: empty_file,
                staged_file: false,
                file_name: "empty.mp4".into(),
                mime_type: String::new(),
                thumbnail_path: None,
                thumbnail_staged: false,
                title: "Empty".into(),
                description: String::new(),
                tags: vec![],
                category_id: "22".into(),
                privacy: StudioPrivacy::Private,
                made_for_kids: false,
                publish_at: None,
            })
            .unwrap_err();
        assert!(err_empty.contains("empty"));

        let snap = mgr
            .enqueue(UploadRequest {
                file_path: video_file.clone(),
                staged_file: false,
                file_name: "clip.webm".into(),
                mime_type: String::new(),
                thumbnail_path: None,
                thumbnail_staged: false,
                title: "  Demo Upload  ".into(),
                description: "Hello".into(),
                tags: vec!["rust".into()],
                category_id: String::new(),
                privacy: StudioPrivacy::Unlisted,
                made_for_kids: false,
                publish_at: Some(" 2027-01-01T00:00:00Z ".into()),
            })
            .unwrap();
        assert!(snap.id.starts_with("up_"));
        assert_eq!(snap.status, UploadStatus::Queued);
        assert_eq!(snap.title, "Demo Upload");
        assert_eq!(snap.file_size, 15);
        assert_eq!(snap.category_id, "22");
        assert_eq!(snap.publish_at.as_deref(), Some("2027-01-01T00:00:00Z"));
        assert_eq!(mgr.active_count(), 1);

        let rec_in_db = store
            .uploads_list()
            .into_iter()
            .find(|r| r.id == snap.id)
            .unwrap();
        assert_eq!(rec_in_db.mime_type, "video/webm");
        assert_eq!(rec_in_db.status, "queued");

        assert!(mgr.pause(&snap.id));
        assert_eq!(mgr.active_count(), 0);
        assert!(mgr.cancel(&snap.id));
        assert_eq!(mgr.snapshot()[0].status, UploadStatus::Cancelled);

        let staging = store.upload_staging_dir();
        std::fs::create_dir_all(&staging).unwrap();
        let failed_staged = staging.join("failed_staged.mp4");
        std::fs::write(&failed_staged, b"staged-bytes").unwrap();
        let mut failed_rec = make_upload_record("up_fail", &failed_staged, "failed");
        failed_rec.staged_file = true;
        failed_rec.error = Some("network down".into());
        store.upload_upsert(&failed_rec);

        let mut completed_rec = make_upload_record("up_done", &video_file, "completed");
        completed_rec.video_id = Some("yt_vid_1".into());
        store.upload_upsert(&completed_rec);

        let mgr2 = UploadManager::new(Arc::clone(&store), authed_yt_client());
        let cleared = mgr2.clear_finished_errors();
        assert_eq!(cleared, 2);
        assert!(!failed_staged.exists());
        assert!(video_file.exists());
        let remaining = mgr2.snapshot();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].id, "up_done");
    }

    #[tokio::test]
    async fn resumable_chunk_upload_retries_transient_error_and_cleans_staged_file() {
        let dir = TempDir::new("upload_resumable_e2e");
        let store = Store::open(dir.path().to_path_buf()).unwrap();
        let staging = store.upload_staging_dir();
        std::fs::create_dir_all(&staging).unwrap();

        let total_size = UPLOAD_CHUNK_BYTES + 1024;
        let payload: Vec<u8> = (0..total_size).map(|i| (i % 251) as u8).collect();
        let staged_file = staging.join("up_video.mp4");
        std::fs::write(&staged_file, &payload).unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let expected_payload = payload.clone();
        let server = tokio::spawn(async move {
            let mut uploaded = vec![0u8; expected_payload.len()];
            let initial_confirmed = 512usize;
            uploaded[..initial_confirmed].copy_from_slice(&expected_payload[..initial_confirmed]);
            let mut confirmed = initial_confirmed;
            let mut injected_503 = false;

            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut raw = Vec::new();
                let mut tmp = [0u8; 8192];
                let header_end = loop {
                    let n = sock.read(&mut tmp).await.unwrap();
                    assert!(n > 0);
                    raw.extend_from_slice(&tmp[..n]);
                    if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        break pos + 4;
                    }
                };
                let headers_str = String::from_utf8_lossy(&raw[..header_end]);
                let mut content_length = 0usize;
                let mut content_range = String::new();
                for line in headers_str.lines() {
                    let lower = line.to_ascii_lowercase();
                    if let Some(v) = lower.strip_prefix("content-length:") {
                        content_length = v.trim().parse().unwrap_or(0);
                    } else if let Some(v) = lower.strip_prefix("content-range:") {
                        content_range = v.trim().to_string();
                    }
                }
                while raw.len() < header_end + content_length {
                    let n = sock.read(&mut tmp).await.unwrap();
                    assert!(n > 0);
                    raw.extend_from_slice(&tmp[..n]);
                }
                let body = &raw[header_end..header_end + content_length];

                if content_range.starts_with("bytes */") {
                    let resp = format!(
                        "HTTP/1.1 308 Resume Incomplete\r\nRange: bytes=0-{}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        confirmed - 1
                    );
                    sock.write_all(resp.as_bytes()).await.unwrap();
                    continue;
                }

                if !injected_503 {
                    injected_503 = true;
                    let resp = "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 4\r\nConnection: close\r\n\r\nbusy";
                    sock.write_all(resp.as_bytes()).await.unwrap();
                    continue;
                }

                let range_part = content_range
                    .strip_prefix("bytes ")
                    .unwrap()
                    .split('/')
                    .next()
                    .unwrap();
                let (s_str, e_str) = range_part.split_once('-').unwrap();
                let start: usize = s_str.parse().unwrap();
                let end: usize = e_str.parse().unwrap();
                assert_eq!(body.len(), end - start + 1);
                uploaded[start..=end].copy_from_slice(body);
                confirmed = end + 1;

                if confirmed >= expected_payload.len() {
                    assert_eq!(uploaded, expected_payload);
                    let json = r#"{"id":"vid_done_999"}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        json.len(),
                        json
                    );
                    sock.write_all(resp.as_bytes()).await.unwrap();
                    break;
                } else {
                    let resp = format!(
                        "HTTP/1.1 308 Resume Incomplete\r\nRange: bytes=0-{}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        confirmed - 1
                    );
                    sock.write_all(resp.as_bytes()).await.unwrap();
                }
            }
        });

        let mut rec = make_upload_record("up_e2e", &staged_file, "paused");
        rec.staged_file = true;
        rec.file_size = total_size as u64;
        rec.uploaded_bytes = 256;
        rec.session_uri = Some(format!("http://{addr}/upload/session/1"));
        store.upload_upsert(&rec);

        let mgr = UploadManager::new(Arc::clone(&store), authed_yt_client());
        assert!(mgr.resume("up_e2e"));

        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let done = loop {
            let snap = mgr.snapshot().into_iter().find(|s| s.id == "up_e2e").unwrap();
            match snap.status {
                UploadStatus::Completed => break snap,
                UploadStatus::Failed | UploadStatus::Cancelled => {
                    panic!("unexpected terminal state: {:?} {:?}", snap.status, snap.error);
                }
                _ => {
                    assert!(tokio::time::Instant::now() < deadline, "timed out at {:?}", snap.status);
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            }
        };

        assert_eq!(done.video_id.as_deref(), Some("vid_done_999"));
        assert_eq!(done.uploaded_bytes, total_size as u64);
        assert!((done.progress - 1.0).abs() < 1e-6);
        assert_eq!(done.speed_bps, 0);
        assert!(!done.staged_file);
        assert!(done.thumbnail_path.is_none());
        assert!(!staged_file.exists());

        let db_rec = store
            .uploads_list()
            .into_iter()
            .find(|r| r.id == "up_e2e")
            .unwrap();
        assert_eq!(db_rec.status, "completed");
        assert_eq!(db_rec.video_id.as_deref(), Some("vid_done_999"));
        assert!(!db_rec.staged_file);
        assert!(db_rec.session_uri.is_none());

        server.await.unwrap();
    }

    #[tokio::test]
    async fn pause_aborts_inflight_upload_preserving_session_and_non_staged_file() {
        let dir = TempDir::new("upload_pause_inflight");
        let store = Store::open(dir.path().to_path_buf()).unwrap();
        let desktop = dir.path().join("desktop");
        std::fs::create_dir_all(&desktop).unwrap();
        let src_file = desktop.join("user_video.mp4");
        let payload = vec![0x5Au8; 4096];
        std::fs::write(&src_file, &payload).unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (chunk_seen_tx, chunk_seen_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let mut chunk_seen_tx = Some(chunk_seen_tx);
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut raw = Vec::new();
                let mut tmp = [0u8; 4096];
                let header_end = loop {
                    let n = sock.read(&mut tmp).await.unwrap();
                    if n == 0 {
                        break raw.len();
                    }
                    raw.extend_from_slice(&tmp[..n]);
                    if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        break pos + 4;
                    }
                };
                let hdrs = String::from_utf8_lossy(&raw[..header_end]);
                if hdrs.contains("bytes */") {
                    let resp = "HTTP/1.1 308 Resume Incomplete\r\nRange: bytes=0-1023\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    sock.write_all(resp.as_bytes()).await.unwrap();
                    continue;
                }
                if let Some(tx) = chunk_seen_tx.take() {
                    let _ = tx.send(());
                }
                tokio::time::sleep(Duration::from_secs(10)).await;
                break;
            }
        });

        let session_uri = format!("http://{addr}/upload/session/pause_me");
        let mut rec = make_upload_record("up_pause", &src_file, "paused");
        rec.staged_file = false;
        rec.file_size = payload.len() as u64;
        rec.uploaded_bytes = 1024;
        rec.session_uri = Some(session_uri.clone());
        store.upload_upsert(&rec);

        let mgr = UploadManager::new(Arc::clone(&store), authed_yt_client());
        assert!(mgr.resume("up_pause"));
        chunk_seen_rx.await.unwrap();

        assert!(mgr.pause("up_pause"));
        let snap = mgr.snapshot().into_iter().find(|s| s.id == "up_pause").unwrap();
        assert_eq!(snap.status, UploadStatus::Paused);
        assert!(snap.can_resume);
        assert_eq!(snap.uploaded_bytes, 1024);

        let persisted = store
            .uploads_list()
            .into_iter()
            .find(|r| r.id == "up_pause")
            .unwrap();
        assert_eq!(persisted.status, "paused");
        assert_eq!(persisted.session_uri.as_deref(), Some(session_uri.as_str()));
        assert_eq!(persisted.uploaded_bytes, 1024);
        assert!(src_file.exists());

        assert!(mgr.remove("up_pause"));
        assert!(src_file.exists());
        server.abort();
    }

    #[tokio::test]
    async fn snapshot_ordering_retry_and_query_already_completed() {
        let dir = TempDir::new("upload_sort_retry");
        let store = Store::open(dir.path().to_path_buf()).unwrap();
        let desktop = dir.path().join("desktop");
        std::fs::create_dir_all(&desktop).unwrap();
        let src_file = desktop.join("clip.mp4");
        std::fs::write(&src_file, b"video-bytes-here").unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut tmp = [0u8; 2048];
            let _ = sock.read(&mut tmp).await.unwrap();
            let json = r#"{"id":"vid_already_done"}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                json.len(),
                json
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
        });

        let mut r_done = make_upload_record("up_done_new", &src_file, "completed");
        r_done.created_at = 500;
        r_done.video_id = Some("v_old".into());
        store.upload_upsert(&r_done);

        let mut r_paused = make_upload_record("up_paused_old", &src_file, "paused");
        r_paused.created_at = 100;
        r_paused.session_uri = Some(format!("http://{addr}/upload/already_done"));
        r_paused.file_size = 16;
        store.upload_upsert(&r_paused);

        let mut r_failed = make_upload_record("up_failed_mid", &src_file, "failed");
        r_failed.created_at = 300;
        r_failed.session_uri = Some("https://expired.example/1".into());
        r_failed.error = Some("temporary failure".into());
        store.upload_upsert(&r_failed);

        let mgr = UploadManager::new(Arc::clone(&store), authed_yt_client());
        let ordered_ids: Vec<String> = mgr.snapshot().into_iter().map(|s| s.id).collect();
        assert_eq!(
            ordered_ids,
            vec!["up_paused_old", "up_done_new", "up_failed_mid"]
        );

        assert!(mgr.resume("up_paused_old"));
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let snap = mgr
                .snapshot()
                .into_iter()
                .find(|s| s.id == "up_paused_old")
                .unwrap();
            if snap.status == UploadStatus::Completed {
                assert_eq!(snap.video_id.as_deref(), Some("vid_already_done"));
                break;
            }
            assert!(tokio::time::Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        server.await.unwrap();

        // Fail retry if OAuth is cleared, then restore OAuth and verify retry resets session_uri
        let mgr_no_auth = UploadManager::new(Arc::clone(&store), YtClient::new(Default::default()).unwrap());
        assert!(!mgr_no_auth.retry("up_failed_mid"));

        let yt_auth = authed_yt_client();
        let mgr_auth = UploadManager::new(Arc::clone(&store), yt_auth);
        assert!(mgr_auth.retry("up_failed_mid"));
        let retried = store
            .uploads_list()
            .into_iter()
            .find(|r| r.id == "up_failed_mid")
            .unwrap();
        assert!(retried.session_uri.is_none());
        assert!(retried.error.is_none());
        assert_eq!(retried.uploaded_bytes, 0);
    }

    #[tokio::test]
    async fn upload_account_isolation_persists_pauses_on_switch_and_blocks_cross_account_resume_retry() {
        let dir = TempDir::new("upload_account_isolation");
        let store = Store::open(dir.path().to_path_buf()).unwrap();
        let desktop = dir.path().join("desktop");
        std::fs::create_dir_all(&desktop).unwrap();
        let src_file = desktop.join("isolated.mp4");
        std::fs::write(&src_file, vec![0x7Au8; 4096]).unwrap();

        let acc_a_sess = yt_core::AuthSession {
            web: Some(yt_core::WebCookieSession {
                user_session_id: Some("uid_a".into()),
                ..Default::default()
            }),
            account: Some(yt_core::AccountInfo {
                name: "Account A".into(),
                email: Some("a@example.com".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let (acc_a, _) = store.account_upsert_and_activate(acc_a_sess, None, false);

        let acc_b_sess = yt_core::AuthSession {
            web: Some(yt_core::WebCookieSession {
                user_session_id: Some("uid_b".into()),
                ..Default::default()
            }),
            account: Some(yt_core::AccountInfo {
                name: "Account B".into(),
                email: Some("b@example.com".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let (acc_b, _) = store.account_upsert_and_activate(acc_b_sess, None, false);
        store.account_switch(&acc_a).unwrap();

        // Slow server to keep an in-flight upload active when switching accounts.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (chunk_seen_tx, chunk_seen_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let mut tx_opt = Some(chunk_seen_tx);
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut raw = Vec::new();
                let mut tmp = [0u8; 4096];
                let header_end = loop {
                    let n = sock.read(&mut tmp).await.unwrap();
                    if n == 0 {
                        break raw.len();
                    }
                    raw.extend_from_slice(&tmp[..n]);
                    if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        break pos + 4;
                    }
                };
                let hdrs = String::from_utf8_lossy(&raw[..header_end]);
                if hdrs.contains("bytes */") {
                    let resp = "HTTP/1.1 308 Resume Incomplete\r\nRange: bytes=0-511\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    sock.write_all(resp.as_bytes()).await.unwrap();
                    continue;
                }
                if let Some(tx) = tx_opt.take() {
                    let _ = tx.send(());
                }
                tokio::time::sleep(Duration::from_secs(10)).await;
                break;
            }
        });

        // 1) Enqueue stamps active account_id and persists it.
        let mgr = UploadManager::new(Arc::clone(&store), authed_yt_client());
        let enqueued = mgr
            .enqueue(UploadRequest {
                file_path: src_file.clone(),
                staged_file: false,
                file_name: "isolated.mp4".into(),
                mime_type: "video/mp4".into(),
                thumbnail_path: None,
                thumbnail_staged: false,
                title: "Account A Upload".into(),
                description: String::new(),
                tags: vec![],
                category_id: "22".into(),
                privacy: StudioPrivacy::Private,
                made_for_kids: false,
                publish_at: None,
            })
            .unwrap();
        assert_eq!(enqueued.account_id, acc_a);
        assert!(mgr.pause(&enqueued.id));
        let persisted_enqueued = store
            .uploads_list()
            .into_iter()
            .find(|r| r.id == enqueued.id)
            .unwrap();
        assert_eq!(persisted_enqueued.account_id, acc_a);

        // 2) Active upload belonging to Account A is paused automatically on switch to Account B.
        let mut active_rec = make_upload_record("up_inflight_a", &src_file, "paused");
        active_rec.account_id = acc_a.clone();
        active_rec.file_size = 4096;
        active_rec.uploaded_bytes = 512;
        active_rec.session_uri = Some(format!("http://{addr}/upload/session/acc_a"));
        store.upload_upsert(&active_rec);

        let mut failed_rec = make_upload_record("up_failed_a", &src_file, "failed");
        failed_rec.account_id = acc_a.clone();
        failed_rec.file_size = 4096;
        store.upload_upsert(&failed_rec);

        let mgr2 = UploadManager::new(Arc::clone(&store), authed_yt_client());
        assert!(mgr2.resume(&active_rec.id));
        chunk_seen_rx.await.unwrap();

        store.account_switch(&acc_b).unwrap();
        mgr2.on_account_changed(Some(&acc_b));

        let snap_after_switch = mgr2
            .snapshot()
            .into_iter()
            .find(|s| s.id == active_rec.id)
            .unwrap();
        assert_eq!(snap_after_switch.status, UploadStatus::Paused);
        assert_eq!(snap_after_switch.account_id, acc_a);
        assert_eq!(
            store
                .uploads_list()
                .into_iter()
                .find(|r| r.id == active_rec.id)
                .unwrap()
                .status,
            "paused"
        );

        // 3) Under Account B, resume & retry for Account A jobs are rejected.
        assert!(!mgr2.resume(&active_rec.id));
        assert_eq!(
            mgr2.resume_checked(&active_rec.id).unwrap_err(),
            "Switch back to the account that started this upload before resuming"
        );
        assert!(!mgr2.retry(&failed_rec.id));
        assert_eq!(
            mgr2.retry_checked(&failed_rec.id).unwrap_err(),
            "Switch back to the account that started this upload before resuming"
        );

        // 4) Switching back to Account A re-enables resume.
        store.account_switch(&acc_a).unwrap();
        mgr2.on_account_changed(Some(&acc_a));
        assert!(mgr2.resume_checked(&active_rec.id).is_ok());
        assert!(mgr2.pause(&active_rec.id));

        server.abort();
    }

    #[test]
    fn duplicate_enqueue_is_rejected_and_standalone_pauses_on_account_switch() {
        let dir = TempDir::new("upload_dup_and_standalone");
        let store = Store::open(dir.path().to_path_buf()).unwrap();
        let src_file = dir.path().join("dup.mp4");
        std::fs::write(&src_file, b"video-bytes-123456").unwrap();

        let mgr = UploadManager::new(Arc::clone(&store), authed_yt_client());
        let first = mgr
            .enqueue(UploadRequest {
                file_path: src_file.clone(),
                staged_file: false,
                file_name: "dup.mp4".into(),
                mime_type: "video/mp4".into(),
                thumbnail_path: None,
                thumbnail_staged: false,
                title: "Standalone".into(),
                description: String::new(),
                tags: vec![],
                category_id: "22".into(),
                privacy: StudioPrivacy::Private,
                made_for_kids: false,
                publish_at: None,
            })
            .unwrap();
        assert_eq!(first.account_id, "");

        let dup_err = mgr
            .enqueue(UploadRequest {
                file_path: src_file.clone(),
                staged_file: false,
                file_name: "dup.mp4".into(),
                mime_type: "video/mp4".into(),
                thumbnail_path: None,
                thumbnail_staged: false,
                title: "Duplicate".into(),
                description: String::new(),
                tags: vec![],
                category_id: "22".into(),
                privacy: StudioPrivacy::Private,
                made_for_kids: false,
                publish_at: None,
            })
            .unwrap_err();
        assert!(dup_err.to_ascii_lowercase().contains("already"));

        mgr.on_account_changed(Some("acc_signed_in"));
        let snap = mgr
            .snapshot()
            .into_iter()
            .find(|s| s.id == first.id)
            .unwrap();
        assert_eq!(snap.status, UploadStatus::Paused);

        let other_acc = mgr
            .enqueue(UploadRequest {
                file_path: src_file,
                staged_file: false,
                file_name: "dup.mp4".into(),
                mime_type: "video/mp4".into(),
                thumbnail_path: None,
                thumbnail_staged: false,
                title: "Other Account".into(),
                description: String::new(),
                tags: vec![],
                category_id: "22".into(),
                privacy: StudioPrivacy::Private,
                made_for_kids: false,
                publish_at: None,
            })
            .unwrap();
        assert_eq!(other_acc.account_id, "acc_signed_in");
        let _ = mgr.cancel(&first.id);
        let _ = mgr.cancel(&other_acc.id);
    }

    #[tokio::test]
    async fn transient_chunk_retry_queries_server_offset_and_advances() {
        let dir = TempDir::new("upload_offset_advance");
        let store = Store::open(dir.path().to_path_buf()).unwrap();
        let total_size = UPLOAD_CHUNK_BYTES + 1024;
        let payload: Vec<u8> = (0..total_size).map(|i| (i % 199) as u8).collect();
        let src_file = dir.path().join("advance.mp4");
        std::fs::write(&src_file, &payload).unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let expected_payload = payload.clone();
        let server = tokio::spawn(async move {
            let mut uploaded = vec![0u8; expected_payload.len()];
            let mut confirmed = 0usize;
            let mut simulated_commit_then_503 = false;
            let mut put_chunks_seen = 0usize;

            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut raw = Vec::new();
                let mut tmp = [0u8; 8192];
                let header_end = loop {
                    let n = sock.read(&mut tmp).await.unwrap();
                    assert!(n > 0);
                    raw.extend_from_slice(&tmp[..n]);
                    if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        break pos + 4;
                    }
                };
                let headers_str = String::from_utf8_lossy(&raw[..header_end]);
                let mut content_length = 0usize;
                let mut content_range = String::new();
                for line in headers_str.lines() {
                    let lower = line.to_ascii_lowercase();
                    if let Some(v) = lower.strip_prefix("content-length:") {
                        content_length = v.trim().parse().unwrap_or(0);
                    } else if let Some(v) = lower.strip_prefix("content-range:") {
                        content_range = v.trim().to_string();
                    }
                }
                while raw.len() < header_end + content_length {
                    let n = sock.read(&mut tmp).await.unwrap();
                    assert!(n > 0);
                    raw.extend_from_slice(&tmp[..n]);
                }
                let body = &raw[header_end..header_end + content_length];

                if content_range.starts_with("bytes */") {
                    let resp = if confirmed == 0 {
                        "HTTP/1.1 308 Resume Incomplete\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                    } else {
                        format!(
                            "HTTP/1.1 308 Resume Incomplete\r\nRange: bytes=0-{}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            confirmed - 1
                        )
                    };
                    sock.write_all(resp.as_bytes()).await.unwrap();
                    continue;
                }

                put_chunks_seen += 1;
                let range_part = content_range
                    .strip_prefix("bytes ")
                    .unwrap()
                    .split('/')
                    .next()
                    .unwrap();
                let (s_str, e_str) = range_part.split_once('-').unwrap();
                let start: usize = s_str.parse().unwrap();
                let end: usize = e_str.parse().unwrap();
                assert_eq!(start, confirmed, "client must not re-PUT already committed chunk");
                uploaded[start..=end].copy_from_slice(body);
                confirmed = end + 1;

                if !simulated_commit_then_503 {
                    simulated_commit_then_503 = true;
                    let resp = "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    sock.write_all(resp.as_bytes()).await.unwrap();
                    continue;
                }

                if confirmed >= expected_payload.len() {
                    assert_eq!(uploaded, expected_payload);
                    assert_eq!(put_chunks_seen, 2);
                    let json = r#"{"id":"vid_advanced_ok"}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}",
                        json.len()
                    );
                    sock.write_all(resp.as_bytes()).await.unwrap();
                    break;
                }
            }
        });

        let mut rec = make_upload_record("up_adv", &src_file, "paused");
        rec.file_size = total_size as u64;
        rec.session_uri = Some(format!("http://{addr}/upload/session/adv"));
        store.upload_upsert(&rec);

        let mgr = UploadManager::new(Arc::clone(&store), authed_yt_client());
        assert!(mgr.resume("up_adv"));

        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let done = loop {
            let snap = mgr.snapshot().into_iter().find(|s| s.id == "up_adv").unwrap();
            match snap.status {
                UploadStatus::Completed => break snap,
                UploadStatus::Failed | UploadStatus::Cancelled => {
                    panic!("unexpected failure: {:?} {:?}", snap.status, snap.error);
                }
                _ => {
                    assert!(tokio::time::Instant::now() < deadline);
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            }
        };
        assert_eq!(done.video_id.as_deref(), Some("vid_advanced_ok"));
        server.await.unwrap();
    }
}
