pub mod downloads;
pub mod feed;
pub mod fmp4_muxer;
pub mod portability;
pub mod qr;
pub mod recommend;
pub mod sync;
pub mod uploads;

pub use uploads::{UploadJobSnapshot, UploadManager, UploadRequest, UploadStatus};

use parking_lot::{Mutex, RwLock};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;
use yt_core::types::{Item, PlaylistItem, VideoItem};

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

pub type Result<T> = std::result::Result<T, StoreError>;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: String,
    pub region: String,
    pub language: String,
    pub default_quality: u32,
    pub codec_pref: String,
    pub default_speed: f64,
    pub autoplay_next: bool,
    pub resume_playback: bool,
    pub volume: f64,
    pub captions_enabled: bool,
    pub captions_lang: String,
    pub sponsorblock: bool,
    pub sponsorblock_server: String,
    pub sb_actions: HashMap<String, String>,
    pub dearrow_titles: bool,
    pub dearrow_thumbnails: bool,
    pub ryd: bool,
    pub hide_shorts: bool,
    pub history_enabled: bool,
    pub search_history_enabled: bool,
    pub ipv4_only: bool,
    pub proxy: String,
    pub original_audio: bool,
    pub sb_user_id: String,
    pub shorts_autoadvance: bool,
    pub theater_mode: bool,
    #[serde(default)]
    pub ui_language: String,
    #[serde(default)]
    pub ui_scale: u16,
    pub ambient_mode: bool,
    pub caption_font_size: u32,
    pub caption_bg_opacity: u32,
    pub minimize_to_tray: bool,
    pub window_width: u32,
    pub window_height: u32,
    pub window_x: Option<i32>,
    pub window_y: Option<i32>,
    pub window_maximized: bool,
    #[serde(default)]
    pub history_max_days: u32,
    #[serde(default = "default_true")]
    pub infinite_scroll: bool,
    #[serde(default = "default_true")]
    pub auto_check_updates: bool,
    #[serde(default)]
    pub skipped_update_version: Option<String>,
}

fn default_true() -> bool {
    true
}

impl Default for Settings {
    fn default() -> Self {
        let mut sb_actions = HashMap::new();
        for (cat, _, _) in yt_services::SB_CATEGORIES {
            let action = match *cat {
                "sponsor" | "selfpromo" | "interaction" => "skip",
                "poi_highlight" | "intro" | "outro" | "preview" | "filler"
                | "music_offtopic" | "hook" => "show",
                _ => "off",
            };
            sb_actions.insert((*cat).to_string(), action.to_string());
        }
        Self {
            theme: "dark".into(),
            region: yt_core::REGION_ALL.into(),
            language: "en".into(),
            default_quality: 1080,
            codec_pref: "vp9".into(),
            default_speed: 1.0,
            autoplay_next: true,
            resume_playback: true,
            volume: 80.0,
            captions_enabled: false,
            captions_lang: "en".into(),
            sponsorblock: true,
            sponsorblock_server: "https://sponsor.ajay.app".into(),
            sb_actions,
            dearrow_titles: false,
            dearrow_thumbnails: false,
            ryd: true,
            hide_shorts: false,
            history_enabled: true,
            search_history_enabled: true,
            ipv4_only: false,
            proxy: String::new(),
            original_audio: true,
            sb_user_id: String::new(),
            shorts_autoadvance: false,
            theater_mode: false,
            ui_language: "en".into(),
            ui_scale: 0,
            ambient_mode: true,
            caption_font_size: 100,
            caption_bg_opacity: 75,
            minimize_to_tray: false,
            window_width: 1280,
            window_height: 820,
            window_x: None,
            window_y: None,
            window_maximized: false,
            history_max_days: 0,
            infinite_scroll: true,
            auto_check_updates: true,
            skipped_update_version: None,
        }
    }
}

pub fn settings_to_client_config(s: &Settings) -> yt_core::ClientConfig {
    let proxy = s.proxy.trim();
    yt_core::ClientConfig {
        language: s.language.clone(),
        region: s.region.clone(),
        ipv4_only: s.ipv4_only,
        proxy_url: (!proxy.is_empty()).then(|| proxy.to_string()),
        ..yt_core::ClientConfig::default()
    }
}

pub fn settings_to_format_prefs(s: &Settings) -> yt_core::FormatPreferences {
    yt_core::FormatPreferences {
        max_height: s.default_quality,
        codec_pref: s.codec_pref.clone(),
        original_audio: s.original_audio,
        ui_language: s.language.clone(),
        ..yt_core::FormatPreferences::default()
    }
}

pub fn settings_from_value(raw: serde_json::Value) -> Settings {
    if let Ok(s) = serde_json::from_value::<Settings>(raw.clone()) {
        return s;
    }
    let serde_json::Value::Object(stored) = raw else {
        return Settings::default();
    };
    let Ok(serde_json::Value::Object(mut merged)) = serde_json::to_value(Settings::default()) else {
        return Settings::default();
    };
    for (k, v) in stored {
        if !merged.contains_key(&k) {
            continue;
        }
        let prev = merged.insert(k.clone(), v);
        if serde_json::from_value::<Settings>(serde_json::Value::Object(merged.clone())).is_err()
            && let Some(p) = prev
        {
            merged.insert(k, p);
        }
    }
    serde_json::from_value(serde_json::Value::Object(merged)).unwrap_or_default()
}

fn normalize_settings(s: &mut Settings) {
    const LADDER: [u32; 9] = [144, 240, 360, 480, 720, 1080, 1440, 2160, 4320];
    if s.default_quality != 0 && !LADDER.contains(&s.default_quality) {
        s.default_quality = LADDER
            .iter()
            .copied()
            .filter(|l| *l <= s.default_quality.max(144))
            .max()
            .unwrap_or(1080);
    }
    if !s.volume.is_finite() {
        s.volume = 80.0;
    } else {
        s.volume = s.volume.clamp(0.0, 100.0);
    }
    if !s.default_speed.is_finite() || s.default_speed <= 0.0 {
        s.default_speed = 1.0;
    }
    if s.ui_language != "vi" {
        s.ui_language = "en".into();
    }
    if s.ui_scale != 0 {
        s.ui_scale = s.ui_scale.clamp(75, 150);
    }
    s.caption_font_size = s.caption_font_size.clamp(75, 200);
    s.caption_bg_opacity = s.caption_bg_opacity.clamp(0, 100);
    s.window_width = s.window_width.clamp(640, 7680);
    s.window_height = s.window_height.clamp(480, 4320);
    if s.sb_user_id.trim().is_empty() {
        s.sb_user_id = yt_services::new_sb_user_id();
    }
}

