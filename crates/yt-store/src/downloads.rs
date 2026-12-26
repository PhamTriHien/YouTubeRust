use crate::fmp4_muxer;
use crate::{DownloadRecord, Result, Store, StoreError};
use parking_lot::RwLock;
use reqwest::StatusCode;
use reqwest::header::{CONTENT_LENGTH, CONTENT_RANGE, RANGE, USER_AGENT};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::io::{AsyncWriteExt, BufWriter};
use tokio::sync::{Semaphore, watch};
use tokio::task::JoinSet;
use url::Url;
use yt_core::types::{CaptionTrack, StreamFormat, StreamInfo, VideoItem};
use yt_core::{
    YtClient, fmt_class, is_hdr_codecs, quality_class, stream_user_agent,
};
use futures_util::StreamExt;

const MAX_CONCURRENT_JOBS: usize = 3;
const MAX_CONCURRENT_SEGMENTS: usize = 4;
const MAX_RETRIES: u32 = 4;
const TRANSIENT_BACKOFF_MS: [u64; 4] = [600, 1500, 3000, 5000];
const MAX_URL_REFRESHES: usize = 2;
const FIRST_CHUNK_BYTES: u64 = 1 << 20;
const RANGE_CHUNK_BYTES: u64 = 8 << 20;
const MAX_STALLS: usize = 5;
const FILE_WRITE_BUFFER_BYTES: usize = 256 * 1024;
const SEGMENT_WRITE_BUFFER_BYTES: usize = 64 * 1024;
const PROGRESS_UPDATE_BYTES: u64 = 256 * 1024;
const PROGRESS_UPDATE_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DownloadStatus {
    Queued,
    Downloading,
    Paused,
    Finalizing,
    Completed,
    Cancelled,
    Failed,
}

impl DownloadStatus {
    fn as_db_str(&self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Downloading => "downloading",
            Self::Paused => "paused",
            Self::Finalizing => "finalizing",
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
            Self::Failed => "failed",
        }
    }

    fn from_db_str(s: &str) -> Self {
        match s {
            "queued" => Self::Queued,
            "downloading" => Self::Downloading,
            "paused" => Self::Paused,
            "finalizing" => Self::Finalizing,
            "completed" => Self::Completed,
            "cancelled" => Self::Cancelled,
            _ => Self::Failed,
        }
    }

    fn is_active(&self) -> bool {
        matches!(self, Self::Queued | Self::Downloading | Self::Finalizing)
    }
}

#[derive(Clone, Debug)]
pub struct DownloadRequest {
    pub video: VideoItem,
    pub audio_only: bool,
    pub max_height: u32,
    pub audio_lang: Option<String>,
    pub codec_pref: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct DownloadJobSnapshot {
    pub id: String,
    pub video: VideoItem,
    pub mode: String,
    pub quality_label: String,
    pub status: DownloadStatus,
    pub progress: f32,
    pub downloaded_bytes: u64,
    pub total_segments: usize,
    pub completed_segments: usize,
    pub path: Option<String>,
    pub is_hls_bundle: bool,
    pub error: Option<String>,
    #[serde(default)]
    pub subtitle_path: Option<String>,
    #[serde(default)]
    pub subtitle_lang: Option<String>,
}

struct JobEntry {
    snapshot: DownloadJobSnapshot,
    cancel: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    abort_handle: Option<tokio::task::AbortHandle>,
    created_at: i64,
    audio_lang: Option<String>,
    request: Option<DownloadRequest>,
}

impl JobEntry {
    fn to_record(&self) -> DownloadRecord {
        DownloadRecord {
            id: self.snapshot.id.clone(),
            video: self.snapshot.video.clone(),
            mode: self.snapshot.mode.clone(),
            quality_label: self.snapshot.quality_label.clone(),
            path: self.snapshot.path.clone().unwrap_or_default(),
            is_hls_bundle: self.snapshot.is_hls_bundle,
            size_bytes: self.snapshot.downloaded_bytes,
            status: self.snapshot.status.as_db_str().to_string(),
            error: self.snapshot.error.clone(),
            created_at: self.created_at,
            subtitle_path: self.snapshot.subtitle_path.clone(),
            subtitle_lang: self.snapshot.subtitle_lang.clone(),
            audio_lang: self.audio_lang.clone(),
        }
    }
}

pub struct DownloadManager {
    store: Arc<Store>,
    yt: YtClient,
    sem: Arc<Semaphore>,
    jobs: Arc<RwLock<HashMap<String, JobEntry>>>,
    rev_tx: watch::Sender<u64>,
    self_ref: Weak<Self>,
}

impl DownloadManager {
    pub fn new(store: Arc<Store>, yt: YtClient) -> Arc<Self> {
        let mut map = HashMap::new();
        let mut keep_part_names = HashSet::new();
        let downloads_dir = store.downloads_dir();
        for rec in store.downloads_list() {
            let parsed = DownloadStatus::from_db_str(&rec.status);
            let stem = job_stem_from_record(&rec);
            let part_name = format!("{stem}.part");
            let v_part_name = format!("{stem}.v.part");
            let a_part_name = format!("{stem}.a.part");
            let part_meta_name = format!("{stem}.part.meta");
            let v_part_meta_name = format!("{stem}.v.part.meta");
            let a_part_meta_name = format!("{stem}.a.part.meta");
            let part_path = downloads_dir.join(&part_name);
            let v_part_path = downloads_dir.join(&v_part_name);
            let a_part_path = downloads_dir.join(&a_part_name);
            let part_exists = part_path.exists() || v_part_path.exists() || a_part_path.exists();

            let (status, error, downloaded_bytes, needs_upsert) =
                if parsed.is_active() && part_exists {
                    if part_path.exists() {
                        keep_part_names.insert(part_name);
                        keep_part_names.insert(part_meta_name);
                    }
                    if v_part_path.exists() {
                        keep_part_names.insert(v_part_name);
                        keep_part_names.insert(v_part_meta_name);
                    }
                    if a_part_path.exists() {
                        keep_part_names.insert(a_part_name);
                        keep_part_names.insert(a_part_meta_name);
                    }
                    let bytes = if rec.size_bytes > 0 {
                        rec.size_bytes
                    } else {
                        path_size_sync(&part_path)
                            + path_size_sync(&v_part_path)
                            + path_size_sync(&a_part_path)
                    };
                    (DownloadStatus::Paused, None, bytes, true)
                } else if parsed == DownloadStatus::Paused {
                    if part_path.exists() {
                        keep_part_names.insert(part_name);
                        keep_part_names.insert(part_meta_name);
                    }
                    if v_part_path.exists() {
                        keep_part_names.insert(v_part_name);
                        keep_part_names.insert(v_part_meta_name);
                    }
                    if a_part_path.exists() {
                        keep_part_names.insert(a_part_name);
                        keep_part_names.insert(a_part_meta_name);
                    }
                    (
                        DownloadStatus::Paused,
                        rec.error.clone(),
                        rec.size_bytes,
                        false,
                    )
                } else if parsed.is_active() {
                    (
                        DownloadStatus::Failed,
                        Some("interrupted".to_string()),
                        rec.size_bytes,
                        true,
                    )
                } else {
                    (parsed, rec.error.clone(), rec.size_bytes, false)
                };

            let path = if status == DownloadStatus::Completed && !rec.path.is_empty() {
                Some(rec.path.clone())
            } else {
                None
            };
            let (subtitle_path, subtitle_lang) = if status == DownloadStatus::Completed {
                (
                    rec.subtitle_path.filter(|p| !p.is_empty()),
                    rec.subtitle_lang.filter(|l| !l.is_empty()),
                )
            } else {
                (None, None)
            };
            let progress = if status == DownloadStatus::Completed {
                1.0
            } else {
                0.0
            };
            let entry = JobEntry {
                snapshot: DownloadJobSnapshot {
                    id: rec.id.clone(),
                    video: rec.video,
                    mode: rec.mode,
                    quality_label: rec.quality_label,
                    status,
                    progress,
                    downloaded_bytes,
                    total_segments: 0,
                    completed_segments: 0,
                    path,
                    is_hls_bundle: rec.is_hls_bundle,
                    error,
                    subtitle_path,
                    subtitle_lang,
                },
                cancel: Arc::new(AtomicBool::new(false)),
                paused: Arc::new(AtomicBool::new(false)),
                abort_handle: None,
                created_at: rec.created_at,
                audio_lang: rec.audio_lang.clone(),
                request: None,
            };
            if needs_upsert {
                store.download_upsert(&entry.to_record());
            }
            map.insert(rec.id, entry);
        }

        cleanup_orphaned_download_temps(&downloads_dir, &keep_part_names);

        let (rev_tx, _) = watch::channel(0u64);
        Arc::new_cyclic(|weak| Self {
            store,
            yt,
            sem: Arc::new(Semaphore::new(MAX_CONCURRENT_JOBS)),
            jobs: Arc::new(RwLock::new(map)),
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

    pub fn enqueue(self: &Arc<Self>, req: DownloadRequest) -> bool {
        let id = if req.audio_only {
            format!("{}:audio", req.video.id)
        } else {
            format!("{}:{}p", req.video.id, req.max_height)
        };
        let mode = if req.audio_only {
            "audio".to_string()
        } else {
            "video".to_string()
        };
        let quality_label = if req.audio_only {
            "Audio".to_string()
        } else if req.max_height == 0 {
            "Best".to_string()
        } else {
            format!("{}p", req.max_height)
        };

        let cancel = Arc::new(AtomicBool::new(false));
        let paused = Arc::new(AtomicBool::new(false));
        let created_at = yt_core::json::now_unix();
        enum EnqueueAction {
            Skip,
            ResumeExisting,
            StartFresh(Box<DownloadRecord>, Option<String>),
        }
        let action = {
            let mut jobs = self.jobs.write();
            if let Some(existing) = jobs.get_mut(&id) {
                if existing.snapshot.status.is_active()
                    || (existing.snapshot.status == DownloadStatus::Completed
                        && existing
                            .snapshot
                            .path
                            .as_deref()
                            .is_some_and(|p| !p.is_empty() && Path::new(p).exists()))
                {
                    EnqueueAction::Skip
                } else if existing.snapshot.status == DownloadStatus::Paused {
                    existing.audio_lang = req.audio_lang.clone();
                    existing.request = Some(req.clone());
                    EnqueueAction::ResumeExisting
                } else {
                    let stale_stem = job_stem_from_snapshot(&existing.snapshot);
                    let entry = JobEntry {
                        snapshot: DownloadJobSnapshot {
                            id: id.clone(),
                            video: req.video.clone(),
                            mode,
                            quality_label,
                            status: DownloadStatus::Queued,
                            progress: 0.0,
                            downloaded_bytes: 0,
                            total_segments: 0,
                            completed_segments: 0,
                            path: None,
                            is_hls_bundle: false,
                            error: None,
                            subtitle_path: None,
                            subtitle_lang: None,
                        },
                        cancel: Arc::clone(&cancel),
                        paused: Arc::clone(&paused),
                        abort_handle: None,
                        created_at,
                        audio_lang: req.audio_lang.clone(),
                        request: Some(req.clone()),
                    };
                    let rec = entry.to_record();
                    jobs.insert(id.clone(), entry);
                    EnqueueAction::StartFresh(Box::new(rec), Some(stale_stem))
                }
            } else {
                let entry = JobEntry {
                    snapshot: DownloadJobSnapshot {
                        id: id.clone(),
                        video: req.video.clone(),
                        mode,
                        quality_label,
                        status: DownloadStatus::Queued,
                        progress: 0.0,
                        downloaded_bytes: 0,
                        total_segments: 0,
                        completed_segments: 0,
                        path: None,
                        is_hls_bundle: false,
                        error: None,
                        subtitle_path: None,
                        subtitle_lang: None,
                    },
                    cancel: Arc::clone(&cancel),
                    paused: Arc::clone(&paused),
                    abort_handle: None,
                    created_at,
                    audio_lang: req.audio_lang.clone(),
                    request: Some(req.clone()),
                };
                let rec = entry.to_record();
                jobs.insert(id.clone(), entry);
                EnqueueAction::StartFresh(Box::new(rec), None)
            }
        };

        match action {
            EnqueueAction::Skip => false,
            EnqueueAction::ResumeExisting => self.resume(&id),
            EnqueueAction::StartFresh(initial_rec, stale_stem) => {
                if let Some(stem) = stale_stem {
                    remove_part_artifact(&self.store.downloads_dir(), &stem);
                }
                self.bump_rev();
                self.store.download_upsert(&initial_rec);
                self.spawn_worker(id, req, cancel, paused);
                true
            }
        }
    }

    pub fn pause(&self, id: &str) -> bool {
        let paused_records = {
            let mut jobs = self.jobs.write();
            let target_ids: Vec<String> = if jobs.contains_key(id) {
                vec![id.to_string()]
            } else {
                jobs.iter()
                    .filter(|(_, e)| {
                        e.snapshot.video.id == id
                            && matches!(
                                e.snapshot.status,
                                DownloadStatus::Queued | DownloadStatus::Downloading
                            )
                    })
                    .map(|(k, _)| k.clone())
                    .collect()
            };

            let mut records = Vec::new();
            for jid in target_ids {
                if let Some(entry) = jobs.get_mut(&jid)
                    && matches!(
                        entry.snapshot.status,
                        DownloadStatus::Queued | DownloadStatus::Downloading
                    )
                {
                    entry.paused.store(true, Ordering::SeqCst);
                    entry.cancel.store(true, Ordering::SeqCst);
                    entry.cancel = Arc::new(AtomicBool::new(false));
                    if let Some(handle) = entry.abort_handle.take() {
                        handle.abort();
                    }
                    entry.snapshot.status = DownloadStatus::Paused;
                    entry.snapshot.error = None;
                    records.push(entry.to_record());
                }
            }
            records
        };

        if paused_records.is_empty() {
            return false;
        }
        self.bump_rev();
        for rec in &paused_records {
            self.store.download_upsert(rec);
        }
        true
    }

    pub fn resume(&self, id: &str) -> bool {
        struct PreparedResume {
            job_id: String,
            rec: DownloadRecord,
            req: DownloadRequest,
            cancel: Arc<AtomicBool>,
            paused: Arc<AtomicBool>,
        }

        let settings = self.store.settings_snapshot();
        let prepared: Vec<PreparedResume> = {
            let mut jobs = self.jobs.write();
            let target_ids: Vec<String> = if jobs.contains_key(id) {
                vec![id.to_string()]
            } else {
                let paused_matches: Vec<String> = jobs
                    .iter()
                    .filter(|(_, e)| {
                        e.snapshot.video.id == id && e.snapshot.status == DownloadStatus::Paused
                    })
                    .map(|(k, _)| k.clone())
                    .collect();
                if !paused_matches.is_empty() {
                    paused_matches
                } else {
                    jobs.iter()
                        .filter(|(_, e)| {
                            e.snapshot.video.id == id
                                && matches!(
                                    e.snapshot.status,
                                    DownloadStatus::Failed | DownloadStatus::Cancelled
                                )
                        })
                        .map(|(k, _)| k.clone())
                        .collect()
                }
            };

            let mut out = Vec::new();
            for jid in target_ids {
                if let Some(entry) = jobs.get_mut(&jid)
                    && matches!(
                        entry.snapshot.status,
                        DownloadStatus::Paused
                            | DownloadStatus::Failed
                            | DownloadStatus::Cancelled
                    )
                {
                    let was_paused = entry.snapshot.status == DownloadStatus::Paused;
                    entry.cancel.store(true, Ordering::SeqCst);
                    let cancel = Arc::new(AtomicBool::new(false));
                    let paused = Arc::new(AtomicBool::new(false));
                    entry.cancel = Arc::clone(&cancel);
                    entry.paused = Arc::clone(&paused);
                    entry.abort_handle = None;
                    entry.snapshot.status = DownloadStatus::Queued;
                    entry.snapshot.error = None;
                    if !was_paused {
                        entry.snapshot.progress = 0.0;
                        entry.snapshot.downloaded_bytes = 0;
                        entry.snapshot.total_segments = 0;
                        entry.snapshot.completed_segments = 0;
                        entry.snapshot.path = None;
                        entry.snapshot.is_hls_bundle = false;
                        entry.snapshot.subtitle_path = None;
                        entry.snapshot.subtitle_lang = None;
                    }
                    let rec = entry.to_record();
                    let req = entry
                        .request
                        .clone()
                        .unwrap_or_else(|| request_from_record(&rec, &settings));
                    entry.audio_lang = req.audio_lang.clone();
                    entry.request = Some(req.clone());
                    let rec = entry.to_record();
                    out.push(PreparedResume {
                        job_id: jid,
                        rec,
                        req,
                        cancel,
                        paused,
                    });
                }
            }
            out
        };

        if !prepared.is_empty() {
            self.bump_rev();
            for item in prepared {
                self.store.download_upsert(&item.rec);
                self.spawn_worker(item.job_id, item.req, item.cancel, item.paused);
            }
            return true;
        }

        let db_matches: Vec<DownloadRecord> = self
            .store
            .downloads_list()
            .into_iter()
            .filter(|r| {
                (r.id == id || r.video.id == id)
                    && matches!(
                        DownloadStatus::from_db_str(&r.status),
                        DownloadStatus::Paused
                            | DownloadStatus::Failed
                            | DownloadStatus::Cancelled
                    )
            })
            .collect();
        if db_matches.is_empty() {
            return false;
        }

        let mut spawned = Vec::new();
        {
            let mut jobs = self.jobs.write();
            for db_rec in db_matches {
                if let Some(existing) = jobs.get(&db_rec.id)
                    && existing.snapshot.status.is_active()
                {
                    continue;
                }
                let parsed = DownloadStatus::from_db_str(&db_rec.status);
                let was_paused = parsed == DownloadStatus::Paused;
                let req = request_from_record(&db_rec, &settings);
                let cancel = Arc::new(AtomicBool::new(false));
                let paused = Arc::new(AtomicBool::new(false));
                let entry = JobEntry {
                    snapshot: DownloadJobSnapshot {
                        id: db_rec.id.clone(),
                        video: db_rec.video.clone(),
                        mode: db_rec.mode.clone(),
                        quality_label: db_rec.quality_label.clone(),
                        status: DownloadStatus::Queued,
                        progress: 0.0,
                        downloaded_bytes: if was_paused { db_rec.size_bytes } else { 0 },
                        total_segments: 0,
                        completed_segments: 0,
                        path: None,
                        is_hls_bundle: if was_paused {
                            db_rec.is_hls_bundle
                        } else {
                            false
                        },
                        error: None,
                        subtitle_path: None,
                        subtitle_lang: None,
                    },
                    cancel: Arc::clone(&cancel),
                    paused: Arc::clone(&paused),
                    abort_handle: None,
                    created_at: db_rec.created_at,
                    audio_lang: req.audio_lang.clone(),
                    request: Some(req.clone()),
                };
                let rec = entry.to_record();
                let jid = db_rec.id.clone();
                jobs.insert(jid.clone(), entry);
                spawned.push(PreparedResume {
                    job_id: jid,
                    rec,
                    req,
                    cancel,
                    paused,
                });
            }
        }

        if spawned.is_empty() {
            return false;
        }
        self.bump_rev();
        for item in spawned {
            self.store.download_upsert(&item.rec);
            self.spawn_worker(item.job_id, item.req, item.cancel, item.paused);
        }
        true
    }

    pub fn retry(&self, job_id: &str) -> bool {
        let settings = self.store.settings_snapshot();
        let prepared = {
            let mut jobs = self.jobs.write();
            if let Some(entry) = jobs.get_mut(job_id) {
                if !matches!(
                    entry.snapshot.status,
                    DownloadStatus::Failed | DownloadStatus::Cancelled
                ) {
                    return false;
                }
                let cancel = Arc::new(AtomicBool::new(false));
                let paused = Arc::new(AtomicBool::new(false));
                entry.cancel.store(true, Ordering::SeqCst);
                entry.cancel = Arc::clone(&cancel);
                entry.paused = Arc::clone(&paused);
                entry.abort_handle = None;
                entry.snapshot.status = DownloadStatus::Queued;
                entry.snapshot.progress = 0.0;
                entry.snapshot.downloaded_bytes = 0;
                entry.snapshot.total_segments = 0;
                entry.snapshot.completed_segments = 0;
                entry.snapshot.path = None;
                entry.snapshot.is_hls_bundle = false;
                entry.snapshot.error = None;
                entry.snapshot.subtitle_path = None;
                entry.snapshot.subtitle_lang = None;
                let rec = entry.to_record();
                let req = entry
                    .request
                    .clone()
                    .unwrap_or_else(|| request_from_record(&rec, &settings));
                entry.audio_lang = req.audio_lang.clone();
                entry.request = Some(req.clone());
                let rec = entry.to_record();
                Some((rec, req, cancel, paused))
            } else {
                None
            }
        };

        let (rec, req, cancel, paused) = match prepared {
            Some(v) => v,
            None => {
                let Some(db_rec) = self
                    .store
                    .downloads_list()
                    .into_iter()
                    .find(|r| r.id == job_id)
                else {
                    return false;
                };
                if !matches!(
                    DownloadStatus::from_db_str(&db_rec.status),
                    DownloadStatus::Failed | DownloadStatus::Cancelled
                ) {
                    return false;
                }
                let req = request_from_record(&db_rec, &settings);
                let cancel = Arc::new(AtomicBool::new(false));
                let paused = Arc::new(AtomicBool::new(false));
                let mut jobs = self.jobs.write();
                if let Some(existing) = jobs.get(job_id)
                    && existing.snapshot.status.is_active()
                {
                    return false;
                }
                let entry = JobEntry {
                    snapshot: DownloadJobSnapshot {
                        id: db_rec.id.clone(),
                        video: db_rec.video.clone(),
                        mode: db_rec.mode.clone(),
                        quality_label: db_rec.quality_label.clone(),
                        status: DownloadStatus::Queued,
                        progress: 0.0,
                        downloaded_bytes: 0,
                        total_segments: 0,
                        completed_segments: 0,
                        path: None,
                        is_hls_bundle: false,
                        error: None,
                        subtitle_path: None,
                        subtitle_lang: None,
                    },
                    cancel: Arc::clone(&cancel),
                    paused: Arc::clone(&paused),
                    abort_handle: None,
                    created_at: db_rec.created_at,
                    audio_lang: req.audio_lang.clone(),
                    request: Some(req.clone()),
                };
                let rec = entry.to_record();
                jobs.insert(job_id.to_string(), entry);
                (rec, req, cancel, paused)
            }
        };

        self.yt.invalidate_stream(&req.video.id);
        self.bump_rev();
        self.store.download_upsert(&rec);
        self.spawn_worker(job_id.to_string(), req, cancel, paused);
        true
    }

    pub fn clear_finished_errors(&self) -> usize {
        let mut removed_ids = Vec::new();
        let mut active_part_names = HashSet::new();
        {
            let mut jobs = self.jobs.write();
            for (id, entry) in jobs.iter() {
                if matches!(
                    entry.snapshot.status,
                    DownloadStatus::Failed | DownloadStatus::Cancelled
                ) {
                    removed_ids.push(id.clone());
                } else if entry.snapshot.status.is_active()
                    || entry.snapshot.status == DownloadStatus::Paused
                {
                    let stem = job_stem_from_snapshot(&entry.snapshot);
                    active_part_names.insert(format!("{stem}.part"));
                    active_part_names.insert(format!("{stem}.v.part"));
                    active_part_names.insert(format!("{stem}.a.part"));
                    active_part_names.insert(format!("{stem}.part.meta"));
                    active_part_names.insert(format!("{stem}.v.part.meta"));
                    active_part_names.insert(format!("{stem}.a.part.meta"));
                    active_part_names.insert(format!("tmp_{stem}_mux.part"));
                    active_part_names.insert(format!("tmp_{stem}_audio.part"));
                    active_part_names.insert(format!("tmp_{stem}_dash.part"));
                }
            }
            for id in &removed_ids {
                jobs.remove(id);
            }
        }

        if !removed_ids.is_empty() {
            self.bump_rev();
        }
        let mut total_removed = removed_ids.len();
        let removed_set: HashSet<String> = removed_ids.iter().cloned().collect();
        for id in &removed_ids {
            self.store.download_remove(id);
        }

        for rec in self.store.downloads_list() {
            if !removed_set.contains(&rec.id)
                && matches!(
                    DownloadStatus::from_db_str(&rec.status),
                    DownloadStatus::Failed | DownloadStatus::Cancelled
                )
            {
                self.store.download_remove(&rec.id);
                total_removed += 1;
            }
        }

        let downloads_dir = self.store.downloads_dir();
        if downloads_dir.is_dir()
            && let Ok(rd) = std::fs::read_dir(&downloads_dir)
        {
            for entry in rd.filter_map(std::result::Result::ok) {
                let name = entry.file_name();
                let name_str = name.to_string_lossy();
                let is_part = (name_str.ends_with(".part") || name_str.ends_with(".part.meta"))
                    && !active_part_names.contains(name_str.as_ref());
                let is_tmp = name_str.starts_with("tmp_") && active_part_names.is_empty();
                if !is_part && !is_tmp {
                    continue;
                }
                let path = entry.path();
                if path.is_dir() {
                    let _ = std::fs::remove_dir_all(&path);
                } else {
                    let _ = std::fs::remove_file(&path);
                }
            }
        }

        total_removed
    }

    fn spawn_worker(
        &self,
        job_id: String,
        req: DownloadRequest,
        cancel: Arc<AtomicBool>,
        paused: Arc<AtomicBool>,
    ) {
        let Some(mgr) = self.self_ref.upgrade() else {
            return;
        };
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let job_id_spawn = job_id.clone();
            let cancel_spawn = Arc::clone(&cancel);
            let join = handle.spawn(async move {
                mgr.run_job(job_id_spawn, req, cancel_spawn, paused).await;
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

    pub fn cancel(&self, id: &str) {
        let (maybe_rec, part_stem) = {
            let mut jobs = self.jobs.write();
            if let Some(entry) = jobs.get_mut(id) {
                entry.cancel.store(true, Ordering::SeqCst);
                if entry.snapshot.status.is_active()
                    || entry.snapshot.status == DownloadStatus::Paused
                {
                    if let Some(handle) = entry.abort_handle.take() {
                        handle.abort();
                    }
                    entry.snapshot.status = DownloadStatus::Cancelled;
                    entry.snapshot.error = None;
                    let stem = job_stem_from_snapshot(&entry.snapshot);
                    (Some(entry.to_record()), Some(stem))
                } else {
                    (None, None)
                }
            } else {
                (None, None)
            }
        };
        if let Some(stem) = part_stem {
            remove_part_artifact(&self.store.downloads_dir(), &stem);
        }
        if let Some(rec) = maybe_rec {
            self.bump_rev();
            self.store.download_upsert(&rec);
        }
    }

    pub fn remove(&self, id: &str) {
        let removed = self.jobs.write().remove(id);
        if let Some(mut entry) = removed {
            self.bump_rev();
            entry.cancel.store(true, Ordering::SeqCst);
            if let Some(handle) = entry.abort_handle.take() {
                handle.abort();
            }
            if entry.snapshot.status != DownloadStatus::Completed {
                remove_part_artifact(
                    &self.store.downloads_dir(),
                    &job_stem_from_snapshot(&entry.snapshot),
                );
            }
        }
        self.store.download_remove(id);
    }

    pub fn snapshot(&self) -> Vec<DownloadJobSnapshot> {
        let jobs = self.jobs.read();
        let mut entries: Vec<&JobEntry> = jobs.values().collect();
        entries.sort_by(|a, b| {
            let a_active = a.snapshot.status.is_active();
            let b_active = b.snapshot.status.is_active();
            b_active
                .cmp(&a_active)
                .then_with(|| b.created_at.cmp(&a.created_at))
                .then_with(|| a.snapshot.id.cmp(&b.snapshot.id))
        });
        entries.into_iter().map(|e| e.snapshot.clone()).collect()
    }

    fn update_job(&self, id: &str, cancel: &Arc<AtomicBool>, f: impl FnOnce(&mut DownloadJobSnapshot)) {
        let updated = {
            let mut jobs = self.jobs.write();
            if let Some(entry) = jobs.get_mut(id)
                && Arc::ptr_eq(&entry.cancel, cancel)
            {
                f(&mut entry.snapshot);
                true
            } else {
                false
            }
        };
        if updated {
            self.bump_rev();
        }
    }

    fn finish_job(
        &self,
        id: &str,
        cancel: &Arc<AtomicBool>,
        f: impl FnOnce(&mut DownloadJobSnapshot),
    ) {
        let maybe_rec = {
            let mut jobs = self.jobs.write();
            if let Some(entry) = jobs.get_mut(id)
                && Arc::ptr_eq(&entry.cancel, cancel)
            {
                f(&mut entry.snapshot);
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
            self.store.download_upsert(&rec);
        }
    }

    async fn run_job(
        &self,
        id: String,
        req: DownloadRequest,
        cancel: Arc<AtomicBool>,
        paused: Arc<AtomicBool>,
    ) {
        let Ok(_permit) = self.sem.acquire().await else {
            return;
        };
        if paused.load(Ordering::SeqCst) {
            return;
        }
        if cancel.load(Ordering::SeqCst) {
            self.finish_job(&id, &cancel, |s| {
                s.status = DownloadStatus::Cancelled;
                s.error = None;
            });
            return;
        }

        self.finish_job(&id, &cancel, |s| {
            s.status = DownloadStatus::Downloading;
            s.error = None;
        });

        let outcome = self.execute_download(&id, &req, &cancel, &paused).await;
        if paused.load(Ordering::SeqCst) {
            return;
        }
        if cancel.load(Ordering::SeqCst) {
            if let Ok(done) = outcome {
                let downloads_dir = self.store.downloads_dir();
                if done.path.starts_with(&downloads_dir) {
                    if done.path.is_dir() {
                        let _ = tokio::fs::remove_dir_all(&done.path).await;
                    } else {
                        let _ = tokio::fs::remove_file(&done.path).await;
                    }
                }
                if let Some(sub) = done.subtitle_path.as_deref().filter(|p| !p.is_empty()) {
                    let sub_p = Path::new(sub);
                    if sub_p.starts_with(&downloads_dir) {
                        let _ = tokio::fs::remove_file(sub_p).await;
                    }
                }
            }
            self.finish_job(&id, &cancel, |s| {
                s.status = DownloadStatus::Cancelled;
                s.error = None;
            });
            return;
        }
        match outcome {
            Ok(done) => {
                self.finish_job(&id, &cancel, |s| {
                    s.status = DownloadStatus::Completed;
                    s.progress = 1.0;
                    s.downloaded_bytes = done.size_bytes;
                    s.path = Some(done.path.to_string_lossy().into_owned());
                    s.is_hls_bundle = done.is_hls_bundle;
                    if let Some(label) = done.quality_label {
                        s.quality_label = label;
                    }
                    s.subtitle_path = done.subtitle_path;
                    s.subtitle_lang = done.subtitle_lang;
                    s.error = None;
                });
            }
            Err(err) => {
                let msg = err.to_string();
                self.finish_job(&id, &cancel, |s| {
                    s.status = DownloadStatus::Failed;
                    s.error = Some(msg);
                });
            }
        }
    }

    async fn execute_download(
        &self,
        id: &str,
        req: &DownloadRequest,
        cancel: &Arc<AtomicBool>,
        paused: &Arc<AtomicBool>,
    ) -> Result<CompletedArtifact> {
        let downloads_dir = self.store.downloads_dir();
        tokio::fs::create_dir_all(&downloads_dir).await?;

        if paused.load(Ordering::SeqCst) {
            return Err(paused_err());
        }
        if cancel.load(Ordering::SeqCst) {
            return Err(cancelled_err());
        }

        let info = self
            .yt
            .get_streams(&req.video.id)
            .await
            .map_err(|e| io_other(e.to_string()))?;

        if paused.load(Ordering::SeqCst) {
            return Err(paused_err());
        }
        if cancel.load(Ordering::SeqCst) {
            return Err(cancelled_err());
        }

        check_stream_downloadable(&info)?;

        let tag = if req.audio_only {
            "audio".to_string()
        } else if req.max_height == 0 {
            "best".to_string()
        } else {
            format!("{}p", req.max_height)
        };
        let title = if req.video.title.trim().is_empty() {
            if !info.title.trim().is_empty() {
                let resolved_title = info.title.clone();
                let rec_to_save = {
                    let mut jobs = self.jobs.write();
                    if let Some(entry) = jobs.get_mut(id)
                        && Arc::ptr_eq(&entry.cancel, cancel)
                    {
                        entry.snapshot.video.title = resolved_title.clone();
                        if let Some(ref mut r) = entry.request {
                            r.video.title = resolved_title;
                        }
                        Some(entry.to_record())
                    } else {
                        None
                    }
                };
                if let Some(rec) = rec_to_save {
                    self.bump_rev();
                    self.store.download_upsert(&rec);
                }
            }
            &info.title
        } else {
            &req.video.title
        };
        let stem = sanitize_stem(title, &req.video.id, &tag);
        let http = self.yt.stream_http_clients().default_client();
        let duration_secs = (info.length_secs > 0)
            .then_some(info.length_secs)
            .or_else(|| req.video.duration_secs.filter(|&d| d > 0));

        let mut info = info;
        if req.audio_only {
            let mut hls_err: Option<StoreError> = None;
            let mut hls_refreshes = 0usize;
            while let Some(hls_url) = info.hls_url.clone() {
                match self
                    .download_hls_audio(
                        id,
                        &hls_url,
                        req,
                        &downloads_dir,
                        &stem,
                        duration_secs,
                        &http,
                        cancel,
                        paused,
                    )
                    .await
                {
                    Ok(artifact) => return Ok(artifact),
                    Err(err) => {
                        if paused.load(Ordering::SeqCst) {
                            return Err(paused_err());
                        }
                        if cancel.load(Ordering::SeqCst) {
                            return Err(cancelled_err());
                        }
                        if is_url_expired_error(&err) && hls_refreshes < MAX_URL_REFRESHES {
                            hls_refreshes += 1;
                            tracing::info!(
                                job_id = id,
                                refresh = hls_refreshes,
                                error = %err,
                                "HLS audio stream URL expired mid-download, refreshing"
                            );
                            match self
                                .refresh_stream_info(&req.video.id, false, cancel, paused)
                                .await
                            {
                                Ok(fresh) => {
                                    info = fresh;
                                    continue;
                                }
                                Err(refresh_err) => {
                                    hls_err = Some(refresh_err);
                                    break;
                                }
                            }
                        }
                        let part_dir = downloads_dir.join(format!("{stem}.part"));
                        if part_dir.is_dir() {
                            let _ = tokio::fs::remove_dir_all(&part_dir).await;
                        }
                        tracing::warn!(
                            job_id = id,
                            error = %err,
                            "HLS audio download failed, falling back to direct download"
                        );
                        hls_err = Some(err);
                        break;
                    }
                }
            }
            let (direct_info, from_vr) = if has_direct_audio_formats(&info) {
                (std::borrow::Cow::Borrowed(&info), false)
            } else {
                match self.yt.android_vr_streams(&req.video.id).await {
                    Ok(vr_info) if has_direct_audio_formats(&vr_info) => {
                        (std::borrow::Cow::Owned(vr_info), true)
                    }
                    Ok(_) => {
                        return Err(hls_err.unwrap_or_else(|| {
                            io_other("no downloadable direct audio stream available")
                        }));
                    }
                    Err(vr_err) => {
                        return Err(hls_err.unwrap_or_else(|| io_other(vr_err.to_string())));
                    }
                }
            };
            return self
                .download_direct_audio(
                    id,
                    direct_info.as_ref(),
                    from_vr,
                    req,
                    &downloads_dir,
                    &stem,
                    &http,
                    cancel,
                    paused,
                )
                .await;
        }

        let mut hls_video_err: Option<StoreError> = None;
        let mut hls_was_non_fmp4 = false;
        let mut artifact = if info.hls_url.is_some() {
            match self
                .download_hls_video_with_refresh(
                    id,
                    &mut info,
                    req,
                    &downloads_dir,
                    &stem,
                    duration_secs,
                    &http,
                    cancel,
                    paused,
                    true,
                )
                .await
            {
                Ok(Some(artifact)) => Some(artifact),
                Ok(None) => {
                    hls_was_non_fmp4 = true;
                    None
                }
                Err(hls_err) => {
                    if paused.load(Ordering::SeqCst) {
                        return Err(paused_err());
                    }
                    if cancel.load(Ordering::SeqCst) {
                        return Err(cancelled_err());
                    }
                    let part_dir = downloads_dir.join(format!("{stem}.part"));
                    if part_dir.is_dir() {
                        let _ = tokio::fs::remove_dir_all(&part_dir).await;
                    }
                    tracing::warn!(
                        job_id = id,
                        error = %hls_err,
                        "HLS video download failed, falling back to direct download"
                    );
                    self.update_job(id, cancel, |s| {
                        s.status = DownloadStatus::Downloading;
                        s.total_segments = 0;
                        s.completed_segments = 0;
                        s.downloaded_bytes = 0;
                        s.progress = 0.0;
                    });
                    hls_video_err = Some(hls_err);
                    None
                }
            }
        } else {
            None
        };

        let mut artifact = match artifact.take() {
            Some(a) => a,
            None => {
                let direct_info = if has_direct_video_formats(&info) {
                    Some((std::borrow::Cow::Borrowed(&info), false))
                } else {
                    match self.yt.android_vr_streams(&req.video.id).await {
                        Ok(vr_info) if has_direct_video_formats(&vr_info) => {
                            Some((std::borrow::Cow::Owned(vr_info), true))
                        }
                        Ok(_) => None,
                        Err(vr_err) => {
                            if hls_video_err.is_none() && !hls_was_non_fmp4 {
                                hls_video_err = Some(io_other(vr_err.to_string()));
                            }
                            None
                        }
                    }
                };
                if let Some((d_info, from_vr)) = direct_info {
                    match self
                        .download_direct_video(
                            id,
                            d_info.as_ref(),
                            from_vr,
                            req,
                            &downloads_dir,
                            &stem,
                            duration_secs,
                            &http,
                            cancel,
                            paused,
                        )
                        .await
                    {
                        Ok(a) => a,
                        Err(direct_err) => {
                            if paused.load(Ordering::SeqCst)
                                || cancel.load(Ordering::SeqCst)
                                || !hls_was_non_fmp4
                            {
                                return Err(direct_err);
                            }
                            if info.hls_url.is_none() {
                                return Err(direct_err);
                            }
                            self.download_hls_video_with_refresh(
                                id,
                                &mut info,
                                req,
                                &downloads_dir,
                                &stem,
                                duration_secs,
                                &http,
                                cancel,
                                paused,
                                false,
                            )
                            .await?
                            .ok_or(direct_err)?
                        }
                    }
                } else if hls_was_non_fmp4 && info.hls_url.is_some() {
                    self.download_hls_video_with_refresh(
                        id,
                        &mut info,
                        req,
                        &downloads_dir,
                        &stem,
                        duration_secs,
                        &http,
                        cancel,
                        paused,
                        false,
                    )
                    .await?
                    .ok_or_else(|| io_other("no downloadable video stream available"))?
                } else {
                    return Err(hls_video_err.unwrap_or_else(|| {
                        io_other("no downloadable direct video stream available")
                    }));
                }
            }
        };

        if !paused.load(Ordering::SeqCst) && !cancel.load(Ordering::SeqCst) {
            let captions_lang = self.store.settings_snapshot().captions_lang.clone();
            let (sub_path, sub_lang) = download_companion_subtitle(
                &self.yt,
                &info,
                &stem,
                &req.video.id,
                &captions_lang,
                &downloads_dir,
            )
            .await;
            artifact.subtitle_path = sub_path;
            artifact.subtitle_lang = sub_lang;
        }

        Ok(artifact)
    }

    async fn refresh_stream_info(
        &self,
        video_id: &str,
        prefer_vr: bool,
        cancel: &AtomicBool,
        paused: &AtomicBool,
    ) -> Result<StreamInfo> {
        if paused.load(Ordering::SeqCst) {
            return Err(paused_err());
        }
        if cancel.load(Ordering::SeqCst) {
            return Err(cancelled_err());
        }
        self.yt.invalidate_stream(video_id);
        let info = if prefer_vr {
            match self.yt.android_vr_streams(video_id).await {
                Ok(v) => v,
                Err(_) => self
                    .yt
                    .get_streams(video_id)
                    .await
                    .map_err(|e| io_other(e.to_string()))?,
            }
        } else {
            self.yt
                .get_streams(video_id)
                .await
                .map_err(|e| io_other(e.to_string()))?
        };
        if paused.load(Ordering::SeqCst) {
            return Err(paused_err());
        }
        if cancel.load(Ordering::SeqCst) {
            return Err(cancelled_err());
        }
        check_stream_downloadable(&info)?;
        Ok(info)
    }

    #[allow(clippy::too_many_arguments)]
    async fn download_hls_video_with_refresh(
        &self,
        id: &str,
        info: &mut StreamInfo,
        req: &DownloadRequest,
        downloads_dir: &Path,
        stem: &str,
        duration_secs: Option<u64>,
        http: &reqwest::Client,
        cancel: &Arc<AtomicBool>,
        paused: &Arc<AtomicBool>,
        require_fmp4_init: bool,
    ) -> Result<Option<CompletedArtifact>> {
        let mut refreshes = 0usize;
        loop {
            let Some(hls_url) = info.hls_url.clone() else {
                return Ok(None);
            };
            match self
                .download_hls_video_bundle(
                    id,
                    &hls_url,
                    req,
                    downloads_dir,
                    stem,
                    duration_secs,
                    http,
                    cancel,
                    paused,
                    require_fmp4_init,
                )
                .await
            {
                Ok(res) => return Ok(res),
                Err(err) => {
                    if paused.load(Ordering::SeqCst) {
                        return Err(paused_err());
                    }
                    if cancel.load(Ordering::SeqCst) {
                        return Err(cancelled_err());
                    }
                    if is_url_expired_error(&err) && refreshes < MAX_URL_REFRESHES {
                        refreshes += 1;
                        tracing::info!(
                            job_id = id,
                            refresh = refreshes,
                            error = %err,
                            "HLS video stream URL expired mid-download, refreshing"
                        );
                        *info = self
                            .refresh_stream_info(&req.video.id, false, cancel, paused)
                            .await?;
                        continue;
                    }
                    return Err(err);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn download_hls_audio(
        &self,
        id: &str,
        master_url: &str,
        req: &DownloadRequest,
        downloads_dir: &Path,
        stem: &str,
        duration_secs: Option<u64>,
        http: &reqwest::Client,
        cancel: &Arc<AtomicBool>,
        paused: &Arc<AtomicBool>,
    ) -> Result<CompletedArtifact> {
        let (master_base, master_text) = fetch_text_with_retries(http, master_url, cancel).await?;
        let audio_rel = select_best_hls_audio_uri(&master_text, None, req.audio_lang.as_deref())
            .ok_or_else(|| io_other("no HLS audio track in master manifest"))?;
        let audio_m3u8_url = resolve_url(Some(&master_base), &audio_rel);
        let (audio_base, audio_text) =
            fetch_text_with_retries(http, &audio_m3u8_url, cancel).await?;

        let (raw_segs, raw_init, _) =
            parse_hls_media_playlist(&audio_text, "a", Some("a_init.mp4"));
        if raw_segs.is_empty() {
            return Err(io_other("HLS audio playlist contains no segments"));
        }

        let part_dir = downloads_dir.join(format!("{stem}.part"));
        if tokio::fs::metadata(&part_dir)
            .await
            .is_ok_and(|m| m.is_file())
        {
            let _ = tokio::fs::remove_file(&part_dir).await;
        }
        tokio::fs::create_dir_all(&part_dir).await?;
        cleanup_stale_hls_tmp_files(&part_dir).await;

        let mut all_tasks: Vec<HlsSegmentTask> = Vec::with_capacity(raw_segs.len() + 1);
        let init_path = part_dir.join("a_init.mp4");
        let has_init = raw_init.is_some();
        if let Some((init_rel, init_range)) = raw_init {
            all_tasks.push(HlsSegmentTask {
                url: resolve_url(Some(&audio_base), &init_rel),
                range: init_range,
                dest: init_path.clone(),
            });
        }
        let mut seg_paths = Vec::with_capacity(raw_segs.len());
        for (idx, (seg_rel, seg_range)) in raw_segs.iter().enumerate() {
            let p = part_dir.join(format!("a_{:05}.seg", idx + 1));
            all_tasks.push(HlsSegmentTask {
                url: resolve_url(Some(&audio_base), seg_rel),
                range: *seg_range,
                dest: p.clone(),
            });
            seg_paths.push(p);
        }

        let total_segments = all_tasks.len();
        let (pending_tasks, existing_completed, existing_bytes) =
            filter_existing_hls_segments(all_tasks).await;

        self.update_job(id, cancel, |s| {
            s.total_segments = total_segments;
            s.completed_segments = existing_completed;
            s.downloaded_bytes = existing_bytes;
            if total_segments > 0 {
                s.progress = (existing_completed as f32 / total_segments as f32).clamp(0.0, 0.99);
            }
        });

        if !pending_tasks.is_empty() {
            let dl_res = self
                .download_segments_to_dir(id, pending_tasks, total_segments, http, cancel)
                .await;
            if let Err(err) = dl_res {
                if cancel.load(Ordering::SeqCst) && !paused.load(Ordering::SeqCst) {
                    let _ = tokio::fs::remove_dir_all(&part_dir).await;
                }
                return Err(err);
            }
        }

        if paused.load(Ordering::SeqCst) {
            return Err(paused_err());
        }
        if cancel.load(Ordering::SeqCst) {
            let _ = tokio::fs::remove_dir_all(&part_dir).await;
            return Err(cancelled_err());
        }

        self.update_job(id, cancel, |s| {
            s.status = DownloadStatus::Finalizing;
        });

        let init_is_fmp4 = if has_init {
            tokio::fs::read(&init_path)
                .await
                .is_ok_and(|bytes| fmp4_muxer::is_fmp4_init(&bytes))
        } else {
            false
        };

        let tmp_out = downloads_dir.join(format!("tmp_{stem}_audio.part"));
        let ext: &'static str = if init_is_fmp4 {
            let init_clone = init_path.clone();
            let segs_clone = seg_paths.clone();
            let tmp_clone = tmp_out.clone();
            let part_dir_c = part_dir.clone();
            let cancel_c = Arc::clone(cancel);
            let paused_c = Arc::clone(paused);
            let mux_res = tokio::task::spawn_blocking(move || {
                let res = fmp4_muxer::finalize_fmp4_audio_cancellable(
                    &init_clone,
                    &segs_clone,
                    &tmp_clone,
                    duration_secs,
                    Some(cancel_c.as_ref()),
                );
                if res.is_err() && cancel_c.load(Ordering::SeqCst) && !paused_c.load(Ordering::SeqCst) {
                    let _ = std::fs::remove_dir_all(&part_dir_c);
                }
                res
            })
            .await
            .map_err(|e| io_other(format!("audio finalize task panicked: {e}")))?;
            if let Err(err) = mux_res {
                let _ = tokio::fs::remove_file(&tmp_out).await;
                if cancel.load(Ordering::SeqCst) && !paused.load(Ordering::SeqCst) {
                    let _ = tokio::fs::remove_dir_all(&part_dir).await;
                }
                return Err(err.into());
            }
            "m4a"
        } else {
            let concat_res = concat_audio_segments_to_file(
                has_init.then_some(init_path.as_path()),
                &seg_paths,
                &tmp_out,
                cancel,
            )
            .await;
            match concat_res {
                Ok(ext) => ext,
                Err(err) => {
                    let _ = tokio::fs::remove_file(&tmp_out).await;
                    if cancel.load(Ordering::SeqCst) && !paused.load(Ordering::SeqCst) {
                        let _ = tokio::fs::remove_dir_all(&part_dir).await;
                    }
                    return Err(err);
                }
            }
        };

        if paused.load(Ordering::SeqCst) {
            let _ = tokio::fs::remove_file(&tmp_out).await;
            return Err(paused_err());
        }
        if cancel.load(Ordering::SeqCst) {
            let _ = tokio::fs::remove_file(&tmp_out).await;
            let _ = tokio::fs::remove_dir_all(&part_dir).await;
            return Err(cancelled_err());
        }

        let size_bytes = tokio::fs::metadata(&tmp_out).await?.len();
        let final_path = downloads_dir.join(format!("{stem}.{ext}"));
        replace_file_atomic(&tmp_out, &final_path).await?;
        let _ = tokio::fs::remove_dir_all(&part_dir).await;

        Ok(CompletedArtifact {
            path: final_path,
            is_hls_bundle: false,
            size_bytes,
            quality_label: Some("Audio".to_string()),
            subtitle_path: None,
            subtitle_lang: None,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn download_direct_audio(
        &self,
        id: &str,
        info: &StreamInfo,
        from_vr: bool,
        req: &DownloadRequest,
        downloads_dir: &Path,
        stem: &str,
        http: &reqwest::Client,
        cancel: &Arc<AtomicBool>,
        paused: &Arc<AtomicBool>,
    ) -> Result<CompletedArtifact> {
        let (init_fmt, mut ext, mut is_muxed_fallback) =
            pick_direct_audio_format(info, req.audio_lang.as_deref())
                .ok_or_else(|| io_other("no downloadable audio stream available"))?;
        let mut cur_fmt = init_fmt.clone();
        let part_path = downloads_dir.join(format!("{stem}.part"));
        let meta_path = part_meta_path(&part_path);
        let mut refreshes = 0usize;
        let size_bytes = loop {
            let res = download_direct_to_part_with_meta(
                self,
                id,
                &cur_fmt.url,
                cur_fmt.content_length,
                cur_fmt.itag,
                &part_path,
                http,
                cancel,
                ProgressWindow::default(),
            )
            .await;
            match res {
                Ok(sz) => break sz,
                Err(err) => {
                    if paused.load(Ordering::SeqCst) {
                        return Err(paused_err());
                    }
                    if cancel.load(Ordering::SeqCst) {
                        let _ = tokio::fs::remove_file(&part_path).await;
                        let _ = tokio::fs::remove_file(&meta_path).await;
                        return Err(cancelled_err());
                    }
                    if is_url_expired_error(&err) && refreshes < MAX_URL_REFRESHES {
                        refreshes += 1;
                        tracing::info!(
                            job_id = id,
                            itag = cur_fmt.itag,
                            refresh = refreshes,
                            error = %err,
                            "direct audio URL expired mid-download, refreshing"
                        );
                        let mut fresh = self
                            .refresh_stream_info(&req.video.id, from_vr, cancel, paused)
                            .await?;
                        if !has_direct_audio_formats(&fresh)
                            && !from_vr
                            && let Ok(vr) = self.yt.android_vr_streams(&req.video.id).await
                        {
                            check_stream_downloadable(&vr)?;
                            fresh = vr;
                        }
                        if let Some((matched, m_ext, m_muxed)) =
                            rematch_direct_audio_format(&fresh, cur_fmt.itag, req.audio_lang.as_deref())
                        {
                            cur_fmt = matched.clone();
                            ext = m_ext;
                            is_muxed_fallback = m_muxed;
                            continue;
                        }
                    }
                    return Err(err);
                }
            }
        };

        if paused.load(Ordering::SeqCst) {
            return Err(paused_err());
        }
        if cancel.load(Ordering::SeqCst) {
            let _ = tokio::fs::remove_file(&part_path).await;
            let _ = tokio::fs::remove_file(&meta_path).await;
            return Err(cancelled_err());
        }

        self.update_job(id, cancel, |s| {
            s.status = DownloadStatus::Finalizing;
        });
        let final_path = downloads_dir.join(format!("{stem}.{ext}"));
        replace_file_atomic(&part_path, &final_path).await?;
        let _ = tokio::fs::remove_file(&meta_path).await;

        let quality_label = direct_audio_quality_label(&cur_fmt, is_muxed_fallback);

        Ok(CompletedArtifact {
            path: final_path,
            is_hls_bundle: false,
            size_bytes,
            quality_label: Some(quality_label),
            subtitle_path: None,
            subtitle_lang: None,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn download_hls_video_bundle(
        &self,
        id: &str,
        master_url: &str,
        req: &DownloadRequest,
        downloads_dir: &Path,
        stem: &str,
        duration_secs: Option<u64>,
        http: &reqwest::Client,
        cancel: &Arc<AtomicBool>,
        paused: &Arc<AtomicBool>,
        require_fmp4_init: bool,
    ) -> Result<Option<CompletedArtifact>> {
        let (master_base, master_text) = fetch_text_with_retries(http, master_url, cancel).await?;
        let (inf_line, video_rel) =
            select_best_hls_video_variant(&master_text, req.max_height, &req.codec_pref)
                .ok_or_else(|| io_other("no playable HLS video variant found"))?;

        let resolved_height = hls_variant_class(inf_line);
        let quality_label = if resolved_height > 0 {
            Some(format!("{resolved_height}p"))
        } else {
            None
        };

        let video_m3u8_url = resolve_url(Some(&master_base), video_rel);
        let (video_base, video_text) =
            fetch_text_with_retries(http, &video_m3u8_url, cancel).await?;
        let (v_segs, v_init, v_local) =
            parse_hls_media_playlist(&video_text, "v", Some("v_init.mp4"));
        if v_segs.is_empty() {
            return Err(io_other("HLS video playlist contains no segments"));
        }

        let audio_group = hls_attr(inf_line, "AUDIO");
        let audio_rel = select_best_hls_audio_uri(
            &master_text,
            audio_group.as_deref(),
            req.audio_lang.as_deref(),
        );
        let audio_data = if let Some(rel) = audio_rel {
            let a_url = resolve_url(Some(&master_base), &rel);
            let (a_base, a_text) = fetch_text_with_retries(http, &a_url, cancel).await?;
            let (a_segs, a_init, a_local) =
                parse_hls_media_playlist(&a_text, "a", Some("a_init.mp4"));
            if a_segs.is_empty() {
                None
            } else {
                Some((a_base, a_segs, a_init, a_local))
            }
        } else {
            None
        };

        if require_fmp4_init && v_init.is_none() {
            return Ok(None);
        }

        let part_dir = downloads_dir.join(format!("{stem}.part"));
        if tokio::fs::metadata(&part_dir)
            .await
            .is_ok_and(|m| m.is_file())
        {
            let _ = tokio::fs::remove_file(&part_dir).await;
        }
        tokio::fs::create_dir_all(&part_dir).await?;
        cleanup_stale_hls_tmp_files(&part_dir).await;

        let mut all_tasks: Vec<HlsSegmentTask> = Vec::new();
        let v_init_path = part_dir.join("v_init.mp4");
        let has_v_init = v_init.is_some();
        if let Some((init_rel, init_range)) = v_init {
            all_tasks.push(HlsSegmentTask {
                url: resolve_url(Some(&video_base), &init_rel),
                range: init_range,
                dest: v_init_path.clone(),
            });
        }
        let mut v_seg_paths = Vec::with_capacity(v_segs.len());
        for (idx, (seg_rel, seg_range)) in v_segs.iter().enumerate() {
            let p = part_dir.join(format!("v_{:05}.seg", idx + 1));
            all_tasks.push(HlsSegmentTask {
                url: resolve_url(Some(&video_base), seg_rel),
                range: *seg_range,
                dest: p.clone(),
            });
            v_seg_paths.push(p);
        }

        let has_audio = audio_data.is_some();
        let mut a_local_m3u8: Option<String> = None;
        let a_init_path = part_dir.join("a_init.mp4");
        let mut has_a_init = false;
        let mut a_seg_paths = Vec::new();
        if let Some((a_base, a_segs, a_init, a_local)) = audio_data {
            a_local_m3u8 = Some(a_local);
            has_a_init = a_init.is_some();
            if let Some((init_rel, init_range)) = a_init {
                all_tasks.push(HlsSegmentTask {
                    url: resolve_url(Some(&a_base), &init_rel),
                    range: init_range,
                    dest: a_init_path.clone(),
                });
            }
            a_seg_paths.reserve(a_segs.len());
            for (idx, (seg_rel, seg_range)) in a_segs.iter().enumerate() {
                let p = part_dir.join(format!("a_{:05}.seg", idx + 1));
                all_tasks.push(HlsSegmentTask {
                    url: resolve_url(Some(&a_base), seg_rel),
                    range: *seg_range,
                    dest: p.clone(),
                });
                a_seg_paths.push(p);
            }
        }

        let total_segments = all_tasks.len();
        let (pending_tasks, existing_completed, existing_bytes) =
            filter_existing_hls_segments(all_tasks).await;

        self.update_job(id, cancel, |s| {
            s.total_segments = total_segments;
            s.completed_segments = existing_completed;
            s.downloaded_bytes = existing_bytes;
            s.is_hls_bundle = true;
            if total_segments > 0 {
                s.progress = (existing_completed as f32 / total_segments as f32).clamp(0.0, 0.99);
            }
            if let Some(label) = &quality_label {
                s.quality_label = label.clone();
            }
        });

        if !pending_tasks.is_empty() {
            let dl_res = self
                .download_segments_to_dir(id, pending_tasks, total_segments, http, cancel)
                .await;
            if let Err(err) = dl_res {
                if cancel.load(Ordering::SeqCst) && !paused.load(Ordering::SeqCst) {
                    let _ = tokio::fs::remove_dir_all(&part_dir).await;
                }
                return Err(err);
            }
        }

        if paused.load(Ordering::SeqCst) {
            return Err(paused_err());
        }
        if cancel.load(Ordering::SeqCst) {
            let _ = tokio::fs::remove_dir_all(&part_dir).await;
            return Err(cancelled_err());
        }

        self.update_job(id, cancel, |s| {
            s.status = DownloadStatus::Finalizing;
        });

        let v_is_fmp4 = if has_v_init {
            tokio::fs::read(&v_init_path)
                .await
                .is_ok_and(|bytes| fmp4_muxer::is_fmp4_init(&bytes))
        } else {
            false
        };
        let a_is_fmp4 = if has_audio && has_a_init {
            tokio::fs::read(&a_init_path)
                .await
                .is_ok_and(|bytes| fmp4_muxer::is_fmp4_init(&bytes))
        } else {
            false
        };
        let a_is_adts = if has_audio && !a_is_fmp4 {
            if let Some(first_a) = a_seg_paths.first().cloned() {
                tokio::task::spawn_blocking(move || fmp4_muxer::is_adts_audio_file(&first_a))
                    .await
                    .unwrap_or(false)
            } else {
                false
            }
        } else {
            false
        };

        if v_is_fmp4 && (!has_audio || a_is_fmp4 || a_is_adts) {
            let tmp_mp4 = downloads_dir.join(format!("tmp_{stem}_mux.part"));
            let v_init_c = v_init_path.clone();
            let v_segs_c = v_seg_paths.clone();
            let a_init_c = a_init_path.clone();
            let a_segs_c = a_seg_paths.clone();
            let tmp_c = tmp_mp4.clone();
            let part_dir_c = part_dir.clone();
            let cancel_c = Arc::clone(cancel);
            let paused_c = Arc::clone(paused);
            let mux_res = tokio::task::spawn_blocking(move || {
                let res = if has_audio && a_is_fmp4 {
                    fmp4_muxer::mux_fmp4_files_cancellable(
                        &v_init_c,
                        &v_segs_c,
                        &a_init_c,
                        &a_segs_c,
                        &tmp_c,
                        duration_secs,
                        Some(cancel_c.as_ref()),
                    )
                } else if has_audio && a_is_adts {
                    fmp4_muxer::mux_fmp4_video_with_adts_audio_cancellable(
                        &v_init_c,
                        &v_segs_c,
                        &a_segs_c,
                        &tmp_c,
                        duration_secs,
                        Some(cancel_c.as_ref()),
                    )
                } else {
                    fmp4_muxer::finalize_fmp4_single_or_muxed_cancellable(
                        &v_init_c,
                        &v_segs_c,
                        &tmp_c,
                        duration_secs,
                        Some(cancel_c.as_ref()),
                    )
                };
                if res.is_err() && cancel_c.load(Ordering::SeqCst) && !paused_c.load(Ordering::SeqCst) {
                    let _ = std::fs::remove_dir_all(&part_dir_c);
                }
                res
            })
            .await
            .map_err(|e| io_other(format!("fMP4 mux task panicked: {e}")))?;

            if let Err(err) = mux_res {
                let _ = tokio::fs::remove_file(&tmp_mp4).await;
                if cancel.load(Ordering::SeqCst) && !paused.load(Ordering::SeqCst) {
                    let _ = tokio::fs::remove_dir_all(&part_dir).await;
                }
                return Err(err.into());
            }

            if paused.load(Ordering::SeqCst) {
                let _ = tokio::fs::remove_file(&tmp_mp4).await;
                return Err(paused_err());
            }
            if cancel.load(Ordering::SeqCst) {
                let _ = tokio::fs::remove_file(&tmp_mp4).await;
                let _ = tokio::fs::remove_dir_all(&part_dir).await;
                return Err(cancelled_err());
            }

            let size_bytes = tokio::fs::metadata(&tmp_mp4).await?.len();
            let final_mp4 = downloads_dir.join(format!("{stem}.mp4"));
            replace_file_atomic(&tmp_mp4, &final_mp4).await?;
            let _ = tokio::fs::remove_dir_all(&part_dir).await;

            return Ok(Some(CompletedArtifact {
                path: final_mp4,
                is_hls_bundle: false,
                size_bytes,
                quality_label,
                subtitle_path: None,
                subtitle_lang: None,
            }));
        }

        let finalize_res: Result<u64> = async {
            tokio::fs::write(part_dir.join("video.m3u8"), v_local.as_bytes()).await?;
            if let Some(a_local) = a_local_m3u8 {
                tokio::fs::write(part_dir.join("audio.m3u8"), a_local.as_bytes()).await?;
            }
            let master_local = build_local_master_m3u8(inf_line, has_audio, false);
            tokio::fs::write(part_dir.join("master.m3u8"), master_local.as_bytes()).await?;
            dir_size_bytes(&part_dir).await
        }
        .await;

        let size_bytes = match finalize_res {
            Ok(sz) => sz,
            Err(err) => {
                if cancel.load(Ordering::SeqCst) && !paused.load(Ordering::SeqCst) {
                    let _ = tokio::fs::remove_dir_all(&part_dir).await;
                }
                return Err(err);
            }
        };

        if paused.load(Ordering::SeqCst) {
            return Err(paused_err());
        }
        if cancel.load(Ordering::SeqCst) {
            let _ = tokio::fs::remove_dir_all(&part_dir).await;
            return Err(cancelled_err());
        }

        let final_dir = downloads_dir.join(stem);
        if let Err(err) = replace_dir_atomic(&part_dir, &final_dir).await {
            if cancel.load(Ordering::SeqCst) && !paused.load(Ordering::SeqCst) {
                let _ = tokio::fs::remove_dir_all(&part_dir).await;
            }
            return Err(err);
        }

        Ok(Some(CompletedArtifact {
            path: final_dir,
            is_hls_bundle: true,
            size_bytes,
            quality_label,
            subtitle_path: None,
            subtitle_lang: None,
        }))
    }

    async fn download_segments_to_dir(
        &self,
        id: &str,
        tasks: Vec<HlsSegmentTask>,
        total_segments: usize,
        http: &reqwest::Client,
        cancel: &Arc<AtomicBool>,
    ) -> Result<()> {
        async fn abort_and_drain<T: 'static>(set: &mut JoinSet<T>) {
            set.abort_all();
            while set.join_next().await.is_some() {}
        }

        let seg_sem = Arc::new(Semaphore::new(MAX_CONCURRENT_SEGMENTS));
        let mut set: JoinSet<Result<u64>> = JoinSet::new();

        for task in tasks {
            let permit = match seg_sem.clone().acquire_owned().await {
                Ok(p) => p,
                Err(e) => {
                    abort_and_drain(&mut set).await;
                    return Err(io_other(format!("segment semaphore closed: {e}")));
                }
            };
            if cancel.load(Ordering::SeqCst) {
                abort_and_drain(&mut set).await;
                return Err(cancelled_err());
            }
            let client = http.clone();
            let cancel_flag = Arc::clone(cancel);
            set.spawn(async move {
                let _permit = permit;
                download_segment_to_file_with_retries(
                    &client,
                    &task.url,
                    task.range,
                    &task.dest,
                    &cancel_flag,
                )
                .await
            });

            while let Some(joined) = set.try_join_next() {
                if cancel.load(Ordering::SeqCst) {
                    abort_and_drain(&mut set).await;
                    return Err(cancelled_err());
                }
                let len = match joined {
                    Ok(Ok(len)) => len,
                    Ok(Err(err)) => {
                        abort_and_drain(&mut set).await;
                        return Err(err);
                    }
                    Err(e) => {
                        abort_and_drain(&mut set).await;
                        return Err(io_other(format!("segment task failed: {e}")));
                    }
                };
                self.record_segment_progress(id, cancel, len, total_segments);
            }
        }

        while let Some(joined) = set.join_next().await {
            if cancel.load(Ordering::SeqCst) {
                abort_and_drain(&mut set).await;
                return Err(cancelled_err());
            }
            let len = match joined {
                Ok(Ok(len)) => len,
                Ok(Err(err)) => {
                    abort_and_drain(&mut set).await;
                    return Err(err);
                }
                Err(e) => {
                    abort_and_drain(&mut set).await;
                    return Err(io_other(format!("segment task failed: {e}")));
                }
            };
            self.record_segment_progress(id, cancel, len, total_segments);
        }

        Ok(())
    }

    fn record_segment_progress(
        &self,
        id: &str,
        cancel: &Arc<AtomicBool>,
        added_bytes: u64,
        total_segments: usize,
    ) {
        self.update_job(id, cancel, |s| {
            s.completed_segments += 1;
            s.downloaded_bytes += added_bytes;
            if total_segments > 0 {
                s.progress = (s.completed_segments as f32 / total_segments as f32).clamp(0.0, 0.99);
            }
        });
    }

    #[allow(clippy::too_many_arguments)]
    async fn download_direct_video(
        &self,
        id: &str,
        info: &StreamInfo,
        from_vr: bool,
        req: &DownloadRequest,
        downloads_dir: &Path,
        stem: &str,
        duration_secs: Option<u64>,
        http: &reqwest::Client,
        cancel: &Arc<AtomicBool>,
        paused: &Arc<AtomicBool>,
    ) -> Result<CompletedArtifact> {
        if let Some((init_v, init_a)) = pick_adaptive_fmp4_pair(
            info,
            req.max_height,
            req.audio_lang.as_deref(),
            &req.codec_pref,
        ) {
            let mut cur_v = init_v.clone();
            let mut cur_a = init_a.clone();
            let v_end = match (cur_v.content_length, cur_a.content_length) {
                (Some(vl), Some(al)) if vl + al > 0 => {
                    (0.98 * (vl as f64 / (vl + al) as f64) as f32).clamp(0.05, 0.93)
                }
                _ => 0.70,
            };
            let v_part = downloads_dir.join(format!("{stem}.v.part"));
            let a_part = downloads_dir.join(format!("{stem}.a.part"));
            let v_meta = part_meta_path(&v_part);
            let a_meta = part_meta_path(&a_part);

            let mut v_refreshes = 0usize;
            let v_bytes = loop {
                let v_res = download_direct_to_part_with_meta(
                    self,
                    id,
                    &cur_v.url,
                    cur_v.content_length,
                    cur_v.itag,
                    &v_part,
                    http,
                    cancel,
                    ProgressWindow {
                        start: 0.0,
                        end: v_end,
                        bytes_offset: 0,
                    },
                )
                .await;
                match v_res {
                    Ok(n) => break n,
                    Err(err) => {
                        if paused.load(Ordering::SeqCst) {
                            return Err(paused_err());
                        }
                        if cancel.load(Ordering::SeqCst) {
                            let _ = tokio::fs::remove_file(&v_part).await;
                            let _ = tokio::fs::remove_file(&a_part).await;
                            let _ = tokio::fs::remove_file(&v_meta).await;
                            let _ = tokio::fs::remove_file(&a_meta).await;
                            return Err(cancelled_err());
                        }
                        if is_url_expired_error(&err) && v_refreshes < MAX_URL_REFRESHES {
                            v_refreshes += 1;
                            tracing::info!(
                                job_id = id,
                                itag = cur_v.itag,
                                refresh = v_refreshes,
                                error = %err,
                                "adaptive video URL expired mid-download, refreshing"
                            );
                            let mut fresh = self
                                .refresh_stream_info(&req.video.id, from_vr, cancel, paused)
                                .await?;
                            if !has_direct_video_formats(&fresh)
                                && !from_vr
                                && let Ok(vr) = self.yt.android_vr_streams(&req.video.id).await
                            {
                                check_stream_downloadable(&vr)?;
                                fresh = vr;
                            }
                            if let Some(matched_v) = rematch_adaptive_video_format(
                                &fresh,
                                cur_v.itag,
                                req.max_height,
                                req.audio_lang.as_deref(),
                                &req.codec_pref,
                            ) {
                                cur_v = matched_v.clone();
                                if let Some(matched_a) = rematch_adaptive_audio_format(
                                    &fresh,
                                    cur_a.itag,
                                    req.audio_lang.as_deref(),
                                ) {
                                    cur_a = matched_a.clone();
                                }
                                continue;
                            }
                        }
                        return Err(err);
                    }
                }
            };

            let mut a_refreshes = 0usize;
            loop {
                let a_res = download_direct_to_part_with_meta(
                    self,
                    id,
                    &cur_a.url,
                    cur_a.content_length,
                    cur_a.itag,
                    &a_part,
                    http,
                    cancel,
                    ProgressWindow {
                        start: v_end,
                        end: 0.98,
                        bytes_offset: v_bytes,
                    },
                )
                .await;
                match a_res {
                    Ok(_) => break,
                    Err(err) => {
                        if paused.load(Ordering::SeqCst) {
                            return Err(paused_err());
                        }
                        if cancel.load(Ordering::SeqCst) {
                            let _ = tokio::fs::remove_file(&v_part).await;
                            let _ = tokio::fs::remove_file(&a_part).await;
                            let _ = tokio::fs::remove_file(&v_meta).await;
                            let _ = tokio::fs::remove_file(&a_meta).await;
                            return Err(cancelled_err());
                        }
                        if is_url_expired_error(&err) && a_refreshes < MAX_URL_REFRESHES {
                            a_refreshes += 1;
                            tracing::info!(
                                job_id = id,
                                itag = cur_a.itag,
                                refresh = a_refreshes,
                                error = %err,
                                "adaptive audio URL expired mid-download, refreshing"
                            );
                            let mut fresh = self
                                .refresh_stream_info(&req.video.id, from_vr, cancel, paused)
                                .await?;
                            if !has_direct_video_formats(&fresh)
                                && !from_vr
                                && let Ok(vr) = self.yt.android_vr_streams(&req.video.id).await
                            {
                                check_stream_downloadable(&vr)?;
                                fresh = vr;
                            }
                            if let Some(matched_a) = rematch_adaptive_audio_format(
                                &fresh,
                                cur_a.itag,
                                req.audio_lang.as_deref(),
                            ) {
                                cur_a = matched_a.clone();
                                continue;
                            }
                        }
                        return Err(err);
                    }
                }
            }

            if paused.load(Ordering::SeqCst) {
                return Err(paused_err());
            }
            if cancel.load(Ordering::SeqCst) {
                let _ = tokio::fs::remove_file(&v_part).await;
                let _ = tokio::fs::remove_file(&a_part).await;
                let _ = tokio::fs::remove_file(&v_meta).await;
                let _ = tokio::fs::remove_file(&a_meta).await;
                return Err(cancelled_err());
            }

            self.update_job(id, cancel, |s| {
                s.status = DownloadStatus::Finalizing;
                s.progress = 0.99;
            });

            let tmp_mp4 = downloads_dir.join(format!("tmp_{stem}_dash.part"));
            let v_c = v_part.clone();
            let a_c = a_part.clone();
            let v_meta_c = v_meta.clone();
            let a_meta_c = a_meta.clone();
            let tmp_c = tmp_mp4.clone();
            let cancel_c = Arc::clone(cancel);
            let paused_c = Arc::clone(paused);
            let mux_res = tokio::task::spawn_blocking(move || {
                let res = fmp4_muxer::mux_two_fmp4_files_cancellable(
                    &v_c,
                    &a_c,
                    &tmp_c,
                    duration_secs,
                    Some(cancel_c.as_ref()),
                );
                if res.is_err() && cancel_c.load(Ordering::SeqCst) && !paused_c.load(Ordering::SeqCst) {
                    let _ = std::fs::remove_file(&v_c);
                    let _ = std::fs::remove_file(&a_c);
                    let _ = std::fs::remove_file(&v_meta_c);
                    let _ = std::fs::remove_file(&a_meta_c);
                }
                res
            })
            .await
            .map_err(|e| io_other(format!("DASH mux task panicked: {e}")))?;

            match mux_res {
                Ok(()) => {
                    if paused.load(Ordering::SeqCst) {
                        let _ = tokio::fs::remove_file(&tmp_mp4).await;
                        return Err(paused_err());
                    }
                    if cancel.load(Ordering::SeqCst) {
                        let _ = tokio::fs::remove_file(&tmp_mp4).await;
                        let _ = tokio::fs::remove_file(&v_part).await;
                        let _ = tokio::fs::remove_file(&a_part).await;
                        let _ = tokio::fs::remove_file(&v_meta).await;
                        let _ = tokio::fs::remove_file(&a_meta).await;
                        return Err(cancelled_err());
                    }
                    let size_bytes = tokio::fs::metadata(&tmp_mp4).await?.len();
                    let final_path = downloads_dir.join(format!("{stem}.mp4"));
                    replace_file_atomic(&tmp_mp4, &final_path).await?;
                    let _ = tokio::fs::remove_file(&v_part).await;
                    let _ = tokio::fs::remove_file(&a_part).await;
                    let _ = tokio::fs::remove_file(&v_meta).await;
                    let _ = tokio::fs::remove_file(&a_meta).await;
                    let label = if cur_v.height > 0 {
                        Some(format!("{}p", fmt_class(&cur_v)))
                    } else {
                        None
                    };
                    return Ok(CompletedArtifact {
                        path: final_path,
                        is_hls_bundle: false,
                        size_bytes,
                        quality_label: label,
                        subtitle_path: None,
                        subtitle_lang: None,
                    });
                }
                Err(err) => {
                    let _ = tokio::fs::remove_file(&tmp_mp4).await;
                    if paused.load(Ordering::SeqCst) {
                        return Err(paused_err());
                    }
                    let _ = tokio::fs::remove_file(&v_part).await;
                    let _ = tokio::fs::remove_file(&a_part).await;
                    let _ = tokio::fs::remove_file(&v_meta).await;
                    let _ = tokio::fs::remove_file(&a_meta).await;
                    if cancel.load(Ordering::SeqCst) {
                        return Err(cancelled_err());
                    }
                    tracing::warn!(
                        job_id = id,
                        error = %err,
                        "adaptive fMP4 mux failed, falling back to single-stream download"
                    );
                    self.update_job(id, cancel, |s| {
                        s.status = DownloadStatus::Downloading;
                        s.downloaded_bytes = 0;
                        s.progress = 0.0;
                    });
                }
            }
        }

        let init_fmt = pick_direct_video_format(info, req.max_height)
            .ok_or_else(|| io_other("no downloadable video stream available"))?;
        let mut cur_fmt = init_fmt.clone();
        let part_path = downloads_dir.join(format!("{stem}.part"));
        let meta_path = part_meta_path(&part_path);
        let mut refreshes = 0usize;
        let size_bytes = loop {
            let res = download_direct_to_part_with_meta(
                self,
                id,
                &cur_fmt.url,
                cur_fmt.content_length,
                cur_fmt.itag,
                &part_path,
                http,
                cancel,
                ProgressWindow::default(),
            )
            .await;
            match res {
                Ok(sz) => break sz,
                Err(err) => {
                    if paused.load(Ordering::SeqCst) {
                        return Err(paused_err());
                    }
                    if cancel.load(Ordering::SeqCst) {
                        let _ = tokio::fs::remove_file(&part_path).await;
                        let _ = tokio::fs::remove_file(&meta_path).await;
                        return Err(cancelled_err());
                    }
                    if is_url_expired_error(&err) && refreshes < MAX_URL_REFRESHES {
                        refreshes += 1;
                        tracing::info!(
                            job_id = id,
                            itag = cur_fmt.itag,
                            refresh = refreshes,
                            error = %err,
                            "direct video URL expired mid-download, refreshing"
                        );
                        let mut fresh = self
                            .refresh_stream_info(&req.video.id, from_vr, cancel, paused)
                            .await?;
                        if !has_direct_video_formats(&fresh)
                            && !from_vr
                            && let Ok(vr) = self.yt.android_vr_streams(&req.video.id).await
                        {
                            check_stream_downloadable(&vr)?;
                            fresh = vr;
                        }
                        if let Some(matched) =
                            rematch_direct_video_format(&fresh, cur_fmt.itag, req.max_height)
                        {
                            cur_fmt = matched.clone();
                            continue;
                        }
                    }
                    return Err(err);
                }
            }
        };

        if paused.load(Ordering::SeqCst) {
            return Err(paused_err());
        }
        if cancel.load(Ordering::SeqCst) {
            let _ = tokio::fs::remove_file(&part_path).await;
            let _ = tokio::fs::remove_file(&meta_path).await;
            return Err(cancelled_err());
        }

        let ext = if cur_fmt.mime.contains("webm") {
            "webm"
        } else {
            "mp4"
        };
        let label = if cur_fmt.height > 0 {
            Some(format!("{}p", fmt_class(&cur_fmt)))
        } else {
            None
        };

        self.update_job(id, cancel, |s| {
            s.status = DownloadStatus::Finalizing;
        });

        let final_path = downloads_dir.join(format!("{stem}.{ext}"));
        replace_file_atomic(&part_path, &final_path).await?;
        let _ = tokio::fs::remove_file(&meta_path).await;

        Ok(CompletedArtifact {
            path: final_path,
            is_hls_bundle: false,
            size_bytes,
            quality_label: label,
            subtitle_path: None,
            subtitle_lang: None,
        })
    }
}

fn check_stream_downloadable(info: &StreamInfo) -> Result<()> {
    if info.is_live {
        return Err(io_other("Live streams cannot be downloaded while live"));
    }
    Ok(())
}

fn transient_backoff(attempt: u32) -> Duration {
    let idx = (attempt as usize).min(TRANSIENT_BACKOFF_MS.len() - 1);
    Duration::from_millis(TRANSIENT_BACKOFF_MS[idx])
}

fn url_expired_err(status: StatusCode, context: &str) -> StoreError {
    StoreError::Io(std::io::Error::new(
        std::io::ErrorKind::PermissionDenied,
        format!("HTTP {status} for {context}"),
    ))
}

fn is_url_expired_error(err: &StoreError) -> bool {
    matches!(
        err,
        StoreError::Io(io)
            if io.kind() == std::io::ErrorKind::PermissionDenied
                && (io.to_string().contains("403") || io.to_string().contains("410"))
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PartMeta {
    itag: u32,
    content_length: Option<u64>,
}

fn part_meta_path(part_path: &Path) -> PathBuf {
    let mut os = part_path.as_os_str().to_os_string();
    os.push(".meta");
    PathBuf::from(os)
}

fn format_part_meta(meta: &PartMeta) -> String {
    let len_str = meta
        .content_length
        .map(|n| n.to_string())
        .unwrap_or_default();
    format!("itag={}\nlen={len_str}\n", meta.itag)
}

fn parse_part_meta(raw: &str) -> Option<PartMeta> {
    let mut itag: Option<u32> = None;
    let mut content_length: Option<u64> = None;
    let mut saw_len = false;
    for line in raw.lines() {
        if let Some(val) = line.strip_prefix("itag=") {
            itag = val.trim().parse::<u32>().ok();
        } else if let Some(val) = line.strip_prefix("len=") {
            saw_len = true;
            let trimmed = val.trim();
            content_length = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.parse::<u64>().ok()?)
            };
        }
    }
    if saw_len {
        itag.map(|itag| PartMeta {
            itag,
            content_length,
        })
    } else {
        None
    }
}

fn part_meta_matches(existing: &PartMeta, expected: &PartMeta) -> bool {
    existing.itag == expected.itag && existing.content_length == expected.content_length
}

async fn reconcile_part_meta(part_path: &Path, expected: &PartMeta) -> Result<()> {
    let meta_path = part_meta_path(part_path);
    if tokio::fs::metadata(part_path)
        .await
        .is_ok_and(|m| m.is_file())
    {
        let matches = tokio::fs::read_to_string(&meta_path)
            .await
            .ok()
            .and_then(|raw| parse_part_meta(&raw))
            .is_some_and(|existing| part_meta_matches(&existing, expected));
        if !matches {
            let _ = tokio::fs::remove_file(part_path).await;
        }
    }
    tokio::fs::write(&meta_path, format_part_meta(expected).as_bytes()).await?;
    Ok(())
}

struct CompletedArtifact {
    path: PathBuf,
    is_hls_bundle: bool,
    size_bytes: u64,
    quality_label: Option<String>,
    subtitle_path: Option<String>,
    subtitle_lang: Option<String>,
}

fn io_other(msg: impl Into<String>) -> StoreError {
    StoreError::Io(std::io::Error::other(msg.into()))
}

fn cancelled_err() -> StoreError {
    StoreError::Io(std::io::Error::new(
        std::io::ErrorKind::Interrupted,
        "download cancelled",
    ))
}

fn paused_err() -> StoreError {
    StoreError::Io(std::io::Error::new(
        std::io::ErrorKind::Interrupted,
        "download paused",
    ))
}

fn direct_audio_quality_label(fmt: &StreamFormat, is_muxed_fallback: bool) -> String {
    if is_muxed_fallback {
        if fmt.height > 0 {
            format!("{}p (muxed)", fmt_class(fmt))
        } else {
            "Muxed".to_string()
        }
    } else {
        "Audio".to_string()
    }
}

static HLS_SEG_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn next_hls_segment_tmp_path(dest: &Path) -> PathBuf {
    let seq = HLS_SEG_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut name = dest
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(format!(".tmp.{seq}"));
    dest.with_file_name(name)
}

fn is_hls_segment_tmp_name(name: &str) -> bool {
    name.ends_with(".tmp")
        || name.rsplit_once(".tmp.").is_some_and(|(_, suffix)| {
            !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit())
        })
}

async fn cleanup_stale_hls_tmp_files(part_dir: &Path) {
    let Ok(mut rd) = tokio::fs::read_dir(part_dir).await else {
        return;
    };
    while let Ok(Some(entry)) = rd.next_entry().await {
        let name = entry.file_name();
        if is_hls_segment_tmp_name(&name.to_string_lossy()) {
            let _ = tokio::fs::remove_file(entry.path()).await;
        }
    }
}

#[derive(Clone, Debug)]
struct HlsSegmentTask {
    url: String,
    range: Option<(u64, u64)>,
    dest: PathBuf,
}

#[derive(Clone, Copy, Debug)]
struct ProgressWindow {
    start: f32,
    end: f32,
    bytes_offset: u64,
}

impl Default for ProgressWindow {
    fn default() -> Self {
        Self {
            start: 0.0,
            end: 0.99,
            bytes_offset: 0,
        }
    }
}

impl ProgressWindow {
    fn map_progress(self, fraction: f32) -> f32 {
        let f = fraction.clamp(0.0, 1.0);
        (self.start + (self.end - self.start) * f).clamp(self.start, self.end)
    }
}

async fn filter_existing_hls_segments(
    tasks: Vec<HlsSegmentTask>,
) -> (Vec<HlsSegmentTask>, usize, u64) {
    let mut pending = Vec::new();
    let mut existing_completed = 0usize;
    let mut existing_bytes = 0u64;
    for task in tasks {
        if let Ok(meta) = tokio::fs::metadata(&task.dest).await
            && meta.is_file()
            && meta.len() > 0
        {
            existing_completed += 1;
            existing_bytes += meta.len();
        } else {
            pending.push(task);
        }
    }
    (pending, existing_completed, existing_bytes)
}

pub fn strip_id3v2_tag(mut bytes: &[u8]) -> &[u8] {
    while bytes.len() >= 10
        && bytes.starts_with(b"ID3")
        && bytes[3] < 0xff
        && bytes[4] < 0xff
        && bytes[6..10].iter().all(|b| (b & 0x80) == 0)
    {
        let tag_len = ((usize::from(bytes[6]) & 0x7f) << 21)
            | ((usize::from(bytes[7]) & 0x7f) << 14)
            | ((usize::from(bytes[8]) & 0x7f) << 7)
            | (usize::from(bytes[9]) & 0x7f);
        let footer_len = if (bytes[5] & 0x10) != 0 { 10 } else { 0 };
        let total = 10usize.saturating_add(tag_len).saturating_add(footer_len);
        if total > bytes.len() {
            break;
        }
        bytes = &bytes[total..];
    }
    bytes
}

pub fn build_local_master_m3u8(video_inf_line: &str, has_audio: bool, has_vtt: bool) -> String {
    let mut out = String::from("#EXTM3U\n#EXT-X-INDEPENDENT-SEGMENTS\n");
    if has_audio {
        out.push_str(
            "#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"audio\",NAME=\"Audio\",DEFAULT=YES,AUTOSELECT=YES,URI=\"audio.m3u8\"\n",
        );
    }
    if has_vtt {
        out.push_str(
            "#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"subs\",NAME=\"Subtitles\",DEFAULT=NO,AUTOSELECT=YES,URI=\"subtitles.m3u8\"\n",
        );
    }

    let trimmed = video_inf_line.trim();
    let raw_attrs = trimmed
        .strip_prefix("#EXT-X-STREAM-INF:")
        .unwrap_or(trimmed);
    let mut attrs: Vec<String> = split_hls_attrs(raw_attrs)
        .into_iter()
        .filter(|a| !a.starts_with("AUDIO=") && !a.starts_with("SUBTITLES="))
        .map(str::to_string)
        .collect();
    if has_audio {
        attrs.push("AUDIO=\"audio\"".to_string());
    }
    if has_vtt {
        attrs.push("SUBTITLES=\"subs\"".to_string());
    }

    out.push_str("#EXT-X-STREAM-INF:");
    out.push_str(&attrs.join(","));
    out.push('\n');
    out.push_str("video.m3u8\n");
    out
}

type HlsPlaylistEntry = (String, Option<(u64, u64)>);

fn parse_hls_byterange(raw: &str, running_offset: &mut u64) -> Option<(u64, u64)> {
    let cleaned = raw.trim().trim_matches('"');
    let (start, len) = match cleaned.split_once('@') {
        Some((len_s, off_s)) => {
            let len = len_s.trim().parse::<u64>().ok()?;
            let off = off_s.trim().parse::<u64>().ok()?;
            (off, len)
        }
        None => {
            let len = cleaned.parse::<u64>().ok()?;
            (*running_offset, len)
        }
    };
    if len == 0 {
        return None;
    }
    let end = start.checked_add(len - 1)?;
    *running_offset = start.saturating_add(len);
    Some((start, end))
}

fn parse_hls_media_playlist(
    raw: &str,
    prefix: &str,
    init_name: Option<&str>,
) -> (Vec<HlsPlaylistEntry>, Option<HlsPlaylistEntry>, String) {
    let clean_prefix = prefix.trim_end_matches('_');
    let default_init = format!("{clean_prefix}_init.mp4");
    let target_init = init_name.unwrap_or(&default_init);

    let mut segments: Vec<HlsPlaylistEntry> = Vec::new();
    let mut init_entry: Option<HlsPlaylistEntry> = None;
    let mut out = String::with_capacity(raw.len());
    let mut pending_seg_range_raw: Option<String> = None;
    let mut map_running_offset = 0u64;
    let mut seg_running_by_uri: HashMap<String, u64> = HashMap::new();

    for line in raw.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        if let Some(br_val) = t.strip_prefix("#EXT-X-BYTERANGE:") {
            pending_seg_range_raw = Some(br_val.trim().to_string());
            continue;
        }
        if t.starts_with("#EXT-X-BYTERANGE") {
            continue;
        }
        if let Some(raw_attrs) = t.strip_prefix("#EXT-X-MAP:") {
            let init_range = hls_attr(t, "BYTERANGE")
                .and_then(|br| parse_hls_byterange(&br, &mut map_running_offset));
            if let Some(uri) = hls_attr(t, "URI").filter(|u| !u.is_empty()) {
                init_entry = Some((uri, init_range));
            }
            let mut attrs: Vec<String> = Vec::new();
            for attr in split_hls_attrs(raw_attrs) {
                let key = attr.split_once('=').map(|(k, _)| k.trim()).unwrap_or("");
                if key.eq_ignore_ascii_case("BYTERANGE") {
                    continue;
                }
                if key.eq_ignore_ascii_case("URI") {
                    attrs.push(format!("URI=\"{target_init}\""));
                } else {
                    attrs.push(attr.to_string());
                }
            }
            out.push_str("#EXT-X-MAP:");
            out.push_str(&attrs.join(","));
            out.push('\n');
            continue;
        }
        if !t.starts_with('#') {
            let range = pending_seg_range_raw.take().and_then(|br| {
                let running = seg_running_by_uri.entry(t.to_string()).or_insert(0);
                parse_hls_byterange(&br, running)
            });
            segments.push((t.to_string(), range));
            let _ = writeln!(out, "{clean_prefix}_{:05}.seg", segments.len());
            continue;
        }
        out.push_str(t);
        out.push('\n');
    }

    (segments, init_entry, out)
}

pub fn rewrite_local_media_m3u8(
    raw: &str,
    prefix: &str,
    init_name: Option<&str>,
) -> (Vec<String>, Option<String>, String) {
    let (segs, init, out) = parse_hls_media_playlist(raw, prefix, init_name);
    (
        segs.into_iter().map(|(u, _)| u).collect(),
        init.map(|(u, _)| u),
        out,
    )
}

fn split_hls_attrs(attrs: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut in_quotes = false;
    let mut start = 0usize;
    for (idx, ch) in attrs.char_indices() {
        match ch {
            '"' => in_quotes = !in_quotes,
            ',' if !in_quotes => {
                let part = attrs[start..idx].trim();
                if !part.is_empty() {
                    out.push(part);
                }
                start = idx + 1;
            }
            _ => {}
        }
    }
    let tail = attrs[start..].trim();
    if !tail.is_empty() {
        out.push(tail);
    }
    out
}

fn hls_attr(line: &str, key: &str) -> Option<String> {
    let mut search = line;
    let needle = format!("{key}=");
    loop {
        let i = search.find(&needle)?;
        let before = search[..i].chars().next_back();
        let rest = &search[i + needle.len()..];
        if matches!(before, Some(':' | ',') | None) || before.is_some_and(char::is_whitespace) {
            return Some(match rest.strip_prefix('"') {
                Some(q) => q.split('"').next()?.to_string(),
                None => rest.split(',').next()?.trim().to_string(),
            });
        }
        search = rest;
    }
}

fn resolve_url(base: Option<&Url>, raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(base) = base
        && let Ok(joined) = base.join(trimmed)
    {
        return joined.into();
    }
    trimmed.to_string()
}

fn hls_variant_class(inf_line: &str) -> u32 {
    hls_attr(inf_line, "RESOLUTION")
        .and_then(|r| {
            r.split_once('x')
                .and_then(|(w, h)| Some(quality_class(w.parse().ok()?, h.parse().ok()?)))
        })
        .unwrap_or(0)
}

fn normalize_codec_pref(pref: &str) -> &'static str {
    let p = pref.trim();
    if p.eq_ignore_ascii_case("av1") || p.eq_ignore_ascii_case("av01") {
        "av1"
    } else if p.eq_ignore_ascii_case("vp9") || p.eq_ignore_ascii_case("vp09") {
        "vp9"
    } else if p.eq_ignore_ascii_case("h264")
        || p.eq_ignore_ascii_case("avc")
        || p.eq_ignore_ascii_case("avc1")
    {
        "h264"
    } else if p.eq_ignore_ascii_case("hevc")
        || p.eq_ignore_ascii_case("h265")
        || p.eq_ignore_ascii_case("hvc1")
    {
        "hevc"
    } else {
        ""
    }
}

fn select_best_hls_video_variant<'a>(
    master_text: &'a str,
    max_height: u32,
    codec_pref: &str,
) -> Option<(&'a str, &'a str)> {
    let lines: Vec<&str> = master_text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let mut variants: Vec<(&str, &str)> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let l = lines[i];
        if l.starts_with("#EXT-X-STREAM-INF")
            && let Some(&u) = lines.get(i + 1).filter(|u| !u.starts_with('#'))
        {
            variants.push((l, u));
            i += 2;
            continue;
        }
        i += 1;
    }

    let pref = normalize_codec_pref(codec_pref);
    let codec_kind = |l: &str| -> &'static str {
        let c = hls_attr(l, "CODECS")
            .unwrap_or_default()
            .to_ascii_lowercase();
        if c.contains("av01") {
            "av1"
        } else if c.contains("vp09") || c.contains("vp9") {
            "vp9"
        } else if c.contains("avc1") || c.contains("avc3") || c.is_empty() {
            "h264"
        } else if c.contains("hvc1")
            || c.contains("hev1")
            || c.contains("dvh1")
            || c.contains("dvhe")
        {
            "hevc"
        } else {
            "other"
        }
    };
    let is_playable = |l: &str| -> bool {
        let kind = codec_kind(l);
        matches!(kind, "av1" | "vp9" | "h264") || (pref == "hevc" && kind == "hevc")
    };
    let codec_rank = |l: &str| -> u32 {
        let kind = codec_kind(l);
        match (pref, kind) {
            ("av1", "av1") | ("vp9", "vp9") | ("h264", "h264") | ("hevc", "hevc") => 4,
            (_, "vp9") => 3,
            (_, "h264") => 2,
            (_, "av1") => 1,
            _ => 0,
        }
    };
    let is_sdr = |l: &str| -> bool {
        let codecs = hls_attr(l, "CODECS").unwrap_or_default();
        let video_range = hls_attr(l, "VIDEO-RANGE")
            .unwrap_or_default()
            .to_ascii_uppercase();
        !is_hdr_codecs(&codecs) && !matches!(video_range.as_str(), "PQ" | "HLG")
    };
    let bw = |l: &str| -> u64 {
        hls_attr(l, "BANDWIDTH")
            .and_then(|b| b.parse::<u64>().ok())
            .unwrap_or(0)
    };

    let fits: Vec<&(&str, &str)> = variants
        .iter()
        .filter(|(l, _)| max_height == 0 || hls_variant_class(l) <= max_height)
        .collect();
    if fits.is_empty() {
        variants
            .iter()
            .min_by_key(|(l, _)| (!is_playable(l), hls_variant_class(l), bw(l)))
            .copied()
    } else {
        fits.into_iter()
            .max_by_key(|(l, _)| {
                (
                    is_playable(l),
                    hls_variant_class(l),
                    is_sdr(l),
                    codec_rank(l),
                    bw(l),
                )
            })
            .copied()
    }
}

fn select_best_hls_audio_uri(
    master_text: &str,
    target_group: Option<&str>,
    audio_lang: Option<&str>,
) -> Option<String> {
    let medias: Vec<&str> = master_text
        .lines()
        .map(str::trim)
        .filter(|l| {
            l.starts_with("#EXT-X-MEDIA")
                && hls_attr(l, "TYPE").as_deref() == Some("AUDIO")
                && hls_attr(l, "URI").is_some_and(|u| !u.is_empty())
        })
        .collect();
    if medias.is_empty() {
        return None;
    }

    let pool: Vec<&str> = if let Some(group) = target_group {
        let in_group: Vec<&str> = medias
            .iter()
            .copied()
            .filter(|m| hls_attr(m, "GROUP-ID").as_deref() == Some(group))
            .collect();
        if in_group.is_empty() { medias } else { in_group }
    } else {
        medias
    };

    let want = audio_lang.map(str::trim).filter(|s| !s.is_empty());
    pool.into_iter()
        .max_by_key(|m| {
            let name = yt_core::hls_media_name(m)
                .or_else(|| hls_attr(m, "NAME"))
                .unwrap_or_default();
            let lang = hls_attr(m, "LANGUAGE").unwrap_or_default();
            let group = hls_attr(m, "GROUP-ID").unwrap_or_default();
            let is_default = hls_attr(m, "DEFAULT").as_deref() == Some("YES");
            let is_auto = hls_attr(m, "AUTOSELECT").as_deref() == Some("YES");
            let is_original = name.to_ascii_lowercase().contains("original");

            let group_rank: u8 = if group == "234" {
                2
            } else if group != "233" {
                1
            } else {
                0
            };

            let lang_rank: u8 = match want {
                Some(w) => {
                    let wl = w.to_ascii_lowercase();
                    let nl = name.to_ascii_lowercase();
                    let ll = lang.to_ascii_lowercase();
                    if nl == wl || ll == wl {
                        2
                    } else if yt_core::streams::audio_lang_matches(&lang, w) {
                        1
                    } else {
                        0
                    }
                }
                None => u8::from(is_original),
            };

            (lang_rank, group_rank, is_default, is_auto)
        })
        .and_then(|m| hls_attr(m, "URI"))
}

fn is_direct_non_hls_format(f: &StreamFormat) -> bool {
    if f.url.trim().is_empty() {
        return false;
    }
    let mime_lower = f.mime.to_ascii_lowercase();
    if mime_lower.contains("mpegurl") || mime_lower.contains("audio/hls") {
        return false;
    }
    let url_lower = f.url.to_ascii_lowercase();
    !url_lower.contains(".m3u8")
}

fn has_direct_video_formats(info: &StreamInfo) -> bool {
    info.muxed.iter().any(is_direct_non_hls_format)
        || (info
            .video
            .iter()
            .any(|f| is_direct_non_hls_format(f) && f.mime.to_ascii_lowercase().contains("mp4"))
            && info
                .audio
                .iter()
                .any(|a| is_direct_non_hls_format(a) && a.mime.to_ascii_lowercase().contains("mp4")))
}

fn rematch_direct_audio_format<'a>(
    info: &'a StreamInfo,
    target_itag: u32,
    audio_lang: Option<&str>,
) -> Option<(&'a StreamFormat, &'static str, bool)> {
    if let Some(a) = info
        .audio
        .iter()
        .find(|f| f.itag == target_itag && is_direct_non_hls_format(f))
    {
        let ext = if a.mime.contains("webm") {
            "webm"
        } else {
            "m4a"
        };
        return Some((a, ext, false));
    }
    if let Some(m) = info
        .muxed
        .iter()
        .find(|f| f.itag == target_itag && is_direct_non_hls_format(f))
    {
        let ext = if m.mime.contains("webm") {
            "webm"
        } else {
            "mp4"
        };
        return Some((m, ext, true));
    }
    pick_direct_audio_format(info, audio_lang)
}

fn rematch_adaptive_video_format<'a>(
    info: &'a StreamInfo,
    target_itag: u32,
    max_height: u32,
    audio_lang: Option<&str>,
    codec_pref: &str,
) -> Option<&'a StreamFormat> {
    info.video
        .iter()
        .find(|f| {
            f.itag == target_itag
                && is_direct_non_hls_format(f)
                && f.mime.to_ascii_lowercase().contains("mp4")
        })
        .or_else(|| {
            pick_adaptive_fmp4_pair(info, max_height, audio_lang, codec_pref).map(|(v, _)| v)
        })
}

fn rematch_adaptive_audio_format<'a>(
    info: &'a StreamInfo,
    target_itag: u32,
    audio_lang: Option<&str>,
) -> Option<&'a StreamFormat> {
    if let Some(a) = info.audio.iter().find(|f| {
        f.itag == target_itag
            && is_direct_non_hls_format(f)
            && f.mime.to_ascii_lowercase().contains("mp4")
    }) {
        return Some(a);
    }
    let want = audio_lang.map(str::trim).filter(|s| !s.is_empty());
    let mut mp4_audio: Vec<&StreamFormat> = info
        .audio
        .iter()
        .filter(|a| is_direct_non_hls_format(a) && a.mime.to_ascii_lowercase().contains("mp4"))
        .collect();
    if let Some(w) = want {
        let matched: Vec<&StreamFormat> = mp4_audio
            .iter()
            .copied()
            .filter(|a| {
                a.audio_language
                    .as_deref()
                    .is_some_and(|l| yt_core::streams::audio_lang_matches(l, w))
            })
            .collect();
        if !matched.is_empty() {
            mp4_audio = matched;
        }
    } else {
        let defaults: Vec<&StreamFormat> = mp4_audio
            .iter()
            .copied()
            .filter(|a| a.audio_default)
            .collect();
        if !defaults.is_empty() {
            mp4_audio = defaults;
        }
    }
    mp4_audio.into_iter().max_by_key(|a| a.bitrate)
}

fn rematch_direct_video_format(
    info: &StreamInfo,
    target_itag: u32,
    max_height: u32,
) -> Option<&StreamFormat> {
    info.muxed
        .iter()
        .find(|f| f.itag == target_itag && is_direct_non_hls_format(f))
        .or_else(|| pick_direct_video_format(info, max_height))
}

fn has_direct_audio_formats(info: &StreamInfo) -> bool {
    info.audio.iter().any(is_direct_non_hls_format)
        || info.muxed.iter().any(is_direct_non_hls_format)
}

fn pick_direct_audio_format<'a>(
    info: &'a StreamInfo,
    audio_lang: Option<&str>,
) -> Option<(&'a StreamFormat, &'static str, bool)> {
    let want = audio_lang.map(str::trim).filter(|s| !s.is_empty());
    let mut cands: Vec<&StreamFormat> = info
        .audio
        .iter()
        .filter(|a| is_direct_non_hls_format(a))
        .collect();
    if let Some(w) = want {
        let matched: Vec<&StreamFormat> = cands
            .iter()
            .copied()
            .filter(|a| {
                a.audio_language
                    .as_deref()
                    .is_some_and(|l| yt_core::streams::audio_lang_matches(l, w))
            })
            .collect();
        if !matched.is_empty() {
            cands = matched;
        }
    } else {
        let defaults: Vec<&StreamFormat> =
            cands.iter().copied().filter(|a| a.audio_default).collect();
        if !defaults.is_empty() {
            cands = defaults;
        }
    }
    if let Some(best) = cands
        .into_iter()
        .max_by_key(|a| (a.mime.contains("mp4"), a.bitrate))
    {
        let ext = if best.mime.contains("webm") {
            "webm"
        } else {
            "m4a"
        };
        return Some((best, ext, false));
    }
    info.muxed
        .iter()
        .filter(|m| is_direct_non_hls_format(m))
        .max_by_key(|m| (m.height, m.bitrate))
        .map(|m| {
            let ext = if m.mime.contains("webm") {
                "webm"
            } else {
                "mp4"
            };
            (m, ext, true)
        })
}

fn pick_adaptive_fmp4_pair<'a>(
    info: &'a StreamInfo,
    max_height: u32,
    audio_lang: Option<&str>,
    codec_pref: &str,
) -> Option<(&'a StreamFormat, &'a StreamFormat)> {
    let want = audio_lang.map(str::trim).filter(|s| !s.is_empty());
    let mut mp4_audio: Vec<&StreamFormat> = info
        .audio
        .iter()
        .filter(|a| is_direct_non_hls_format(a) && a.mime.to_ascii_lowercase().contains("mp4"))
        .collect();
    let mut explicit_lang_matched = false;
    if let Some(w) = want {
        let matched: Vec<&StreamFormat> = mp4_audio
            .iter()
            .copied()
            .filter(|a| {
                a.audio_language
                    .as_deref()
                    .is_some_and(|l| yt_core::streams::audio_lang_matches(l, w))
            })
            .collect();
        if !matched.is_empty() {
            mp4_audio = matched;
            explicit_lang_matched = true;
        }
    } else {
        let defaults: Vec<&StreamFormat> = mp4_audio
            .iter()
            .copied()
            .filter(|a| a.audio_default)
            .collect();
        if !defaults.is_empty() {
            mp4_audio = defaults;
        }
    }
    let audio_fmt = mp4_audio.into_iter().max_by_key(|a| a.bitrate)?;

    let best_muxed_height = info
        .muxed
        .iter()
        .filter(|f| is_direct_non_hls_format(f) && (max_height == 0 || fmt_class(f) <= max_height))
        .map(fmt_class)
        .max()
        .unwrap_or(0);
    if !explicit_lang_matched && max_height != 0 && max_height <= best_muxed_height {
        return None;
    }

    let pref = normalize_codec_pref(codec_pref);
    let codec_rank = |codecs: &str| -> u32 {
        let c = codecs.to_ascii_lowercase();
        let kind = if c.contains("av01") {
            "av1"
        } else if c.contains("vp09") || c.contains("vp9") {
            "vp9"
        } else if c.contains("avc1") || c.contains("avc3") || c.is_empty() {
            "h264"
        } else if c.contains("hvc1") || c.contains("hev1") {
            "hevc"
        } else {
            "other"
        };
        match (pref, kind) {
            ("av1", "av1") | ("vp9", "vp9") | ("h264", "h264") | ("hevc", "hevc") => 4,
            (_, "avc1") | (_, "h264") => 3,
            (_, "vp9") => 2,
            (_, "av1") => 1,
            _ => 0,
        }
    };

    let video_fmt = info
        .video
        .iter()
        .filter(|f| {
            is_direct_non_hls_format(f)
                && f.mime.to_ascii_lowercase().contains("mp4")
                && (explicit_lang_matched || fmt_class(f) > best_muxed_height)
                && (max_height == 0 || fmt_class(f) <= max_height)
        })
        .max_by_key(|f| {
            (
                fmt_class(f),
                !is_hdr_codecs(&f.codecs),
                codec_rank(&f.codecs),
                f.fps,
                f.bitrate,
            )
        })?;

    Some((video_fmt, audio_fmt))
}

#[cfg(test)]
fn pick_caption_track<'a>(
    captions: &'a [CaptionTrack],
    preferred_lang: &str,
) -> Option<&'a CaptionTrack> {
    pick_caption_track_with_translate(captions, preferred_lang).map(|(t, _)| t)
}

fn pick_caption_track_with_translate<'a, 'b>(
    captions: &'a [CaptionTrack],
    preferred_lang: &'b str,
) -> Option<(&'a CaptionTrack, Option<&'b str>)> {
    if captions.is_empty() {
        return None;
    }
    let trimmed = preferred_lang.trim();
    let pref = trimmed.to_ascii_lowercase();
    if !pref.is_empty() {
        if let Some(exact) = captions
            .iter()
            .filter(|t| t.lang.eq_ignore_ascii_case(&pref))
            .max_by_key(|t| !t.auto)
        {
            return Some((exact, None));
        }
        let prefix = format!("{pref}-");
        if let Some(prefixed) = captions
            .iter()
            .filter(|t| t.lang.to_ascii_lowercase().starts_with(&prefix))
            .max_by_key(|t| !t.auto)
        {
            return Some((prefixed, None));
        }
        if let Some(translatable) = captions
            .iter()
            .filter(|t| t.is_translatable)
            .max_by_key(|t| !t.auto)
        {
            return Some((translatable, Some(trimmed)));
        }
    }
    captions.first().map(|t| (t, None))
}

async fn download_companion_subtitle(
    yt: &YtClient,
    info: &StreamInfo,
    stem: &str,
    video_id: &str,
    preferred_lang: &str,
    downloads_dir: &Path,
) -> (Option<String>, Option<String>) {
    let Some((track, translate_lang)) =
        pick_caption_track_with_translate(&info.captions, preferred_lang)
    else {
        return (None, None);
    };
    let transcript = match yt.fetch_transcript(track, translate_lang).await {
        Ok(t) => t,
        Err(err) => {
            tracing::debug!(
                video_id,
                lang = %track.lang,
                translate_lang = ?translate_lang,
                error = %err,
                "companion subtitle fetch failed"
            );
            return (None, None);
        }
    };
    if transcript.cues.is_empty() {
        return (None, None);
    }
    let vtt = transcript.to_vtt();
    let raw_lang = if transcript.lang.trim().is_empty() {
        track.lang.trim()
    } else {
        transcript.lang.trim()
    };
    let clean_lang: String = raw_lang
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    let lang_part = if clean_lang.is_empty() { "sub" } else { &clean_lang };
    let vtt_path = downloads_dir.join(format!("{stem}.{lang_part}.vtt"));
    if let Err(err) = tokio::fs::write(&vtt_path, vtt.as_bytes()).await {
        tracing::warn!(
            path = %vtt_path.display(),
            error = %err,
            "failed to write companion subtitle"
        );
        return (None, None);
    }
    (
        Some(vtt_path.to_string_lossy().into_owned()),
        Some(raw_lang.to_string()),
    )
}

async fn concat_audio_segments_to_file(
    init_path: Option<&Path>,
    seg_paths: &[PathBuf],
    dst: &Path,
    cancel: &AtomicBool,
) -> Result<&'static str> {
    let mut out = tokio::fs::File::create(dst).await?;
    let mut is_adts_aac: Option<bool> = None;