fn sanitize_filename(raw: &str) -> String {
    let segment = raw
        .rsplit(['/', '\\'])
        .find(|s| !s.is_empty() && *s != "." && *s != "..")
        .unwrap_or("export");
    let cleaned: String = segment
        .chars()
        .map(|c| {
            if "\\/:*?\"<>|".contains(c) || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches(|c: char| c.is_whitespace() || c == '.');
    let safe = if trimmed.contains("..") {
        trimmed.replace("..", "_")
    } else {
        trimmed.to_string()
    };
    let final_trimmed = safe.trim_matches(|c: char| c.is_whitespace() || c == '.');
    if final_trimmed.is_empty() {
        "export".to_string()
    } else {
        final_trimmed.to_string()
    }
}

fn unique_export_path(dir: &Path, safe_name: &str) -> std::result::Result<PathBuf, String> {
    let candidate = dir.join(safe_name);
    if !candidate.exists() {
        return Ok(candidate);
    }
    let path = Path::new(safe_name);
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("export");
    let ext = path.extension().and_then(|s| s.to_str());
    for idx in 1..10_000u32 {
        let name = match ext {
            Some(e) if !e.is_empty() => format!("{stem} ({idx}).{e}"),
            _ => format!("{stem} ({idx})"),
        };
        let next = dir.join(name);
        if !next.exists() {
            return Ok(next);
        }
    }
    Err("too many conflicting export files".to_string())
}

fn write_settings_file(path: &Path, s: &Settings) -> Result<()> {
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(s)?)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

const TABLES: &str = "
    CREATE TABLE IF NOT EXISTS kv (key TEXT PRIMARY KEY, value TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS subscriptions (channel_id TEXT PRIMARY KEY, name TEXT NOT NULL, avatar TEXT, added_at INTEGER NOT NULL);
    CREATE TABLE IF NOT EXISTS history (video_id TEXT PRIMARY KEY, json TEXT NOT NULL, watched_at INTEGER NOT NULL, progress REAL NOT NULL DEFAULT 0, duration REAL NOT NULL DEFAULT 0);
    CREATE TABLE IF NOT EXISTS playlists (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, created_at INTEGER NOT NULL, protected INTEGER NOT NULL DEFAULT 0, yt_id TEXT);
    CREATE TABLE IF NOT EXISTS playlist_items (playlist_id INTEGER NOT NULL, video_id TEXT NOT NULL, json TEXT NOT NULL, added_at INTEGER NOT NULL, position INTEGER NOT NULL, PRIMARY KEY(playlist_id, video_id));
    CREATE TABLE IF NOT EXISTS search_history (query TEXT PRIMARY KEY, at INTEGER NOT NULL);
    CREATE TABLE IF NOT EXISTS feed_cache (channel_id TEXT PRIMARY KEY, json TEXT NOT NULL, fetched_at INTEGER NOT NULL);
    CREATE TABLE IF NOT EXISTS saved_playlists (playlist_id TEXT PRIMARY KEY, json TEXT NOT NULL, added_at INTEGER NOT NULL);
    CREATE TABLE IF NOT EXISTS downloads (id TEXT PRIMARY KEY, video_json TEXT NOT NULL, mode TEXT NOT NULL, quality_label TEXT NOT NULL, path TEXT NOT NULL, is_hls_bundle INTEGER NOT NULL DEFAULT 0, size_bytes INTEGER NOT NULL DEFAULT 0, status TEXT NOT NULL, error TEXT, created_at INTEGER NOT NULL, subtitle_path TEXT, subtitle_lang TEXT, audio_lang TEXT);
    CREATE TABLE IF NOT EXISTS uploads (
        id TEXT PRIMARY KEY,
        file_path TEXT NOT NULL,
        staged_file INTEGER NOT NULL DEFAULT 0,
        file_name TEXT NOT NULL,
        file_size INTEGER NOT NULL DEFAULT 0,
        mime_type TEXT NOT NULL,
        thumbnail_path TEXT,
        thumbnail_staged INTEGER NOT NULL DEFAULT 0,
        title TEXT NOT NULL,
        description TEXT NOT NULL,
        tags_json TEXT NOT NULL,
        category_id TEXT NOT NULL,
        privacy TEXT NOT NULL,
        made_for_kids INTEGER NOT NULL DEFAULT 0,
        publish_at TEXT,
        session_uri TEXT,
        uploaded_bytes INTEGER NOT NULL DEFAULT 0,
        status TEXT NOT NULL,
        video_id TEXT,
        error TEXT,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL,
        account_id TEXT NOT NULL DEFAULT ''
    );
";

fn open_checked(path: &Path) -> Result<Connection> {
    let conn = Connection::open(path)?;
    let ok = conn
        .query_row("PRAGMA quick_check(1)", [], |r| r.get::<_, String>(0))
        .map(|r| r == "ok")
        .unwrap_or(false);
    if ok {
        return Ok(conn);
    }
    tracing::warn!(path = %path.display(), "database failed integrity check, rebuilding");
    let fresh = path.with_extension("db.rebuild");
    let _ = std::fs::remove_file(&fresh);
    if let Err(err) = rebuild_into(&conn, &fresh) {
        tracing::error!(error = %err, "database rebuild failed");
        let _ = std::fs::remove_file(&fresh);
        return Ok(conn);
    }
    drop(conn);
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let damaged = path.with_extension(format!("db.damaged-{stamp}"));
    if let Err(err) = std::fs::rename(path, &damaged) {
        tracing::error!(error = %err, "failed to move damaged database aside");
        let _ = std::fs::remove_file(&fresh);
        return Ok(Connection::open(path)?);
    }
    for ext in ["-wal", "-shm"] {
        let from = PathBuf::from(format!("{}{ext}", path.display()));
        if from.exists() {
            let _ = std::fs::rename(&from, PathBuf::from(format!("{}{ext}", damaged.display())));
        }
    }
    std::fs::rename(&fresh, path)?;
    Ok(Connection::open(path)?)
}

fn rebuild_into(old: &Connection, fresh: &Path) -> Result<()> {
    let new = Connection::open(fresh)?;
    new.execute_batch(TABLES)?;
    let tables: Vec<String> = {
        let mut st = new.prepare(
            "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'",
        )?;
        st.query_map([], |r| r.get(0))?
            .filter_map(std::result::Result::ok)
            .collect()
    };
    new.execute_batch("BEGIN")?;
    for t in tables {
        let Ok(st) = old.prepare(&format!("SELECT * FROM \"{t}\" LIMIT 0")) else {
            continue;
        };
        let n = st.column_count();
        let cols: Vec<String> = st.column_names().map(|c| format!("\"{c}\"")).collect();
        drop(st);
        let marks = vec!["?"; n].join(",");
        let insert = format!(
            "INSERT OR IGNORE INTO \"{t}\"({}) VALUES ({marks})",
            cols.join(",")
        );
        // Walk the table directly by rowid so a corrupted index cannot misdirect reads.
        let select =
            format!("SELECT rowid, * FROM \"{t}\" NOT INDEXED WHERE rowid > ?1 ORDER BY rowid");
        let mut after = i64::MIN;
        let mut skip = 1i64;
        let mut tries = 0;
        while tries < 64 {
            let Ok(mut st) = old.prepare(&select) else {
                break;
            };
            let Ok(mut rows) = st.query([after]) else {
                break;
            };
            let mut progressed = false;
            let finished = loop {
                match rows.next() {
                    Ok(Some(r)) => {
                        let Ok(id) = r.get::<_, i64>(0) else {
                            continue;
                        };
                        after = id;
                        progressed = true;
                        let vals: Vec<rusqlite::types::Value> = (1..=n)
                            .map(|i| r.get(i).unwrap_or(rusqlite::types::Value::Null))
                            .collect();
                        let _ = new.execute(&insert, rusqlite::params_from_iter(vals));
                    }
                    Ok(None) => break true,
                    Err(_) => break false,
                }
            };
            if finished {
                break;
            }
            skip = if progressed {
                1
            } else {
                skip.saturating_mul(4)
            };
            after = after.saturating_add(skip);
            tries += 1;
        }
    }
    new.execute_batch("COMMIT")?;
    Ok(())
}

pub(crate) fn load_kv_json<T: for<'de> Deserialize<'de>>(
    conn: &Connection,
    key: &str,
) -> Option<T> {
    let raw: Option<String> = conn
        .query_row("SELECT value FROM kv WHERE key=?1", [key], |r| r.get(0))
        .optional()
        .ok()
        .flatten();
    raw.and_then(|s| serde_json::from_str(&s).ok())
}

pub(crate) fn save_kv_json<T: Serialize>(conn: &Connection, key: &str, v: &T) -> Result<()> {
    conn.execute(
        "INSERT INTO kv(key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![key, serde_json::to_string(v)?],
    )?;
    Ok(())
}

pub struct Store {
    data_dir: PathBuf,
    db: Mutex<Connection>,
    settings: RwLock<Arc<Settings>>,
    write_lock: Mutex<()>,
    pub(crate) recommend_cache: Mutex<Option<(Vec<Item>, Instant, u64)>>,
}

impl Store {
    pub fn default_desktop_dir() -> PathBuf {
        dirs::data_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("YouTubeRust")
    }

    pub fn open(data_dir: PathBuf) -> Result<Arc<Self>> {
        std::fs::create_dir_all(&data_dir)?;
        let db_path = data_dir.join("app.db");
        if !db_path.exists() {
            // Drop orphaned WAL/SHM files so SQLite will not replay stale frames onto a new database.
            for ext in ["-wal", "-shm"] {
                let orphan = PathBuf::from(format!("{}{ext}", db_path.display()));
                if orphan.exists() {
                    let _ = std::fs::remove_file(orphan);
                }
            }
        }
        let conn = open_checked(&db_path)?;
        conn.execute_batch(&format!("PRAGMA journal_mode=WAL; {TABLES}"))?;
        for alter in [
            "ALTER TABLE downloads ADD COLUMN subtitle_path TEXT",
            "ALTER TABLE downloads ADD COLUMN subtitle_lang TEXT",
            "ALTER TABLE downloads ADD COLUMN audio_lang TEXT",
            "ALTER TABLE uploads ADD COLUMN thumbnail_staged INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE uploads ADD COLUMN account_id TEXT NOT NULL DEFAULT ''",
        ] {
            if let Err(err) = conn.execute(alter, []) {
                let msg = err.to_string();
                if !msg.contains("duplicate column name") {
                    return Err(err.into());
                }
            }
        }

        let protected_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM playlists WHERE protected=1",
                [],
                |r| r.get(0),
            )
            .unwrap_or(0);
        if protected_count == 0 {
            let now = yt_core::json::now_unix();
            conn.execute(
                "INSERT INTO playlists(name, created_at, protected) VALUES ('Watch later', ?1, 1)",
                [now],
            )?;
            conn.execute(
                "INSERT INTO playlists(name, created_at, protected) VALUES ('Favorites', ?1, 1)",
                [now + 1],
            )?;
        }

        let settings_path = data_dir.join("settings.json");
        let from_file = std::fs::read_to_string(&settings_path)
            .ok()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
            .filter(|v| v.is_object());
        let raw = from_file.or_else(|| {
            load_kv_json::<serde_json::Value>(&conn, "settings").map(|v| match v {
                serde_json::Value::String(inner) => {
                    serde_json::from_str(&inner).unwrap_or(serde_json::Value::Null)
                }
                other => other,
            })
        });
        let mut settings = raw.map(settings_from_value).unwrap_or_default();
        normalize_settings(&mut settings);
        if !settings_path.exists()
            && let Err(err) = write_settings_file(&settings_path, &settings)
        {
            tracing::warn!(error = %err, "failed to write initial settings.json");
        }

        Ok(Arc::new(Self {
            data_dir,
            db: Mutex::new(conn),
            settings: RwLock::new(Arc::new(settings)),
            write_lock: Mutex::new(()),
            recommend_cache: Mutex::new(None),
        }))
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn exports_dir(&self) -> PathBuf {
        dirs::download_dir().unwrap_or_else(|| self.data_dir().join("exports"))
    }

    pub fn downloads_dir(&self) -> PathBuf {
        self.data_dir().join("downloads")
    }

    pub fn upload_staging_dir(&self) -> PathBuf {
        self.data_dir.join("upload_staging")
    }

    pub fn updates_dir(&self) -> PathBuf {
        self.data_dir.join("updates")
    }

    pub fn export_to_file(
        &self,
        filename: &str,
        bytes: &[u8],
    ) -> std::result::Result<PathBuf, String> {
        let safe_name = sanitize_filename(filename);
        let dir = self.exports_dir();
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;

        let target = unique_export_path(&dir, &safe_name)?;
        static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp = dir.join(format!(".{safe_name}.{}.{seq}.tmp", std::process::id()));
        if let Err(err) = std::fs::write(&tmp, bytes) {
            let _ = std::fs::remove_file(&tmp);
            return Err(err.to_string());
        }
        if let Err(err) = std::fs::rename(&tmp, &target) {
            let _ = std::fs::remove_file(&tmp);
            return Err(err.to_string());
        }
        Ok(target)
    }

    pub fn clear_caches(&self) {
        *self.recommend_cache.lock() = None;
        let conn = self.db.lock();
        if let Err(err) = conn.execute("DELETE FROM feed_cache", []) {
            tracing::warn!(error = %err, "failed to clear feed cache");
        }
        if let Err(err) = conn.execute(
            "DELETE FROM kv WHERE key LIKE 'recommend%' OR key LIKE 'cache:%'",
            [],
        ) {
            tracing::warn!(error = %err, "failed to clear cached kv entries");
        }
    }

    pub fn settings_snapshot(&self) -> Arc<Settings> {
        self.settings.read().clone()
    }

    pub fn update_settings(&self, f: impl FnOnce(&mut Settings)) -> Result<Arc<Settings>> {
        let _guard = self.write_lock.lock();
        let mut next = (*self.settings_snapshot()).clone();
        f(&mut next);
        normalize_settings(&mut next);
        write_settings_file(&self.data_dir.join("settings.json"), &next)?;
        {
            let conn = self.db.lock();
            save_kv_json(&conn, "settings", &next)?;
        }
        let arc = Arc::new(next);
        *self.settings.write() = arc.clone();
        Ok(arc)
    }

    pub fn kv_get(&self, key: &str) -> Option<String> {
        let conn = self.db.lock();
        load_kv_json(&conn, key)
    }

    pub fn kv_set(&self, key: &str, v: &str) {
        let conn = self.db.lock();
        if let Err(err) = save_kv_json(&conn, key, &v) {
            tracing::warn!(key, error = %err, "failed to save kv entry");
        }
    }

    pub fn subscriptions(&self) -> Vec<Subscription> {
        let conn = self.db.lock();
        let Ok(mut st) =
            conn.prepare("SELECT channel_id, name, avatar FROM subscriptions ORDER BY name COLLATE NOCASE")
        else {
            return Vec::new();
        };
        let Ok(rows) = st.query_map([], |r| {
            Ok(Subscription {
                channel_id: r.get(0)?,
                name: r.get(1)?,
                avatar: r.get(2)?,
            })
        }) else {
            return Vec::new();
        };
        rows.filter_map(std::result::Result::ok).collect()
    }

    pub fn is_subscribed(&self, channel_id: &str) -> bool {
        self.db
            .lock()
            .query_row(
                "SELECT 1 FROM subscriptions WHERE channel_id=?1",
                [channel_id],
                |_| Ok(()),
            )
            .optional()
            .ok()
            .flatten()
            .is_some()
    }

    pub fn subscribe(&self, channel_id: &str, name: &str, avatar: Option<&str>) {
        if let Err(err) = self.db.lock().execute(
            "INSERT INTO subscriptions(channel_id, name, avatar, added_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(channel_id) DO UPDATE SET name=excluded.name, avatar=COALESCE(excluded.avatar, avatar)",
            params![channel_id, name, avatar, yt_core::json::now_unix()],
        ) {
            tracing::warn!(channel_id, error = %err, "failed to save subscription");
        }
    }

    pub fn unsubscribe(&self, channel_id: &str) {
        let conn = self.db.lock();
        if let Err(err) = conn.execute("DELETE FROM subscriptions WHERE channel_id=?1", [channel_id])
        {
            tracing::warn!(channel_id, error = %err, "failed to delete subscription");
        }
        if let Err(err) = conn.execute("DELETE FROM feed_cache WHERE channel_id=?1", [channel_id]) {
            tracing::warn!(channel_id, error = %err, "failed to clear feed cache for channel");
        }
    }

    pub fn subscriptions_with_added_at(&self) -> Vec<(Subscription, i64)> {
        let conn = self.db.lock();
        let Ok(mut st) = conn.prepare(
            "SELECT channel_id, name, avatar, added_at FROM subscriptions ORDER BY name COLLATE NOCASE",
        ) else {
            return Vec::new();
        };
        let Ok(rows) = st.query_map([], |r| {
            Ok((
                Subscription {
                    channel_id: r.get(0)?,
                    name: r.get(1)?,
                    avatar: r.get(2)?,
                },
                r.get::<_, i64>(3)?,
            ))
        }) else {
            return Vec::new();
        };
        rows.filter_map(std::result::Result::ok).collect()
    }

    pub fn history_count(&self) -> usize {
        self.db
            .lock()
            .query_row("SELECT COUNT(*) FROM history", [], |r| r.get::<_, i64>(0))
            .unwrap_or(0)
            .max(0) as usize
    }

    pub fn channel_interaction_stats(&self) -> HashMap<String, ChannelInteractionStats> {
        let subs = self.subscriptions_with_added_at();
        let mut stats: HashMap<String, ChannelInteractionStats> = HashMap::with_capacity(subs.len());
        let mut name_to_id: HashMap<String, String> = HashMap::with_capacity(subs.len());
        for (sub, added_at) in subs {
            let trimmed_name = sub.name.trim().to_lowercase();
            if !trimmed_name.is_empty() {
                name_to_id
                    .entry(trimmed_name)
                    .or_insert_with(|| sub.channel_id.clone());
            }
            stats.insert(
                sub.channel_id.clone(),
                ChannelInteractionStats {
                    channel_id: sub.channel_id,
                    watched_videos: 0,
                    total_watch_secs: 0.0,
                    last_watched_at: None,
                    subscribed_at: added_at,
                },
            );
        }
        if stats.is_empty() {
            return stats;
        }

        let rows: Vec<(String, i64, f64)> = {
            let conn = self.db.lock();
            let Ok(mut st) = conn.prepare("SELECT json, watched_at, progress FROM history") else {
                return stats;
            };
            let Ok(mapped) = st.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, f64>(2)?,
                ))
            }) else {
                return stats;
            };
            mapped.filter_map(std::result::Result::ok).collect()
        };

        for (json_str, watched_at, progress) in rows {
            let Ok(v) = serde_json::from_str::<VideoItem>(&json_str) else {
                continue;
            };
            let target_id = v
                .channel_id
                .as_deref()
                .map(str::trim)
                .filter(|cid| !cid.is_empty() && stats.contains_key(*cid))
                .map(str::to_string)
                .or_else(|| {
                    let key = v.channel_name.trim().to_lowercase();
                    name_to_id.get(&key).cloned()
                });
            let Some(cid) = target_id else {
                continue;
            };
            if let Some(entry) = stats.get_mut(&cid) {
                entry.watched_videos += 1;
                if progress.is_finite() && progress > 0.0 {
                    entry.total_watch_secs += progress;
                }
                entry.last_watched_at =
                    Some(entry.last_watched_at.map_or(watched_at, |cur| cur.max(watched_at)));
            }
        }
        stats
    }

    pub fn subscription_whitelist(&self) -> std::collections::HashSet<String> {
        let conn = self.db.lock();
        load_kv_json::<Vec<String>>(&conn, "sub_manager_whitelist")
            .unwrap_or_default()
            .into_iter()
            .filter(|id| !id.trim().is_empty())
            .collect()
    }

    pub fn set_subscription_whitelisted(&self, channel_id: &str, protected: bool) {
        let cid = channel_id.trim();
        if cid.is_empty() {
            return;
        }
        let mut set = self.subscription_whitelist();
        if protected {
            set.insert(cid.to_string());
        } else {
            set.remove(cid);
        }
        let mut list: Vec<String> = set.into_iter().collect();
        list.sort();
        let conn = self.db.lock();
        if let Err(err) = save_kv_json(&conn, "sub_manager_whitelist", &list) {
            tracing::warn!(channel_id = cid, error = %err, "failed to save subscription whitelist");
        }
    }

    pub fn sub_cleanup_rules(&self) -> SubCleanupRules {
        let conn = self.db.lock();
        load_kv_json::<SubCleanupRules>(&conn, "sub_manager_rules").unwrap_or_default()
    }

    pub fn save_sub_cleanup_rules(&self, rules: &SubCleanupRules) {
        let conn = self.db.lock();
        if let Err(err) = save_kv_json(&conn, "sub_manager_rules", rules) {
            tracing::warn!(error = %err, "failed to save subscription cleanup rules");
        }
    }

    pub fn feed_cache_get(&self, channel_id: &str) -> Option<(Vec<VideoItem>, i64)> {
        self.db
            .lock()
            .query_row(
                "SELECT json, fetched_at FROM feed_cache WHERE channel_id=?1",
                [channel_id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
            )
            .optional()
            .ok()
            .flatten()
            .and_then(|(j, t)| serde_json::from_str(&j).ok().map(|v| (v, t)))
    }

    pub fn feed_cache_put(&self, channel_id: &str, videos: &[VideoItem]) {
        let Ok(json) = serde_json::to_string(videos) else {
            return;
        };
        if let Err(err) = self.db.lock().execute(
            "INSERT INTO feed_cache(channel_id, json, fetched_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(channel_id) DO UPDATE SET json=excluded.json, fetched_at=excluded.fetched_at",
            params![channel_id, json, yt_core::json::now_unix()],
        ) {
            tracing::warn!(channel_id, error = %err, "failed to update feed cache");
        }
    }

    pub fn history_add(&self, v: &VideoItem) {
        if !self.settings_snapshot().history_enabled {
            return;
        }
        let Ok(json) = serde_json::to_string(v) else {
            return;
        };
        if let Err(err) = self.db.lock().execute(
            "INSERT INTO history(video_id, json, watched_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(video_id) DO UPDATE SET json=excluded.json, watched_at=excluded.watched_at",
            params![v.id, json, yt_core::json::now_unix()],
        ) {
            tracing::warn!(video_id = %v.id, error = %err, "failed to record watch history");
        }
    }

    pub fn history_progress(&self, video_id: &str, progress: f64, duration: f64) {
        if !self.settings_snapshot().history_enabled {
            return;
        }
        if let Err(err) = self.db.lock().execute(
            "UPDATE history SET progress=?2, duration=?3 WHERE video_id=?1",
            params![video_id, progress, duration],
        ) {
            tracing::warn!(video_id, error = %err, "failed to update history progress");
        }
    }

    pub fn history_list(&self, query: &str, limit: usize) -> Vec<HistoryEntry> {
        let conn = self.db.lock();
        let Ok(mut st) =
            conn.prepare("SELECT json, watched_at, progress, duration FROM history ORDER BY watched_at DESC")
        else {
            return Vec::new();
        };
        let Ok(rows) = st.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, f64>(2)?,
                r.get::<_, f64>(3)?,
            ))
        }) else {
            return Vec::new();
        };
        let q = query.to_lowercase();
        rows.filter_map(std::result::Result::ok)
            .filter_map(|(j, t, p, d)| {
                let video: VideoItem = serde_json::from_str(&j).ok()?;
                Some(HistoryEntry {
                    video,
                    watched_at: t,
                    progress: p,
                    duration: d,
                })
            })
            .filter(|h| {
                q.is_empty()
                    || h.video.title.to_lowercase().contains(&q)
                    || h.video.channel_name.to_lowercase().contains(&q)
            })
            .take(limit)
            .collect()
    }

    pub fn progress_map(&self) -> HashMap<String, (f64, f64)> {
        let conn = self.db.lock();
        let Ok(mut st) = conn.prepare("SELECT video_id, progress, duration FROM history") else {
            return HashMap::new();
        };
        let Ok(rows) = st.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                (r.get::<_, f64>(1)?, r.get::<_, f64>(2)?),
            ))
        }) else {
            return HashMap::new();
        };
        rows.filter_map(std::result::Result::ok).collect()
    }

    pub fn history_remove(&self, video_id: &str) {
        if let Err(err) = self
            .db
            .lock()
            .execute("DELETE FROM history WHERE video_id=?1", [video_id])
        {
            tracing::warn!(video_id, error = %err, "failed to remove history item");
        }
    }

    pub fn history_clear(&self) {
        if let Err(err) = self.db.lock().execute("DELETE FROM history", []) {
            tracing::warn!(error = %err, "failed to clear history");
        }
    }

    pub fn prune_history_older_than(&self, days: u32) -> usize {
        if days == 0 {
            return 0;
        }
        let cutoff = yt_core::json::now_unix()
            .saturating_sub(i64::from(days).saturating_mul(86_400));
        let mut conn = self.db.lock();
        let Ok(tx) = conn.transaction() else {
            return 0;
        };
        let removed = match tx.execute("DELETE FROM history WHERE watched_at < ?1", [cutoff]) {
            Ok(n) => n,
            Err(err) => {
                tracing::warn!(days, error = %err, "failed to prune watch history");
                return 0;
            }
        };
        if let Err(err) = tx.commit() {
            tracing::warn!(days, error = %err, "failed to commit history prune");
            return 0;
        }
        removed
    }

    pub fn search_history_add(&self, q: &str) {
        let trimmed = q.trim();
        if !self.settings_snapshot().search_history_enabled || trimmed.is_empty() {
            return;
        }
        if let Err(err) = self.db.lock().execute(
            "INSERT INTO search_history(query, at) VALUES (?1, ?2)
             ON CONFLICT(query) DO UPDATE SET at=excluded.at",
            params![trimmed, yt_core::json::now_unix()],
        ) {
            tracing::warn!(error = %err, "failed to add search history");
        }
    }

    pub fn search_history(&self, prefix: &str, limit: usize) -> Vec<String> {
        let conn = self.db.lock();
        let Ok(mut st) = conn.prepare(
            "SELECT query FROM search_history WHERE query LIKE ?1 ESCAPE '\\' ORDER BY at DESC LIMIT ?2",
        ) else {
            return Vec::new();
        };
        let escaped = prefix
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_");
        let Ok(rows) = st.query_map(params![format!("{escaped}%"), limit as i64], |r| r.get(0))
        else {
            return Vec::new();
        };
        rows.filter_map(std::result::Result::ok).collect()
    }

    pub fn search_history_remove(&self, q: &str) {
        if let Err(err) = self
            .db
            .lock()
            .execute("DELETE FROM search_history WHERE query=?1", [q])
        {
            tracing::warn!(error = %err, "failed to remove search history item");
        }
    }

    pub fn search_history_clear(&self) {
        if let Err(err) = self.db.lock().execute("DELETE FROM search_history", []) {
            tracing::warn!(error = %err, "failed to clear search history");
        }
    }

    pub fn search_history_entries(&self) -> Vec<(String, i64)> {
        let conn = self.db.lock();
        let Ok(mut st) =
            conn.prepare("SELECT query, at FROM search_history ORDER BY at DESC, query ASC")
        else {
            return Vec::new();
        };
        let Ok(rows) = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
        else {
            return Vec::new();
        };
        rows.filter_map(std::result::Result::ok).collect()
    }

    pub fn playlists(&self) -> Vec<LocalPlaylist> {
        let conn = self.db.lock();
        let Ok(mut st) = conn.prepare(
            "SELECT p.id, p.name, p.protected,
                    (SELECT COUNT(*) FROM playlist_items i WHERE i.playlist_id=p.id),
                    (SELECT json FROM playlist_items i WHERE i.playlist_id=p.id ORDER BY position LIMIT 1),
                    p.yt_id
             FROM playlists p
             ORDER BY p.protected DESC, p.created_at",
        ) else {
            return Vec::new();
        };
        let Ok(rows) = st.query_map([], |r| {
            let first_json: Option<String> = r.get(4)?;
            Ok(LocalPlaylist {
                id: r.get(0)?,
                name: r.get(1)?,
                protected: r.get::<_, i64>(2)? != 0,
                count: r.get::<_, i64>(3)? as usize,
                thumbnail: first_json
                    .and_then(|j| serde_json::from_str::<VideoItem>(&j).ok())
                    .map(|v| v.thumbnail),
                yt_id: r.get(5)?,
            })
        }) else {
            return Vec::new();
        };
        rows.filter_map(std::result::Result::ok).collect()
    }

    pub fn playlist_set_yt_id(&self, id: i64, yt_id: Option<&str>) {
        if let Err(err) = self
            .db
            .lock()
            .execute("UPDATE playlists SET yt_id=?2 WHERE id=?1", params![id, yt_id])
        {
            tracing::warn!(playlist_id = id, error = %err, "failed to update playlist yt_id");
        }
    }

    pub fn playlist_by_yt_id(&self, yt_id: &str) -> Option<i64> {
        self.db
            .lock()
            .query_row(
                "SELECT id FROM playlists WHERE yt_id=?1 LIMIT 1",
                [yt_id],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten()
    }

    pub fn playlist_find_by_name_unlinked(&self, name: &str) -> Option<i64> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return None;
        }
        self.db
            .lock()
            .query_row(
                "SELECT id FROM playlists
                 WHERE protected=0 AND (yt_id IS NULL OR trim(yt_id)='') AND lower(trim(name))=lower(trim(?1))
                 ORDER BY id ASC
                 LIMIT 1",
                [trimmed],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten()
    }

    pub fn playlist_upsert_remote(&self, yt_id: &str, title: &str) -> (i64, bool) {
        let clean_yt_id = yt_id.trim();
        if clean_yt_id.is_empty() {
            return (0, false);
        }
        let raw_title = title.trim();
        let effective_title = if raw_title.is_empty() {
            "Playlist"
        } else {
            raw_title
        };
        let conn = self.db.lock();

        if let Ok(Some((id, cur_name, prot))) = conn
            .query_row(
                "SELECT id, name, protected FROM playlists WHERE yt_id=?1 LIMIT 1",
                [clean_yt_id],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?)),
            )
            .optional()
        {
            if prot == 0
                && !raw_title.is_empty()
                && cur_name != raw_title
                && let Err(err) = conn.execute(
                    "UPDATE playlists SET name=?2 WHERE id=?1",
                    params![id, raw_title],
                )
            {
                tracing::warn!(playlist_id = id, error = %err, "failed to sync playlist title");
            }
            return (id, false);
        }

        if !raw_title.is_empty()
            && let Ok(Some(id)) = conn
                .query_row(
                    "SELECT id FROM playlists
                     WHERE protected=0 AND (yt_id IS NULL OR trim(yt_id)='') AND lower(trim(name))=lower(trim(?1))
                     ORDER BY id ASC
                     LIMIT 1",
                    [raw_title],
                    |r| r.get::<_, i64>(0),
                )
                .optional()
        {
            if let Err(err) = conn.execute(
                "UPDATE playlists SET yt_id=?2 WHERE id=?1",
                params![id, clean_yt_id],
            ) {
                tracing::warn!(playlist_id = id, yt_id = clean_yt_id, error = %err, "failed to link playlist yt_id");
            }
            return (id, false);
        }

        if let Err(err) = conn.execute(
            "INSERT INTO playlists(name, created_at, protected, yt_id) VALUES (?1, ?2, 0, ?3)",
            params![effective_title, yt_core::json::now_unix(), clean_yt_id],
        ) {
            tracing::warn!(yt_id = clean_yt_id, error = %err, "failed to insert remote playlist");
            return (0, false);
        }
        (conn.last_insert_rowid(), true)
    }

    pub fn playlist_sync_items(&self, playlist_id: i64, videos: &[VideoItem]) -> usize {
        if playlist_id <= 0 {
            return 0;
        }
        let mut conn = self.db.lock();
        let Ok(tx) = conn.transaction() else {
            return 0;
        };

        let existing_added: HashMap<String, i64> = {
            let Ok(mut st) = tx.prepare(
                "SELECT video_id, added_at FROM playlist_items WHERE playlist_id=?1",
            ) else {
                return 0;
            };
            let Ok(rows) = st.query_map([playlist_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
            }) else {
                return 0;
            };
            rows.filter_map(std::result::Result::ok).collect()
        };

        let mut deduped = Vec::with_capacity(videos.len());
        let mut seen = HashSet::with_capacity(videos.len());
        for v in videos {
            let vid = v.id.trim();
            if vid.is_empty() || !seen.insert(vid.to_string()) {
                continue;
            }
            let Ok(json) = serde_json::to_string(v) else {
                continue;
            };
            deduped.push((vid.to_string(), json));
        }

        let newly_added = deduped
            .iter()
            .filter(|(vid, _)| !existing_added.contains_key(vid))
            .count();

        if let Err(err) = tx.execute(
            "DELETE FROM playlist_items WHERE playlist_id=?1",
            [playlist_id],
        ) {
            tracing::warn!(playlist_id, error = %err, "failed to clear playlist items during sync");
            return 0;
        }

        let now = yt_core::json::now_unix();
        for (pos, (vid, json)) in deduped.into_iter().enumerate() {
            let added_at = existing_added.get(&vid).copied().unwrap_or(now);
            if let Err(err) = tx.execute(
                "INSERT INTO playlist_items(playlist_id, video_id, json, added_at, position) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![playlist_id, vid, json, added_at, pos as i64],
            ) {
                tracing::warn!(playlist_id, video_id = vid, error = %err, "failed to insert synced playlist item");
                return 0;
            }
        }

        if let Err(err) = tx.commit() {
            tracing::warn!(playlist_id, error = %err, "failed to commit playlist items sync");
            return 0;
        }
        newly_added
    }

    pub fn playlist_delete_by_yt_id(&self, yt_id: &str) {
        let clean = yt_id.trim();
        if clean.is_empty() {
            return;
        }
        let mut conn = self.db.lock();
        let Ok(tx) = conn.transaction() else {
            return;
        };
        let ids: Vec<i64> = {
            let Ok(mut st) = tx.prepare(
                "SELECT id FROM playlists WHERE yt_id=?1 AND protected=0",
            ) else {
                return;
            };
            let Ok(rows) = st.query_map([clean], |r| r.get::<_, i64>(0)) else {
                return;
            };
            rows.filter_map(std::result::Result::ok).collect()
        };
        for id in ids {
            let _ = tx.execute("DELETE FROM playlist_items WHERE playlist_id=?1", [id]);
            let _ = tx.execute("DELETE FROM playlists WHERE id=?1 AND protected=0", [id]);
        }
        if let Err(err) = tx.commit() {
            tracing::warn!(yt_id = clean, error = %err, "failed to delete playlist by yt_id");
        }
    }

    pub fn playlist_create(&self, name: &str) -> i64 {
        let conn = self.db.lock();
        if let Err(err) = conn.execute(
            "INSERT INTO playlists(name, created_at) VALUES (?1, ?2)",
            params![name, yt_core::json::now_unix()],
        ) {
            tracing::warn!(name, error = %err, "failed to create playlist");
            return 0;
        }
        conn.last_insert_rowid()
    }

    pub fn playlist_rename(&self, id: i64, name: &str) {
        if let Err(err) = self
            .db
            .lock()
            .execute("UPDATE playlists SET name=?2 WHERE id=?1", params![id, name])
        {
            tracing::warn!(playlist_id = id, error = %err, "failed to rename playlist");
        }
    }

    pub fn playlist_delete(&self, id: i64) {
        let conn = self.db.lock();
        match conn.execute("DELETE FROM playlists WHERE id=?1 AND protected=0", [id]) {
            Ok(0) => {}
            Ok(_) => {
                if let Err(err) =
                    conn.execute("DELETE FROM playlist_items WHERE playlist_id=?1", [id])
                {
                    tracing::warn!(playlist_id = id, error = %err, "failed to delete playlist items");
                }
            }
            Err(err) => {
                tracing::warn!(playlist_id = id, error = %err, "failed to delete playlist");
            }
        }
    }

    pub fn playlist_items(&self, id: i64) -> Vec<VideoItem> {
        let conn = self.db.lock();
        let Ok(mut st) = conn.prepare(
            "SELECT json FROM playlist_items WHERE playlist_id=?1 ORDER BY position",
        ) else {
            return Vec::new();
        };
        let Ok(rows) = st.query_map([id], |r| r.get::<_, String>(0)) else {
            return Vec::new();
        };
        rows.filter_map(std::result::Result::ok)
            .filter_map(|j| serde_json::from_str(&j).ok())
            .collect()
    }

    pub fn playlist_add(&self, id: i64, v: &VideoItem) {
        let Ok(json) = serde_json::to_string(v) else {
            return;
        };
        let conn = self.db.lock();
        let pos: i64 = conn
            .query_row(
                "SELECT COALESCE(MAX(position), -1) + 1 FROM playlist_items WHERE playlist_id=?1",
                [id],
                |r| r.get(0),
            )
            .unwrap_or(0);
        if let Err(err) = conn.execute(
            "INSERT OR IGNORE INTO playlist_items(playlist_id, video_id, json, added_at, position) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![id, v.id, json, yt_core::json::now_unix(), pos],
        ) {
            tracing::warn!(playlist_id = id, video_id = %v.id, error = %err, "failed to add playlist item");
        }
    }

    pub fn playlist_remove(&self, id: i64, video_id: &str) {
        if let Err(err) = self.db.lock().execute(
            "DELETE FROM playlist_items WHERE playlist_id=?1 AND video_id=?2",
            params![id, video_id],
        ) {
            tracing::warn!(playlist_id = id, video_id, error = %err, "failed to remove playlist item");
        }
    }

    pub fn playlist_contains(&self, id: i64, video_id: &str) -> bool {
        self.db
            .lock()
            .query_row(
                "SELECT 1 FROM playlist_items WHERE playlist_id=?1 AND video_id=?2",
                params![id, video_id],
                |_| Ok(()),
            )
            .optional()
            .ok()
            .flatten()
            .is_some()
    }

    pub fn playlist_move(&self, id: i64, video_id: &str, delta: i64) {
        let mut conn = self.db.lock();
        let mut ids: Vec<String> = {
            let Ok(mut st) = conn.prepare(
                "SELECT video_id FROM playlist_items WHERE playlist_id=?1 ORDER BY position",
            ) else {
                return;
            };
            let Ok(rows) = st.query_map([id], |r| r.get(0)) else {
                return;
            };
            rows.filter_map(std::result::Result::ok).collect()
        };
        let Some(idx) = ids.iter().position(|v| v == video_id) else {
            return;
        };
        let target = idx as i64 + delta;
        if target < 0 || target >= ids.len() as i64 {
            return;
        }
        ids.swap(idx, target as usize);
        let Ok(tx) = conn.transaction() else {
            return;
        };
        for (i, vid) in ids.iter().enumerate() {
            if let Err(err) = tx.execute(
                "UPDATE playlist_items SET position=?3 WHERE playlist_id=?1 AND video_id=?2",
                params![id, vid, i as i64],
            ) {
                tracing::warn!(playlist_id = id, video_id = vid, error = %err, "failed to reorder playlist item");
                return;
            }
        }
        if let Err(err) = tx.commit() {
            tracing::warn!(playlist_id = id, error = %err, "failed to commit playlist reorder");
        }
    }

    pub fn saved_playlists(&self) -> Vec<PlaylistItem> {
        let conn = self.db.lock();
        let Ok(mut st) = conn.prepare("SELECT json FROM saved_playlists ORDER BY added_at DESC")
        else {
            return Vec::new();
        };
        let Ok(rows) = st.query_map([], |r| r.get::<_, String>(0)) else {
            return Vec::new();
        };
        rows.filter_map(std::result::Result::ok)
            .filter_map(|j| serde_json::from_str(&j).ok())
            .collect()
    }

    pub fn save_playlist(&self, p: &PlaylistItem, save: bool) {
        let conn = self.db.lock();
        let res = if save {
            let Ok(json) = serde_json::to_string(p) else {
                return;
            };
            conn.execute(
                "INSERT OR REPLACE INTO saved_playlists(playlist_id, json, added_at) VALUES (?1, ?2, ?3)",
                params![p.id, json, yt_core::json::now_unix()],
            )
        } else {
            conn.execute(
                "DELETE FROM saved_playlists WHERE playlist_id=?1",
                [&p.id],
            )
        };
        if let Err(err) = res {
            tracing::warn!(playlist_id = %p.id, error = %err, "failed to update saved playlist");
        }
    }

    pub fn is_playlist_saved(&self, id: &str) -> bool {
        self.db
            .lock()
            .query_row(
                "SELECT 1 FROM saved_playlists WHERE playlist_id=?1",
                [id],
                |_| Ok(()),
            )
            .optional()
            .ok()
            .flatten()
            .is_some()
    }

    pub fn merge_remote_saved_playlists(&self, playlists: &[PlaylistItem]) -> usize {
        if playlists.is_empty() {
            return 0;
        }
        let mut conn = self.db.lock();
        let Ok(tx) = conn.transaction() else {
            return 0;
        };
        let mut existing: HashSet<String> = {
            let Ok(mut st) = tx.prepare("SELECT playlist_id FROM saved_playlists") else {
                return 0;
            };
            let Ok(rows) = st.query_map([], |r| r.get::<_, String>(0)) else {
                return 0;
            };
            rows.filter_map(std::result::Result::ok).collect()
        };
        let now = yt_core::json::now_unix();
        let mut added = 0usize;
        for pl in playlists {
            let pid = pl.id.trim();
            if pid.is_empty() || pid == "WL" || pid == "LL" {
                continue;
            }
            let Ok(json) = serde_json::to_string(pl) else {
                continue;
            };
            if existing.insert(pid.to_string()) {
                added += 1;
            }
            if let Err(err) = tx.execute(
                "INSERT OR REPLACE INTO saved_playlists(playlist_id, json, added_at) VALUES (?1, ?2, ?3)",
                params![pid, json, now],
            ) {
                tracing::warn!(playlist_id = pid, error = %err, "failed to merge saved playlist");
                return 0;
            }
        }
        if let Err(err) = tx.commit() {
            tracing::warn!(error = %err, "failed to commit saved playlists merge");
            return 0;
        }
        added
    }

    pub fn rating(&self, video_id: &str) -> i8 {
        self.kv_get(&format!("rating:{video_id}"))
            .and_then(|s| s.parse().ok())
            .unwrap_or(0)
    }

    pub fn set_rating(&self, video_id: &str, r: i8) {
        self.kv_set(&format!("rating:{video_id}"), &r.to_string());
    }

    pub fn all_ratings(&self) -> BTreeMap<String, i8> {
        let conn = self.db.lock();
        let Ok(mut st) = conn.prepare("SELECT key, value FROM kv WHERE key LIKE 'rating:%'") else {
            return BTreeMap::new();
        };
        let Ok(rows) = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        else {
            return BTreeMap::new();
        };
        let mut map = BTreeMap::new();
        for (key, raw_val) in rows.filter_map(std::result::Result::ok) {
            let Some(vid) = key.strip_prefix("rating:") else {
                continue;
            };
            if vid.trim().is_empty() {
                continue;
            }
            let parsed = serde_json::from_str::<String>(&raw_val)
                .ok()
                .and_then(|s| s.trim().parse::<i8>().ok())
                .or_else(|| raw_val.trim().parse::<i8>().ok());
            if let Some(val) = parsed {
                map.insert(vid.to_string(), val);
            }
        }
        map
    }

    pub fn set_ratings_bulk(&self, map: &BTreeMap<String, i8>) {
        if map.is_empty() {
            return;
        }
        let mut conn = self.db.lock();
        let Ok(tx) = conn.transaction() else {
            return;
        };
        for (vid, &r) in map {
            let trimmed = vid.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Err(err) = save_kv_json(&tx, &format!("rating:{trimmed}"), &r.to_string()) {
                tracing::warn!(video_id = trimmed, error = %err, "failed to save rating in bulk");
                return;
            }
        }
        if let Err(err) = tx.commit() {
            tracing::warn!(error = %err, "failed to commit bulk ratings");
        }
    }

    pub fn auth_session_load(&self) -> Option<yt_core::AuthSession> {
        let conn = self.db.lock();
        load_kv_json(&conn, "auth_session")
    }

    pub fn auth_session_save(&self, session: Option<&yt_core::AuthSession>) {
        let conn = self.db.lock();
        save_auth_session_conn(&conn, session);
    }

    pub fn studio_oauth_load(&self) -> Option<yt_core::StudioOAuthTokens> {
        let conn = self.db.lock();
        load_kv_json(&conn, "studio_oauth")
    }

    pub fn studio_oauth_save(&self, tokens: Option<&yt_core::StudioOAuthTokens>) {
        let conn = self.db.lock();
        save_studio_oauth_conn(&conn, tokens);
    }

    pub fn accounts_vault_load(&self) -> AccountsVault {
        let conn = self.db.lock();
        load_accounts_vault_conn(&conn)
    }

    pub fn accounts_vault_save(&self, vault: &AccountsVault) {
        let conn = self.db.lock();
        save_accounts_vault_conn(&conn, vault);
    }

    pub fn sessions_match_same_account(
        a: &yt_core::AuthSession,
        b: &yt_core::AuthSession,
    ) -> bool {
        sessions_match_same_account_impl(a, b)
    }

    pub fn account_upsert_and_activate(
        &self,
        session: yt_core::AuthSession,
        studio_oauth: Option<yt_core::StudioOAuthTokens>,
        merge_into_active: bool,
    ) -> (String, AccountsVault) {
        let _guard = self.write_lock.lock();
        let conn = self.db.lock();
        let mut vault = load_accounts_vault_conn(&conn);
        let res = upsert_and_activate_in_vault(&mut vault, session, studio_oauth, merge_into_active);
        save_accounts_vault_conn(&conn, &vault);
        (res, vault)
    }

    pub fn account_sync_active(
        &self,
        session: Option<&yt_core::AuthSession>,
        studio_oauth: Option<&yt_core::StudioOAuthTokens>,
    ) -> AccountsVault {
        let _guard = self.write_lock.lock();
        let conn = self.db.lock();
        let mut vault = load_accounts_vault_conn(&conn);
        match session.filter(|s| session_has_credentials(s)) {
            Some(s) => {
                if let Some(active_id) = vault.active_id.as_deref()
                    && let Some(pos) = vault.accounts.iter().position(|a| a.id == active_id)
                {
                    let now_ms = monotonic_now_ms(&vault.accounts);
                    let acc = &mut vault.accounts[pos];
                    acc.session = s.clone();
                    acc.studio_oauth = studio_oauth.cloned();
                    acc.last_used_at = now_ms;
                } else {
                    upsert_and_activate_in_vault(
                        &mut vault,
                        s.clone(),
                        studio_oauth.cloned(),
                        false,
                    );
                }
            }
            None => {
                vault.active_id = None;
            }
        }
        save_accounts_vault_conn(&conn, &vault);
        vault
    }

    pub fn account_switch(&self, account_id: &str) -> Option<(SavedAccount, AccountsVault)> {
        let _guard = self.write_lock.lock();
        let conn = self.db.lock();
        let mut vault = load_accounts_vault_conn(&conn);
        let idx = vault.accounts.iter().position(|a| a.id == account_id)?;
        let now_ms = monotonic_now_ms(&vault.accounts);
        vault.accounts[idx].last_used_at = now_ms;
        vault.active_id = Some(account_id.to_string());
        let chosen = vault.accounts[idx].clone();
        save_accounts_vault_conn(&conn, &vault);
        Some((chosen, vault))
    }

    pub fn account_remove(
        &self,
        account_id: &str,
    ) -> (Option<SavedAccount>, Option<SavedAccount>, AccountsVault) {
        let _guard = self.write_lock.lock();
        let conn = self.db.lock();
        let mut vault = load_accounts_vault_conn(&conn);
        let Some(pos) = vault.accounts.iter().position(|a| a.id == account_id) else {
            let active = active_account_cloned(&vault);
            return (None, active, vault);
        };
        let removed = vault.accounts.remove(pos);
        if vault.active_id.as_deref() == Some(account_id) {
            vault.active_id = vault
                .accounts
                .iter()
                .enumerate()
                .max_by_key(|(idx, acc)| (acc.last_used_at, std::cmp::Reverse(*idx)))
                .map(|(_, acc)| acc.id.clone());
        }
        save_accounts_vault_conn(&conn, &vault);
        let new_active = active_account_cloned(&vault);
        (Some(removed), new_active, vault)
    }

    pub fn account_clear_all(&self) -> (Vec<SavedAccount>, AccountsVault) {
        let _guard = self.write_lock.lock();
        let conn = self.db.lock();
        let mut vault = load_accounts_vault_conn(&conn);
        let removed = std::mem::take(&mut vault.accounts);
        vault.active_id = None;
        save_accounts_vault_conn(&conn, &vault);
        (removed, vault)
    }

    pub fn import_history_entry(&self, v: &VideoItem, watched_at: i64, progress: f64, duration: f64) {
        let conn = self.db.lock();
        if let Err(err) = import_history_with_conn(&conn, v, watched_at, progress, duration) {
            tracing::warn!(video_id = %v.id, error = %err, "failed to import history entry");
        }
    }

    pub fn merge_remote_subscriptions(&self, channels: &[yt_core::ChannelItem]) -> usize {
        if channels.is_empty() {
            return 0;
        }
        let mut conn = self.db.lock();
        let Ok(tx) = conn.transaction() else {
            return 0;
        };
        let now = yt_core::json::now_unix();
        let mut added = 0usize;
        for ch in channels {
            if upsert_subscription_tx(
                &tx,
                &ch.id,
                &ch.name,
                ch.avatar.as_deref(),
                now,
            ) {
                added += 1;
            }
        }
        if let Err(err) = tx.commit() {
            tracing::warn!(error = %err, "failed to commit remote subscriptions merge");
            return 0;
        }
        added
    }

    pub fn reconcile_remote_subscriptions(&self, channels: &[yt_core::ChannelItem]) -> (usize, usize) {
        if channels.is_empty() {
            return (0, 0);
        }
        let mut remote_ids = HashSet::with_capacity(channels.len());
        for ch in channels {
            let cid = ch.id.trim();
            if !cid.is_empty() {
                remote_ids.insert(cid.to_string());
            }
        }
        if remote_ids.is_empty() {
            return (0, 0);
        }

        let mut conn = self.db.lock();
        let Ok(tx) = conn.transaction() else {
            return (0, 0);
        };
        let now = yt_core::json::now_unix();
        let mut added = 0usize;
        for ch in channels {
            if upsert_subscription_tx(
                &tx,
                &ch.id,
                &ch.name,
                ch.avatar.as_deref(),
                now,
            ) {
                added += 1;
            }
        }

        let local_ids: Vec<String> = {
            let Ok(mut st) = tx.prepare("SELECT channel_id FROM subscriptions") else {
                return (0, 0);
            };
            let Ok(rows) = st.query_map([], |r| r.get::<_, String>(0)) else {
                return (0, 0);
            };
            rows.filter_map(std::result::Result::ok).collect()
        };

        let mut removed = 0usize;
        for local_id in local_ids {
            if !remote_ids.contains(&local_id)
                && let Ok(n) = tx.execute("DELETE FROM subscriptions WHERE channel_id=?1", [&local_id])
            {
                removed += n;
            }
        }

        if let Err(err) = tx.commit() {
            tracing::warn!(error = %err, "failed to commit remote subscriptions reconciliation");
            return (0, 0);
        }
        (added, removed)
    }

    pub fn merge_remote_history(&self, videos: &[VideoItem]) -> usize {
        if videos.is_empty() {
            return 0;
        }
        let mut conn = self.db.lock();
        let Ok(tx) = conn.transaction() else {
            return 0;
        };
        let now = yt_core::json::now_unix();
        let mut added = 0usize;
        for (i, v) in videos.iter().enumerate() {
            if v.id.trim().is_empty() {
                continue;
            }
            let Ok(json) = serde_json::to_string(v) else {
                continue;
            };
            let watched_at = now - (i as i64) * 60;
            let duration = v.duration_secs.unwrap_or(0) as f64;
            let seeded_progress = match (v.watched_percent, v.duration_secs) {
                (Some(pct), Some(dur)) if (1..=95).contains(&pct) && dur > 15 => {
                    (dur as f64) * (f64::from(pct) / 100.0)
                }
                _ => 0.0,
            };

            let existing: Option<(f64, f64)> = tx
                .query_row(
                    "SELECT progress, duration FROM history WHERE video_id=?1",
                    [&v.id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .ok()
                .flatten();

            match existing {
                None => {
                    if tx
                        .execute(
                            "INSERT INTO history(video_id, json, watched_at, progress, duration)
                             VALUES (?1, ?2, ?3, ?4, ?5)",
                            params![v.id, json, watched_at, seeded_progress, duration],
                        )
                        .is_ok()
                    {
                        added += 1;
                    }
                }
                Some((cur_progress, cur_duration)) => {
                    if seeded_progress > 0.0 && cur_progress <= 0.0 {
                        let next_duration = if cur_duration <= 0.0 {
                            duration
                        } else {
                            cur_duration
                        };
                        let _ = tx.execute(
                            "UPDATE history SET progress=?2, duration=?3 WHERE video_id=?1 AND progress<=0",
                            params![v.id, seeded_progress, next_duration],
                        );
                    }
                }
            }
        }
        if let Err(err) = tx.commit() {
            tracing::warn!(error = %err, "failed to commit remote history merge");
            return 0;
        }
        added
    }

    pub fn merge_remote_search_history(&self, queries: &[String]) -> usize {
        if queries.is_empty() {
            return 0;
        }
        let mut conn = self.db.lock();
        let Ok(tx) = conn.transaction() else {
            return 0;
        };
        let now = yt_core::json::now_unix();
        let mut added = 0usize;
        for (i, raw_q) in queries.iter().enumerate() {
            let trimmed = raw_q.trim();
            if trimmed.is_empty() {
                continue;
            }
            let at = now - (i as i64) * 60;
            if let Ok(n) = tx.execute(
                "INSERT OR IGNORE INTO search_history(query, at) VALUES (?1, ?2)",
                params![trimmed, at],
            ) {
                added += n;
            }
        }
        if let Err(err) = tx.commit() {
            tracing::warn!(error = %err, "failed to commit remote search history merge");
            return 0;
        }
        added
    }

    pub fn downloads_list(&self) -> Vec<DownloadRecord> {
        let conn = self.db.lock();
        let Ok(mut st) = conn.prepare(
            "SELECT id, video_json, mode, quality_label, path, is_hls_bundle, size_bytes, status, error, created_at, subtitle_path, subtitle_lang, audio_lang
             FROM downloads
             ORDER BY created_at DESC",
        ) else {
            return Vec::new();
        };
        let Ok(rows) = st.query_map([], |r| {
            let video_json: String = r.get(1)?;
            let Ok(video) = serde_json::from_str::<VideoItem>(&video_json) else {
                return Ok(None);
            };
            Ok(Some(DownloadRecord {
                id: r.get(0)?,
                video,
                mode: r.get(2)?,
                quality_label: r.get(3)?,
                path: r.get(4)?,
                is_hls_bundle: r.get::<_, i64>(5)? != 0,
                size_bytes: r.get::<_, i64>(6)?.max(0) as u64,
                status: r.get(7)?,
                error: r.get(8)?,
                created_at: r.get(9)?,
                subtitle_path: r.get(10)?,
                subtitle_lang: r.get(11)?,
                audio_lang: r.get(12)?,
            }))
        }) else {
            return Vec::new();
        };
        rows.filter_map(std::result::Result::ok).flatten().collect()
    }

    pub fn download_upsert(&self, rec: &DownloadRecord) {
        let Ok(video_json) = serde_json::to_string(&rec.video) else {
            return;
        };
        if let Err(err) = self.db.lock().execute(
            "INSERT INTO downloads(id, video_json, mode, quality_label, path, is_hls_bundle, size_bytes, status, error, created_at, subtitle_path, subtitle_lang, audio_lang)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
             ON CONFLICT(id) DO UPDATE SET
                 video_json=excluded.video_json,
                 mode=excluded.mode,
                 quality_label=excluded.quality_label,
                 path=excluded.path,
                 is_hls_bundle=excluded.is_hls_bundle,
                 size_bytes=excluded.size_bytes,
                 status=excluded.status,
                 error=excluded.error,
                 created_at=excluded.created_at,
                 subtitle_path=excluded.subtitle_path,
                 subtitle_lang=excluded.subtitle_lang,
                 audio_lang=excluded.audio_lang",
            params![
                rec.id,
                video_json,
                rec.mode,
                rec.quality_label,
                rec.path,
                i64::from(rec.is_hls_bundle),
                rec.size_bytes.min(i64::MAX as u64) as i64,
                rec.status,
                rec.error,
                rec.created_at,
                rec.subtitle_path,
                rec.subtitle_lang,
                rec.audio_lang,
            ],
        ) {
            tracing::warn!(download_id = %rec.id, error = %err, "failed to upsert download record");
        }
    }

    pub fn download_remove(&self, id: &str) {
        let existing_paths: Option<(String, Option<String>, bool)> = {
            let conn = self.db.lock();
            let paths = conn
                .query_row(
                    "SELECT path, subtitle_path FROM downloads WHERE id=?1",
                    [id],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
                )
                .optional()
                .ok()
                .flatten();
            if let Err(err) = conn.execute("DELETE FROM downloads WHERE id=?1", [id]) {
                tracing::warn!(download_id = id, error = %err, "failed to delete download record");
            }
            paths.map(|(p, sub)| {
                let sub_still_referenced = sub
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .is_some_and(|s| {
                        conn.query_row(
                            "SELECT EXISTS(SELECT 1 FROM downloads WHERE subtitle_path=?1)",
                            [s],
                            |r| r.get::<_, bool>(0),
                        )
                        .unwrap_or(false)
                    });
                (p, sub, sub_still_referenced)
            })
        };

        let Some((raw_path, raw_sub_path, sub_still_referenced)) = existing_paths else {
            return;
        };
        let downloads_dir = self.downloads_dir();
        if !raw_path.trim().is_empty() {
            let target = Path::new(&raw_path);
            if is_inside_dir(target, &downloads_dir) {
                if target.is_dir() {
                    if let Err(err) = std::fs::remove_dir_all(target) {
                        tracing::warn!(path = %target.display(), error = %err, "failed to remove download directory");
                    }
                } else if target.exists()
                    && let Err(err) = std::fs::remove_file(target)
                {
                    tracing::warn!(path = %target.display(), error = %err, "failed to remove download file");
                }
            }
        }
        if !sub_still_referenced
            && let Some(sub_path) = raw_sub_path.filter(|p| !p.trim().is_empty())
        {
            let sub_target = Path::new(&sub_path);
            if is_inside_dir(sub_target, &downloads_dir)
                && sub_target.is_file()
                && let Err(err) = std::fs::remove_file(sub_target)
            {
                tracing::warn!(path = %sub_target.display(), error = %err, "failed to remove subtitle file");
            }
        }
    }

    pub fn uploads_list(&self) -> Vec<UploadRecord> {
        let conn = self.db.lock();
        let Ok(mut st) = conn.prepare(
            "SELECT id, file_path, staged_file, file_name, file_size, mime_type,
                    thumbnail_path, thumbnail_staged, title, description, tags_json,
                    category_id, privacy, made_for_kids, publish_at, session_uri,
                    uploaded_bytes, status, video_id, error, created_at, updated_at,
                    account_id
             FROM uploads
             ORDER BY created_at DESC",
        ) else {
            return Vec::new();
        };
        let Ok(rows) = st.query_map([], |r| {
            Ok(UploadRecord {
                id: r.get(0)?,
                file_path: r.get(1)?,
                staged_file: r.get::<_, i64>(2)? != 0,
                file_name: r.get(3)?,
                file_size: r.get::<_, i64>(4)?.max(0) as u64,
                mime_type: r.get(5)?,
                thumbnail_path: r.get(6)?,
                thumbnail_staged: r.get::<_, i64>(7)? != 0,
                title: r.get(8)?,
                description: r.get(9)?,
                tags_json: r.get(10)?,
                category_id: r.get(11)?,
                privacy: r.get(12)?,
                made_for_kids: r.get::<_, i64>(13)? != 0,
                publish_at: r.get(14)?,
                session_uri: r.get(15)?,
                uploaded_bytes: r.get::<_, i64>(16)?.max(0) as u64,
                status: r.get(17)?,
                video_id: r.get(18)?,
                error: r.get(19)?,
                created_at: r.get(20)?,
                updated_at: r.get(21)?,
                account_id: r.get(22)?,
            })
        }) else {
            return Vec::new();
        };
        rows.filter_map(std::result::Result::ok).collect()
    }

    pub fn upload_upsert(&self, rec: &UploadRecord) {
        if let Err(err) = self.db.lock().execute(
            "INSERT INTO uploads(
                 id, file_path, staged_file, file_name, file_size, mime_type,
                 thumbnail_path, thumbnail_staged, title, description, tags_json,
                 category_id, privacy, made_for_kids, publish_at, session_uri,
                 uploaded_bytes, status, video_id, error, created_at, updated_at,
                 account_id
             )
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23)
             ON CONFLICT(id) DO UPDATE SET
                 file_path=excluded.file_path,
                 staged_file=excluded.staged_file,
                 file_name=excluded.file_name,
                 file_size=excluded.file_size,
                 mime_type=excluded.mime_type,
                 thumbnail_path=excluded.thumbnail_path,
                 thumbnail_staged=excluded.thumbnail_staged,
                 title=excluded.title,
                 description=excluded.description,
                 tags_json=excluded.tags_json,
                 category_id=excluded.category_id,
                 privacy=excluded.privacy,
                 made_for_kids=excluded.made_for_kids,
                 publish_at=excluded.publish_at,
                 session_uri=excluded.session_uri,
                 uploaded_bytes=excluded.uploaded_bytes,
                 status=excluded.status,
                 video_id=excluded.video_id,
                 error=excluded.error,
                 created_at=excluded.created_at,
                 updated_at=excluded.updated_at,
                 account_id=excluded.account_id",
            params![
                rec.id,
                rec.file_path,
                i64::from(rec.staged_file),
                rec.file_name,
                rec.file_size.min(i64::MAX as u64) as i64,
                rec.mime_type,
                rec.thumbnail_path,
                i64::from(rec.thumbnail_staged),
                rec.title,
                rec.description,
                rec.tags_json,
                rec.category_id,
                rec.privacy,
                i64::from(rec.made_for_kids),
                rec.publish_at,
                rec.session_uri,
                rec.uploaded_bytes.min(i64::MAX as u64) as i64,
                rec.status,
                rec.video_id,
                rec.error,
                rec.created_at,
                rec.updated_at,
                rec.account_id,
            ],
        ) {
            tracing::warn!(upload_id = %rec.id, error = %err, "failed to upsert upload record");
        }
    }

    pub fn upload_remove(&self, id: &str) {
        let existing: Option<(String, bool, Option<String>, bool, bool, bool)> = {
            let conn = self.db.lock();
            let row = conn
                .query_row(
                    "SELECT file_path, staged_file, thumbnail_path, thumbnail_staged FROM uploads WHERE id=?1",
                    [id],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, i64>(1)? != 0,
                            r.get::<_, Option<String>>(2)?,
                            r.get::<_, i64>(3)? != 0,
                        ))
                    },
                )
                .optional()
                .ok()
                .flatten();
            if let Err(err) = conn.execute("DELETE FROM uploads WHERE id=?1", [id]) {
                tracing::warn!(upload_id = id, error = %err, "failed to delete upload record");
            }
            row.map(|(fp, f_staged, tp, t_staged)| {
                let file_still_ref = f_staged
                    && !fp.trim().is_empty()
                    && conn
                        .query_row(
                            "SELECT EXISTS(SELECT 1 FROM uploads WHERE file_path=?1)",
                            [&fp],
                            |r| r.get::<_, bool>(0),
                        )
                        .unwrap_or(false);
                let thumb_still_ref = t_staged
                    && tp
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .is_some_and(|s| {
                            conn.query_row(
                                "SELECT EXISTS(SELECT 1 FROM uploads WHERE thumbnail_path=?1)",
                                [s],
                                |r| r.get::<_, bool>(0),
                            )
                            .unwrap_or(false)
                        });
                (fp, f_staged, tp, t_staged, file_still_ref, thumb_still_ref)
            })
        };

        let Some((file_path, staged_file, thumb_path, thumb_staged, file_still_ref, thumb_still_ref)) =
            existing
        else {
            return;
        };

        let staging_dir = self.upload_staging_dir();
        if staged_file && !file_still_ref && !file_path.trim().is_empty() {
            let target = Path::new(&file_path);
            if is_inside_dir(target, &staging_dir)
                && target.is_file()
                && let Err(err) = std::fs::remove_file(target)
            {
                tracing::warn!(path = %target.display(), error = %err, "failed to remove staged upload file");
            }
        }
        if thumb_staged
            && !thumb_still_ref
            && let Some(tp) = thumb_path.filter(|p| !p.trim().is_empty())
        {
            let thumb_target = Path::new(&tp);
            if is_inside_dir(thumb_target, &staging_dir)
                && thumb_target.is_file()
                && let Err(err) = std::fs::remove_file(thumb_target)
            {
                tracing::warn!(path = %thumb_target.display(), error = %err, "failed to remove staged upload thumbnail");
            }
        }
    }
}