    if let Some(init) = init_path
        && tokio::fs::metadata(init).await.is_ok_and(|m| m.is_file())
    {
        if cancel.load(Ordering::SeqCst) {
            return Err(cancelled_err());
        }
        let init_bytes = tokio::fs::read(init).await?;
        is_adts_aac = Some(false);
        out.write_all(&init_bytes).await?;
    }

    for seg in seg_paths {
        if cancel.load(Ordering::SeqCst) {
            return Err(cancelled_err());
        }
        let chunk = tokio::fs::read(seg).await?;
        let detected = *is_adts_aac.get_or_insert_with(|| {
            chunk.starts_with(b"ID3")
                || (chunk.len() >= 2 && chunk[0] == 0xFF && (chunk[1] & 0xF0) == 0xF0)
        });
        let slice = if detected {
            strip_id3v2_tag(&chunk)
        } else {
            &chunk
        };
        out.write_all(slice).await?;
    }

    out.flush().await?;
    Ok(if is_adts_aac == Some(true) {
        "aac"
    } else {
        "m4a"
    })
}

fn pick_direct_video_format(info: &StreamInfo, max_height: u32) -> Option<&StreamFormat> {
    let list: Vec<&StreamFormat> = info
        .muxed
        .iter()
        .filter(|f| is_direct_non_hls_format(f))
        .collect();
    if list.is_empty() {
        return None;
    }
    let fits: Vec<&StreamFormat> = list
        .iter()
        .copied()
        .filter(|f| max_height == 0 || fmt_class(f) <= max_height)
        .collect();
    if fits.is_empty() {
        list.into_iter().min_by_key(|f| (fmt_class(f), f.bitrate))
    } else {
        fits.into_iter()
            .max_by_key(|f| (fmt_class(f), f.fps, f.bitrate))
    }
}

async fn fetch_text_with_retries(
    http: &reqwest::Client,
    url: &str,
    cancel: &AtomicBool,
) -> Result<(Url, String)> {
    let mut last_err: Option<StoreError> = None;
    for attempt in 0..=MAX_RETRIES {
        if cancel.load(Ordering::SeqCst) {
            return Err(cancelled_err());
        }
        match http.get(url).header(USER_AGENT, stream_user_agent(url)).send().await {
            Ok(resp) if resp.status().is_success() => {
                let resolved = resp.url().clone();
                match resp.text().await {
                    Ok(txt) => return Ok((resolved, txt)),
                    Err(err) => last_err = Some(io_other(err.to_string())),
                }
            }
            Ok(resp) => {
                let status = resp.status();
                if matches!(status, StatusCode::FORBIDDEN | StatusCode::GONE) {
                    return Err(url_expired_err(status, url));
                }
                last_err = Some(io_other(format!("HTTP {status} for {url}")));
            }
            Err(err) => {
                last_err = Some(io_other(err.to_string()));
            }
        }
        if attempt < MAX_RETRIES && !cancel.load(Ordering::SeqCst) {
            tokio::time::sleep(transient_backoff(attempt)).await;
        }
    }
    Err(last_err.unwrap_or_else(|| io_other(format!("failed to fetch {url}"))))
}