const AUTH_ACCOUNTS_KV_KEY: &str = "auth_accounts_v1";

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct SavedAccount {
    pub id: String,
    pub session: yt_core::AuthSession,
    #[serde(default)]
    pub studio_oauth: Option<yt_core::StudioOAuthTokens>,
    pub added_at: i64,
    pub last_used_at: i64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AccountsVault {
    pub active_id: Option<String>,
    pub accounts: Vec<SavedAccount>,
}

pub(crate) fn session_has_credentials(s: &yt_core::AuthSession) -> bool {
    s.web.is_some() || s.tv.is_some()
}

pub(crate) fn next_account_id(now_ms: i64) -> String {
    static ACCOUNT_SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let seq = ACCOUNT_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("acc_{now_ms}_{seq:08x}")
}

pub(crate) fn monotonic_now_ms(accounts: &[SavedAccount]) -> i64 {
    let wall = chrono::Utc::now().timestamp_millis();
    let max_seen = accounts
        .iter()
        .map(|a| a.last_used_at.max(a.added_at))
        .max()
        .unwrap_or(0);
    wall.max(max_seen.saturating_add(1))
}

fn non_empty_trimmed(s: Option<&str>) -> Option<&str> {
    s.map(str::trim).filter(|v| !v.is_empty())
}

fn sessions_match_same_account_impl(
    a: &yt_core::AuthSession,
    b: &yt_core::AuthSession,
) -> bool {
    if let (Some(ea), Some(eb)) = (
        non_empty_trimmed(a.account.as_ref().and_then(|acc| acc.email.as_deref())),
        non_empty_trimmed(b.account.as_ref().and_then(|acc| acc.email.as_deref())),
    ) {
        return ea.eq_ignore_ascii_case(eb);
    }
    if let (Some(ua), Some(ub)) = (
        non_empty_trimmed(a.web.as_ref().and_then(|w| w.user_session_id.as_deref())),
        non_empty_trimmed(b.web.as_ref().and_then(|w| w.user_session_id.as_deref())),
    ) {
        return ua == ub;
    }
    if let (Some(ha), Some(hb)) = (
        non_empty_trimmed(a.account.as_ref().and_then(|acc| acc.handle.as_deref())),
        non_empty_trimmed(b.account.as_ref().and_then(|acc| acc.handle.as_deref())),
    ) {
        return ha.eq_ignore_ascii_case(hb);
    }
    if let (Some(ra), Some(rb)) = (
        non_empty_trimmed(a.tv.as_ref().map(|t| t.refresh_token.as_str())),
        non_empty_trimmed(b.tv.as_ref().map(|t| t.refresh_token.as_str())),
    ) {
        return ra == rb;
    }
    false
}

pub(crate) fn merge_same_account_credentials(
    existing: &mut yt_core::AuthSession,
    existing_studio: &mut Option<yt_core::StudioOAuthTokens>,
    incoming: yt_core::AuthSession,
    incoming_studio: Option<yt_core::StudioOAuthTokens>,
) {
    if incoming.web.is_some() {
        existing.web = incoming.web;
    }
    if incoming.tv.is_some() {
        existing.tv = incoming.tv;
    }
    if let Some(mut inc_acc) = incoming.account {
        if let Some(prev_acc) = existing.account.take() {
            if inc_acc.name.trim().is_empty() {
                inc_acc.name = prev_acc.name;
            }
            inc_acc.handle = inc_acc.handle.or(prev_acc.handle);
            inc_acc.email = inc_acc.email.or(prev_acc.email);
            inc_acc.avatar = inc_acc.avatar.or(prev_acc.avatar);
        }
        existing.account = Some(inc_acc);
    }
    if !incoming.channels.is_empty() {
        existing.channels = incoming.channels;
    }
    if incoming.active_page_id.is_some() {
        existing.active_page_id = incoming.active_page_id;
    }
    if incoming_studio.is_some() {
        *existing_studio = incoming_studio;
    }
}

fn active_account_cloned(vault: &AccountsVault) -> Option<SavedAccount> {
    vault
        .active_id
        .as_deref()
        .and_then(|aid| vault.accounts.iter().find(|a| a.id == aid))
        .cloned()
}

pub(crate) fn save_auth_session_conn(conn: &Connection, session: Option<&yt_core::AuthSession>) {
    match session {
        Some(s) => {
            if let Err(err) = save_kv_json(conn, "auth_session", s) {
                tracing::warn!(error = %err, "failed to save auth session");
            }
        }
        None => {
            if let Err(err) = conn.execute("DELETE FROM kv WHERE key='auth_session'", []) {
                tracing::warn!(error = %err, "failed to clear auth session");
            }
        }
    }
}

pub(crate) fn save_studio_oauth_conn(
    conn: &Connection,
    tokens: Option<&yt_core::StudioOAuthTokens>,
) {
    match tokens {
        Some(t) => {
            if let Err(err) = save_kv_json(conn, "studio_oauth", t) {
                tracing::warn!(error = %err, "failed to save studio oauth tokens");
            }
        }
        None => {
            if let Err(err) = conn.execute("DELETE FROM kv WHERE key='studio_oauth'", []) {
                tracing::warn!(error = %err, "failed to clear studio oauth tokens");
            }
        }
    }
}

pub(crate) fn load_accounts_vault_conn(conn: &Connection) -> AccountsVault {
    let raw_present: Option<String> = conn
        .query_row(
            "SELECT value FROM kv WHERE key=?1",
            [AUTH_ACCOUNTS_KV_KEY],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten();

    if let Some(raw_json) = raw_present {
        let mut vault = serde_json::from_str::<AccountsVault>(&raw_json).unwrap_or_default();
        let mut seen_ids = HashSet::new();
        vault.accounts.retain(|acc| {
            !acc.id.trim().is_empty()
                && session_has_credentials(&acc.session)
                && seen_ids.insert(acc.id.clone())
        });
        if let Some(ref active_id) = vault.active_id
            && !vault.accounts.iter().any(|a| &a.id == active_id)
        {
            vault.active_id = None;
        }
        return vault;
    }

    let legacy_session: Option<yt_core::AuthSession> = load_kv_json(conn, "auth_session");
    let legacy_studio: Option<yt_core::StudioOAuthTokens> = load_kv_json(conn, "studio_oauth");
    if let Some(session) = legacy_session.filter(session_has_credentials) {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let id = next_account_id(now_ms);
        let vault = AccountsVault {
            active_id: Some(id.clone()),
            accounts: vec![SavedAccount {
                id,
                session,
                studio_oauth: legacy_studio,
                added_at: now_ms,
                last_used_at: now_ms,
            }],
        };
        if let Err(err) = save_kv_json(conn, AUTH_ACCOUNTS_KV_KEY, &vault) {
            tracing::warn!(error = %err, "failed to persist migrated accounts vault");
        }
        return vault;
    }

    AccountsVault::default()
}

pub(crate) fn save_accounts_vault_conn(conn: &Connection, vault: &AccountsVault) {
    if let Err(err) = save_kv_json(conn, AUTH_ACCOUNTS_KV_KEY, vault) {
        tracing::warn!(error = %err, "failed to save accounts vault");
    }
    match active_account_cloned(vault) {
        Some(active) => {
            save_auth_session_conn(conn, Some(&active.session));
            save_studio_oauth_conn(conn, active.studio_oauth.as_ref());
        }
        None => {
            save_auth_session_conn(conn, None);
            save_studio_oauth_conn(conn, None);
        }
    }
}

pub(crate) fn upsert_and_activate_in_vault(
    vault: &mut AccountsVault,
    session: yt_core::AuthSession,
    studio_oauth: Option<yt_core::StudioOAuthTokens>,
    merge_into_active: bool,
) -> String {
    let now_ms = monotonic_now_ms(&vault.accounts);
    if merge_into_active
        && let Some(active_id) = vault.active_id.as_deref()
        && let Some(pos) = vault.accounts.iter().position(|a| a.id == active_id)
    {
        let acc = &mut vault.accounts[pos];
        acc.session = session;
        if studio_oauth.is_some() {
            acc.studio_oauth = studio_oauth;
        }
        acc.last_used_at = now_ms;
        return acc.id.clone();
    }

    if let Some(pos) = vault
        .accounts
        .iter()
        .position(|a| sessions_match_same_account_impl(&a.session, &session))
    {
        let acc = &mut vault.accounts[pos];
        merge_same_account_credentials(
            &mut acc.session,
            &mut acc.studio_oauth,
            session,
            studio_oauth,
        );
        acc.last_used_at = now_ms;
        let id = acc.id.clone();
        vault.active_id = Some(id.clone());
        return id;
    }

    let id = next_account_id(now_ms);
    vault.accounts.push(SavedAccount {
        id: id.clone(),
        session,
        studio_oauth,
        added_at: now_ms,
        last_used_at: now_ms,
    });
    vault.active_id = Some(id.clone());
    id
}

pub(crate) fn upsert_subscription_tx(
    conn: &Connection,
    raw_id: &str,
    raw_name: &str,
    raw_avatar: Option<&str>,
    now: i64,
) -> bool {
    let cid = raw_id.trim();
    if cid.is_empty() {
        return false;
    }
    let next_name = raw_name.trim();
    let next_avatar = raw_avatar.map(str::trim).filter(|a| !a.is_empty());
    let existing: Option<(String, Option<String>)> = conn
        .query_row(
            "SELECT name, avatar FROM subscriptions WHERE channel_id=?1",
            [cid],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .ok()
        .flatten();

    match existing {
        None => {
            let insert_name = if next_name.is_empty() { cid } else { next_name };
            conn.execute(
                "INSERT INTO subscriptions(channel_id, name, avatar, added_at) VALUES (?1, ?2, ?3, ?4)",
                params![cid, insert_name, next_avatar, now],
            )
            .is_ok()
        }
        Some((cur_name, cur_avatar)) => {
            let better_name = (!next_name.is_empty()
                && next_name != cid
                && (cur_name.trim().is_empty() || cur_name == cid))
            .then_some(next_name);
            let better_avatar = next_avatar.filter(|_| {
                cur_avatar
                    .as_deref()
                    .is_none_or(|a| a.trim().is_empty())
            });
            if better_name.is_some() || better_avatar.is_some() {
                let _ = conn.execute(
                    "UPDATE subscriptions SET name=COALESCE(?2, name), avatar=COALESCE(?3, avatar) WHERE channel_id=?1",
                    params![cid, better_name, better_avatar],
                );
            }
            false
        }
    }
}

pub(crate) fn import_history_with_conn(
    conn: &Connection,
    v: &VideoItem,
    watched_at: i64,
    progress: f64,
    duration: f64,
) -> Result<()> {
    if v.id.trim().is_empty() {
        return Ok(());
    }
    let json = serde_json::to_string(v)?;
    conn.execute(
        "INSERT INTO history(video_id, json, watched_at, progress, duration)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(video_id) DO UPDATE SET
             json = CASE
                 WHEN excluded.watched_at >= history.watched_at AND length(excluded.json) >= length(history.json)
                 THEN excluded.json
                 ELSE history.json
             END,
             watched_at = MAX(history.watched_at, excluded.watched_at),
             progress = CASE
                 WHEN history.progress <= 0 THEN MAX(history.progress, excluded.progress)
                 ELSE history.progress
             END,
             duration = CASE
                 WHEN history.duration <= 0 THEN MAX(history.duration, excluded.duration)
                 ELSE history.duration
             END",
        params![v.id, json, watched_at, progress, duration],
    )?;
    Ok(())
}

pub(crate) fn is_inside_dir(target: &Path, base: &Path) -> bool {
    if target
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return false;
    }
    if let (Ok(canon_target), Ok(canon_base)) =
        (std::fs::canonicalize(target), std::fs::canonicalize(base))
    {
        return canon_target.starts_with(&canon_base) && canon_target != canon_base;
    }
    target.starts_with(base) && target != base
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DownloadRecord {
    pub id: String,
    pub video: VideoItem,
    pub mode: String,
    pub quality_label: String,
    pub path: String,
    pub is_hls_bundle: bool,
    pub size_bytes: u64,
    pub status: String,
    pub error: Option<String>,
    pub created_at: i64,
    #[serde(default)]
    pub subtitle_path: Option<String>,
    #[serde(default)]
    pub subtitle_lang: Option<String>,
    #[serde(default)]
    pub audio_lang: Option<String>,
}

impl Eq for DownloadRecord {}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UploadRecord {
    pub id: String,
    pub file_path: String,
    pub staged_file: bool,
    pub file_name: String,
    pub file_size: u64,
    pub mime_type: String,
    #[serde(default)]
    pub thumbnail_path: Option<String>,
    #[serde(default)]
    pub thumbnail_staged: bool,
    pub title: String,
    pub description: String,
    pub tags_json: String,
    pub category_id: String,
    pub privacy: String,
    pub made_for_kids: bool,
    #[serde(default)]
    pub publish_at: Option<String>,
    #[serde(default)]
    pub session_uri: Option<String>,
    pub uploaded_bytes: u64,
    pub status: String,
    #[serde(default)]
    pub video_id: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default)]
    pub account_id: String,
}

impl Eq for UploadRecord {}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Subscription {
    pub channel_id: String,
    pub name: String,
    pub avatar: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChannelInteractionStats {
    pub channel_id: String,
    pub watched_videos: usize,
    pub total_watch_secs: f64,
    pub last_watched_at: Option<i64>,
    pub subscribed_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SubCleanupRules {
    pub remove_banned: bool,
    pub remove_low_interaction: bool,
    pub inactive_watch_days: u32,
    pub min_watched_videos: usize,
    pub remove_inactive_uploads: bool,
    pub inactive_upload_days: u32,
}

impl Default for SubCleanupRules {
    fn default() -> Self {
        Self {
            remove_banned: true,
            remove_low_interaction: true,
            inactive_watch_days: 90,
            min_watched_videos: 1,
            remove_inactive_uploads: false,
            inactive_upload_days: 365,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CleanupMatch {
    pub is_banned: bool,
    pub is_low_interaction: bool,
    pub is_inactive_uploads: bool,
}

impl CleanupMatch {
    pub fn matches_any(&self, rules: &SubCleanupRules, is_protected: bool) -> bool {
        if is_protected {
            return false;
        }
        (rules.remove_banned && self.is_banned)
            || (rules.remove_low_interaction && self.is_low_interaction)
            || (rules.remove_inactive_uploads && self.is_inactive_uploads)
    }
}

pub fn evaluate_cleanup_reasons(
    rules: &SubCleanupRules,
    stats: &ChannelInteractionStats,
    audit: Option<&yt_core::ChannelAudit>,
    _is_protected: bool,
    now: i64,
) -> CleanupMatch {
    let is_banned = matches!(
        audit.map(|a| &a.health),
        Some(yt_core::ChannelHealth::BannedOrDeleted { .. })
    );
    let watch_window = i64::from(rules.inactive_watch_days.max(1)).saturating_mul(86_400);
    let is_low_interaction = stats.watched_videos < rules.min_watched_videos
        || stats
            .last_watched_at
            .is_some_and(|t| now.saturating_sub(t) >= watch_window);

    let upload_window = i64::from(rules.inactive_upload_days.max(1)).saturating_mul(86_400);
    let is_inactive_uploads = match audit {
        Some(a) if matches!(a.health, yt_core::ChannelHealth::Active) => {
            (a.video_count_sample == 0 && a.latest_upload_ts.is_none())
                || a.latest_upload_ts
                    .is_some_and(|t| now.saturating_sub(t) >= upload_window)
        }
        _ => false,
    };

    CleanupMatch {
        is_banned,
        is_low_interaction,
        is_inactive_uploads,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct HistoryEntry {
    pub video: VideoItem,
    pub watched_at: i64,
    pub progress: f64,
    pub duration: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LocalPlaylist {
    pub id: i64,
    pub name: String,
    pub protected: bool,
    pub count: usize,
    pub thumbnail: Option<String>,
    pub yt_id: Option<String>,
}

pub fn is_filtered(v: &VideoItem, s: &Settings) -> bool {
    s.hide_shorts && v.is_short
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    pub(crate) struct TempDir(PathBuf);

    impl TempDir {
        pub(crate) fn new(label: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "yt-store-test-{label}-{}-{n}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        pub(crate) fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    pub(crate) fn sample_video(id: &str, title: &str, short: bool) -> VideoItem {
        VideoItem {
            id: id.into(),
            title: title.into(),
            channel_name: "Channel One".into(),
            channel_id: Some("UC1".into()),
            thumbnail: format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg"),
            is_short: short,
            ..Default::default()
        }
    }

    #[test]
    fn a_bad_field_keeps_the_others() {
        let raw = serde_json::json!({
            "hide_shorts": true,
            "language": "fr",
            "sb_actions": { "sponsor": "ask" },
            "default_quality": "high",
            "not_a_setting": 1
        });
        let s = settings_from_value(raw);
        assert!(s.hide_shorts);
        assert_eq!(s.language, "fr");
        assert_eq!(s.sb_actions.get("sponsor").map(String::as_str), Some("ask"));
        assert_eq!(s.default_quality, Settings::default().default_quality);
    }

    #[test]
    fn damaged_database_is_rebuilt() {
        let dir = TempDir::new("rebuild");
        let path = dir.path().join("app.db");
        {
            let c = Connection::open(&path).unwrap();
            c.execute_batch(TABLES).unwrap();
            for i in 0..300 {
                c.execute(
                    "INSERT INTO kv VALUES (?1, ?2)",
                    params![format!("k{i}"), "x".repeat(200)],
                )
                .unwrap();
            }
            c.execute(
                "INSERT INTO subscriptions VALUES ('UC1', 'One', NULL, 1)",
                [],
            )
            .unwrap();
        }
        {
            use std::io::{Seek, SeekFrom, Write};
            let mut f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
            f.seek(SeekFrom::Start(4096 * 6)).unwrap();
            f.write_all(&[0xAB; 64]).unwrap();
        }
        let store = Store::open(dir.path().to_path_buf()).unwrap();
        let ok: String = store
            .db
            .lock()
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ok, "ok");
        let n: i64 = store
            .db
            .lock()
            .query_row("SELECT COUNT(*) FROM kv", [], |r| r.get(0))
            .unwrap();
        assert!(n > 100, "kept {n} rows");
        assert!(store.is_subscribed("UC1"));
        let damaged = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(std::result::Result::ok)
            .any(|e| e.file_name().to_string_lossy().contains("damaged"));
        assert!(damaged, "the damaged file is kept");
    }

    #[test]
    fn store_crud_roundtrip() {
        let dir = TempDir::new("crud");
        let store = Store::open(dir.path().to_path_buf()).unwrap();
        assert_eq!(store.data_dir(), dir.path());

        let updated = store
            .update_settings(|s| {
                s.hide_shorts = true;
                s.language = "vi".into();
                s.proxy = "http://127.0.0.1:8080".into();
            })
            .unwrap();
        assert!(updated.hide_shorts);
        let cfg = settings_to_client_config(&updated);
        assert_eq!(cfg.language, "vi");
        assert_eq!(cfg.proxy_url.as_deref(), Some("http://127.0.0.1:8080"));
        let prefs = settings_to_format_prefs(&updated);
        assert_eq!(prefs.max_height, 1080);
        assert_eq!(prefs.ui_language, "vi");

        store.kv_set("custom", "value");
        assert_eq!(store.kv_get("custom").as_deref(), Some("value"));
        store.set_rating("v1", 1);
        assert_eq!(store.rating("v1"), 1);

        store.subscribe("UC1", "Channel One", Some("https://example.com/a.jpg"));
        assert!(store.is_subscribed("UC1"));
        let subs = store.subscriptions();
        assert_eq!(subs.len(), 1);
        assert_eq!(subs[0].name, "Channel One");
        let v1 = sample_video("v1", "Rust Basics", false);
        let v2 = sample_video("v2", "Quick Short", true);
        assert!(!is_filtered(&v1, &updated));
        assert!(is_filtered(&v2, &updated));
        store.feed_cache_put("UC1", std::slice::from_ref(&v1));
        assert!(store.feed_cache_get("UC1").is_some());

        store.history_add(&v1);
        store.history_progress("v1", 42.5, 120.0);
        let hist = store.history_list("rust", 10);
        assert_eq!(hist.len(), 1);
        assert_eq!(hist[0].progress, 42.5);
        assert_eq!(hist[0].duration, 120.0);
        assert_eq!(store.progress_map().get("v1"), Some(&(42.5, 120.0)));
        store.history_remove("v1");
        assert!(store.history_list("", 10).is_empty());
        store.history_add(&v1);
        store.history_clear();
        assert!(store.history_list("", 10).is_empty());

        let pls = store.playlists();
        assert_eq!(pls.len(), 2);
        assert!(pls[0].protected);
        assert!(pls[1].protected);
        let pid = store.playlist_create("Study");
        assert!(pid > 0);
        store.playlist_rename(pid, "Rust Talks");
        store.playlist_add(pid, &v1);
        store.playlist_add(pid, &v2);
        assert!(store.playlist_contains(pid, "v1"));
        store.playlist_move(pid, "v1", 1);
        let items = store.playlist_items(pid);
        assert_eq!(
            items.iter().map(|v| v.id.as_str()).collect::<Vec<_>>(),
            vec!["v2", "v1"]
        );
        store.playlist_remove(pid, "v2");
        assert!(!store.playlist_contains(pid, "v2"));
        store.playlist_delete(pid);
        store.playlist_delete(pls[0].id);
        assert_eq!(store.playlists().len(), 2);

        let remote_pl = PlaylistItem {
            id: "PL1".into(),
            title: "Saved".into(),
            ..Default::default()
        };
        store.save_playlist(&remote_pl, true);
        assert!(store.is_playlist_saved("PL1"));
        assert_eq!(store.saved_playlists().len(), 1);
        store.save_playlist(&remote_pl, false);
        assert!(!store.is_playlist_saved("PL1"));

        store.search_history_add("rust async");
        store.search_history_add("rusqlite wal");
        assert_eq!(store.search_history("rus", 10).len(), 2);
        store.search_history_remove("rust async");
        assert_eq!(store.search_history("", 10), vec!["rusqlite wal".to_string()]);
        store.search_history_clear();
        assert!(store.search_history("", 10).is_empty());

        store.unsubscribe("UC1");
        assert!(!store.is_subscribed("UC1"));
        assert!(store.feed_cache_get("UC1").is_none());

        drop(store);
        let reopened = Store::open(dir.path().to_path_buf()).unwrap();
        assert!(reopened.settings_snapshot().hide_shorts);
        assert_eq!(reopened.rating("v1"), 1);
    }

    #[test]
    fn settings_new_defaults_and_auth_session_db_only() {
        let dir = TempDir::new("auth_sync");
        let store = Store::open(dir.path().to_path_buf()).unwrap();
        let snap = store.settings_snapshot();
        assert!(!snap.shorts_autoadvance);
        assert!(!snap.theater_mode);
        assert!(store.auth_session_load().is_none());

        let mut cookies = std::collections::BTreeMap::new();
        cookies.insert("SAPISID".into(), "secret_sapisid_value".into());
        let session = yt_core::AuthSession {
            tv: Some(yt_core::TvOAuthTokens {
                access_token: "access_secret".into(),
                refresh_token: "refresh_secret".into(),
                expires_at: 9_999_999_999,
            }),
            web: Some(yt_core::WebCookieSession {
                cookies,
                user_session_id: Some("uid_1".into()),
                channel_syncid: None,
                session_index: 0,
            }),
            ..Default::default()
        };
        store.auth_session_save(Some(&session));
        assert_eq!(store.auth_session_load(), Some(session));

        let settings_file = std::fs::read_to_string(dir.path().join("settings.json")).unwrap();
        assert!(!settings_file.contains("refresh_secret"));
        assert!(!settings_file.contains("secret_sapisid_value"));
        assert!(!settings_file.contains("auth_session"));

        store.auth_session_save(None);
        assert!(store.auth_session_load().is_none());
    }

    #[test]
    fn playlist_yt_id_and_remote_merges() {
        let dir = TempDir::new("merges");
        let store = Store::open(dir.path().to_path_buf()).unwrap();

        let pid = store.playlist_create("Synced");
        assert_eq!(store.playlist_by_yt_id("PLyt1"), None);
        store.playlist_set_yt_id(pid, Some("PLyt1"));
        assert_eq!(store.playlist_by_yt_id("PLyt1"), Some(pid));
        let pls = store.playlists();
        let synced = pls.iter().find(|p| p.id == pid).unwrap();
        assert_eq!(synced.yt_id.as_deref(), Some("PLyt1"));
        store.playlist_set_yt_id(pid, None);
        assert_eq!(store.playlist_by_yt_id("PLyt1"), None);

        store.subscribe("UC1", "UC1", None);
        let added_subs = store.merge_remote_subscriptions(&[
            yt_core::ChannelItem {
                id: "UC1".into(),
                name: "Better Name".into(),
                avatar: Some("https://example.com/1.png".into()),
                ..Default::default()
            },
            yt_core::ChannelItem {
                id: "UC2".into(),
                name: "Channel Two".into(),
                avatar: None,
                ..Default::default()
            },
        ]);
        assert_eq!(added_subs, 1);
        let subs = store.subscriptions();
        let uc1 = subs.iter().find(|s| s.channel_id == "UC1").unwrap();
        assert_eq!(uc1.name, "Better Name");
        assert_eq!(uc1.avatar.as_deref(), Some("https://example.com/1.png"));

        let v1 = sample_video("v1", "Local Watched", false);
        let v2 = sample_video("v2", "Remote Only", false);
        store.history_add(&v1);
        store.history_progress("v1", 75.0, 200.0);
        let added_hist = store.merge_remote_history(&[v1.clone(), v2.clone()]);
        assert_eq!(added_hist, 1);
        assert_eq!(store.progress_map().get("v1"), Some(&(75.0, 200.0)));
        assert_eq!(store.progress_map().get("v2"), Some(&(0.0, 0.0)));

        store.import_history_entry(&v1, 100, 120.0, 200.0);
        assert_eq!(store.progress_map().get("v1"), Some(&(75.0, 200.0)));

        let v3 = sample_video("v3", "Zero Progress", false);
        store.import_history_entry(&v3, 500, 0.0, 100.0);
        store.import_history_entry(&v3, 600, 40.0, 100.0);
        let h3 = store.history_list("", 10).into_iter().find(|h| h.video.id == "v3").unwrap();
        assert_eq!(h3.watched_at, 600);
        assert_eq!(h3.progress, 40.0);

        store.search_history_add("local query");
        let added_q = store.merge_remote_search_history(&[
            "local query".into(),
            "remote query 1".into(),
            "remote query 2".into(),
            "  ".into(),
        ]);
        assert_eq!(added_q, 2);
        assert_eq!(store.search_history("", 10).len(), 3);
    }

    #[test]
    fn normalize_settings_preserves_full_ladder_and_auto() {
        for q in [0u32, 144, 240, 360, 480, 720, 1080, 1440, 2160, 4320] {
            let mut s = Settings {
                default_quality: q,
                ..Settings::default()
            };
            normalize_settings(&mut s);
            assert_eq!(s.default_quality, q, "expected {q} to be preserved");
        }

        let mut low = Settings {
            default_quality: 50,
            ..Settings::default()
        };
        normalize_settings(&mut low);
        assert_eq!(low.default_quality, 144);

        let mut mid = Settings {
            default_quality: 500,
            ..Settings::default()
        };
        normalize_settings(&mut mid);
        assert_eq!(mid.default_quality, 480);

        let mut high = Settings {
            default_quality: 9999,
            ..Settings::default()
        };
        normalize_settings(&mut high);
        assert_eq!(high.default_quality, 4320);
    }

    #[test]
    fn update_settings_normalizes_before_persisting() {
        let dir = TempDir::new("norm_persist");
        let store = Store::open(dir.path().to_path_buf()).unwrap();

        let s1 = store
            .update_settings(|s| {
                s.default_quality = 360;
            })
            .unwrap();
        assert_eq!(s1.default_quality, 360);

        let s2 = store
            .update_settings(|s| {
                s.default_quality = 500;
                s.volume = 150.0;
                s.default_speed = -2.0;
            })
            .unwrap();
        assert_eq!(s2.default_quality, 480);
        assert_eq!(s2.volume, 100.0);
        assert_eq!(s2.default_speed, 1.0);

        drop(store);
        let reopened = Store::open(dir.path().to_path_buf()).unwrap();
        let snap = reopened.settings_snapshot();
        assert_eq!(snap.default_quality, 480);
        assert_eq!(snap.volume, 100.0);
        assert_eq!(snap.default_speed, 1.0);
    }

    #[test]
    fn clear_caches_clears_feed_and_recommend_cache() {
        let dir = TempDir::new("clear_caches");
        let store = Store::open(dir.path().to_path_buf()).unwrap();

        let v = sample_video("vid1", "Cached", false);
        store.feed_cache_put("UC1", std::slice::from_ref(&v));
        assert!(store.feed_cache_get("UC1").is_some());

        *store.recommend_cache.lock() = Some((vec![Item::Video(v)], Instant::now(), 42));
        store.kv_set("recommend_cache", "stale");
        store.kv_set("recommend:home", "stale");
        store.set_rating("vid1", 1);

        store.clear_caches();

        assert!(store.feed_cache_get("UC1").is_none());
        assert!(store.recommend_cache.lock().is_none());
        assert!(store.kv_get("recommend_cache").is_none());
        assert!(store.kv_get("recommend:home").is_none());
        assert_eq!(store.rating("vid1"), 1);
    }

    #[test]
    fn export_to_file_writes_bytes_and_sanitizes_traversal() {
        let dir = TempDir::new("export_file");
        let store = Store::open(dir.path().to_path_buf()).unwrap();
        assert_eq!(store.downloads_dir(), dir.path().join("downloads"));

        let base_name = format!("yt-store-test-export-{}.txt", std::process::id());
        let traversal = format!("../../{base_name}");
        let path1 = store.export_to_file(&traversal, b"first-bytes").unwrap();
        assert_eq!(path1.parent(), Some(store.exports_dir().as_path()));
        assert_eq!(
            path1.file_name().and_then(|n| n.to_str()),
            Some(base_name.as_str())
        );
        assert_eq!(std::fs::read(&path1).unwrap(), b"first-bytes");

        let path2 = store.export_to_file(&base_name, b"second-bytes").unwrap();
        assert_ne!(path1, path2);
        assert_eq!(std::fs::read(&path1).unwrap(), b"first-bytes");
        assert_eq!(std::fs::read(&path2).unwrap(), b"second-bytes");

        let _ = std::fs::remove_file(&path1);
        let _ = std::fs::remove_file(&path2);
    }

    #[test]
    fn normalize_settings_clamps_new_fields_and_generates_sb_user_id() {
        let mut s = Settings {
            ui_language: "fr".into(),
            ui_scale: 50,
            caption_font_size: 10,
            caption_bg_opacity: 250,
            window_width: 200,
            window_height: 9999,
            sb_user_id: "   ".into(),
            ..Settings::default()
        };
        normalize_settings(&mut s);
        assert_eq!(s.ui_language, "en");
        assert_eq!(s.ui_scale, 75);
        assert_eq!(s.caption_font_size, 75);
        assert_eq!(s.caption_bg_opacity, 100);
        assert_eq!(s.window_width, 640);
        assert_eq!(s.window_height, 4320);
        assert_eq!(s.sb_user_id.len(), 36);
        assert!(s.sb_user_id.chars().all(|c| c.is_ascii_alphanumeric()));

        let mut s_auto = Settings::default();
        normalize_settings(&mut s_auto);
        assert_eq!(s_auto.ui_scale, 0);

        let mut s_vi = Settings {
            ui_language: "vi".into(),
            ui_scale: 250,
            caption_font_size: 999,
            caption_bg_opacity: 50,
            window_width: 99999,
            window_height: 100,
            sb_user_id: "custom-existing-id".into(),
            ..Settings::default()
        };
        normalize_settings(&mut s_vi);
        assert_eq!(s_vi.ui_language, "vi");
        assert_eq!(s_vi.ui_scale, 150);
        assert_eq!(s_vi.caption_font_size, 200);
        assert_eq!(s_vi.caption_bg_opacity, 50);
        assert_eq!(s_vi.window_width, 7680);
        assert_eq!(s_vi.window_height, 480);
        assert_eq!(s_vi.sb_user_id, "custom-existing-id");
    }

    #[test]
    fn downloads_table_migrates_subtitle_columns_and_removes_subtitle_file() {
        let dir = TempDir::new("dl_sub_migration");
        let db_path = dir.path().join("app.db");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE downloads (id TEXT PRIMARY KEY, video_json TEXT NOT NULL, mode TEXT NOT NULL, quality_label TEXT NOT NULL, path TEXT NOT NULL, is_hls_bundle INTEGER NOT NULL DEFAULT 0, size_bytes INTEGER NOT NULL DEFAULT 0, status TEXT NOT NULL, error TEXT, created_at INTEGER NOT NULL);",
            )
            .unwrap();
        }
        let store = Store::open(dir.path().to_path_buf()).unwrap();
        let dl_dir = store.downloads_dir();
        std::fs::create_dir_all(&dl_dir).unwrap();
        let video_file = dl_dir.join("v.mp4");
        let sub_file = dl_dir.join("vid1_en.vtt");
        std::fs::write(&video_file, b"mp4").unwrap();
        std::fs::write(&sub_file, b"WEBVTT\n\n").unwrap();

        let rec = DownloadRecord {
            id: "vid1:1080p".into(),
            video: sample_video("vid1", "Sub Video", false),
            mode: "video".into(),
            quality_label: "1080p".into(),
            path: video_file.to_string_lossy().into_owned(),
            is_hls_bundle: false,
            size_bytes: 3,
            status: "completed".into(),
            error: None,
            created_at: 123,
            subtitle_path: Some(sub_file.to_string_lossy().into_owned()),
            subtitle_lang: Some("en".into()),
            audio_lang: Some("ja".into()),
        };
        store.download_upsert(&rec);
        let loaded = store.downloads_list();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].subtitle_path.as_deref(), rec.subtitle_path.as_deref());
        assert_eq!(loaded[0].subtitle_lang.as_deref(), Some("en"));
        assert_eq!(loaded[0].audio_lang.as_deref(), Some("ja"));

        store.download_remove("vid1:1080p");
        assert!(!video_file.exists());
        assert!(!sub_file.exists());
    }

    #[test]
    fn channel_interaction_stats_aggregates_by_id_and_name_fallback() {
        let dir = TempDir::new("chan_stats");
        let store = Store::open(dir.path().to_path_buf()).unwrap();
        store.subscribe("UC_A", "Alpha Channel", None);
        store.subscribe("UC_B", "Beta Channel", None);
        store.subscribe("UC_C", "Gamma Channel", None);

        let mut v1 = sample_video("v1", "A1", false);
        v1.channel_id = Some("UC_A".into());
        v1.channel_name = "Other Name".into();
        let mut v2 = sample_video("v2", "A2", false);
        v2.channel_id = Some("UC_A".into());
        let mut v3 = sample_video("v3", "B1", false);
        v3.channel_id = None;
        v3.channel_name = "beta channel".into();

        store.import_history_entry(&v1, 1000, 120.0, 300.0);
        store.import_history_entry(&v2, 2000, 80.0, 300.0);
        store.import_history_entry(&v3, 1500, 45.0, 100.0);

        assert_eq!(store.history_count(), 3);
        let stats = store.channel_interaction_stats();
        let a = stats.get("UC_A").unwrap();
        assert_eq!(a.watched_videos, 2);
        assert_eq!(a.total_watch_secs, 200.0);
        assert_eq!(a.last_watched_at, Some(2000));

        let b = stats.get("UC_B").unwrap();
        assert_eq!(b.watched_videos, 1);
        assert_eq!(b.total_watch_secs, 45.0);
        assert_eq!(b.last_watched_at, Some(1500));

        let c = stats.get("UC_C").unwrap();
        assert_eq!(c.watched_videos, 0);
        assert_eq!(c.last_watched_at, None);
    }

    #[test]
    fn subscription_whitelist_and_cleanup_rules_roundtrip() {
        let dir = TempDir::new("sub_mgr_prefs");
        let store = Store::open(dir.path().to_path_buf()).unwrap();

        assert!(store.subscription_whitelist().is_empty());
        store.set_subscription_whitelisted("UC_KEEP", true);
        store.set_subscription_whitelisted("UC_TMP", true);
        store.set_subscription_whitelisted("UC_TMP", false);
        let wl = store.subscription_whitelist();
        assert!(wl.contains("UC_KEEP"));
        assert!(!wl.contains("UC_TMP"));

        let def = store.sub_cleanup_rules();
        assert!(def.remove_banned);
        assert!(def.remove_low_interaction);
        assert_eq!(def.inactive_watch_days, 90);
        assert!(!def.remove_inactive_uploads);

        let custom = SubCleanupRules {
            remove_banned: false,
            remove_low_interaction: true,
            inactive_watch_days: 180,
            min_watched_videos: 2,
            remove_inactive_uploads: true,
            inactive_upload_days: 730,
        };
        store.save_sub_cleanup_rules(&custom);
        assert_eq!(store.sub_cleanup_rules(), custom);
    }

    #[test]
    fn evaluate_cleanup_reasons_respects_protection_and_thresholds() {
        let now = 2_000_000_000i64;
        let rules = SubCleanupRules {
            remove_banned: true,
            remove_low_interaction: true,
            inactive_watch_days: 90,
            min_watched_videos: 1,
            remove_inactive_uploads: true,
            inactive_upload_days: 365,
        };

        let active_recent_stats = ChannelInteractionStats {
            channel_id: "UC1".into(),
            watched_videos: 3,
            total_watch_secs: 500.0,
            last_watched_at: Some(now - 5 * 86_400),
            subscribed_at: now - 100 * 86_400,
        };
        let stale_watch_stats = ChannelInteractionStats {
            channel_id: "UC2".into(),
            watched_videos: 4,
            total_watch_secs: 800.0,
            last_watched_at: Some(now - 95 * 86_400),
            subscribed_at: now - 200 * 86_400,
        };
        let zero_watch_stats = ChannelInteractionStats {
            channel_id: "UC3".into(),
            watched_videos: 0,
            total_watch_secs: 0.0,
            last_watched_at: None,
            subscribed_at: now - 10 * 86_400,
        };

        let banned_audit = yt_core::ChannelAudit {
            channel_id: "UC1".into(),
            health: yt_core::ChannelHealth::BannedOrDeleted {
                reason: "Terminated".into(),
            },
            ..Default::default()
        };
        let failed_audit = yt_core::ChannelAudit {
            channel_id: "UC2".into(),
            health: yt_core::ChannelHealth::CheckFailed {
                reason: "Timeout".into(),
            },
            ..Default::default()
        };
        let stale_upload_audit = yt_core::ChannelAudit {
            channel_id: "UC2".into(),
            health: yt_core::ChannelHealth::Active,
            latest_upload_ts: Some(now - 400 * 86_400),
            video_count_sample: 10,
            ..Default::default()
        };

        let m_banned = evaluate_cleanup_reasons(&rules, &active_recent_stats, Some(&banned_audit), false, now);
        assert!(m_banned.is_banned);
        assert!(!m_banned.is_low_interaction);
        assert!(m_banned.matches_any(&rules, false));
        assert!(!m_banned.matches_any(&rules, true));

        let m_failed = evaluate_cleanup_reasons(&rules, &active_recent_stats, Some(&failed_audit), false, now);
        assert!(!m_failed.is_banned);
        assert!(!m_failed.is_inactive_uploads);
        assert!(!m_failed.matches_any(&rules, false));

        let m_stale = evaluate_cleanup_reasons(&rules, &stale_watch_stats, Some(&stale_upload_audit), false, now);
        assert!(m_stale.is_low_interaction);
        assert!(m_stale.is_inactive_uploads);
        assert!(m_stale.matches_any(&rules, false));

        let m_zero = evaluate_cleanup_reasons(&rules, &zero_watch_stats, None, false, now);
        assert!(m_zero.is_low_interaction);
        assert!(!m_zero.is_inactive_uploads);
        assert!(m_zero.matches_any(&rules, false));
    }

    #[test]
    fn reconcile_subscriptions_ratings_bulk_and_remote_resume_seeding() {
        let dir = TempDir::new("phase1_store");
        let store = Store::open(dir.path().to_path_buf()).unwrap();

        // Empty remote slice must not wipe local subscriptions
        store.subscribe("UC_LOCAL_ONLY", "Local Only", None);
        assert_eq!(store.reconcile_remote_subscriptions(&[]), (0, 0));
        assert!(store.is_subscribed("UC_LOCAL_ONLY"));

        // Reconcile adds UC_NEW, keeps & upgrades UC_KEEP, removes UC_LOCAL_ONLY
        store.subscribe("UC_KEEP", "UC_KEEP", None);
        let (added, removed) = store.reconcile_remote_subscriptions(&[
            yt_core::ChannelItem {
                id: "UC_KEEP".into(),
                name: "Kept Channel".into(),
                avatar: Some("https://example.com/kept.png".into()),
                ..Default::default()
            },
            yt_core::ChannelItem {
                id: "UC_NEW".into(),
                name: "New Channel".into(),
                avatar: None,
                ..Default::default()
            },
        ]);
        assert_eq!(added, 1);
        assert_eq!(removed, 1);
        assert!(!store.is_subscribed("UC_LOCAL_ONLY"));
        assert!(store.is_subscribed("UC_NEW"));
        let kept = store
            .subscriptions()
            .into_iter()
            .find(|s| s.channel_id == "UC_KEEP")
            .unwrap();
        assert_eq!(kept.name, "Kept Channel");

        // Bulk ratings & search history entries
        let mut ratings = BTreeMap::new();
        ratings.insert("vidA".into(), 1);
        ratings.insert("vidB".into(), -1);
        store.set_ratings_bulk(&ratings);
        assert_eq!(store.rating("vidA"), 1);
        assert_eq!(store.rating("vidB"), -1);
        assert_eq!(store.all_ratings(), ratings);

        store.search_history_add("first query");
        store.search_history_add("second query");
        let entries = store.search_history_entries();
        assert_eq!(entries.len(), 2);

        // Remote resume seeding: inserts new with seeded progress, updates 0-progress existing, ignores existing > 0 and out-of-range
        let mut v_seed = sample_video("seed1", "Seeded", false);
        v_seed.duration_secs = Some(200);
        v_seed.watched_percent = Some(50);

        let mut v_zero = sample_video("zero1", "Zero Existing", false);
        v_zero.duration_secs = Some(100);
        store.import_history_entry(&v_zero, 500, 0.0, 100.0);
        v_zero.watched_percent = Some(40);

        let mut v_has_prog = sample_video("keep1", "Has Progress", false);
        v_has_prog.duration_secs = Some(100);
        store.import_history_entry(&v_has_prog, 500, 80.0, 100.0);
        v_has_prog.watched_percent = Some(25);

        let mut v_too_short = sample_video("short1", "Too Short", false);
        v_too_short.duration_secs = Some(10);
        v_too_short.watched_percent = Some(50);

        let mut v_over_95 = sample_video("done1", "Almost Done", false);
        v_over_95.duration_secs = Some(200);
        v_over_95.watched_percent = Some(98);

        let inserted = store.merge_remote_history(&[
            v_seed,
            v_zero,
            v_has_prog,
            v_too_short,
            v_over_95,
        ]);
        assert_eq!(inserted, 3);
        let pmap = store.progress_map();
        assert_eq!(pmap.get("seed1"), Some(&(100.0, 200.0)));
        assert_eq!(pmap.get("zero1"), Some(&(40.0, 100.0)));
        assert_eq!(pmap.get("keep1"), Some(&(80.0, 100.0)));
        assert_eq!(pmap.get("short1"), Some(&(0.0, 10.0)));
        assert_eq!(pmap.get("done1"), Some(&(0.0, 200.0)));
    }

    #[test]
    fn studio_oauth_db_only_and_excluded_from_settings_and_portability_backup() {
        let dir = TempDir::new("studio_oauth_db");
        let store = Store::open(dir.path().to_path_buf()).unwrap();
        assert!(store.studio_oauth_load().is_none());

        let tokens = yt_core::StudioOAuthTokens {
            client_id: "client_id_public".into(),
            client_secret: "STUDIO_SECRET_CLIENT".into(),
            access_token: "STUDIO_SECRET_ACCESS".into(),
            refresh_token: "STUDIO_SECRET_REFRESH".into(),
            expires_at: 9_999_999_999,
            channel_id: Some("UC_STUDIO".into()),
            channel_title: Some("Studio Channel".into()),
            uploads_playlist_id: Some("UU_STUDIO".into()),
        };
        store.studio_oauth_save(Some(&tokens));
        assert_eq!(store.studio_oauth_load(), Some(tokens));

        let settings_file = std::fs::read_to_string(dir.path().join("settings.json")).unwrap();
        assert!(!settings_file.contains("STUDIO_SECRET_CLIENT"));
        assert!(!settings_file.contains("STUDIO_SECRET_ACCESS"));
        assert!(!settings_file.contains("STUDIO_SECRET_REFRESH"));
        assert!(!settings_file.contains("studio_oauth"));

        let backup = crate::portability::export_backup_json(&store).unwrap();
        assert!(!backup.contains("STUDIO_SECRET_CLIENT"));
        assert!(!backup.contains("STUDIO_SECRET_ACCESS"));
        assert!(!backup.contains("STUDIO_SECRET_REFRESH"));
        assert!(!backup.contains("studio_oauth"));

        drop(store);
        let reopened = Store::open(dir.path().to_path_buf()).unwrap();
        assert!(reopened.studio_oauth_load().is_some());

        reopened.studio_oauth_save(None);
        assert!(reopened.studio_oauth_load().is_none());
    }

    #[test]
    fn uploads_crud_and_remove_staged_safety() {
        let dir = TempDir::new("uploads_crud");
        let store = Store::open(dir.path().to_path_buf()).unwrap();
        let staging = store.upload_staging_dir();
        std::fs::create_dir_all(&staging).unwrap();

        let desktop = dir.path().join("desktop");
        std::fs::create_dir_all(&desktop).unwrap();
        let desktop_video = desktop.join("my_original.mp4");
        let desktop_thumb = desktop.join("my_thumb.png");
        std::fs::write(&desktop_video, b"original-video").unwrap();
        std::fs::write(&desktop_thumb, b"original-thumb").unwrap();

        let staged_video = staging.join("staged_up1.mp4");
        let staged_thumb = staging.join("staged_up1.jpg");
        std::fs::write(&staged_video, b"staged-video").unwrap();
        std::fs::write(&staged_thumb, b"staged-thumb").unwrap();

        let rec_non_staged = UploadRecord {
            id: "up_desktop".into(),
            file_path: desktop_video.to_string_lossy().into_owned(),
            staged_file: false,
            file_name: "my_original.mp4".into(),
            file_size: 14,
            mime_type: "video/mp4".into(),
            thumbnail_path: Some(desktop_thumb.to_string_lossy().into_owned()),
            thumbnail_staged: false,
            title: "Desktop Video".into(),
            description: "Kept safe".into(),
            tags_json: r#"["tag1"]"#.into(),
            category_id: "22".into(),
            privacy: "private".into(),
            made_for_kids: false,
            publish_at: None,
            session_uri: None,
            uploaded_bytes: 0,
            status: "queued".into(),
            video_id: None,
            error: None,
            created_at: 100,
            updated_at: 100,
            account_id: String::new(),
        };
        let mut rec_staged = UploadRecord {
            id: "up_staged".into(),
            file_path: staged_video.to_string_lossy().into_owned(),
            staged_file: true,
            file_name: "staged_up1.mp4".into(),
            file_size: 12,
            mime_type: "video/mp4".into(),
            thumbnail_path: Some(staged_thumb.to_string_lossy().into_owned()),
            thumbnail_staged: true,
            title: "Staged Video".into(),
            description: "Staged copy".into(),
            tags_json: "[]".into(),
            category_id: "24".into(),
            privacy: "unlisted".into(),
            made_for_kids: true,
            publish_at: Some("2027-02-01T12:00:00Z".into()),
            session_uri: Some("https://upload.example/1".into()),
            uploaded_bytes: 6,
            status: "uploading".into(),
            video_id: None,
            error: None,
            created_at: 200,
            updated_at: 205,
            account_id: "acc_1".into(),
        };
        let rec_spoofed_staged = UploadRecord {
            id: "up_spoofed".into(),
            file_path: desktop_video.to_string_lossy().into_owned(),
            staged_file: true,
            file_name: "my_original.mp4".into(),
            file_size: 14,
            mime_type: "video/mp4".into(),
            thumbnail_path: Some(
                staging
                    .join("..")
                    .join("desktop")
                    .join("my_thumb.png")
                    .to_string_lossy()
                    .into_owned(),
            ),
            thumbnail_staged: true,
            title: "External Path".into(),
            description: String::new(),
            tags_json: "[]".into(),
            category_id: "22".into(),
            privacy: "private".into(),
            made_for_kids: false,
            publish_at: None,
            session_uri: None,
            uploaded_bytes: 0,
            status: "failed".into(),
            video_id: None,
            error: Some("err".into()),
            created_at: 50,
            updated_at: 50,
            account_id: String::new(),
        };

        store.upload_upsert(&rec_non_staged);
        store.upload_upsert(&rec_staged);
        store.upload_upsert(&rec_spoofed_staged);

        let listed = store.uploads_list();
        assert_eq!(listed.len(), 3);
        assert_eq!(listed[0].id, "up_staged");
        assert_eq!(listed[1].id, "up_desktop");
        assert_eq!(listed[2].id, "up_spoofed");
        assert_eq!(listed[0], rec_staged);
        assert_eq!(listed[1], rec_non_staged);

        rec_staged.status = "completed".into();
        rec_staged.video_id = Some("vid_xyz".into());
        rec_staged.uploaded_bytes = 12;
        rec_staged.updated_at = 210;
        store.upload_upsert(&rec_staged);
        let updated = store
            .uploads_list()
            .into_iter()
            .find(|r| r.id == "up_staged")
            .unwrap();
        assert_eq!(updated.status, "completed");
        assert_eq!(updated.video_id.as_deref(), Some("vid_xyz"));

        store.upload_remove("up_desktop");
        assert!(desktop_video.exists());
        assert!(desktop_thumb.exists());

        store.upload_remove("up_spoofed");
        assert!(desktop_video.exists());
        assert!(desktop_thumb.exists());

        store.upload_remove("up_staged");
        assert!(!staged_video.exists());
        assert!(!staged_thumb.exists());
        assert!(store.uploads_list().is_empty());
    }

    #[test]
    fn uploads_table_migrates_thumbnail_staged_column() {
        let dir = TempDir::new("uploads_migrate");
        let db_path = dir.path().join("app.db");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE uploads (
                    id TEXT PRIMARY KEY,
                    file_path TEXT NOT NULL,
                    staged_file INTEGER NOT NULL DEFAULT 0,
                    file_name TEXT NOT NULL,
                    file_size INTEGER NOT NULL DEFAULT 0,
                    mime_type TEXT NOT NULL,
                    thumbnail_path TEXT,
                    title TEXT NOT NULL,
                    description TEXT NOT NULL,
                    tags_json TEXT NOT NULL,
                    category_id TEXT NOT NULL,
                    privacy TEXT NOT NULL,
                    made_for_kids INTEGER NOT NULL DEFAULT 0,
                    publish_at TEXT,
                    session_uri TEXT,
                    uploaded_bytes INTEGER NOT NULL DEFAULT 0,
                    status TEXT NOT NULL,
                    video_id TEXT,
                    error TEXT,
                    created_at INTEGER NOT NULL,
                    updated_at INTEGER NOT NULL
                );
                INSERT INTO uploads(
                    id, file_path, staged_file, file_name, file_size, mime_type,
                    thumbnail_path, title, description, tags_json, category_id,
                    privacy, made_for_kids, publish_at, session_uri, uploaded_bytes,
                    status, video_id, error, created_at, updated_at
                ) VALUES (
                    'legacy1', 'C:/video.mp4', 0, 'video.mp4', 100, 'video/mp4',
                    NULL, 'Legacy', '', '[]', '22', 'private', 0, NULL, NULL, 0,
                    'paused', NULL, NULL, 10, 10
                );",
            )
            .unwrap();
        }
        let store = Store::open(dir.path().to_path_buf()).unwrap();
        let rows = store.uploads_list();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "legacy1");
        assert!(!rows[0].thumbnail_staged);
        assert!(rows[0].account_id.is_empty());
    }

    #[test]
    fn cloud_playlist_upsert_sync_items_delete_and_saved_merge() {
        let dir = TempDir::new("cloud_pl_sync");
        let store = Store::open(dir.path().to_path_buf()).unwrap();

        let local_unlinked = store.playlist_create("Nhac Chill");
        assert_eq!(
            store.playlist_find_by_name_unlinked("  nhac chill "),
            Some(local_unlinked)
        );

        let (linked_id, created_first) = store.playlist_upsert_remote("PL_CHILL_1", "Nhac Chill");
        assert!(!created_first);
        assert_eq!(linked_id, local_unlinked);
        assert_eq!(store.playlist_by_yt_id("PL_CHILL_1"), Some(local_unlinked));
        assert_eq!(store.playlist_find_by_name_unlinked("Nhac Chill"), None);

        let (renamed_id, created_rename) =
            store.playlist_upsert_remote("PL_CHILL_1", "Nhac Chill Renamed");
        assert!(!created_rename);
        assert_eq!(renamed_id, local_unlinked);
        assert!(
            store
                .playlists()
                .iter()
                .any(|p| p.id == local_unlinked && p.name == "Nhac Chill Renamed")
        );

        let (fresh_id, created_fresh) = store.playlist_upsert_remote("PL_NEW_2", "Workout");
        assert!(created_fresh);
        assert_ne!(fresh_id, local_unlinked);

        let v1 = VideoItem {
            id: "dQw4w9WgXcQ".into(),
            title: "Track 1".into(),
            ..Default::default()
        };
        let v2 = VideoItem {
            id: "jNQXAC9IVRw".into(),
            title: "Track 2".into(),
            ..Default::default()
        };
        assert_eq!(
            store.playlist_sync_items(fresh_id, &[v1.clone(), v1.clone(), v2.clone()]),
            2
        );
        let items = store.playlist_items(fresh_id);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].id, "dQw4w9WgXcQ");
        assert_eq!(items[1].id, "jNQXAC9IVRw");

        let added_saved = store.merge_remote_saved_playlists(&[
            PlaylistItem {
                id: "WL".into(),
                title: "Watch Later".into(),
                ..Default::default()
            },
            PlaylistItem {
                id: "OLAK5uy_123".into(),
                title: "Saved Album".into(),
                ..Default::default()
            },
        ]);
        assert_eq!(added_saved, 1);
        assert!(store.is_playlist_saved("OLAK5uy_123"));
        assert!(!store.is_playlist_saved("WL"));

        store.playlist_delete_by_yt_id("PL_NEW_2");
        assert_eq!(store.playlist_by_yt_id("PL_NEW_2"), None);
        assert!(store.playlist_items(fresh_id).is_empty());
    }

    #[test]
    fn settings_update_fields_defaults_and_updates_dir() {
        let dir = TempDir::new("settings_updates");
        let store = Store::open(dir.path().to_path_buf()).unwrap();
        assert_eq!(store.updates_dir(), dir.path().join("updates"));

        let snap = store.settings_snapshot();
        assert!(snap.auto_check_updates);
        assert!(snap.skipped_update_version.is_none());

        let legacy = settings_from_value(serde_json::json!({
            "hide_shorts": true
        }));
        assert!(legacy.hide_shorts);
        assert!(legacy.auto_check_updates);
        assert!(legacy.skipped_update_version.is_none());

        let updated = store
            .update_settings(|s| {
                s.auto_check_updates = false;
                s.skipped_update_version = Some("0.2.0".into());
            })
            .unwrap();
        assert!(!updated.auto_check_updates);
        assert_eq!(updated.skipped_update_version.as_deref(), Some("0.2.0"));

        drop(store);
        let reopened = Store::open(dir.path().to_path_buf()).unwrap();
        let reloaded = reopened.settings_snapshot();
        assert!(!reloaded.auto_check_updates);
        assert_eq!(reloaded.skipped_update_version.as_deref(), Some("0.2.0"));
    }

    #[test]
    fn accounts_vault_migration_and_sanitization() {
        let dir = TempDir::new("vault_migrate");
        let store = Store::open(dir.path().to_path_buf()).unwrap();

        let legacy_sess = yt_core::AuthSession {
            web: Some(yt_core::WebCookieSession {
                user_session_id: Some("legacy_uid".into()),
                ..Default::default()
            }),
            account: Some(yt_core::AccountInfo {
                name: "Legacy".into(),
                email: Some("legacy@example.com".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let legacy_studio = yt_core::StudioOAuthTokens {
            client_id: "cid".into(),
            client_secret: "csec".into(),
            access_token: "acc".into(),
            refresh_token: "ref".into(),
            expires_at: 9_999_999_999,
            ..Default::default()
        };
        store.auth_session_save(Some(&legacy_sess));
        store.studio_oauth_save(Some(&legacy_studio));

        let migrated = store.accounts_vault_load();
        assert_eq!(migrated.accounts.len(), 1);
        assert_eq!(migrated.active_id.as_deref(), Some(migrated.accounts[0].id.as_str()));
        assert_eq!(migrated.accounts[0].session, legacy_sess);
        assert_eq!(migrated.accounts[0].studio_oauth, Some(legacy_studio));

        let raw_migrated: AccountsVault =
            load_kv_json(&store.db.lock(), AUTH_ACCOUNTS_KV_KEY).unwrap();
        assert_eq!(raw_migrated, migrated);

        // Corrupted/invalid entries and dangling active_id are stripped on load.
        let mut dirty = migrated.clone();
        dirty.accounts.push(SavedAccount {
            id: "   ".into(),
            session: legacy_sess.clone(),
            ..Default::default()
        });
        dirty.accounts.push(SavedAccount {
            id: "empty_creds".into(),
            session: yt_core::AuthSession::default(),
            ..Default::default()
        });
        dirty.active_id = Some("nonexistent_id".into());
        save_kv_json(&store.db.lock(), AUTH_ACCOUNTS_KV_KEY, &dirty).unwrap();

        let sanitized = store.accounts_vault_load();
        assert_eq!(sanitized.accounts.len(), 1);
        assert!(sanitized.active_id.is_none());
    }

    #[test]
    fn accounts_vault_multi_account_dedup_switch_remove_and_sync_active() {
        let dir = TempDir::new("vault_multi");
        let store = Store::open(dir.path().to_path_buf()).unwrap();

        let acc_a_web = yt_core::AuthSession {
            web: Some(yt_core::WebCookieSession {
                user_session_id: Some("uid_a".into()),
                ..Default::default()
            }),
            account: Some(yt_core::AccountInfo {
                name: "Alice".into(),
                email: Some("Alice@Example.com".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let studio_a = yt_core::StudioOAuthTokens {
            client_id: "cid_a".into(),
            client_secret: "sec_a".into(),
            access_token: "tok_a".into(),
            refresh_token: "ref_a".into(),
            expires_at: 1000,
            ..Default::default()
        };
        let (id_a, v1) = store.account_upsert_and_activate(acc_a_web, Some(studio_a.clone()), false);
        assert_eq!(v1.accounts.len(), 1);
        assert_eq!(v1.active_id.as_deref(), Some(id_a.as_str()));

        let acc_b = yt_core::AuthSession {
            tv: Some(yt_core::TvOAuthTokens {
                access_token: "tv_b".into(),
                refresh_token: "tv_ref_b".into(),
                expires_at: 2000,
            }),
            account: Some(yt_core::AccountInfo {
                name: "Bob".into(),
                email: Some("bob@example.com".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let (id_b, v2) = store.account_upsert_and_activate(acc_b, None, false);
        assert_ne!(id_a, id_b);
        assert_eq!(v2.accounts.len(), 2);
        assert_eq!(v2.active_id.as_deref(), Some(id_b.as_str()));
        assert!(store.studio_oauth_load().is_none());

        // Re-login to Alice with TV-only and trimmed/lowercase email merges into Alice without losing web or studio_oauth.
        let acc_a_tv = yt_core::AuthSession {
            tv: Some(yt_core::TvOAuthTokens {
                access_token: "tv_a".into(),
                refresh_token: "tv_ref_a".into(),
                expires_at: 3000,
            }),
            account: Some(yt_core::AccountInfo {
                name: "Alice".into(),
                email: Some("  alice@example.com ".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let (id_a_again, v3) = store.account_upsert_and_activate(acc_a_tv, None, false);
        assert_eq!(id_a_again, id_a);
        assert_eq!(v3.accounts.len(), 2);
        let alice = v3.accounts.iter().find(|a| a.id == id_a).unwrap();
        assert!(alice.session.web.is_some());
        assert!(alice.session.tv.is_some());
        assert_eq!(alice.studio_oauth, Some(studio_a.clone()));
        assert_eq!(store.studio_oauth_load(), Some(studio_a.clone()));

        // Switch to Bob, verify Bob's tokens are mirrored and Alice's studio_oauth stays intact in vault.
        let (switched_b, v4) = store.account_switch(&id_b).unwrap();
        assert_eq!(switched_b.id, id_b);
        assert_eq!(v4.active_id.as_deref(), Some(id_b.as_str()));
        assert_eq!(
            store.auth_session_load().and_then(|s| s.account).and_then(|a| a.email),
            Some("bob@example.com".into())
        );
        assert!(store.studio_oauth_load().is_none());
        assert_eq!(
            v4.accounts.iter().find(|a| a.id == id_a).unwrap().studio_oauth,
            Some(studio_a.clone())
        );

        // Sign out active session via account_sync_active(None, None) preserves both accounts in vault.
        let v_signed_out = store.account_sync_active(None, None);
        assert!(v_signed_out.active_id.is_none());
        assert_eq!(v_signed_out.accounts.len(), 2);
        assert!(store.auth_session_load().is_none());
        assert!(store.studio_oauth_load().is_none());

        // Add third account C, switch to A (making A and C recent, A newest, B older), then remove A -> picks C (most recent).
        let acc_c = yt_core::AuthSession {
            web: Some(yt_core::WebCookieSession {
                user_session_id: Some("uid_c".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let (id_c, _) = store.account_upsert_and_activate(acc_c, None, false);
        store.account_switch(&id_a).unwrap();
        let (removed_a, fallback, v_after_rm) = store.account_remove(&id_a);
        assert_eq!(removed_a.unwrap().id, id_a);
        assert_eq!(fallback.as_ref().map(|a| a.id.as_str()), Some(id_c.as_str()));
        assert_eq!(v_after_rm.active_id.as_deref(), Some(id_c.as_str()));
        assert_eq!(v_after_rm.accounts.len(), 2);

        let (cleared, v_empty) = store.account_clear_all();
        assert_eq!(cleared.len(), 2);
        assert!(v_empty.active_id.is_none());
        assert!(v_empty.accounts.is_empty());
        assert!(store.auth_session_load().is_none());
    }

    #[test]
    fn sessions_match_same_account_precedence() {
        let a = yt_core::AuthSession {
            account: Some(yt_core::AccountInfo {
                email: Some("one@example.com".into()),
                handle: Some("@same".into()),
                ..Default::default()
            }),
            web: Some(yt_core::WebCookieSession {
                user_session_id: Some("same_uid".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let b = yt_core::AuthSession {
            account: Some(yt_core::AccountInfo {
                email: Some("two@example.com".into()),
                handle: Some("@same".into()),
                ..Default::default()
            }),
            web: Some(yt_core::WebCookieSession {
                user_session_id: Some("same_uid".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(!Store::sessions_match_same_account(&a, &b));

        let c = yt_core::AuthSession {
            account: Some(yt_core::AccountInfo {
                handle: Some("  @SAME ".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(Store::sessions_match_same_account(&a, &c));

        let d = yt_core::AuthSession {
            tv: Some(yt_core::TvOAuthTokens {
                refresh_token: "rt_shared".into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        let e = yt_core::AuthSession {
            tv: Some(yt_core::TvOAuthTokens {
                refresh_token: "rt_shared".into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(Store::sessions_match_same_account(&d, &e));
        assert!(!Store::sessions_match_same_account(&a, &d));
    }
}