struct TmpFileGuard {
    path: PathBuf,
    armed: bool,
}

impl TmpFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TmpFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

async fn rename_with_retries(from: &Path, to: &Path) -> std::io::Result<()> {
    const MAX_RENAME_ATTEMPTS: usize = 4;
    const RENAME_RETRY_DELAY: Duration = Duration::from_millis(30);
    let mut last_err = None;
    for attempt in 0..MAX_RENAME_ATTEMPTS {
        match tokio::fs::rename(from, to).await {
            Ok(()) => return Ok(()),
            Err(err) => {
                last_err = Some(err);
                if attempt + 1 < MAX_RENAME_ATTEMPTS {
                    tokio::time::sleep(RENAME_RETRY_DELAY).await;
                }
            }
        }
    }
    Err(last_err.unwrap_or_else(|| std::io::Error::other("rename failed")))
}

async fn download_segment_to_file_with_retries(
    http: &reqwest::Client,
    url: &str,
    range: Option<(u64, u64)>,
    seg_path: &Path,
    cancel: &AtomicBool,
) -> Result<u64> {
    let mut last_err: Option<StoreError> = None;
    for attempt in 0..=MAX_RETRIES {
        if cancel.load(Ordering::SeqCst) {
            return Err(cancelled_err());
        }
        let mut req = http.get(url).header(USER_AGENT, stream_user_agent(url));
        if let Some((start, end)) = range {
            req = req.header(RANGE, format!("bytes={start}-{end}"));
        }
        match req.send().await {
            Ok(resp) if resp.status() == StatusCode::NO_CONTENT => {
                last_err = Some(io_other(format!("HTTP 204 No Content for {url}")));
            }
            Ok(resp) if resp.status().is_success() => {
                let status = resp.status();
                let slice_full_body = range.filter(|_| status == StatusCode::OK);
                let tmp_path = next_hls_segment_tmp_path(seg_path);
                let mut tmp_guard = TmpFileGuard::new(tmp_path.clone());
                let file = tokio::fs::File::create(&tmp_path).await?;
                let mut writer = BufWriter::with_capacity(SEGMENT_WRITE_BUFFER_BYTES, file);
                let mut stream = resp.bytes_stream();
                let mut seen: u64 = 0;
                let mut written: u64 = 0;
                let mut stream_err: Option<StoreError> = None;
                let mut write_err: Option<std::io::Error> = None;
                let mut cancelled = false;

                while let Some(item) = stream.next().await {
                    if cancel.load(Ordering::SeqCst) {
                        cancelled = true;
                        break;
                    }
                    match item {
                        Ok(chunk) => {
                            if let Some((start, end)) = slice_full_body {
                                let chunk_start = seen;
                                let chunk_end = seen.saturating_add(chunk.len() as u64);
                                seen = chunk_end;
                                let target_end = end.saturating_add(1);
                                if chunk_end > start && chunk_start < target_end {
                                    let lo = start.saturating_sub(chunk_start) as usize;
                                    let hi = (target_end.min(chunk_end) - chunk_start) as usize;
                                    if let Err(err) = writer.write_all(&chunk[lo..hi]).await {
                                        write_err = Some(err);
                                        break;
                                    }
                                    written += (hi - lo) as u64;
                                }
                                if seen >= target_end {
                                    break;
                                }
                            } else {
                                if let Err(err) = writer.write_all(&chunk).await {
                                    write_err = Some(err);
                                    break;
                                }
                                written += chunk.len() as u64;
                            }
                        }
                        Err(err) => {
                            stream_err = Some(io_other(err.to_string()));
                            break;
                        }
                    }
                }

                if cancelled {
                    drop(writer);
                    let _ = tokio::fs::remove_file(&tmp_path).await;
                    tmp_guard.disarm();
                    return Err(cancelled_err());
                }
                if let Some(err) = write_err {
                    drop(writer);
                    let _ = tokio::fs::remove_file(&tmp_path).await;
                    tmp_guard.disarm();
                    return Err(err.into());
                }
                if let Some(err) = stream_err {
                    drop(writer);
                    let _ = tokio::fs::remove_file(&tmp_path).await;
                    tmp_guard.disarm();
                    last_err = Some(err);
                } else if let Some((start, end)) = slice_full_body
                    && (seen <= end
                        || written != end.saturating_sub(start).saturating_add(1))
                {
                    drop(writer);
                    let _ = tokio::fs::remove_file(&tmp_path).await;
                    tmp_guard.disarm();
                    last_err = Some(io_other(format!(
                        "truncated byte range {start}-{end}: expected {} bytes, got {written} (response length {seen})",
                        end.saturating_sub(start).saturating_add(1)
                    )));
                } else if written == 0 {
                    drop(writer);
                    let _ = tokio::fs::remove_file(&tmp_path).await;
                    tmp_guard.disarm();
                    last_err = Some(io_other(format!("empty segment body (0 bytes) for {url}")));
                } else {
                    let flush_res = writer.flush().await;
                    drop(writer);
                    if let Err(err) = flush_res {
                        let _ = tokio::fs::remove_file(&tmp_path).await;
                        tmp_guard.disarm();
                        return Err(err.into());
                    }
                    if let Err(err) = rename_with_retries(&tmp_path, seg_path).await {
                        let _ = tokio::fs::remove_file(&tmp_path).await;
                        tmp_guard.disarm();
                        return Err(err.into());
                    }
                    tmp_guard.disarm();
                    return Ok(written);
                }
            }
            Ok(resp) => {
                let status = resp.status();
                if matches!(status, StatusCode::FORBIDDEN | StatusCode::GONE) {
                    return Err(url_expired_err(status, url));
                }
                last_err = Some(io_other(format!("HTTP {status} for {url}")));
            }
            Err(err) => {
                last_err = Some(io_other(err.to_string()));
            }
        }
        if attempt < MAX_RETRIES && !cancel.load(Ordering::SeqCst) {
            tokio::time::sleep(transient_backoff(attempt)).await;
        }
    }
    Err(last_err.unwrap_or_else(|| io_other(format!("failed to download {url}"))))
}

async fn probe_total_length(
    http: &reqwest::Client,
    url: &str,
    cancel: &AtomicBool,
) -> Result<Option<u64>> {
    for attempt in 0..=MAX_RETRIES {
        if cancel.load(Ordering::SeqCst) {
            return Err(cancelled_err());
        }
        if let Ok(resp) = http
            .get(url)
            .header(USER_AGENT, stream_user_agent(url))
            .header(RANGE, "bytes=0-0")
            .send()
            .await
        {
            let status = resp.status();
            if matches!(status, StatusCode::FORBIDDEN | StatusCode::GONE) {
                return Err(url_expired_err(status, "length probe"));
            }
            if let Some(cr) = resp
                .headers()
                .get(CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                && let Some(total) = cr.rsplit('/').next().and_then(|s| s.trim().parse().ok())
            {
                return Ok(Some(total));
            }
            if status == StatusCode::OK
                && let Some(cl) = resp
                    .headers()
                    .get(CONTENT_LENGTH)
                    .and_then(|v| v.to_str().ok())
                && let Ok(total) = cl.parse::<u64>()
            {
                return Ok(Some(total));
            }
        }
        if attempt < MAX_RETRIES && !cancel.load(Ordering::SeqCst) {
            tokio::time::sleep(transient_backoff(attempt)).await;
        }
    }
    Ok(None)
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
async fn download_direct_to_part(
    mgr: &DownloadManager,
    id: &str,
    url: &str,
    known_len: Option<u64>,
    part_path: &Path,
    http: &reqwest::Client,
    cancel: &Arc<AtomicBool>,
    window: ProgressWindow,
) -> Result<u64> {
    if tokio::fs::metadata(part_path)
        .await
        .is_ok_and(|m| m.is_dir())
    {
        let _ = tokio::fs::remove_dir_all(part_path).await;
    }

    let total = match known_len {
        Some(len) => Some(len),
        None => probe_total_length(http, url, cancel).await?,
    };

    match total {
        Some(total) => {
            download_range_to_file(mgr, id, url, total, part_path, http, cancel, window).await
        }
        None => download_unbounded_to_file(mgr, id, url, part_path, http, cancel, window).await,
    }
}

#[allow(clippy::too_many_arguments)]
async fn download_direct_to_part_with_meta(
    mgr: &DownloadManager,
    id: &str,
    url: &str,
    known_len: Option<u64>,
    itag: u32,
    part_path: &Path,
    http: &reqwest::Client,
    cancel: &Arc<AtomicBool>,
    window: ProgressWindow,
) -> Result<u64> {
    if tokio::fs::metadata(part_path)
        .await
        .is_ok_and(|m| m.is_dir())
    {
        let _ = tokio::fs::remove_dir_all(part_path).await;
    }

    let total = match known_len {
        Some(len) => Some(len),
        None => probe_total_length(http, url, cancel).await?,
    };

    let expected_meta = PartMeta {
        itag,
        content_length: total,
    };
    reconcile_part_meta(part_path, &expected_meta).await?;

    match total {
        Some(total) => {
            download_range_to_file(mgr, id, url, total, part_path, http, cancel, window).await
        }
        None => download_unbounded_to_file(mgr, id, url, part_path, http, cancel, window).await,
    }
}

fn parse_content_range_total(resp: &reqwest::Response) -> Option<u64> {
    resp.headers()
        .get(CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|cr| cr.rsplit('/').next())
        .and_then(|s| s.trim().parse::<u64>().ok())
}

#[allow(clippy::too_many_arguments)]
async fn download_range_to_file(
    mgr: &DownloadManager,
    id: &str,
    url: &str,
    total: u64,
    part_path: &Path,
    http: &reqwest::Client,
    cancel: &Arc<AtomicBool>,
    window: ProgressWindow,
) -> Result<u64> {
    if total == 0 {
        let mut file = tokio::fs::File::create(part_path).await?;
        file.flush().await?;
        return Ok(0);
    }

    let existing_len = tokio::fs::metadata(part_path)
        .await
        .ok()
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .unwrap_or(0);

    if existing_len == total {
        mgr.update_job(id, cancel, |s| {
            s.downloaded_bytes = window.bytes_offset + total;
            s.progress = window.end;
        });
        return Ok(total);
    }

    let (mut writer, mut pos) = if existing_len > 0 && existing_len < total {
        let f = tokio::fs::OpenOptions::new()
            .write(true)
            .append(true)
            .open(part_path)
            .await?;
        mgr.update_job(id, cancel, |s| {
            s.downloaded_bytes = window.bytes_offset + existing_len;
            s.progress = window.map_progress(existing_len as f32 / total as f32);
        });
        (BufWriter::with_capacity(FILE_WRITE_BUFFER_BYTES, f), existing_len)
    } else {
        let f = tokio::fs::File::create(part_path).await?;
        (BufWriter::with_capacity(FILE_WRITE_BUFFER_BYTES, f), 0u64)
    };

    let mut first = pos == 0;
    let mut flushed_first = pos > 0;
    let mut stalls = 0usize;
    let mut restarted_from_416 = false;
    let mut last_update_pos = pos;
    let mut last_update_at = Instant::now();
    while pos < total {
        if cancel.load(Ordering::SeqCst) {
            let _ = writer.flush().await;
            return Err(cancelled_err());
        }
        let chunk_size = if first {
            FIRST_CHUNK_BYTES
        } else {
            RANGE_CHUNK_BYTES
        };
        first = false;
        let chunk_end = pos.saturating_add(chunk_size - 1).min(total - 1);
        let mut chunk_ok = false;
        let mut restart_from_zero = false;
        let mut last_err: Option<StoreError> = None;

        for attempt in 0..=MAX_RETRIES {
            if cancel.load(Ordering::SeqCst) {
                let _ = writer.flush().await;
                return Err(cancelled_err());
            }
            let range_header = if pos > 0 {
                format!("bytes={pos}-{chunk_end}")
            } else {
                format!("bytes=0-{chunk_end}")
            };
            let resp = http
                .get(url)
                .header(USER_AGENT, stream_user_agent(url))
                .header(RANGE, range_header)
                .send()
                .await;
            match resp {
                Ok(r) if r.status() == StatusCode::PARTIAL_CONTENT || r.status() == StatusCode::OK => {
                    let is_full_reset = r.status() == StatusCode::OK;
                    if is_full_reset && pos > 0 {
                        drop(writer);
                        let f = tokio::fs::File::create(part_path).await?;
                        writer = BufWriter::with_capacity(FILE_WRITE_BUFFER_BYTES, f);
                        pos = 0;
                        flushed_first = false;
                        last_update_pos = 0;
                        last_update_at = Instant::now();
                        mgr.update_job(id, cancel, |s| {
                            s.downloaded_bytes = window.bytes_offset;
                            s.progress = window.start;
                        });
                    }
                    let effective_end = if is_full_reset { total - 1 } else { chunk_end };
                    let mut stream = r.bytes_stream();
                    let mut read_err = None;
                    while let Some(item) = stream.next().await {
                        if cancel.load(Ordering::SeqCst) {
                            let _ = writer.flush().await;
                            return Err(cancelled_err());
                        }
                        match item {
                            Ok(bytes) => {
                                if bytes.is_empty() {
                                    continue;
                                }
                                let remaining = (effective_end - pos + 1) as usize;
                                let slice = &bytes[..bytes.len().min(remaining)];
                                writer.write_all(slice).await?;
                                pos += slice.len() as u64;
                                if !flushed_first
                                    || pos.saturating_sub(last_update_pos) >= PROGRESS_UPDATE_BYTES
                                    || last_update_at.elapsed() >= PROGRESS_UPDATE_INTERVAL
                                {
                                    writer.flush().await?;
                                    flushed_first = true;
                                    last_update_pos = pos;
                                    last_update_at = Instant::now();
                                    mgr.update_job(id, cancel, |s| {
                                        s.downloaded_bytes = window.bytes_offset + pos;
                                        s.progress = window.map_progress(pos as f32 / total as f32);
                                    });
                                }
                                if pos > effective_end {
                                    break;
                                }
                            }
                            Err(err) => {
                                read_err = Some(io_other(err.to_string()));
                                break;
                            }
                        }
                    }
                    if let Some(err) = read_err {
                        let _ = writer.flush().await;
                        last_err = Some(err);
                    } else {
                        chunk_ok = true;
                        break;
                    }
                }
                Ok(r) => {
                    let status = r.status();
                    if matches!(status, StatusCode::FORBIDDEN | StatusCode::GONE) {
                        let _ = writer.flush().await;
                        return Err(url_expired_err(status, "range download"));
                    }
                    if status == StatusCode::RANGE_NOT_SATISFIABLE {
                        if let Some(actual_total) = parse_content_range_total(&r)
                            && actual_total > 0
                            && pos == actual_total
                        {
                            writer.flush().await?;
                            drop(writer);
                            mgr.update_job(id, cancel, |s| {
                                s.downloaded_bytes = window.bytes_offset + pos;
                                s.progress = window.end;
                            });
                            return Ok(pos);
                        }
                        if pos > 0 && !restarted_from_416 {
                            restarted_from_416 = true;
                            drop(writer);
                            let f = tokio::fs::File::create(part_path).await?;
                            writer = BufWriter::with_capacity(FILE_WRITE_BUFFER_BYTES, f);
                            pos = 0;
                            first = true;
                            flushed_first = false;
                            stalls = 0;
                            last_update_pos = 0;
                            last_update_at = Instant::now();
                            mgr.update_job(id, cancel, |s| {
                                s.downloaded_bytes = window.bytes_offset;
                                s.progress = window.start;
                            });
                            restart_from_zero = true;
                            break;
                        }
                        let _ = writer.flush().await;
                        return Err(io_other(format!("HTTP {status} for range download")));
                    }
                    last_err = Some(io_other(format!("HTTP {status} for range download")));
                }
                Err(err) => {
                    last_err = Some(io_other(err.to_string()));
                }
            }
            if attempt < MAX_RETRIES && !cancel.load(Ordering::SeqCst) {
                tokio::time::sleep(transient_backoff(attempt)).await;
            }
        }

        if restart_from_zero {
            continue;
        }
        if !chunk_ok {
            let _ = writer.flush().await;
            return Err(last_err.unwrap_or_else(|| io_other("range download chunk failed")));
        }
        if pos < total && pos <= chunk_end {
            stalls += 1;
            if stalls > MAX_STALLS {
                let _ = writer.flush().await;
                return Err(io_other("range download stalled"));
            }
        } else {
            stalls = 0;
        }
    }

    writer.flush().await?;
    drop(writer);
    mgr.update_job(id, cancel, |s| {
        s.downloaded_bytes = window.bytes_offset + pos;
        s.progress = window.map_progress(pos as f32 / total as f32);
    });
    Ok(pos)
}

async fn download_unbounded_to_file(
    mgr: &DownloadManager,
    id: &str,
    url: &str,
    part_path: &Path,
    http: &reqwest::Client,
    cancel: &Arc<AtomicBool>,
    window: ProgressWindow,
) -> Result<u64> {
    let mut last_err: Option<StoreError> = None;
    for attempt in 0..=MAX_RETRIES {
        if cancel.load(Ordering::SeqCst) {
            return Err(cancelled_err());
        }
        let offset = tokio::fs::metadata(part_path)
            .await
            .ok()
            .filter(|m| m.is_file())
            .map(|m| m.len())
            .unwrap_or(0);
        let mut req = http.get(url).header(USER_AGENT, stream_user_agent(url));
        if offset > 0 {
            req = req.header(RANGE, format!("bytes={offset}-"));
        }
        match req.send().await {
            Ok(resp) if resp.status().is_success() => {
                let (mut writer, mut written, expected) =
                    if offset > 0 && resp.status() == StatusCode::PARTIAL_CONTENT {
                        let expected = parse_content_range_total(&resp)
                            .or_else(|| resp.content_length().map(|cl| offset + cl));
                        let f = tokio::fs::OpenOptions::new()
                            .write(true)
                            .append(true)
                            .open(part_path)
                            .await?;
                        mgr.update_job(id, cancel, |s| {
                            s.downloaded_bytes = window.bytes_offset + offset;
                            if let Some(tot) = expected
                                && tot > 0
                            {
                                s.progress = window.map_progress(offset as f32 / tot as f32);
                            }
                        });
                        (BufWriter::with_capacity(FILE_WRITE_BUFFER_BYTES, f), offset, expected)
                    } else {
                        let expected = resp.content_length();
                        let f = tokio::fs::File::create(part_path).await?;
                        if offset > 0 {
                            mgr.update_job(id, cancel, |s| {
                                s.downloaded_bytes = window.bytes_offset;
                                s.progress = window.start;
                            });
                        }
                        (BufWriter::with_capacity(FILE_WRITE_BUFFER_BYTES, f), 0u64, expected)
                    };
                let mut stream = resp.bytes_stream();
                let mut read_err = None;
                let mut flushed_first = written > 0;
                let mut last_update_bytes = written;
                let mut last_update_at = Instant::now();
                while let Some(item) = stream.next().await {
                    if cancel.load(Ordering::SeqCst) {
                        let _ = writer.flush().await;
                        return Err(cancelled_err());
                    }
                    match item {
                        Ok(chunk) => {
                            if !chunk.is_empty() {
                                writer.write_all(&chunk).await?;
                                written += chunk.len() as u64;
                                if !flushed_first
                                    || written.saturating_sub(last_update_bytes) >= PROGRESS_UPDATE_BYTES
                                    || last_update_at.elapsed() >= PROGRESS_UPDATE_INTERVAL
                                {
                                    writer.flush().await?;
                                    flushed_first = true;
                                    last_update_bytes = written;
                                    last_update_at = Instant::now();
                                    mgr.update_job(id, cancel, |s| {
                                        s.downloaded_bytes = window.bytes_offset + written;
                                        if let Some(tot) = expected
                                            && tot > 0
                                        {
                                            s.progress =
                                                window.map_progress(written as f32 / tot as f32);
                                        }
                                    });
                                }
                            }
                        }
                        Err(err) => {
                            read_err = Some(io_other(err.to_string()));
                            break;
                        }
                    }
                }
                if let Some(err) = read_err {
                    let _ = writer.flush().await;
                    last_err = Some(err);
                } else {
                    writer.flush().await?;
                    drop(writer);
                    mgr.update_job(id, cancel, |s| {
                        s.downloaded_bytes = window.bytes_offset + written;
                        if let Some(tot) = expected
                            && tot > 0
                        {
                            s.progress = window.map_progress(written as f32 / tot as f32);
                        }
                    });
                    return Ok(written);
                }
            }
            Ok(resp) => {
                let status = resp.status();
                if matches!(status, StatusCode::FORBIDDEN | StatusCode::GONE) {
                    return Err(url_expired_err(status, "direct download"));
                }
                if offset > 0 && status == StatusCode::RANGE_NOT_SATISFIABLE {
                    if let Some(actual_total) = parse_content_range_total(&resp)
                        && actual_total > 0
                        && offset == actual_total
                    {
                        mgr.update_job(id, cancel, |s| {
                            s.downloaded_bytes = window.bytes_offset + offset;
                            s.progress = window.end;
                        });
                        return Ok(offset);
                    }
                    let _ = tokio::fs::remove_file(part_path).await;
                    mgr.update_job(id, cancel, |s| {
                        s.downloaded_bytes = window.bytes_offset;
                        s.progress = window.start;
                    });
                }
                last_err = Some(io_other(format!("HTTP {status} for direct download")));
            }
            Err(err) => {
                last_err = Some(io_other(err.to_string()));
            }
        }
        if attempt < MAX_RETRIES && !cancel.load(Ordering::SeqCst) {
            tokio::time::sleep(transient_backoff(attempt)).await;
        }
    }
    Err(last_err.unwrap_or_else(|| io_other("direct download failed")))
}

fn backup_path_for(to: &Path) -> PathBuf {
    static BAK_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = BAK_SEQ.fetch_add(1, Ordering::Relaxed);
    let name = to
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "target".to_string());
    let bak_name = format!(".{name}.{}.{seq}.bak", std::process::id());
    to.parent()
        .map(|p| p.join(&bak_name))
        .unwrap_or_else(|| PathBuf::from(bak_name))
}

async fn replace_path_atomic(from: &Path, to: &Path) -> Result<()> {
    let bak = if tokio::fs::try_exists(to).await.unwrap_or(false) {
        let bak_path = backup_path_for(to);
        tokio::fs::rename(to, &bak_path).await?;
        Some(bak_path)
    } else {
        None
    };

    match tokio::fs::rename(from, to).await {
        Ok(()) => {
            if let Some(bak_path) = bak {
                if tokio::fs::metadata(&bak_path)
                    .await
                    .is_ok_and(|m| m.is_dir())
                {
                    let _ = tokio::fs::remove_dir_all(&bak_path).await;
                } else {
                    let _ = tokio::fs::remove_file(&bak_path).await;
                }
            }
            Ok(())
        }
        Err(err) => {
            if let Some(bak_path) = bak {
                let _ = tokio::fs::rename(&bak_path, to).await;
            }
            Err(err.into())
        }
    }
}

async fn replace_file_atomic(from: &Path, to: &Path) -> Result<()> {
    replace_path_atomic(from, to).await
}

async fn replace_dir_atomic(from: &Path, to: &Path) -> Result<()> {
    replace_path_atomic(from, to).await
}

async fn dir_size_bytes(dir: &Path) -> Result<u64> {
    let mut total = 0u64;
    let mut rd = tokio::fs::read_dir(dir).await?;
    while let Some(entry) = rd.next_entry().await? {
        if let Ok(meta) = entry.metadata().await
            && meta.is_file()
        {
            total += meta.len();
        }
    }
    Ok(total)
}

fn cleanup_orphaned_download_temps(downloads_dir: &Path, keep_part_names: &HashSet<String>) {
    let Ok(rd) = std::fs::read_dir(downloads_dir) else {
        return;
    };
    for entry in rd.filter_map(std::result::Result::ok) {
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if keep_part_names.contains(name_str.as_ref()) {
            continue;
        }
        if !name_str.ends_with(".part")
            && !name_str.ends_with(".part.meta")
            && !name_str.starts_with("tmp_")
        {
            continue;
        }
        if path.is_dir() {
            let _ = std::fs::remove_dir_all(&path);
        } else {
            let _ = std::fs::remove_file(&path);
        }
    }
}

fn path_size_sync(path: &Path) -> u64 {
    if let Ok(meta) = std::fs::metadata(path) {
        if meta.is_file() {
            return meta.len();
        }
        if meta.is_dir()
            && let Ok(rd) = std::fs::read_dir(path)
        {
            return rd
                .filter_map(std::result::Result::ok)
                .filter_map(|e| e.metadata().ok())
                .filter(|m| m.is_file())
                .map(|m| m.len())
                .sum();
        }
    }
    0
}

fn remove_part_artifact(downloads_dir: &Path, stem: &str) {
    let candidates = [
        format!("{stem}.part"),
        format!("{stem}.v.part"),
        format!("{stem}.a.part"),
        format!("{stem}.part.meta"),
        format!("{stem}.v.part.meta"),
        format!("{stem}.a.part.meta"),
        format!("tmp_{stem}_mux.part"),
        format!("tmp_{stem}_audio.part"),
        format!("tmp_{stem}_dash.part"),
    ];
    for name in candidates {
        let part_path = downloads_dir.join(name);
        if let Ok(meta) = std::fs::metadata(&part_path) {
            if meta.is_dir() {
                let _ = std::fs::remove_dir_all(&part_path);
            } else {
                let _ = std::fs::remove_file(&part_path);
            }
        }
    }
}

fn job_stem_from_parts(
    id: &str,
    mode: &str,
    quality_label: &str,
    title: &str,
    video_id: &str,
) -> String {
    let tag = if mode == "audio" {
        "audio"
    } else if id.ends_with(":0p") || quality_label.eq_ignore_ascii_case("best") {
        "best"
    } else {
        id.rsplit(':').next().unwrap_or(quality_label)
    };
    sanitize_stem(title, video_id, tag)
}

fn job_stem_from_snapshot(s: &DownloadJobSnapshot) -> String {
    job_stem_from_parts(&s.id, &s.mode, &s.quality_label, &s.video.title, &s.video.id)
}

fn job_stem_from_record(rec: &DownloadRecord) -> String {
    job_stem_from_parts(
        &rec.id,
        &rec.mode,
        &rec.quality_label,
        &rec.video.title,
        &rec.video.id,
    )
}

fn request_from_record(rec: &DownloadRecord, settings: &crate::Settings) -> DownloadRequest {
    let audio_only = rec.mode == "audio";
    let max_height = if audio_only {
        0
    } else {
        rec.id
            .rsplit(':')
            .next()
            .and_then(|s| s.strip_suffix('p'))
            .and_then(|n| n.parse::<u32>().ok())
            .or_else(|| {
                rec.quality_label
                    .strip_suffix('p')
                    .and_then(|n| n.parse::<u32>().ok())
            })
            .or_else(|| {
                rec.quality_label
                    .eq_ignore_ascii_case("best")
                    .then_some(0)
            })
            .unwrap_or(settings.default_quality)
    };
    DownloadRequest {
        video: rec.video.clone(),
        audio_only,
        max_height,
        audio_lang: rec.audio_lang.clone(),
        codec_pref: settings.codec_pref.clone(),
    }
}

fn sanitize_stem(title: &str, video_id: &str, tag: &str) -> String {
    let clean_title: String = title
        .chars()
        .map(|c| {
            if "\\/:*?\"<>|".contains(c) || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect::<String>()
        .trim_matches(|c: char| c.is_whitespace() || c == '.')
        .chars()
        .take(60)
        .collect::<String>()
        .trim_matches(|c: char| c.is_whitespace() || c == '.')
        .to_string();
    let base = if clean_title.is_empty() {
        "video"
    } else {
        &clean_title
    };
    let clean_id: String = video_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    let clean_tag: String = tag
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    format!("{base} [{clean_id}] ({clean_tag})")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{TempDir, sample_video};

    #[test]
    fn strip_id3v2_tag_strips_packed_audio_header() {
        let mut packed = Vec::new();
        packed.extend_from_slice(b"ID3\x04\x00\x00\x00\x00\x00\x05");
        packed.extend_from_slice(b"HELLO");
        let adts = [0xFFu8, 0xF1, 0x50, 0x80, 0x02, 0x1F, 0xFC];
        packed.extend_from_slice(&adts);

        assert_eq!(strip_id3v2_tag(&packed), &adts);

        let mut with_footer = Vec::new();
        with_footer.extend_from_slice(b"ID3\x04\x00\x10\x00\x00\x00\x05");
        with_footer.extend_from_slice(b"HELLO");
        with_footer.extend_from_slice(b"3DI\x04\x00\x10\x00\x00\x00\x05");
        with_footer.extend_from_slice(&adts);
        assert_eq!(strip_id3v2_tag(&with_footer), &adts);

        assert_eq!(strip_id3v2_tag(&adts), &adts);
        assert_eq!(strip_id3v2_tag(b"ID3\x04"), b"ID3\x04");
    }

    #[test]
    fn rewrite_local_media_m3u8_replaces_map_and_segments() {
        let raw = "\
#EXTM3U
#EXT-X-VERSION:7
#EXT-X-TARGETDURATION:5
#EXT-X-MAP:URI=\"https://cdn.example.com/init.mp4\",BYTERANGE=\"720@0\"
#EXTINF:5.0,
#EXT-X-BYTERANGE:5120@720
https://cdn.example.com/seg1.m4s
#EXTINF:5.0,
#EXT-X-BYTERANGE:4096@5840
seg2.m4s
#EXT-X-ENDLIST
";
        let (segs, init_map, local_m3u8) = rewrite_local_media_m3u8(raw, "v", Some("v_init.mp4"));
        assert_eq!(
            segs,
            vec![
                "https://cdn.example.com/seg1.m4s".to_string(),
                "seg2.m4s".to_string()
            ]
        );
        assert_eq!(init_map.as_deref(), Some("https://cdn.example.com/init.mp4"));
        assert!(local_m3u8.contains("#EXT-X-MAP:URI=\"v_init.mp4\"\n"));
        assert!(!local_m3u8.contains("BYTERANGE"));
        assert!(!local_m3u8.contains("#EXT-X-BYTERANGE"));
        assert!(local_m3u8.contains("\nv_00001.seg\n"));
        assert!(local_m3u8.contains("\nv_00002.seg\n"));
        assert!(!local_m3u8.contains("https://cdn.example.com"));

        let swapped_map = "\
#EXTM3U
#EXT-X-MAP:BYTERANGE=\"600@0\",URI=\"https://cdn.example.com/a_init.mp4\"
#EXTINF:4.0,
#EXT-X-BYTERANGE:2048@600
https://cdn.example.com/a1.m4s
";
        let (a_segs, a_init, a_local) =
            rewrite_local_media_m3u8(swapped_map, "a", Some("a_init.mp4"));
        assert_eq!(a_segs, vec!["https://cdn.example.com/a1.m4s".to_string()]);
        assert_eq!(a_init.as_deref(), Some("https://cdn.example.com/a_init.mp4"));
        assert!(a_local.contains("#EXT-X-MAP:URI=\"a_init.mp4\"\n"));
        assert!(!a_local.contains("BYTERANGE"));
        assert!(a_local.contains("\na_00001.seg\n"));
    }

    #[test]
    fn build_local_master_m3u8_rewrites_audio_and_subtitles() {
        let inf = "#EXT-X-STREAM-INF:BANDWIDTH=3500000,CODECS=\"vp09.00.40.08,mp4a.40.2\",RESOLUTION=1920x1080,AUDIO=\"234\",SUBTITLES=\"subs\"";
        let with_audio = build_local_master_m3u8(inf, true, false);
        assert!(with_audio.contains("#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"audio\",NAME=\"Audio\",DEFAULT=YES,AUTOSELECT=YES,URI=\"audio.m3u8\""));
        assert!(!with_audio.contains("TYPE=SUBTITLES"));
        assert!(with_audio.contains("AUDIO=\"audio\""));
        assert!(!with_audio.contains("AUDIO=\"234\""));
        assert!(!with_audio.contains("SUBTITLES="));
        assert!(with_audio.ends_with("video.m3u8\n"));

        let video_only = build_local_master_m3u8(inf, false, false);
        assert!(!video_only.contains("TYPE=AUDIO"));
        assert!(!video_only.contains("AUDIO="));
    }

    #[test]
    fn select_hls_audio_avoids_233_when_234_exists() {
        let master = "\
#EXTM3U
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"233\",NAME=\"English original\",LANGUAGE=\"en\",DEFAULT=YES,AUTOSELECT=YES,URI=\"low.m3u8\"
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"234\",NAME=\"English original\",LANGUAGE=\"en\",DEFAULT=NO,AUTOSELECT=YES,URI=\"high.m3u8\"
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"234\",NAME=\"Spanish\",LANGUAGE=\"es\",DEFAULT=NO,AUTOSELECT=YES,URI=\"es_high.m3u8\"
";
        assert_eq!(
            select_best_hls_audio_uri(master, None, None).as_deref(),
            Some("high.m3u8")
        );
        assert_eq!(
            select_best_hls_audio_uri(master, None, Some("es")).as_deref(),
            Some("es_high.m3u8")
        );
    }

    #[test]
    fn downloads_table_crud_and_safe_cleanup() {
        let dir = TempDir::new("dl_crud");
        let store = Store::open(dir.path().to_path_buf()).unwrap();
        let dl_dir = dir.path().join("downloads");
        std::fs::create_dir_all(&dl_dir).unwrap();

        let inside_file = dl_dir.join("test_video.mp4");
        std::fs::write(&inside_file, b"video-bytes").unwrap();

        let outside_file = dir.path().join("unrelated.txt");
        std::fs::write(&outside_file, b"keep-me").unwrap();

        let v = sample_video("vid1", "Test Video", false);
        let rec1 = DownloadRecord {
            id: "vid1:1080p".into(),
            video: v.clone(),
            mode: "video".into(),
            quality_label: "1080p".into(),
            path: inside_file.to_string_lossy().into_owned(),
            is_hls_bundle: false,
            size_bytes: 11,
            status: "completed".into(),
            error: None,
            created_at: 200,
            subtitle_path: None,
            subtitle_lang: None,
            audio_lang: None,
        };
        let rec2 = DownloadRecord {
            id: "vid1:audio".into(),
            video: v.clone(),
            mode: "audio".into(),
            quality_label: "Audio".into(),
            path: outside_file.to_string_lossy().into_owned(),
            is_hls_bundle: false,
            size_bytes: 7,
            status: "completed".into(),
            error: None,
            created_at: 100,
            subtitle_path: None,
            subtitle_lang: None,
            audio_lang: None,
        };
        let rec_interrupted = DownloadRecord {
            id: "vid1:720p".into(),
            video: v,
            mode: "video".into(),
            quality_label: "720p".into(),
            path: String::new(),
            is_hls_bundle: false,
            size_bytes: 0,
            status: "downloading".into(),
            error: None,
            created_at: 50,
            subtitle_path: None,
            subtitle_lang: None,
            audio_lang: None,
        };

        store.download_upsert(&rec1);
        store.download_upsert(&rec2);
        store.download_upsert(&rec_interrupted);

        let listed = store.downloads_list();
        assert_eq!(listed.len(), 3);
        assert_eq!(listed[0].id, "vid1:1080p");
        assert_eq!(listed[1].id, "vid1:audio");

        store.download_remove("vid1:1080p");
        assert!(!inside_file.exists(), "file inside downloads/ must be deleted");

        store.download_remove("vid1:audio");
        assert!(
            outside_file.exists(),
            "unrelated path outside downloads/ must NOT be deleted"
        );
        assert_eq!(store.downloads_list().len(), 1);

        let yt = YtClient::new(Default::default()).unwrap();
        let mgr = DownloadManager::new(Arc::clone(&store), yt);
        let snaps = mgr.snapshot();
        assert_eq!(snaps.len(), 1);
        assert_eq!(snaps[0].id, "vid1:720p");
        assert_eq!(snaps[0].status, DownloadStatus::Failed);
        assert_eq!(snaps[0].error.as_deref(), Some("interrupted"));
    }

    #[tokio::test]
    async fn enqueue_dedups_cancels_and_removes() {
        let dir = TempDir::new("dl_queue");
        let store = Store::open(dir.path().to_path_buf()).unwrap();
        let yt = YtClient::new(Default::default()).unwrap();
        let mgr = DownloadManager::new(Arc::clone(&store), yt);

        let req = DownloadRequest {
            video: sample_video("vid9", "Queued Video", false),
            audio_only: false,
            max_height: 1080,
            audio_lang: None,
            codec_pref: "vp9".into(),
        };
        assert!(mgr.enqueue(req.clone()));
        assert!(!mgr.enqueue(req));
        let id1 = "vid9:1080p";

        mgr.cancel(id1);
        tokio::task::yield_now().await;
        let snaps = mgr.snapshot();
        assert_eq!(snaps.len(), 1);
        assert_eq!(snaps[0].status, DownloadStatus::Cancelled);

        mgr.remove(id1);
        assert!(mgr.snapshot().is_empty());
        assert!(store.downloads_list().is_empty());
    }

    #[test]
    fn startup_cleans_orphaned_part_and_tmp_entries() {
        let dir = TempDir::new("dl_startup_clean");
        let store = Store::open(dir.path().to_path_buf()).unwrap();
        let dl_dir = store.downloads_dir();
        std::fs::create_dir_all(&dl_dir).unwrap();

        let part_file = dl_dir.join("Orphan [v1] (720p).part");
        std::fs::write(&part_file, b"partial").unwrap();
        let part_dir = dl_dir.join("Orphan [v2] (1080p).part");
        std::fs::create_dir_all(&part_dir).unwrap();
        std::fs::write(part_dir.join("v_00001.seg"), b"seg").unwrap();
        let tmp_dir = dl_dir.join("tmp_work");
        std::fs::create_dir_all(&tmp_dir).unwrap();
        std::fs::write(tmp_dir.join("chunk.bin"), b"tmp").unwrap();
        let completed_file = dl_dir.join("Finished [v3] (1080p).mp4");
        std::fs::write(&completed_file, b"done").unwrap();

        let yt = YtClient::new(Default::default()).unwrap();
        let _mgr = DownloadManager::new(Arc::clone(&store), yt);

        assert!(!part_file.exists());
        assert!(!part_dir.exists());
        assert!(!tmp_dir.exists());
        assert!(completed_file.exists());
    }

    #[tokio::test]
    async fn retry_resets_failed_and_cancelled_jobs() {
        let dir = TempDir::new("dl_retry");
        let store = Store::open(dir.path().to_path_buf()).unwrap();
        let dl_dir = store.downloads_dir();
        std::fs::create_dir_all(&dl_dir).unwrap();
        let done_path = dl_dir.join("done.mp4");
        std::fs::write(&done_path, b"video").unwrap();

        store.download_upsert(&DownloadRecord {
            id: "fail1:720p".into(),
            video: sample_video("fail1", "Failed Video", false),
            mode: "video".into(),
            quality_label: "720p".into(),
            path: String::new(),
            is_hls_bundle: false,
            size_bytes: 512,
            status: "failed".into(),
            error: Some("network error".into()),
            created_at: 100,
            subtitle_path: None,
            subtitle_lang: None,
            audio_lang: None,
        });
        store.download_upsert(&DownloadRecord {
            id: "cancel1:360p".into(),
            video: sample_video("cancel1", "Cancelled Video", false),
            mode: "video".into(),
            quality_label: "360p".into(),
            path: String::new(),
            is_hls_bundle: false,
            size_bytes: 128,
            status: "cancelled".into(),
            error: None,
            created_at: 200,
            subtitle_path: None,
            subtitle_lang: None,
            audio_lang: None,
        });
        store.download_upsert(&DownloadRecord {
            id: "done1:1080p".into(),
            video: sample_video("done1", "Done Video", false),
            mode: "video".into(),
            quality_label: "1080p".into(),
            path: done_path.to_string_lossy().into_owned(),
            is_hls_bundle: false,
            size_bytes: 5,
            status: "completed".into(),
            error: None,
            created_at: 300,
            subtitle_path: None,
            subtitle_lang: None,
            audio_lang: None,
        });

        let yt = YtClient::new(Default::default()).unwrap();
        let mgr = DownloadManager::new(Arc::clone(&store), yt);

        assert!(!mgr.retry("missing:720p"));
        assert!(!mgr.retry("done1:1080p"));

        assert!(mgr.retry("fail1:720p"));
        assert!(!mgr.retry("fail1:720p"));
        let snap = mgr.snapshot();
        let retried_fail = snap.iter().find(|j| j.id == "fail1:720p").unwrap();
        assert_eq!(retried_fail.status, DownloadStatus::Queued);
        assert_eq!(retried_fail.downloaded_bytes, 0);
        assert_eq!(retried_fail.error, None);

        let db_fail = store
            .downloads_list()
            .into_iter()
            .find(|r| r.id == "fail1:720p")
            .unwrap();
        assert_eq!(db_fail.status, "queued");
        assert_eq!(db_fail.size_bytes, 0);
        assert_eq!(db_fail.error, None);

        assert!(mgr.retry("cancel1:360p"));
        let snap2 = mgr.snapshot();
        let retried_cancel = snap2.iter().find(|j| j.id == "cancel1:360p").unwrap();
        assert_eq!(retried_cancel.status, DownloadStatus::Queued);
        assert_eq!(retried_cancel.downloaded_bytes, 0);
        assert_eq!(retried_cancel.error, None);

        mgr.remove("fail1:720p");
        mgr.remove("cancel1:360p");
    }

    #[test]
    fn clear_finished_errors_removes_failed_and_cancelled_and_cleans_temps() {
        let dir = TempDir::new("dl_clear_errors");
        let store = Store::open(dir.path().to_path_buf()).unwrap();
        let dl_dir = store.downloads_dir();
        std::fs::create_dir_all(&dl_dir).unwrap();

        let done_path = dl_dir.join("keep.mp4");
        std::fs::write(&done_path, b"keep").unwrap();
        let orphan_part = dl_dir.join("Fail Vid [f1] (720p).part");
        std::fs::write(&orphan_part, b"part").unwrap();
        let tmp_dir = dl_dir.join("tmp_leftover");
        std::fs::create_dir_all(&tmp_dir).unwrap();

        store.download_upsert(&DownloadRecord {
            id: "f1:720p".into(),
            video: sample_video("f1", "Fail Vid", false),
            mode: "video".into(),
            quality_label: "720p".into(),
            path: String::new(),
            is_hls_bundle: false,
            size_bytes: 10,
            status: "failed".into(),
            error: Some("boom".into()),
            created_at: 10,
            subtitle_path: None,
            subtitle_lang: None,
            audio_lang: None,
        });
        store.download_upsert(&DownloadRecord {
            id: "c1:audio".into(),
            video: sample_video("c1", "Cancel Audio", false),
            mode: "audio".into(),
            quality_label: "Audio".into(),
            path: String::new(),
            is_hls_bundle: false,
            size_bytes: 20,
            status: "cancelled".into(),
            error: None,
            created_at: 20,
            subtitle_path: None,
            subtitle_lang: None,
            audio_lang: None,
        });
        store.download_upsert(&DownloadRecord {
            id: "ok1:1080p".into(),
            video: sample_video("ok1", "Good Vid", false),
            mode: "video".into(),
            quality_label: "1080p".into(),
            path: done_path.to_string_lossy().into_owned(),
            is_hls_bundle: false,
            size_bytes: 4,
            status: "completed".into(),
            error: None,
            created_at: 30,
            subtitle_path: None,
            subtitle_lang: None,
            audio_lang: None,
        });

        let yt = YtClient::new(Default::default()).unwrap();
        let mgr = DownloadManager::new(Arc::clone(&store), yt);
        std::fs::write(&orphan_part, b"part").unwrap();
        std::fs::create_dir_all(&tmp_dir).unwrap();

        let removed = mgr.clear_finished_errors();
        assert_eq!(removed, 2);
        assert!(!orphan_part.exists());
        assert!(!tmp_dir.exists());
        assert!(done_path.exists());

        let snaps = mgr.snapshot();
        assert_eq!(snaps.len(), 1);
        assert_eq!(snaps[0].id, "ok1:1080p");
        assert_eq!(store.downloads_list().len(), 1);
    }

    #[tokio::test]
    async fn enqueue_preserves_completed_job_with_existing_file() {
        let dir = TempDir::new("dl_keep_completed");
        let store = Store::open(dir.path().to_path_buf()).unwrap();
        let dl_dir = store.downloads_dir();
        std::fs::create_dir_all(&dl_dir).unwrap();
        let done_path = dl_dir.join("Existing [v10] (1080p).mp4");
        std::fs::write(&done_path, b"existing-video").unwrap();

        let video = sample_video("v10", "Existing", false);
        store.download_upsert(&DownloadRecord {
            id: "v10:1080p".into(),
            video: video.clone(),
            mode: "video".into(),
            quality_label: "1080p".into(),
            path: done_path.to_string_lossy().into_owned(),
            is_hls_bundle: false,
            size_bytes: 14,
            status: "completed".into(),
            error: None,
            created_at: 500,
            subtitle_path: None,
            subtitle_lang: None,
            audio_lang: None,
        });

        let yt = YtClient::new(Default::default()).unwrap();
        let mgr = DownloadManager::new(Arc::clone(&store), yt);

        assert!(!mgr.enqueue(DownloadRequest {
            video,
            audio_only: false,
            max_height: 1080,
            audio_lang: None,
            codec_pref: "vp9".into(),
        }));

        let snap = mgr.snapshot();
        assert_eq!(snap.len(), 1);
        assert_eq!(snap[0].status, DownloadStatus::Completed);
        assert_eq!(
            snap[0].path.as_deref(),
            Some(done_path.to_string_lossy().as_ref())
        );
        let db_rec = store.downloads_list().into_iter().next().unwrap();
        assert_eq!(db_rec.path, done_path.to_string_lossy());
    }

    #[test]
    fn pick_direct_video_format_prefers_muxed_over_video_only() {
        let muxed_360 = StreamFormat {
            itag: 18,
            url: "https://example.com/18.mp4".into(),
            width: 640,
            height: 360,
            bitrate: 500_000,
            fps: 30,
            is_muxed: true,
            ..Default::default()
        };
        let muxed_720 = StreamFormat {
            itag: 22,
            url: "https://example.com/22.mp4".into(),
            width: 1280,
            height: 720,
            bitrate: 1_500_000,
            fps: 30,
            is_muxed: true,
            ..Default::default()
        };
        let video_1080 = StreamFormat {
            itag: 137,
            url: "https://example.com/137.mp4".into(),
            width: 1920,
            height: 1080,
            bitrate: 4_000_000,
            fps: 60,
            ..Default::default()
        };
        let video_720 = StreamFormat {
            itag: 136,
            url: "https://example.com/136.mp4".into(),
            width: 1280,
            height: 720,
            bitrate: 2_000_000,
            fps: 30,
            ..Default::default()
        };

        let with_muxed = StreamInfo {
            muxed: vec![muxed_360, muxed_720],
            video: vec![video_720.clone(), video_1080.clone()],
            ..Default::default()
        };
        assert_eq!(
            pick_direct_video_format(&with_muxed, 1080).map(|f| f.itag),
            Some(22)
        );
        assert_eq!(
            pick_direct_video_format(&with_muxed, 480).map(|f| f.itag),
            Some(18)
        );

        let video_only = StreamInfo {
            muxed: Vec::new(),
            video: vec![video_720, video_1080],
            ..Default::default()
        };
        assert!(pick_direct_video_format(&video_only, 720).is_none());
        assert!(pick_direct_video_format(&video_only, 0).is_none());
    }

    #[test]
    fn pick_direct_audio_format_labels_muxed_fallback() {
        let muxed_360 = StreamFormat {
            itag: 18,
            url: "https://example.com/18.mp4".into(),
            width: 640,
            height: 360,
            bitrate: 500_000,
            mime: "video/mp4".into(),
            is_muxed: true,
            ..Default::default()
        };
        let audio_140 = StreamFormat {
            itag: 140,
            url: "https://example.com/140.m4a".into(),
            bitrate: 128_000,
            mime: "audio/mp4".into(),
            audio_default: true,
            ..Default::default()
        };

        let muxed_only = StreamInfo {
            muxed: vec![muxed_360],
            ..Default::default()
        };
        let (fmt, ext, is_muxed) = pick_direct_audio_format(&muxed_only, None).unwrap();
        assert!(is_muxed);
        assert_eq!(ext, "mp4");
        assert_eq!(direct_audio_quality_label(fmt, is_muxed), "360p (muxed)");

        let with_audio = StreamInfo {
            audio: vec![audio_140],
            ..muxed_only
        };
        let (afmt, aext, a_is_muxed) = pick_direct_audio_format(&with_audio, None).unwrap();
        assert!(!a_is_muxed);
        assert_eq!(aext, "m4a");
        assert_eq!(direct_audio_quality_label(afmt, a_is_muxed), "Audio");
    }

    #[tokio::test]
    async fn pause_and_resume_preserves_progress_and_part_files() {
        let dir = TempDir::new("dl_pause_resume");
        let store = Store::open(dir.path().to_path_buf()).unwrap();
        let dl_dir = store.downloads_dir();
        std::fs::create_dir_all(&dl_dir).unwrap();

        let video = sample_video("pv1", "Paused Video", false);
        let stem = sanitize_stem(&video.title, &video.id, "1080p");
        let part_file = dl_dir.join(format!("{stem}.part"));
        std::fs::write(&part_file, b"partial-bytes-123").unwrap();

        store.download_upsert(&DownloadRecord {
            id: "pv1:1080p".into(),
            video: video.clone(),
            mode: "video".into(),
            quality_label: "1080p".into(),
            path: String::new(),
            is_hls_bundle: false,
            size_bytes: 17,
            status: "downloading".into(),
            error: None,
            created_at: 100,
            subtitle_path: None,
            subtitle_lang: None,
            audio_lang: None,
        });

        let yt = YtClient::new(Default::default()).unwrap();
        let mgr = DownloadManager::new(Arc::clone(&store), yt);

        assert!(!mgr.pause("pv1:1080p"));
        let snap = mgr.snapshot();
        assert_eq!(snap.len(), 1);
        assert_eq!(snap[0].status, DownloadStatus::Paused);
        assert_eq!(snap[0].downloaded_bytes, 17);
        assert!(part_file.exists());

        assert_eq!(mgr.clear_finished_errors(), 0);
        assert!(part_file.exists());

        assert!(mgr.resume("pv1"));
        let resumed = mgr.snapshot();
        assert_eq!(resumed[0].status, DownloadStatus::Queued);
        assert_eq!(resumed[0].downloaded_bytes, 17);

        assert!(mgr.pause("pv1"));
        let paused_again = mgr.snapshot();
        assert_eq!(paused_again[0].status, DownloadStatus::Paused);
        assert_eq!(paused_again[0].downloaded_bytes, 17);
        assert!(part_file.exists());

        let db_rec = store.downloads_list().into_iter().next().unwrap();
        assert_eq!(db_rec.status, "paused");
        assert_eq!(db_rec.size_bytes, 17);

        mgr.cancel("pv1:1080p");
        assert!(!part_file.exists());
    }

    #[test]
    fn startup_converts_downloading_with_part_to_paused_and_preserves_paused_parts() {
        let dir = TempDir::new("dl_startup_paused");
        let store = Store::open(dir.path().to_path_buf()).unwrap();
        let dl_dir = store.downloads_dir();
        std::fs::create_dir_all(&dl_dir).unwrap();

        let v_dl_file = sample_video("d1", "Direct Active", false);
        let part_file = dl_dir.join(format!(
            "{}.part",
            sanitize_stem(&v_dl_file.title, &v_dl_file.id, "720p")
        ));
        std::fs::write(&part_file, b"0123456789").unwrap();

        let v_dl_hls = sample_video("d2", "HLS Active", false);
        let part_dir = dl_dir.join(format!(
            "{}.part",
            sanitize_stem(&v_dl_hls.title, &v_dl_hls.id, "1080p")
        ));
        std::fs::create_dir_all(&part_dir).unwrap();
        std::fs::write(part_dir.join("v_init.mp4"), b"init").unwrap();
        std::fs::write(part_dir.join("v_00001.seg"), b"seg1").unwrap();

        let v_paused = sample_video("p1", "Already Paused", false);
        let paused_part = dl_dir.join(format!(
            "{}.part",
            sanitize_stem(&v_paused.title, &v_paused.id, "audio")
        ));
        std::fs::write(&paused_part, b"audio-part").unwrap();

        let v_no_part = sample_video("f1", "Missing Part", false);
        let orphan_part = dl_dir.join("Orphan [x1] (360p).part");
        std::fs::write(&orphan_part, b"orphan").unwrap();

        store.download_upsert(&DownloadRecord {
            id: "d1:720p".into(),
            video: v_dl_file,
            mode: "video".into(),
            quality_label: "720p".into(),
            path: String::new(),
            is_hls_bundle: false,
            size_bytes: 512,
            status: "downloading".into(),
            error: None,
            created_at: 400,
            subtitle_path: None,
            subtitle_lang: None,
            audio_lang: None,
        });
        store.download_upsert(&DownloadRecord {
            id: "d2:1080p".into(),
            video: v_dl_hls,
            mode: "video".into(),
            quality_label: "1080p".into(),
            path: String::new(),
            is_hls_bundle: true,
            size_bytes: 0,
            status: "downloading".into(),
            error: None,
            created_at: 300,
            subtitle_path: None,
            subtitle_lang: None,
            audio_lang: None,
        });
        store.download_upsert(&DownloadRecord {
            id: "p1:audio".into(),
            video: v_paused,
            mode: "audio".into(),
            quality_label: "Audio".into(),
            path: String::new(),
            is_hls_bundle: false,
            size_bytes: 250,
            status: "paused".into(),
            error: None,
            created_at: 200,
            subtitle_path: None,
            subtitle_lang: None,
            audio_lang: None,
        });
        store.download_upsert(&DownloadRecord {
            id: "f1:480p".into(),
            video: v_no_part,
            mode: "video".into(),
            quality_label: "480p".into(),
            path: String::new(),
            is_hls_bundle: false,
            size_bytes: 0,
            status: "downloading".into(),
            error: None,
            created_at: 100,
            subtitle_path: None,
            subtitle_lang: None,
            audio_lang: None,
        });

        let yt = YtClient::new(Default::default()).unwrap();
        let mgr = DownloadManager::new(Arc::clone(&store), yt);

        assert!(part_file.exists());
        assert!(part_dir.exists());
        assert!(paused_part.exists());
        assert!(!orphan_part.exists());

        let snaps = mgr.snapshot();
        let s_d1 = snaps.iter().find(|s| s.id == "d1:720p").unwrap();
        assert_eq!(s_d1.status, DownloadStatus::Paused);
        assert_eq!(s_d1.downloaded_bytes, 512);

        let s_d2 = snaps.iter().find(|s| s.id == "d2:1080p").unwrap();
        assert_eq!(s_d2.status, DownloadStatus::Paused);
        assert_eq!(s_d2.downloaded_bytes, 8);

        let s_p1 = snaps.iter().find(|s| s.id == "p1:audio").unwrap();
        assert_eq!(s_p1.status, DownloadStatus::Paused);
        assert_eq!(s_p1.downloaded_bytes, 250);

        let s_f1 = snaps.iter().find(|s| s.id == "f1:480p").unwrap();
        assert_eq!(s_f1.status, DownloadStatus::Failed);
        assert_eq!(s_f1.error.as_deref(), Some("interrupted"));
    }

    #[tokio::test]
    async fn download_direct_to_part_resumes_with_range_and_handles_200_reset() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let dir = TempDir::new("dl_http_resume");
        let store = Store::open(dir.path().to_path_buf()).unwrap();
        let yt = YtClient::new(Default::default()).unwrap();
        let http = yt.stream_http_clients().default_client();
        let mgr = DownloadManager::new(Arc::clone(&store), yt);
        let cancel = Arc::new(AtomicBool::new(false));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let full_payload = b"hello world";
            for _ in 0..3 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap();
                let req_str = String::from_utf8_lossy(&buf[..n]);
                let path = req_str
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let range_start = req_str
                    .lines()
                    .find(|l| l.to_ascii_lowercase().starts_with("range:"))
                    .and_then(|l| l.split('=').nth(1))
                    .and_then(|r| r.split('-').next())
                    .and_then(|s| s.trim().parse::<usize>().ok());

                if path == "/range" {
                    let start = range_start.unwrap_or(0);
                    let body = &full_payload[start..];
                    let end = full_payload.len() - 1;
                    let hdr = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nConnection: close\r\n\r\n",
                        body.len(),
                        start,
                        end,
                        full_payload.len()
                    );
                    sock.write_all(hdr.as_bytes()).await.unwrap();
                    sock.write_all(body).await.unwrap();
                } else {
                    let body = b"fresh bytes";
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    sock.write_all(hdr.as_bytes()).await.unwrap();
                    sock.write_all(body).await.unwrap();
                }
            }
        });

        let part_206 = dir.path().join("r206.part");
        std::fs::write(&part_206, b"hello ").unwrap();
        let url_206 = format!("http://{addr}/range");
        let sz_206 = download_direct_to_part(
            &mgr,
            "job206",
            &url_206,
            None,
            &part_206,
            &http,
            &cancel,
            ProgressWindow::default(),
        )
        .await
        .unwrap();
        assert_eq!(sz_206, 11);
        assert_eq!(std::fs::read(&part_206).unwrap(), b"hello world");

        let part_200 = dir.path().join("r200.part");
        std::fs::write(&part_200, b"stale ").unwrap();
        let url_200 = format!("http://{addr}/full");
        let sz_200 = download_direct_to_part(
            &mgr,
            "job200",
            &url_200,
            Some(11),
            &part_200,
            &http,
            &cancel,
            ProgressWindow::default(),
        )
        .await
        .unwrap();
        assert_eq!(sz_200, 11);
        assert_eq!(std::fs::read(&part_200).unwrap(), b"fresh bytes");

        server.await.unwrap();
    }

    #[tokio::test]
    async fn hls_segment_filter_reuses_existing_nonempty_segments() {
        let dir = TempDir::new("dl_hls_reuse");
        let part_dir = dir.path().join("vid.part");
        std::fs::create_dir_all(&part_dir).unwrap();

        std::fs::write(part_dir.join("v_init.mp4"), b"init").unwrap();
        std::fs::write(part_dir.join("v_00001.seg"), b"0123456789").unwrap();
        std::fs::write(part_dir.join("v_00002.seg"), b"").unwrap();

        let tasks = vec![
            HlsSegmentTask {
                url: "https://example.com/init".into(),
                range: None,
                dest: part_dir.join("v_init.mp4"),
            },
            HlsSegmentTask {
                url: "https://example.com/1".into(),
                range: None,
                dest: part_dir.join("v_00001.seg"),
            },
            HlsSegmentTask {
                url: "https://example.com/2".into(),
                range: None,
                dest: part_dir.join("v_00002.seg"),
            },
            HlsSegmentTask {
                url: "https://example.com/3".into(),
                range: None,
                dest: part_dir.join("v_00003.seg"),
            },
        ];

        let (pending, completed, bytes) = filter_existing_hls_segments(tasks).await;
        assert_eq!(completed, 2);
        assert_eq!(bytes, 14);
        assert_eq!(pending.len(), 2);
        assert_eq!(pending[0].url, "https://example.com/2");
        assert_eq!(pending[1].url, "https://example.com/3");
    }

    #[test]
    fn pick_adaptive_fmp4_pair_selects_higher_mp4_tracks() {
        let muxed_360 = StreamFormat {
            itag: 18,
            url: "https://example.com/18.mp4".into(),
            width: 640,
            height: 360,
            mime: "video/mp4".into(),
            is_muxed: true,
            ..Default::default()
        };
        let video_1080_mp4 = StreamFormat {
            itag: 137,
            url: "https://example.com/137.mp4".into(),
            width: 1920,
            height: 1080,
            bitrate: 4_000_000,
            mime: "video/mp4".into(),
            codecs: "avc1.640028".into(),
            ..Default::default()
        };
        let video_1080_webm = StreamFormat {
            itag: 248,
            url: "https://example.com/248.webm".into(),
            width: 1920,
            height: 1080,
            bitrate: 4_500_000,
            mime: "video/webm".into(),
            codecs: "vp9".into(),
            ..Default::default()
        };
        let audio_mp4 = StreamFormat {
            itag: 140,
            url: "https://example.com/140.m4a".into(),
            bitrate: 128_000,
            mime: "audio/mp4".into(),
            audio_default: true,
            is_audio: true,
            ..Default::default()
        };
        let audio_webm = StreamFormat {
            itag: 251,
            url: "https://example.com/251.webm".into(),
            bitrate: 160_000,
            mime: "audio/webm".into(),
            is_audio: true,
            ..Default::default()
        };

        let info = StreamInfo {
            muxed: vec![muxed_360],
            video: vec![video_1080_webm, video_1080_mp4],
            audio: vec![audio_webm, audio_mp4],
            ..Default::default()
        };

        let (v, a) = pick_adaptive_fmp4_pair(&info, 1080, None, "vp9").unwrap();
        assert_eq!(v.itag, 137);
        assert_eq!(a.itag, 140);

        let (v_best, a_best) = pick_adaptive_fmp4_pair(&info, 0, None, "vp9").unwrap();
        assert_eq!(v_best.itag, 137);
        assert_eq!(a_best.itag, 140);

        assert!(pick_adaptive_fmp4_pair(&info, 360, None, "vp9").is_none());
    }

    #[test]
    fn pick_caption_track_prefers_exact_then_prefix_then_first() {
        let tracks = vec![
            CaptionTrack {
                lang: "fr".into(),
                name: "French".into(),
                ..Default::default()
            },
            CaptionTrack {
                lang: "en-US".into(),
                name: "English (US)".into(),
                auto: true,
                ..Default::default()
            },
            CaptionTrack {
                lang: "vi".into(),
                name: "Vietnamese".into(),
                auto: false,
                ..Default::default()
            },
        ];
        assert_eq!(pick_caption_track(&tracks, "vi").map(|t| t.lang.as_str()), Some("vi"));
        assert_eq!(pick_caption_track(&tracks, "en").map(|t| t.lang.as_str()), Some("en-US"));
        assert_eq!(pick_caption_track(&tracks, "ja").map(|t| t.lang.as_str()), Some("fr"));
    }

    #[tokio::test]
    async fn concat_audio_segments_detects_adts_aac_and_strips_id3() {
        let dir = TempDir::new("dl_concat_adts");
        let seg1 = dir.path().join("a_00001.seg");
        let seg2 = dir.path().join("a_00002.seg");
        let dst = dir.path().join("out.part");

        let mut p1 = Vec::new();
        p1.extend_from_slice(b"ID3\x04\x00\x00\x00\x00\x00\x03");
        p1.extend_from_slice(b"TAG");
        let adts1 = [0xFFu8, 0xF1, 0x50, 0x80, 0x02, 0x1F, 0xFC];
        p1.extend_from_slice(&adts1);
        std::fs::write(&seg1, &p1).unwrap();

        let adts2 = [0xFFu8, 0xF1, 0x50, 0x80, 0x03, 0x1F, 0xFC];
        std::fs::write(&seg2, adts2).unwrap();

        let cancel = AtomicBool::new(false);
        let ext = concat_audio_segments_to_file(None, &[seg1, seg2], &dst, &cancel)
            .await
            .unwrap();
        assert_eq!(ext, "aac");
        let written = std::fs::read(&dst).unwrap();
        let mut expected = Vec::new();
        expected.extend_from_slice(&adts1);
        expected.extend_from_slice(&adts2);
        assert_eq!(written, expected);
    }

    #[test]
    fn pick_direct_formats_exclude_empty_and_hls_urls() {
        let empty_url = StreamFormat {
            itag: 137,
            url: String::new(),
            height: 1080,
            mime: "video/mp4".into(),
            ..Default::default()
        };
        let mpegurl_mime = StreamFormat {
            itag: 96,
            url: "https://example.com/playlist".into(),
            height: 1080,
            mime: "application/x-mpegURL".into(),
            ..Default::default()
        };
        let m3u8_url = StreamFormat {
            itag: 95,
            url: "https://example.com/manifest/index.m3u8".into(),
            height: 720,
            mime: "video/mp4".into(),
            ..Default::default()
        };
        let audio_hls = StreamFormat {
            itag: 234,
            url: "https://example.com/audio".into(),
            mime: "audio/hls".into(),
            is_audio: true,
            ..Default::default()
        };

        let hls_only_info = StreamInfo {
            video: vec![empty_url, mpegurl_mime, m3u8_url],
            audio: vec![audio_hls],
            ..Default::default()
        };
        assert!(pick_direct_video_format(&hls_only_info, 1080).is_none());
        assert!(pick_direct_audio_format(&hls_only_info, None).is_none());
        assert!(!has_direct_video_formats(&hls_only_info));
        assert!(!has_direct_audio_formats(&hls_only_info));
    }

    #[test]
    fn hls_byterange_parser_tracks_explicit_and_running_offsets() {
        let m3u8 = "\
#EXTM3U
#EXT-X-VERSION:7
#EXT-X-MAP:URI=\"media.mp4\",BYTERANGE=\"720@0\"
#EXTINF:5.0,
#EXT-X-BYTERANGE:1000@720
media.mp4
#EXTINF:5.0,
#EXT-X-BYTERANGE:500
media.mp4
#EXTINF:5.0,
#EXT-X-BYTERANGE:250
media.mp4
#EXT-X-ENDLIST
";
        let (segs, init, local) = parse_hls_media_playlist(m3u8, "v", Some("v_init.mp4"));
        assert_eq!(init, Some(("media.mp4".into(), Some((0, 719)))));
        assert_eq!(
            segs,
            vec![
                ("media.mp4".into(), Some((720, 1719))),
                ("media.mp4".into(), Some((1720, 2219))),
                ("media.mp4".into(), Some((2220, 2469))),
            ]
        );
        assert!(!local.contains("BYTERANGE"));
        assert!(local.contains("#EXT-X-MAP:URI=\"v_init.mp4\"\n"));
    }

    #[tokio::test]
    async fn download_segment_to_file_with_retries_sends_http_range_for_byterange_slice() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let dir = TempDir::new("seg_stream_206");
        let dest = dir.path().join("seg_00001.seg");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let full = b"0123456789ABCDEFGHIJ";
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let n = sock.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]);
            let range_hdr = req
                .lines()
                .find(|l| l.to_ascii_lowercase().starts_with("range:"))
                .unwrap_or("");
            assert!(range_hdr.contains("bytes=10-14"), "got {range_hdr}");
            let body = &full[10..=14];
            let resp = format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes 10-14/{}\r\nConnection: close\r\n\r\n",
                body.len(),
                full.len()
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
            sock.write_all(body).await.unwrap();
        });

        let yt = YtClient::new(Default::default()).unwrap();
        let http = yt.stream_http_clients().default_client();
        let cancel = AtomicBool::new(false);
        let url = format!("http://{addr}/media.mp4");
        let written =
            download_segment_to_file_with_retries(&http, &url, Some((10, 14)), &dest, &cancel)
                .await
                .unwrap();
        assert_eq!(written, 5);
        assert_eq!(std::fs::read(&dest).unwrap(), b"ABCDE");
        assert!(!has_any_hls_tmp_files(dir.path()));
        server.await.unwrap();
    }

    fn has_any_hls_tmp_files(dir: &Path) -> bool {
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .any(|e| is_hls_segment_tmp_name(&e.file_name().to_string_lossy()))
    }

    #[tokio::test]
    async fn download_segment_to_file_with_retries_slices_200_ok_and_stops_on_403() {
        use std::sync::atomic::AtomicUsize;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let dir = TempDir::new("seg_stream_200_403");
        let dest_ok = dir.path().join("seg_ok.seg");
        let dest_403 = dir.path().join("seg_403.seg");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let forbidden_hits = Arc::new(AtomicUsize::new(0));
        let forbidden_hits_srv = Arc::clone(&forbidden_hits);

        let server = tokio::spawn(async move {
            let full = b"0123456789ABCDEFGHIJ";
            for _ in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                if req.starts_with("GET /forbidden ") {
                    forbidden_hits_srv.fetch_add(1, Ordering::SeqCst);
                    let resp = "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    sock.write_all(resp.as_bytes()).await.unwrap();
                } else {
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        full.len()
                    );
                    sock.write_all(resp.as_bytes()).await.unwrap();
                    sock.write_all(full).await.unwrap();
                }
            }
        });

        let yt = YtClient::new(Default::default()).unwrap();
        let http = yt.stream_http_clients().default_client();
        let cancel = AtomicBool::new(false);

        let written = download_segment_to_file_with_retries(
            &http,
            &format!("http://{addr}/full.mp4"),
            Some((10, 14)),
            &dest_ok,
            &cancel,
        )
        .await
        .unwrap();
        assert_eq!(written, 5);
        assert_eq!(std::fs::read(&dest_ok).unwrap(), b"ABCDE");
        assert!(!has_any_hls_tmp_files(dir.path()));

        let err = download_segment_to_file_with_retries(
            &http,
            &format!("http://{addr}/forbidden"),
            None,
            &dest_403,
            &cancel,
        )
        .await
        .unwrap_err();
        assert!(is_url_expired_error(&err));
        assert_eq!(forbidden_hits.load(Ordering::SeqCst), 1);
        assert!(!dest_403.exists());
        assert!(!has_any_hls_tmp_files(dir.path()));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn download_segment_to_file_with_retries_rejects_truncated_200_ok_range_and_retries() {
        use std::sync::atomic::AtomicUsize;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let dir = TempDir::new("seg_stream_trunc_200");
        let dest = dir.path().join("seg_trunc.seg");
        let dest_srv = dest.clone();
        let dir_srv = dir.path().to_path_buf();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = Arc::clone(&hits);

        let server = tokio::spawn(async move {
            let truncated = b"0123456789AB";
            let full = b"0123456789ABCDEFGHIJ";
            for attempt in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 2048];
                let _ = sock.read(&mut buf).await.unwrap();
                hits_srv.fetch_add(1, Ordering::SeqCst);
                if attempt == 0 {
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        truncated.len()
                    );
                    sock.write_all(resp.as_bytes()).await.unwrap();
                    sock.write_all(truncated).await.unwrap();
                } else {
                    assert!(!dest_srv.exists(), "truncated attempt must not create dest");
                    assert!(!has_any_hls_tmp_files(&dir_srv), "truncated attempt must remove tmp");
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        full.len()
                    );
                    sock.write_all(resp.as_bytes()).await.unwrap();
                    sock.write_all(full).await.unwrap();
                }
            }
        });

        let yt = YtClient::new(Default::default()).unwrap();
        let http = yt.stream_http_clients().default_client();
        let cancel = AtomicBool::new(false);
        let written = download_segment_to_file_with_retries(
            &http,
            &format!("http://{addr}/media.mp4"),
            Some((10, 14)),
            &dest,
            &cancel,
        )
        .await
        .unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        assert_eq!(written, 5);
        assert_eq!(std::fs::read(&dest).unwrap(), b"ABCDE");
        assert!(!has_any_hls_tmp_files(dir.path()));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn download_segment_to_file_with_retries_rejects_204_and_empty_body() {
        use std::sync::atomic::AtomicUsize;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let dir = TempDir::new("seg_stream_204_empty");
        let dest = dir.path().join("seg_empty.seg");
        let dest_srv = dest.clone();
        let dir_srv = dir.path().to_path_buf();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = Arc::clone(&hits);

        let server = tokio::spawn(async move {
            for attempt in 0..3 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 2048];
                let _ = sock.read(&mut buf).await.unwrap();
                hits_srv.fetch_add(1, Ordering::SeqCst);
                if attempt > 0 {
                    assert!(!dest_srv.exists(), "empty/204 attempt must not create dest");
                    assert!(!has_any_hls_tmp_files(&dir_srv), "empty/204 attempt must clean tmp");
                }
                match attempt {
                    0 => {
                        let resp = "HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n";
                        sock.write_all(resp.as_bytes()).await.unwrap();
                    }
                    1 => {
                        let resp = "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                        sock.write_all(resp.as_bytes()).await.unwrap();
                    }
                    _ => {
                        let body = b"VALID";
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        sock.write_all(resp.as_bytes()).await.unwrap();
                        sock.write_all(body).await.unwrap();
                    }
                }
            }
        });

        let yt = YtClient::new(Default::default()).unwrap();
        let http = yt.stream_http_clients().default_client();
        let cancel = AtomicBool::new(false);
        let written = download_segment_to_file_with_retries(
            &http,
            &format!("http://{addr}/seg.ts"),
            None,
            &dest,
            &cancel,
        )
        .await
        .unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), 3);
        assert_eq!(written, 5);
        assert_eq!(std::fs::read(&dest).unwrap(), b"VALID");
        assert!(!has_any_hls_tmp_files(dir.path()));
        server.await.unwrap();
    }

    #[test]
    fn clear_finished_errors_protects_finalizing_temp_files() {
        let dir = TempDir::new("dl_protect_finalizing");
        let store = Store::open(dir.path().to_path_buf()).unwrap();
        let dl_dir = store.downloads_dir();
        std::fs::create_dir_all(&dl_dir).unwrap();

        let active_vid = sample_video("a1", "Active Vid", false);
        let active_stem = sanitize_stem(&active_vid.title, &active_vid.id, "1080p");
        let tmp_mux = dl_dir.join(format!("tmp_{active_stem}_mux.part"));
        let tmp_audio = dl_dir.join(format!("tmp_{active_stem}_audio.part"));
        let tmp_dash = dl_dir.join(format!("tmp_{active_stem}_dash.part"));
        std::fs::write(&tmp_mux, b"mux").unwrap();
        std::fs::write(&tmp_audio, b"aud").unwrap();
        std::fs::write(&tmp_dash, b"dash").unwrap();

        let orphan_tmp = dl_dir.join("tmp_orphan_mux.part");
        std::fs::write(&orphan_tmp, b"orphan").unwrap();

        let yt = YtClient::new(Default::default()).unwrap();
        let mgr = DownloadManager::new(Arc::clone(&store), yt);
        // Re-create temps after startup cleanup to simulate an active finalizing job
        std::fs::write(&tmp_mux, b"mux").unwrap();
        std::fs::write(&tmp_audio, b"aud").unwrap();
        std::fs::write(&tmp_dash, b"dash").unwrap();
        std::fs::write(&orphan_tmp, b"orphan").unwrap();

        {
            let mut jobs = mgr.jobs.write();
            jobs.insert(
                "a1:1080p".into(),
                JobEntry {
                    snapshot: DownloadJobSnapshot {
                        id: "a1:1080p".into(),
                        video: active_vid,
                        mode: "video".into(),
                        quality_label: "1080p".into(),
                        status: DownloadStatus::Finalizing,
                        progress: 0.99,
                        downloaded_bytes: 100,
                        total_segments: 0,
                        completed_segments: 0,
                        path: None,
                        is_hls_bundle: false,
                        error: None,
                        subtitle_path: None,
                        subtitle_lang: None,
                    },
                    cancel: Arc::new(AtomicBool::new(false)),
                    paused: Arc::new(AtomicBool::new(false)),
                    abort_handle: None,
                    created_at: 10,
                    audio_lang: None,
                    request: None,
                },
            );
        }

        mgr.clear_finished_errors();
        assert!(tmp_mux.exists());
        assert!(tmp_audio.exists());
        assert!(tmp_dash.exists());
        assert!(!orphan_tmp.exists());

        remove_part_artifact(&dl_dir, &active_stem);
        assert!(!tmp_mux.exists());
        assert!(!tmp_audio.exists());
        assert!(!tmp_dash.exists());
    }

    #[test]
    fn progress_window_keeps_combined_dash_progress_monotonic() {
        let v_win = ProgressWindow {
            start: 0.0,
            end: 0.70,
            bytes_offset: 0,
        };
        let a_win = ProgressWindow {
            start: 0.70,
            end: 0.98,
            bytes_offset: 1000,
        };
        assert!((v_win.map_progress(0.0) - 0.0).abs() < 1e-6);
        assert!((v_win.map_progress(0.5) - 0.35).abs() < 1e-6);
        assert!((v_win.map_progress(1.0) - 0.70).abs() < 1e-6);
        assert!((a_win.map_progress(0.0) - 0.70).abs() < 1e-6);
        assert!((a_win.map_progress(0.5) - 0.84).abs() < 1e-6);
        assert!((a_win.map_progress(1.0) - 0.98).abs() < 1e-6);
    }

    #[tokio::test]
    #[ignore]
    async fn live_download_standalone_mp4_and_vtt() {
        let dir = TempDir::new("live_dl_zoo");
        let store = Store::open(dir.path().to_path_buf()).unwrap();
        let yt = YtClient::new(Default::default()).unwrap();
        let mgr = DownloadManager::new(Arc::clone(&store), yt.clone());

        let mut video = sample_video("M7lc1UVf-VE", "YouTube Developers Live", false);
        video.duration_secs = Some(1344);
        assert!(mgr.enqueue(DownloadRequest {
            video,
            audio_only: false,
            max_height: 360,
            audio_lang: None,
            codec_pref: "vp9".into(),
        }));

        let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
        let done = loop {
            let snap = mgr
                .snapshot()
                .into_iter()
                .find(|s| s.id == "M7lc1UVf-VE:360p")
                .expect("job present");
            match snap.status {
                DownloadStatus::Completed => break snap,
                DownloadStatus::Failed | DownloadStatus::Cancelled => {
                    panic!("download failed: {:?}", snap.error);
                }
                _ => {
                    assert!(
                        tokio::time::Instant::now() < deadline,
                        "live download timed out at {:?}",
                        snap.status
                    );
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
            }
        };

        assert!(!done.is_hls_bundle);
        let out_path = PathBuf::from(done.path.as_deref().expect("output path"));
        assert!(out_path.exists());
        assert_eq!(out_path.extension().and_then(|e| e.to_str()), Some("mp4"));

        let bytes = std::fs::read(&out_path).unwrap();
        assert!(bytes.len() > 50 * 1024, "expected > 50 KB, got {}", bytes.len());
        assert_eq!(&bytes[4..8], b"ftyp");
        assert!(bytes.windows(4).any(|w| w == b"moov"));
        assert!(bytes.windows(4).any(|w| w == b"mdat"));
        assert_eq!(&bytes[bytes.len() - 12..bytes.len() - 8], b"mfro");

        let sub_path = done.subtitle_path.as_deref().map(PathBuf::from);
        if let Some(ref sp) = sub_path {
            let vtt = std::fs::read_to_string(sp).unwrap();
            assert!(vtt.starts_with("WEBVTT"));
        }

        let leftover_temps = std::fs::read_dir(store.downloads_dir())
            .unwrap()
            .filter_map(std::result::Result::ok)
            .any(|e| {
                let n = e.file_name().to_string_lossy().into_owned();
                n.ends_with(".part") || n.starts_with("tmp_")
            });
        assert!(!leftover_temps);

        mgr.remove(&done.id);
        assert!(!out_path.exists());
        if let Some(ref sp) = sub_path {
            assert!(!sp.exists());
        }
        assert!(mgr.snapshot().is_empty());
        assert!(store.downloads_list().is_empty());
    }

    #[tokio::test]
    async fn pause_stops_active_download_immediately_and_preserves_part_file() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let dir = TempDir::new("dl_pause_active");
        let store = Store::open(dir.path().to_path_buf()).unwrap();
        let dl_dir = store.downloads_dir();
        std::fs::create_dir_all(&dl_dir).unwrap();
        let yt = YtClient::new(Default::default()).unwrap();
        let http = yt.stream_http_clients().default_client();
        let mgr = DownloadManager::new(Arc::clone(&store), yt);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (first_chunk_sent_tx, first_chunk_sent_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let _ = sock.read(&mut buf).await.unwrap();
            let hdr = "HTTP/1.1 206 Partial Content\r\nContent-Length: 100000\r\nContent-Range: bytes 0-99999/100000\r\nConnection: close\r\n\r\n";
            let _ = sock.write_all(hdr.as_bytes()).await;
            let _ = sock.write_all(b"partial-chunk-data").await;
            let _ = sock.flush().await;
            let _ = first_chunk_sent_tx.send(());
            tokio::time::sleep(Duration::from_secs(30)).await;
        });

        let video = sample_video("active1", "Active Pause Test", false);
        let id = "active1:1080p".to_string();
        let stem = sanitize_stem(&video.title, &video.id, "1080p");
        let part_path = dl_dir.join(format!("{stem}.part"));

        let cancel = Arc::new(AtomicBool::new(false));
        let paused = Arc::new(AtomicBool::new(false));
        {
            let mut jobs = mgr.jobs.write();
            jobs.insert(
                id.clone(),
                JobEntry {
                    snapshot: DownloadJobSnapshot {
                        id: id.clone(),
                        video: video.clone(),
                        mode: "video".into(),
                        quality_label: "1080p".into(),
                        status: DownloadStatus::Queued,
                        progress: 0.0,
                        downloaded_bytes: 0,
                        total_segments: 0,
                        completed_segments: 0,
                        path: None,
                        is_hls_bundle: false,
                        error: None,
                        subtitle_path: None,
                        subtitle_lang: None,
                    },
                    cancel: Arc::clone(&cancel),
                    paused: Arc::clone(&paused),
                    abort_handle: None,
                    created_at: 1,
                    audio_lang: None,
                    request: None,
                },
            );
        }

        let mgr_task = Arc::clone(&mgr);
        let id_task = id.clone();
        let cancel_task = Arc::clone(&cancel);
        let paused_task = Arc::clone(&paused);
        let part_task = part_path.clone();
        let url = format!("http://{addr}/video.mp4");
        let join = tokio::spawn(async move {
            mgr_task.finish_job(&id_task, &cancel_task, |s| {
                s.status = DownloadStatus::Downloading;
                s.error = None;
            });
            let _ = download_direct_to_part(
                &mgr_task,
                &id_task,
                &url,
                Some(100_000),
                &part_task,
                &http,
                &cancel_task,
                ProgressWindow::default(),
            )
            .await;
            if paused_task.load(Ordering::SeqCst) {
                return;
            }
            if cancel_task.load(Ordering::SeqCst) {
                let _ = tokio::fs::remove_file(&part_task).await;
            }
        });
        let abort_handle = join.abort_handle();
        {
            let mut jobs = mgr.jobs.write();
            if let Some(entry) = jobs.get_mut(&id) {
                entry.abort_handle = Some(abort_handle);
            }
        }

        first_chunk_sent_rx.await.unwrap();
        // Wait briefly for the client to flush the initial bytes into the .part file
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while !part_path.exists() || std::fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0) == 0
        {
            assert!(tokio::time::Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        // Calling finish_job(Downloading) must NOT clear abort_handle, so pause() aborts immediately
        assert!(mgr.pause(&id));
        assert!(cancel.load(Ordering::SeqCst), "old cancel flag must be set true on pause");
        assert!(paused.load(Ordering::SeqCst));

        let join_res = tokio::time::timeout(Duration::from_secs(2), join)
            .await
            .expect("aborted task must terminate immediately");
        assert!(join_res.unwrap_err().is_cancelled());

        assert!(part_path.exists(), ".part file must remain intact after pause");
        assert_eq!(std::fs::read(&part_path).unwrap(), b"partial-chunk-data");
        let snap = mgr.snapshot();
        assert_eq!(snap[0].status, DownloadStatus::Paused);

        server.abort();
    }

    #[test]
    fn select_best_hls_video_variant_avoids_hevc_unless_requested() {
        let master = "\
#EXTM3U
#EXT-X-STREAM-INF:BANDWIDTH=8000000,CODECS=\"hvc1.1.6.L153.90,mp4a.40.2\",RESOLUTION=3840x2160
hevc_4k.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=4000000,CODECS=\"hev1.1.6.L120.90,mp4a.40.2\",RESOLUTION=1920x1080
hev1_1080.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=3500000,CODECS=\"avc1.640028,mp4a.40.2\",RESOLUTION=1920x1080
avc_1080.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=2000000,CODECS=\"vp09.00.40.08,mp4a.40.2\",RESOLUTION=1280x720
vp9_720.m3u8
";
        let (_, chosen_default) = select_best_hls_video_variant(master, 0, "vp9").unwrap();
        assert_eq!(chosen_default, "avc_1080.m3u8");

        let (_, chosen_1080) = select_best_hls_video_variant(master, 1080, "h264").unwrap();
        assert_eq!(chosen_1080, "avc_1080.m3u8");

        let (_, chosen_hevc) = select_best_hls_video_variant(master, 0, "hevc").unwrap();
        assert_eq!(chosen_hevc, "hevc_4k.m3u8");
    }

    #[test]
    fn check_stream_downloadable_rejects_live_streams() {
        let live_info = StreamInfo {
            is_live: true,
            ..Default::default()
        };
        let err = check_stream_downloadable(&live_info).unwrap_err();
        assert!(err.to_string().contains("live"));

        let vod_info = StreamInfo {
            is_live: false,
            ..Default::default()
        };
        assert!(check_stream_downloadable(&vod_info).is_ok());
    }

    #[test]
    fn audio_lang_normalized_matching_and_request_restoration() {
        let en_us = StreamFormat {
            itag: 140,
            url: "https://example.com/en-us.m4a".into(),
            bitrate: 128_000,
            mime: "audio/mp4".into(),
            audio_language: Some("en-US".into()),
            is_audio: true,
            ..Default::default()
        };
        let ja = StreamFormat {
            itag: 141,
            url: "https://example.com/ja.m4a".into(),
            bitrate: 256_000,
            mime: "audio/mp4".into(),
            audio_language: Some("ja".into()),
            audio_default: true,
            is_audio: true,
            ..Default::default()
        };
        let info = StreamInfo {
            audio: vec![ja, en_us],
            ..Default::default()
        };
        let (fmt, _, _) = pick_direct_audio_format(&info, Some("en")).unwrap();
        assert_eq!(fmt.itag, 140);

        let rec = DownloadRecord {
            id: "v1:1080p".into(),
            video: sample_video("v1", "Audio Lang", false),
            mode: "video".into(),
            quality_label: "1080p".into(),
            path: String::new(),
            is_hls_bundle: false,
            size_bytes: 0,
            status: "paused".into(),
            error: None,
            created_at: 1,
            subtitle_path: None,
            subtitle_lang: None,
            audio_lang: Some("en-GB".into()),
        };
        let restored = request_from_record(&rec, &crate::Settings::default());
        assert_eq!(restored.audio_lang.as_deref(), Some("en-GB"));
    }

    #[test]
    fn pick_caption_track_with_translate_falls_back_to_translatable_track() {
        let tracks = vec![
            CaptionTrack {
                lang: "en".into(),
                name: "English".into(),
                is_translatable: true,
                ..Default::default()
            },
            CaptionTrack {
                lang: "fr".into(),
                name: "French".into(),
                is_translatable: false,
                ..Default::default()
            },
        ];
        let (track, tlang) = pick_caption_track_with_translate(&tracks, "vi").unwrap();
        assert_eq!(track.lang, "en");
        assert_eq!(tlang, Some("vi"));

        let (native, tlang_none) = pick_caption_track_with_translate(&tracks, "fr").unwrap();
        assert_eq!(native.lang, "fr");
        assert_eq!(tlang_none, None);
    }

    #[tokio::test]
    async fn download_range_to_file_resets_stalls_after_successful_chunks() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let dir = TempDir::new("dl_stalls_reset");
        let store = Store::open(dir.path().to_path_buf()).unwrap();
        let yt = YtClient::new(Default::default()).unwrap();
        let http = yt.stream_http_clients().default_client();
        let mgr = DownloadManager::new(Arc::clone(&store), yt);
        let cancel = Arc::new(AtomicBool::new(false));

        let total = 8 * FIRST_CHUNK_BYTES;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let mut served = 0usize;
            while served < 16 {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                served += 1;
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                let range_hdr = req
                    .lines()
                    .find(|l| l.to_ascii_lowercase().starts_with("range:"))
                    .unwrap();
                let range_val = range_hdr.split('=').nth(1).unwrap().trim();
                let (s_str, e_str) = range_val.split_once('-').unwrap();
                let start: u64 = s_str.parse().unwrap();
                let req_end: u64 = e_str.parse().unwrap();
                // Deliberately send short responses on 2 non-consecutive chunks (< MAX_STALLS)
                // separated by full chunks so stalls must reset to 0 and complete.
                let actual_end = if start == 0 || start == 2 * FIRST_CHUNK_BYTES {
                    (start + 512 * 1024 - 1).min(req_end)
                } else {
                    req_end
                };
                let len = (actual_end - start + 1) as usize;
                let hdr = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Length: {len}\r\nContent-Range: bytes {start}-{actual_end}/{total}\r\nConnection: close\r\n\r\n"
                );
                sock.write_all(hdr.as_bytes()).await.unwrap();
                let body = vec![0x42u8; len];
                sock.write_all(&body).await.unwrap();
                if actual_end + 1 >= total {
                    break;
                }
            }
        });

        let part = dir.path().join("stalls.part");
        let url = format!("http://{addr}/big.mp4");
        let sz = download_range_to_file(
            &mgr,
            "stalls_job",
            &url,
            total,
            &part,
            &http,
            &cancel,
            ProgressWindow::default(),
        )
        .await
        .unwrap();
        assert_eq!(sz, total);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn part_meta_validates_format_fingerprint_and_truncates_on_mismatch() {
        let dir = TempDir::new("dl_part_meta");
        let part = dir.path().join("vid.part");
        let meta_path = part_meta_path(&part);

        let expected = PartMeta {
            itag: 140,
            content_length: Some(12345),
        };
        assert_eq!(parse_part_meta(&format_part_meta(&expected)), Some(expected.clone()));
        let no_len = PartMeta {
            itag: 18,
            content_length: None,
        };
        assert_eq!(parse_part_meta(&format_part_meta(&no_len)), Some(no_len));

        std::fs::write(&part, b"partial-good-bytes").unwrap();
        std::fs::write(&meta_path, format_part_meta(&expected)).unwrap();
        reconcile_part_meta(&part, &expected).await.unwrap();
        assert_eq!(std::fs::read(&part).unwrap(), b"partial-good-bytes");

        let diff_itag = PartMeta {
            itag: 251,
            content_length: Some(12345),
        };
        reconcile_part_meta(&part, &diff_itag).await.unwrap();
        assert!(!part.exists());
        assert_eq!(
            parse_part_meta(&std::fs::read_to_string(&meta_path).unwrap()),
            Some(diff_itag.clone())
        );

        std::fs::write(&part, b"stale-bytes").unwrap();
        let diff_len = PartMeta {
            itag: 251,
            content_length: Some(99999),
        };
        reconcile_part_meta(&part, &diff_len).await.unwrap();
        assert!(!part.exists());

        std::fs::write(&part, b"unknown-origin").unwrap();
        std::fs::remove_file(&meta_path).unwrap();
        reconcile_part_meta(&part, &diff_len).await.unwrap();
        assert!(!part.exists());
        assert!(meta_path.exists());
    }

    #[test]
    fn pick_adaptive_fmp4_pair_honors_explicit_audio_lang_at_muxed_height() {
        let muxed_720 = StreamFormat {
            itag: 22,
            url: "https://example.com/22.mp4".into(),
            width: 1280,
            height: 720,
            mime: "video/mp4".into(),
            is_muxed: true,
            ..Default::default()
        };
        let video_720 = StreamFormat {
            itag: 136,
            url: "https://example.com/136.mp4".into(),
            width: 1280,
            height: 720,
            bitrate: 2_000_000,
            mime: "video/mp4".into(),
            codecs: "avc1.4d401f".into(),
            ..Default::default()
        };
        let audio_en = StreamFormat {
            itag: 140,
            url: "https://example.com/140-en.m4a".into(),
            bitrate: 128_000,
            mime: "audio/mp4".into(),
            audio_language: Some("en".into()),
            audio_default: true,
            is_audio: true,
            ..Default::default()
        };
        let audio_vi = StreamFormat {
            itag: 141,
            url: "https://example.com/141-vi.m4a".into(),
            bitrate: 128_000,
            mime: "audio/mp4".into(),
            audio_language: Some("vi".into()),
            audio_default: false,
            is_audio: true,
            ..Default::default()
        };
        let info = StreamInfo {
            muxed: vec![muxed_720],
            video: vec![video_720],
            audio: vec![audio_en, audio_vi],
            ..Default::default()
        };

        assert!(pick_adaptive_fmp4_pair(&info, 720, None, "vp9").is_none());

        let (v, a) = pick_adaptive_fmp4_pair(&info, 720, Some("vi"), "vp9").unwrap();
        assert_eq!(v.itag, 136);
        assert_eq!(a.itag, 141);
    }

    #[tokio::test]
    async fn startup_recovers_finalizing_and_queued_with_part_and_retry_preserves_part() {
        let dir = TempDir::new("dl_recovery_and_retry");
        let store = Store::open(dir.path().to_path_buf()).unwrap();
        let dl_dir = store.downloads_dir();
        std::fs::create_dir_all(&dl_dir).unwrap();

        let v_fin = sample_video("fin1", "Finalizing Vid", false);
        let fin_stem = sanitize_stem(&v_fin.title, &v_fin.id, "1080p");
        let fin_part = dl_dir.join(format!("{fin_stem}.part"));
        let fin_meta = part_meta_path(&fin_part);
        std::fs::write(&fin_part, b"almost-done").unwrap();
        std::fs::write(&fin_meta, "itag=137\nlen=100\n").unwrap();

        let v_q = sample_video("q1", "Queued Vid", false);
        let q_stem = sanitize_stem(&v_q.title, &v_q.id, "720p");
        let q_part = dl_dir.join(format!("{q_stem}.part"));
        std::fs::write(&q_part, b"queued-bytes").unwrap();

        let v_fail = sample_video("rf1", "Retry Vid", false);
        let fail_stem = sanitize_stem(&v_fail.title, &v_fail.id, "720p");
        let fail_part = dl_dir.join(format!("{fail_stem}.part"));

        for (id, video, ql, status) in [
            ("fin1:1080p", v_fin, "1080p", "finalizing"),
            ("q1:720p", v_q, "720p", "queued"),
            ("rf1:720p", v_fail, "720p", "failed"),
        ] {
            store.download_upsert(&DownloadRecord {
                id: id.into(),
                video,
                mode: "video".into(),
                quality_label: ql.into(),
                path: String::new(),
                is_hls_bundle: false,
                size_bytes: 0,
                status: status.into(),
                error: None,
                created_at: 100,
                subtitle_path: None,
                subtitle_lang: None,
                audio_lang: None,
            });
        }

        let yt = YtClient::new(Default::default()).unwrap();
        let mgr = DownloadManager::new(Arc::clone(&store), yt);

        let snaps = mgr.snapshot();
        assert_eq!(
            snaps.iter().find(|s| s.id == "fin1:1080p").unwrap().status,
            DownloadStatus::Paused
        );
        assert_eq!(
            snaps.iter().find(|s| s.id == "q1:720p").unwrap().status,
            DownloadStatus::Paused
        );
        assert!(fin_part.exists());
        assert!(fin_meta.exists());
        assert!(q_part.exists());

        std::fs::write(&fail_part, b"95-percent-progress").unwrap();
        assert!(mgr.retry("rf1:720p"));
        assert!(fail_part.exists());
        mgr.cancel("rf1:720p");
        assert!(!fail_part.exists());
    }

    #[tokio::test]
    async fn replace_file_atomic_restores_backup_on_failure_and_handles_416() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let dir = TempDir::new("dl_atomic_416");
        let existing = dir.path().join("target.mp4");
        std::fs::write(&existing, b"original-good-file").unwrap();
        let missing_src = dir.path().join("does_not_exist.part");

        assert!(replace_file_atomic(&missing_src, &existing).await.is_err());
        assert_eq!(std::fs::read(&existing).unwrap(), b"original-good-file");

        let valid_src = dir.path().join("new.part");
        std::fs::write(&valid_src, b"replacement-file").unwrap();
        replace_file_atomic(&valid_src, &existing).await.unwrap();
        assert_eq!(std::fs::read(&existing).unwrap(), b"replacement-file");
        assert!(!valid_src.exists());

        let store = Store::open(dir.path().to_path_buf()).unwrap();
        let yt = YtClient::new(Default::default()).unwrap();
        let http = yt.stream_http_clients().default_client();
        let mgr = DownloadManager::new(Arc::clone(&store), yt);
        let cancel = Arc::new(AtomicBool::new(false));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let payload = b"fresh-data-0123456789";
            for _ in 0..4 {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                let range = req
                    .lines()
                    .find(|l| l.to_ascii_lowercase().starts_with("range:"))
                    .unwrap_or("");
                if range.contains("bytes=0-") {
                    let hdr = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes 0-{}/{}\r\nConnection: close\r\n\r\n",
                        payload.len(),
                        payload.len() - 1,
                        payload.len()
                    );
                    sock.write_all(hdr.as_bytes()).await.unwrap();
                    sock.write_all(payload).await.unwrap();
                    break;
                } else {
                    let hdr = format!(
                        "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        payload.len()
                    );
                    sock.write_all(hdr.as_bytes()).await.unwrap();
                }
            }
        });

        let part = dir.path().join("r416.part");
        std::fs::write(&part, b"stale-partial").unwrap();
        let sz = download_range_to_file(
            &mgr,
            "job_416",
            &format!("http://{addr}/f.mp4"),
            21,
            &part,
            &http,
            &cancel,
            ProgressWindow::default(),
        )
        .await
        .unwrap();
        assert_eq!(sz, 21);
        assert_eq!(std::fs::read(&part).unwrap(), b"fresh-data-0123456789");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn cancel_aborts_active_downloading_job_and_403_signals_url_expired() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let dir = TempDir::new("dl_cancel_and_403");
        let store = Store::open(dir.path().to_path_buf()).unwrap();
        let dl_dir = store.downloads_dir();
        std::fs::create_dir_all(&dl_dir).unwrap();
        let yt = YtClient::new(Default::default()).unwrap();
        let http = yt.stream_http_clients().default_client();
        let mgr = DownloadManager::new(Arc::clone(&store), yt);

        // Verify 403 returns immediately as a URL-expired error (no transient retries).
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hits_srv = Arc::clone(&hits);
        let srv = tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                hits_srv.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 1024];
                let _ = sock.read(&mut buf).await;
                let _ = sock
                    .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .await;
            }
        });
        let cancel = Arc::new(AtomicBool::new(false));
        let part_403 = dir.path().join("exp.part");
        let err = download_range_to_file(
            &mgr,
            "job_403",
            &format!("http://{addr}/expired.mp4"),
            1000,
            &part_403,
            &http,
            &cancel,
            ProgressWindow::default(),
        )
        .await
        .unwrap_err();
        assert!(is_url_expired_error(&err));
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        srv.await.unwrap();

        // Verify cancel() immediately aborts an active Downloading task and cleans .part + .meta.
        let video = sample_video("act_c1", "Cancel Active", false);
        let id = "act_c1:1080p".to_string();
        let stem = sanitize_stem(&video.title, &video.id, "1080p");
        let part_file = dl_dir.join(format!("{stem}.part"));
        let meta_file = part_meta_path(&part_file);
        std::fs::write(&part_file, b"in-progress").unwrap();
        std::fs::write(&meta_file, "itag=137\nlen=100\n").unwrap();

        let join = tokio::spawn(async { tokio::time::sleep(Duration::from_secs(60)).await });
        let abort_handle = join.abort_handle();
        let cancel_flag = Arc::new(AtomicBool::new(false));
        {
            let mut jobs = mgr.jobs.write();
            jobs.insert(
                id.clone(),
                JobEntry {
                    snapshot: DownloadJobSnapshot {
                        id: id.clone(),
                        video,
                        mode: "video".into(),
                        quality_label: "1080p".into(),
                        status: DownloadStatus::Downloading,
                        progress: 0.5,
                        downloaded_bytes: 50,
                        total_segments: 0,
                        completed_segments: 0,
                        path: None,
                        is_hls_bundle: false,
                        error: None,
                        subtitle_path: None,
                        subtitle_lang: None,
                    },
                    cancel: Arc::clone(&cancel_flag),
                    paused: Arc::new(AtomicBool::new(false)),
                    abort_handle: Some(abort_handle),
                    created_at: 10,
                    audio_lang: None,
                    request: None,
                },
            );
        }

        mgr.cancel(&id);
        assert!(cancel_flag.load(Ordering::SeqCst));
        let join_res = tokio::time::timeout(Duration::from_secs(2), join)
            .await
            .expect("cancel must abort active task immediately");
        assert!(join_res.unwrap_err().is_cancelled());
        assert_eq!(
            mgr.snapshot().into_iter().find(|s| s.id == id).unwrap().status,
            DownloadStatus::Cancelled
        );
        assert!(!part_file.exists());
        assert!(!meta_file.exists());
    }
}
