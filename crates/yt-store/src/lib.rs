pub mod downloads;
pub mod fmp4_muxer;
pub mod portability;
pub mod qr;
pub mod sync;
pub mod uploads;

pub use uploads::{UploadJobSnapshot, UploadManager, UploadRequest, UploadStatus};

use parking_lot::{Mutex, RwLock};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use yt_core::types::VideoItem;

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
    #[serde(default)]
    pub hardware_acceleration: bool,
    pub caption_font_size: u32,
    pub caption_bg_opacity: u32,
    pub minimize_to_tray: bool,
    pub window_width: u32,
    pub window_height: u32,
    pub window_x: Option<i32>,
    pub window_y: Option<i32>,
    pub window_maximized: bool,
    #[serde(default = "default_true")]
    pub infinite_scroll: bool,
    #[serde(default = "default_true")]
    pub auto_check_updates: bool,
    #[serde(default)]
    pub skipped_update_version: Option<String>,
    #[serde(default)]
    pub settings_updated_at: i64,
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
            ipv4_only: false,
            proxy: String::new(),
            original_audio: true,
            sb_user_id: String::new(),
            shorts_autoadvance: false,
            theater_mode: false,
            ui_language: "en".into(),
            ui_scale: 0,
            ambient_mode: false,
            hardware_acceleration: false,
            caption_font_size: 100,
            caption_bg_opacity: 75,
            minimize_to_tray: false,
            window_width: 1280,
            window_height: 820,
            window_x: None,
            window_y: None,
            window_maximized: false,
            infinite_scroll: true,
            auto_check_updates: true,
            skipped_update_version: None,
            settings_updated_at: 0,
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

fn next_settings_updated_at(prev: i64) -> i64 {
    static LAST_TS: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
    let wall = chrono::Utc::now().timestamp_millis().max(1);
    let mut cur = LAST_TS.load(std::sync::atomic::Ordering::Relaxed);
    loop {
        let candidate = wall.max(prev.saturating_add(1)).max(cur.saturating_add(1));
        match LAST_TS.compare_exchange_weak(
            cur,
            candidate,
            std::sync::atomic::Ordering::SeqCst,
            std::sync::atomic::Ordering::Relaxed,
        ) {
            Ok(_) => return candidate,
            Err(actual) => cur = actual,
        }
    }
}

pub(crate) fn strip_device_local_settings(s: &Settings) -> Settings {
    let mut c = s.clone();
    let d = Settings::default();
    c.proxy = d.proxy;
    c.ui_scale = d.ui_scale;
    c.hardware_acceleration = d.hardware_acceleration;
    c.skipped_update_version = d.skipped_update_version;
    c.window_width = d.window_width;
    c.window_height = d.window_height;
    c.window_x = d.window_x;
    c.window_y = d.window_y;
    c.window_maximized = d.window_maximized;
    c.minimize_to_tray = d.minimize_to_tray;
    c.settings_updated_at = 0;
    c
}

pub(crate) fn syncable_settings_equal(a: &Settings, b: &Settings) -> bool {
    strip_device_local_settings(a) == strip_device_local_settings(b)
}

pub(crate) fn is_default_syncable_settings(s: &Settings) -> bool {
    let mut normalized = strip_device_local_settings(s);
    normalized.sb_user_id.clear();
    normalized == strip_device_local_settings(&Settings::default())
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

const MAX_PLAYBACK_PROGRESS_ENTRIES: i64 = 500;

const TABLES: &str = "
    CREATE TABLE IF NOT EXISTS kv (key TEXT PRIMARY KEY, value TEXT NOT NULL);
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
    CREATE TABLE IF NOT EXISTS playback_progress (
        video_id TEXT PRIMARY KEY,
        position_secs REAL NOT NULL,
        duration_secs REAL NOT NULL,
        updated_at INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS idx_playback_progress_updated_at ON playback_progress(updated_at DESC);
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
    accounts_vault: RwLock<Option<AccountsVault>>,
    write_lock: Mutex<()>,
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
        conn.execute_batch(&format!(
            "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA temp_store=MEMORY; PRAGMA cache_size=-1024; PRAGMA busy_timeout=5000; PRAGMA journal_size_limit=1048576; {TABLES}"
        ))?;
        let user_version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if user_version < 1 {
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

            let had_legacy: i64 = conn.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name IN ('playlists','playlist_items','saved_playlists','subscriptions','history','search_history','feed_cache')",
                [],
                |r| r.get(0),
            )?;
            conn.execute_batch(
                "DROP TABLE IF EXISTS playlists;
                 DROP TABLE IF EXISTS playlist_items;
                 DROP TABLE IF EXISTS saved_playlists;
                 DROP TABLE IF EXISTS subscriptions;
                 DROP TABLE IF EXISTS history;
                 DROP TABLE IF EXISTS search_history;
                 DROP TABLE IF EXISTS feed_cache;
                 DELETE FROM kv WHERE key LIKE 'rating:%' OR key LIKE 'recommend%';",
            )?;
            if had_legacy > 0 {
                let _ = conn.execute_batch("VACUUM;");
            }
            conn.execute_batch("PRAGMA user_version = 1;")?;
        }
        if user_version < 2 {
            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS playback_progress (
                    video_id TEXT PRIMARY KEY,
                    position_secs REAL NOT NULL,
                    duration_secs REAL NOT NULL,
                    updated_at INTEGER NOT NULL
                );
                CREATE INDEX IF NOT EXISTS idx_playback_progress_updated_at ON playback_progress(updated_at DESC);
                PRAGMA user_version = 2;",
            )?;
        }
        let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
        let accounts_vault = load_accounts_vault_conn(&conn);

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
            accounts_vault: RwLock::new(Some(accounts_vault)),
            write_lock: Mutex::new(()),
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
        let conn = self.db.lock();
        if let Err(err) = conn.execute(
            "DELETE FROM kv WHERE key LIKE 'cache:%' OR key LIKE 'recommend%'",
            [],
        ) {
            tracing::warn!(error = %err, "failed to clear cached kv entries");
        }
    }

    pub fn checkpoint_wal(&self) {
        let conn = self.db.lock();
        let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
    }

    pub fn settings_snapshot(&self) -> Arc<Settings> {
        self.settings.read().clone()
    }

    pub fn update_settings(&self, f: impl FnOnce(&mut Settings)) -> Result<Arc<Settings>> {
        let _guard = self.write_lock.lock();
        let prev = (*self.settings_snapshot()).clone();
        let prev_updated_at = prev.settings_updated_at;
        let mut next = prev.clone();
        f(&mut next);
        normalize_settings(&mut next);
        if !syncable_settings_equal(&prev, &next) && next.settings_updated_at == prev_updated_at {
            next.settings_updated_at = next_settings_updated_at(prev_updated_at);
        }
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

    pub fn save_playback_progress(&self, video_id: &str, position_secs: f64, duration_secs: f64) {
        let video_id = video_id.trim();
        if video_id.is_empty() || !position_secs.is_finite() || position_secs < 0.0 {
            return;
        }
        let duration_secs = if duration_secs.is_finite() && duration_secs > 0.0 {
            duration_secs
        } else {
            0.0
        };
        if position_secs < 5.0 || (duration_secs > 30.0 && position_secs / duration_secs >= 0.95) {
            self.clear_playback_progress(video_id);
            return;
        }
        let now = chrono::Utc::now().timestamp();
        let conn = self.db.lock();
        if let Err(err) = conn.execute(
            "INSERT OR REPLACE INTO playback_progress(video_id, position_secs, duration_secs, updated_at) VALUES (?1, ?2, ?3, ?4)",
            params![video_id, position_secs, duration_secs, now],
        ) {
            tracing::warn!(video_id, error = %err, "failed to save playback progress");
            return;
        }
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM playback_progress", [], |r| r.get(0))
            .unwrap_or(0);
        if count > MAX_PLAYBACK_PROGRESS_ENTRIES
            && let Err(err) = conn.execute(
                "DELETE FROM playback_progress WHERE video_id NOT IN (
                    SELECT video_id FROM playback_progress ORDER BY updated_at DESC, rowid DESC LIMIT ?1
                )",
                [MAX_PLAYBACK_PROGRESS_ENTRIES],
            )
        {
            tracing::warn!(error = %err, "failed to prune playback progress table");
        }
    }

    pub fn get_playback_progress(&self, video_id: &str) -> Option<(f64, f64)> {
        let video_id = video_id.trim();
        if video_id.is_empty() {
            return None;
        }
        let conn = self.db.lock();
        conn.query_row(
            "SELECT position_secs, duration_secs FROM playback_progress WHERE video_id = ?1",
            [video_id],
            |r| Ok((r.get::<_, f64>(0)?, r.get::<_, f64>(1)?)),
        )
        .optional()
        .ok()
        .flatten()
        .filter(|(pos, dur)| pos.is_finite() && *pos >= 0.0 && dur.is_finite() && *dur >= 0.0)
    }

    pub fn clear_playback_progress(&self, video_id: &str) {
        let video_id = video_id.trim();
        if video_id.is_empty() {
            return;
        }
        let conn = self.db.lock();
        if let Err(err) = conn.execute(
            "DELETE FROM playback_progress WHERE video_id = ?1",
            [video_id],
        ) {
            tracing::warn!(video_id, error = %err, "failed to clear playback progress");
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

    pub fn sub_manager_whitelist_load(&self, account_key: &str) -> HashSet<String> {
        let key = format!("sub_manager_whitelist_v1:{}", account_key.trim());
        let conn = self.db.lock();
        load_kv_json::<Vec<String>>(&conn, &key)
            .map(|items| {
                items
                    .into_iter()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn sub_manager_whitelist_save(&self, account_key: &str, ids: &HashSet<String>) {
        let key = format!("sub_manager_whitelist_v1:{}", account_key.trim());
        let mut sorted: Vec<String> = ids
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        sorted.sort();
        sorted.dedup();
        let conn = self.db.lock();
        if let Err(err) = save_kv_json(&conn, &key, &sorted) {
            tracing::warn!(key, error = %err, "failed to save subscription manager whitelist");
        }
    }

    pub fn auth_session_load(&self) -> Option<yt_core::AuthSession> {
        let conn = self.db.lock();
        load_kv_json(&conn, "auth_session")
    }

    pub fn auth_session_save(&self, session: Option<&yt_core::AuthSession>) {
        let conn = self.db.lock();
        save_auth_session_conn(&conn, session);
        *self.accounts_vault.write() = None;
    }

    pub fn studio_oauth_load(&self) -> Option<yt_core::StudioOAuthTokens> {
        let conn = self.db.lock();
        load_kv_json(&conn, "studio_oauth")
    }

    pub fn studio_oauth_save(&self, tokens: Option<&yt_core::StudioOAuthTokens>) {
        let conn = self.db.lock();
        save_studio_oauth_conn(&conn, tokens);
        *self.accounts_vault.write() = None;
    }

    fn load_vault_cached(&self, conn: &Connection) -> AccountsVault {
        if let Some(vault) = self.accounts_vault.read().as_ref() {
            return vault.clone();
        }
        let vault = load_accounts_vault_conn(conn);
        *self.accounts_vault.write() = Some(vault.clone());
        vault
    }

    pub fn accounts_vault_load(&self) -> AccountsVault {
        if let Some(vault) = self.accounts_vault.read().as_ref() {
            return vault.clone();
        }
        let conn = self.db.lock();
        let vault = load_accounts_vault_conn(&conn);
        *self.accounts_vault.write() = Some(vault.clone());
        vault
    }

    pub fn accounts_vault_save(&self, vault: &AccountsVault) {
        let _guard = self.write_lock.lock();
        self.accounts_vault_save_locked(vault);
    }

    pub(crate) fn accounts_vault_save_locked(&self, vault: &AccountsVault) {
        let conn = self.db.lock();
        save_accounts_vault_conn(&conn, vault);
        *self.accounts_vault.write() = Some(vault.clone());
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
        let mut vault = self.load_vault_cached(&conn);
        let res = upsert_and_activate_in_vault(&mut vault, session, studio_oauth, merge_into_active);
        save_accounts_vault_conn(&conn, &vault);
        *self.accounts_vault.write() = Some(vault.clone());
        (res, vault)
    }

    pub fn account_sync_active(
        &self,
        session: Option<&yt_core::AuthSession>,
        studio_oauth: Option<&yt_core::StudioOAuthTokens>,
    ) -> AccountsVault {
        let _guard = self.write_lock.lock();
        let conn = self.db.lock();
        let mut vault = self.load_vault_cached(&conn);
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
                save_accounts_vault_conn(&conn, &vault);
                save_studio_oauth_conn(&conn, studio_oauth);
                *self.accounts_vault.write() = Some(vault.clone());
                return vault;
            }
        }
        save_accounts_vault_conn(&conn, &vault);
        *self.accounts_vault.write() = Some(vault.clone());
        vault
    }

    pub fn account_switch(&self, account_id: &str) -> Option<(SavedAccount, AccountsVault)> {
        let _guard = self.write_lock.lock();
        let conn = self.db.lock();
        let mut vault = self.load_vault_cached(&conn);
        let idx = vault.accounts.iter().position(|a| a.id == account_id)?;
        let now_ms = monotonic_now_ms(&vault.accounts);
        vault.accounts[idx].last_used_at = now_ms;
        vault.active_id = Some(account_id.to_string());
        let chosen = vault.accounts[idx].clone();
        save_accounts_vault_conn(&conn, &vault);
        *self.accounts_vault.write() = Some(vault.clone());
        Some((chosen, vault))
    }

    pub fn account_remove(
        &self,
        account_id: &str,
    ) -> (Option<SavedAccount>, Option<SavedAccount>, AccountsVault) {
        let _guard = self.write_lock.lock();
        let conn = self.db.lock();
        let mut vault = self.load_vault_cached(&conn);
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
        *self.accounts_vault.write() = Some(vault.clone());
        let new_active = active_account_cloned(&vault);
        (Some(removed), new_active, vault)
    }

    pub fn account_clear_all(&self) -> (Vec<SavedAccount>, AccountsVault) {
        let _guard = self.write_lock.lock();
        let conn = self.db.lock();
        let mut vault = self.load_vault_cached(&conn);
        let removed = std::mem::take(&mut vault.accounts);
        vault.active_id = None;
        save_accounts_vault_conn(&conn, &vault);
        *self.accounts_vault.write() = Some(vault.clone());
        (removed, vault)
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

fn web_session_auth_score(w: &yt_core::WebCookieSession) -> (bool, usize) {
    let has_sapisid = w.cookies.contains_key("SAPISID")
        || w.cookies.contains_key("__Secure-3PAPISID")
        || w.cookies.contains_key("__Secure-1PAPISID");
    (has_sapisid, w.cookies.len())
}

pub(crate) fn merge_same_account_credentials(
    existing: &mut yt_core::AuthSession,
    existing_studio: &mut Option<yt_core::StudioOAuthTokens>,
    incoming: yt_core::AuthSession,
    incoming_studio: Option<yt_core::StudioOAuthTokens>,
) {
    if let Some(mut inc_web) = incoming.web {
        match existing.web.take() {
            None => existing.web = Some(inc_web),
            Some(mut cur_web) => {
                let cur_score = web_session_auth_score(&cur_web);
                let inc_score = web_session_auth_score(&inc_web);
                if (cur_score.0 && !inc_score.0)
                    || (!cur_web.cookies.is_empty() && inc_web.cookies.is_empty())
                {
                    cur_web.user_session_id = cur_web.user_session_id.or(inc_web.user_session_id);
                    cur_web.channel_syncid = cur_web.channel_syncid.or(inc_web.channel_syncid);
                    existing.web = Some(cur_web);
                } else {
                    inc_web.user_session_id = inc_web.user_session_id.or(cur_web.user_session_id);
                    inc_web.channel_syncid = inc_web.channel_syncid.or(cur_web.channel_syncid);
                    existing.web = Some(inc_web);
                }
            }
        }
    }
    if let Some(mut inc_tv) = incoming.tv {
        match existing.tv.take() {
            None => existing.tv = Some(inc_tv),
            Some(mut cur_tv) => {
                let cur_has_access = !cur_tv.access_token.trim().is_empty();
                let cur_has_refresh = !cur_tv.refresh_token.trim().is_empty();
                let inc_has_access = !inc_tv.access_token.trim().is_empty();
                let inc_has_refresh = !inc_tv.refresh_token.trim().is_empty();
                let take_incoming = inc_tv.expires_at > cur_tv.expires_at
                    || (inc_tv.expires_at == cur_tv.expires_at
                        && ((!cur_has_access && inc_has_access)
                            || (!cur_has_refresh && inc_has_refresh)));
                if take_incoming {
                    if !inc_has_refresh && cur_has_refresh {
                        inc_tv.refresh_token = cur_tv.refresh_token;
                    }
                    existing.tv = Some(inc_tv);
                } else {
                    if !cur_has_refresh && inc_has_refresh {
                        cur_tv.refresh_token = inc_tv.refresh_token;
                    }
                    existing.tv = Some(cur_tv);
                }
            }
        }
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
    if let Some(mut inc_studio) = incoming_studio {
        match existing_studio.take() {
            None => *existing_studio = Some(inc_studio),
            Some(mut cur_studio) => {
                let cur_has_access = !cur_studio.access_token.trim().is_empty();
                let cur_has_refresh = !cur_studio.refresh_token.trim().is_empty();
                let inc_has_access = !inc_studio.access_token.trim().is_empty();
                let inc_has_refresh = !inc_studio.refresh_token.trim().is_empty();
                let take_incoming = inc_studio.expires_at > cur_studio.expires_at
                    || (inc_studio.expires_at == cur_studio.expires_at
                        && ((!cur_has_access && inc_has_access)
                            || (!cur_has_refresh && inc_has_refresh)));
                if take_incoming {
                    if inc_studio.refresh_token.trim().is_empty() && cur_has_refresh {
                        inc_studio.refresh_token = cur_studio.refresh_token;
                    }
                    if inc_studio.client_id.trim().is_empty() {
                        inc_studio.client_id = cur_studio.client_id;
                    }
                    if inc_studio.client_secret.trim().is_empty() {
                        inc_studio.client_secret = cur_studio.client_secret;
                    }
                    inc_studio.channel_id = inc_studio.channel_id.or(cur_studio.channel_id);
                    inc_studio.channel_title = inc_studio.channel_title.or(cur_studio.channel_title);
                    inc_studio.uploads_playlist_id = inc_studio
                        .uploads_playlist_id
                        .or(cur_studio.uploads_playlist_id);
                    *existing_studio = Some(inc_studio);
                } else {
                    if !cur_has_refresh && inc_has_refresh {
                        cur_studio.refresh_token = inc_studio.refresh_token;
                    }
                    cur_studio.channel_id = cur_studio.channel_id.or(inc_studio.channel_id);
                    cur_studio.channel_title = cur_studio.channel_title.or(inc_studio.channel_title);
                    cur_studio.uploads_playlist_id = cur_studio
                        .uploads_playlist_id
                        .or(inc_studio.uploads_playlist_id);
                    *existing_studio = Some(cur_studio);
                }
            }
        }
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
    fn settings_from_value_ignores_removed_keys() {
        let raw = serde_json::json!({
            "theme": "light",
            "history_enabled": false,
            "resume_playback": false,
            "search_history_enabled": false,
            "history_max_days": 30
        });
        let s = settings_from_value(raw);
        assert_eq!(s.theme, "light");
        assert!(!s.history_enabled);
        assert!(!s.resume_playback);
    }

    #[test]
    fn open_drops_legacy_local_list_tables_and_kv_keys() {
        let dir = TempDir::new("drop_legacy");
        let db_path = dir.path().join("app.db");
        {
            let c = Connection::open(&db_path).unwrap();
            c.execute_batch(&format!(
                "{TABLES}
                CREATE TABLE playlists (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, created_at INTEGER NOT NULL, protected INTEGER NOT NULL DEFAULT 0, yt_id TEXT);
                CREATE TABLE playlist_items (playlist_id INTEGER NOT NULL, video_id TEXT NOT NULL, json TEXT NOT NULL, added_at INTEGER NOT NULL, position INTEGER NOT NULL, PRIMARY KEY(playlist_id, video_id));
                CREATE TABLE saved_playlists (playlist_id TEXT PRIMARY KEY, json TEXT NOT NULL, added_at INTEGER NOT NULL);
                CREATE TABLE subscriptions (channel_id TEXT PRIMARY KEY, name TEXT NOT NULL, avatar TEXT, added_at INTEGER NOT NULL);
                CREATE TABLE history (video_id TEXT PRIMARY KEY, json TEXT NOT NULL, watched_at INTEGER NOT NULL, progress REAL NOT NULL DEFAULT 0, duration REAL NOT NULL DEFAULT 0);
                CREATE TABLE search_history (query TEXT PRIMARY KEY, at INTEGER NOT NULL);
                CREATE TABLE feed_cache (channel_id TEXT PRIMARY KEY, json TEXT NOT NULL, fetched_at INTEGER NOT NULL);
                INSERT INTO playlists(name, created_at, protected) VALUES ('Old', 1, 1);
                INSERT INTO playlist_items VALUES (1, 'v1', '{{}}', 1, 0);
                INSERT INTO saved_playlists VALUES ('PL1', '{{}}', 1);
                INSERT INTO subscriptions VALUES ('UC1', 'Old', NULL, 1);
                INSERT INTO history VALUES ('v1', '{{}}', 1, 10.0, 100.0);
                INSERT INTO search_history VALUES ('old query', 1);
                INSERT INTO feed_cache VALUES ('UC1', '[]', 1);
                INSERT INTO kv VALUES ('rating:abc', '\"1\"');
                INSERT INTO kv VALUES ('recommend_v1', '\"stale\"');
                INSERT INTO kv VALUES ('sub_manager_whitelist', '[\"UC1\"]');
                INSERT INTO kv VALUES ('settings', '{{\"theme\":\"light\"}}');
                INSERT INTO kv VALUES ('auth_accounts_v1', '{{\"active_id\":null,\"accounts\":[]}}');
                INSERT INTO kv VALUES ('sub_manager_rules', '{{\"remove_banned\":false,\"remove_low_interaction\":true,\"inactive_watch_days\":45,\"min_watched_videos\":2,\"remove_inactive_uploads\":false,\"inactive_upload_days\":365}}');
                INSERT INTO uploads(id, file_path, staged_file, file_name, file_size, mime_type, thumbnail_path, thumbnail_staged, title, description, tags_json, category_id, privacy, made_for_kids, publish_at, session_uri, uploaded_bytes, status, video_id, error, created_at, updated_at, account_id)
                VALUES ('up1', 'C:/up.mp4', 0, 'up.mp4', 99, 'video/mp4', NULL, 0, 'Keep Up', '', '[]', '22', 'private', 0, NULL, NULL, 0, 'queued', NULL, NULL, 10, 10, '');"
            ))
            .unwrap();
            let dl_json = serde_json::to_string(&sample_video("v1", "Keep", false)).unwrap();
            c.execute(
                "INSERT INTO downloads(id, video_json, mode, quality_label, path, is_hls_bundle, size_bytes, status, error, created_at)
                 VALUES ('dl1', ?1, 'video', '1080p', 'C:/keep.mp4', 0, 42, 'completed', NULL, 100)",
                [dl_json],
            )
            .unwrap();
        }

        let store = Store::open(dir.path().to_path_buf()).unwrap();
        let conn = store.db.lock();
        let legacy_tables: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name IN ('playlists','playlist_items','saved_playlists','subscriptions','history','search_history','feed_cache')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(legacy_tables, 0);

        let legacy_kv: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM kv WHERE key IN ('rating:abc','recommend_v1')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(legacy_kv, 0);

        let kept_kv: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM kv WHERE key IN ('settings','auth_accounts_v1','sub_manager_rules','sub_manager_whitelist')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(kept_kv, 4);
        drop(conn);

        assert_eq!(store.settings_snapshot().theme, "light");
        assert_eq!(store.sub_cleanup_rules().inactive_watch_days, 45);
        assert_eq!(store.downloads_list().len(), 1);
        assert_eq!(store.downloads_list()[0].id, "dl1");
        assert_eq!(store.uploads_list().len(), 1);
        assert_eq!(store.uploads_list()[0].id, "up1");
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
            let dl_json = serde_json::to_string(&sample_video("v1", "Kept", false)).unwrap();
            c.execute(
                "INSERT INTO downloads(id, video_json, mode, quality_label, path, is_hls_bundle, size_bytes, status, error, created_at)
                 VALUES ('dl1', ?1, 'video', '1080p', 'C:/v.mp4', 0, 10, 'completed', NULL, 1)",
                [dl_json],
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
        assert!(store.downloads_list().iter().any(|d| d.id == "dl1"));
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

        let v1 = sample_video("v1", "Rust Basics", false);
        let v2 = sample_video("v2", "Quick Short", true);
        assert!(!is_filtered(&v1, &updated));
        assert!(is_filtered(&v2, &updated));

        drop(store);
        let reopened = Store::open(dir.path().to_path_buf()).unwrap();
        assert!(reopened.settings_snapshot().hide_shorts);
        assert_eq!(reopened.kv_get("custom").as_deref(), Some("value"));
    }

    #[test]
    fn settings_new_defaults_and_auth_session_db_only() {
        let dir = TempDir::new("auth_sync");
        let store = Store::open(dir.path().to_path_buf()).unwrap();
        let snap = store.settings_snapshot();
        assert!(!snap.shorts_autoadvance);
        assert!(!snap.theater_mode);
        assert!(!snap.ambient_mode);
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
    fn clear_caches_removes_cache_and_recommend_kv_entries() {
        let dir = TempDir::new("clear_caches");
        let store = Store::open(dir.path().to_path_buf()).unwrap();

        store.kv_set("cache:home", "stale");
        store.kv_set("recommend_cache", "stale");
        store.kv_set("recommend:home", "stale");
        store.kv_set("keep_me", "ok");

        store.clear_caches();

        assert!(store.kv_get("cache:home").is_none());
        assert!(store.kv_get("recommend_cache").is_none());
        assert!(store.kv_get("recommend:home").is_none());
        assert_eq!(store.kv_get("keep_me").as_deref(), Some("ok"));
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
    fn sub_cleanup_rules_roundtrip() {
        let dir = TempDir::new("sub_mgr_prefs");
        let store = Store::open(dir.path().to_path_buf()).unwrap();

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

        let backup = crate::portability::export_settings_json(&store).unwrap();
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

        let store = Store::open(dir.path().to_path_buf()).unwrap();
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

        let store = Store::open(dir.path().to_path_buf()).unwrap();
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

    #[test]
    fn store_sets_user_version_and_keeps_accounts_vault_cache_consistent() {
        let dir = TempDir::new("user_version_vault_cache");
        let store = Store::open(dir.path().to_path_buf()).unwrap();
        let version: i64 = store
            .db
            .lock()
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, 2);

        let sess = yt_core::AuthSession {
            web: Some(yt_core::WebCookieSession {
                user_session_id: Some("cached_uid".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let (id, vault) = store.account_upsert_and_activate(sess, None, false);
        assert_eq!(vault.active_id.as_deref(), Some(id.as_str()));
        assert_eq!(store.accounts_vault_load(), vault);

        let (_, _) = store.account_clear_all();
        assert!(store.accounts_vault_load().accounts.is_empty());

        let reopened = Store::open(dir.path().to_path_buf()).unwrap();
        assert!(reopened.accounts_vault_load().accounts.is_empty());
    }

    #[test]
    fn playback_progress_crud_thresholds_and_pruning() {
        let dir = TempDir::new("playback_progress");
        let store = Store::open(dir.path().to_path_buf()).unwrap();

        store.save_playback_progress("", 25.0, 100.0);
        store.save_playback_progress("   ", 25.0, 100.0);
        store.save_playback_progress("bad_nan", f64::NAN, 100.0);
        store.save_playback_progress("bad_inf", f64::INFINITY, 100.0);
        store.save_playback_progress("bad_neg", -5.0, 100.0);
        assert!(store.get_playback_progress("").is_none());
        assert!(store.get_playback_progress("bad_nan").is_none());
        assert!(store.get_playback_progress("bad_inf").is_none());
        assert!(store.get_playback_progress("bad_neg").is_none());

        store.save_playback_progress("vid1", 42.5, 300.0);
        assert_eq!(store.get_playback_progress("vid1"), Some((42.5, 300.0)));

        store.save_playback_progress("vid1", 120.25, 300.0);
        assert_eq!(store.get_playback_progress("vid1"), Some((120.25, 300.0)));

        store.clear_caches();
        assert_eq!(store.get_playback_progress("vid1"), Some((120.25, 300.0)));

        store.save_playback_progress("vid1", 4.9, 300.0);
        assert!(store.get_playback_progress("vid1").is_none());

        store.save_playback_progress("vid2", 50.0, 200.0);
        assert_eq!(store.get_playback_progress("vid2"), Some((50.0, 200.0)));
        store.save_playback_progress("vid2", 190.0, 200.0);
        assert!(store.get_playback_progress("vid2").is_none());

        store.save_playback_progress("short_vid", 29.0, 30.0);
        assert_eq!(store.get_playback_progress("short_vid"), Some((29.0, 30.0)));

        store.clear_playback_progress("short_vid");
        assert!(store.get_playback_progress("short_vid").is_none());

        for i in 0..520 {
            store.save_playback_progress(&format!("v_{i:03}"), 15.0 + i as f64 * 0.1, 600.0);
        }
        let count: i64 = store
            .db
            .lock()
            .query_row("SELECT COUNT(*) FROM playback_progress", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, MAX_PLAYBACK_PROGRESS_ENTRIES);
        assert!(store.get_playback_progress("v_000").is_none());
        assert!(store.get_playback_progress("v_019").is_none());
        assert!(store.get_playback_progress("v_020").is_some());
        assert!(store.get_playback_progress("v_519").is_some());

        drop(store);
        let reopened = Store::open(dir.path().to_path_buf()).unwrap();
        assert!(reopened.get_playback_progress("v_519").is_some());
    }

    #[test]
    fn open_migrates_v1_database_to_v2_without_data_loss() {
        let dir = TempDir::new("migrate_v1_v2");
        let db_path = dir.path().join("app.db");
        {
            let c = Connection::open(&db_path).unwrap();
            c.execute_batch(
                "CREATE TABLE kv (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                CREATE TABLE downloads (id TEXT PRIMARY KEY, video_json TEXT NOT NULL, mode TEXT NOT NULL, quality_label TEXT NOT NULL, path TEXT NOT NULL, is_hls_bundle INTEGER NOT NULL DEFAULT 0, size_bytes INTEGER NOT NULL DEFAULT 0, status TEXT NOT NULL, error TEXT, created_at INTEGER NOT NULL, subtitle_path TEXT, subtitle_lang TEXT, audio_lang TEXT);
                CREATE TABLE uploads (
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
                INSERT INTO kv VALUES ('keep_v1', '\"ok\"');
                INSERT INTO uploads(id, file_path, staged_file, file_name, file_size, mime_type, thumbnail_path, thumbnail_staged, title, description, tags_json, category_id, privacy, made_for_kids, publish_at, session_uri, uploaded_bytes, status, video_id, error, created_at, updated_at, account_id)
                VALUES ('up_v1', 'C:/v1.mp4', 0, 'v1.mp4', 12, 'video/mp4', NULL, 0, 'V1', '', '[]', '22', 'private', 0, NULL, NULL, 0, 'queued', NULL, NULL, 10, 10, '');
                PRAGMA user_version = 1;",
            )
            .unwrap();
            let dl_json = serde_json::to_string(&sample_video("v1", "Keep", false)).unwrap();
            c.execute(
                "INSERT INTO downloads(id, video_json, mode, quality_label, path, is_hls_bundle, size_bytes, status, error, created_at)
                 VALUES ('dl_v1', ?1, 'video', '1080p', 'C:/v1.mp4', 0, 12, 'completed', NULL, 10)",
                [dl_json],
            )
            .unwrap();
        }

        let store = Store::open(dir.path().to_path_buf()).unwrap();
        let version: i64 = store
            .db
            .lock()
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, 2);

        let index_exists: i64 = store
            .db
            .lock()
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name='idx_playback_progress_updated_at'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(index_exists, 1);

        assert_eq!(store.kv_get("keep_v1").as_deref(), Some("ok"));
        assert_eq!(store.downloads_list().len(), 1);
        assert_eq!(store.downloads_list()[0].id, "dl_v1");
        assert_eq!(store.uploads_list().len(), 1);
        assert_eq!(store.uploads_list()[0].id, "up_v1");

        store.save_playback_progress("migrated_vid", 88.5, 400.0);
        assert_eq!(
            store.get_playback_progress("migrated_vid"),
            Some((88.5, 400.0))
        );
    }

    #[test]
    fn account_sync_active_none_persists_standalone_studio_oauth() {
        let dir = TempDir::new("standalone_studio_oauth");
        let store = Store::open(dir.path().to_path_buf()).unwrap();
        let studio = yt_core::StudioOAuthTokens {
            client_id: "cid".into(),
            client_secret: "csec".into(),
            access_token: "standalone_acc".into(),
            refresh_token: "standalone_ref".into(),
            expires_at: 9_999_999_999,
            channel_id: Some("UC_STUDIO".into()),
            channel_title: Some("Creator".into()),
            uploads_playlist_id: Some("UU_STUDIO".into()),
        };

        let vault = store.account_sync_active(None, Some(&studio));
        assert!(vault.active_id.is_none());
        assert!(store.auth_session_load().is_none());
        assert_eq!(store.studio_oauth_load(), Some(studio.clone()));

        drop(store);
        let reopened = Store::open(dir.path().to_path_buf()).unwrap();
        assert_eq!(reopened.studio_oauth_load(), Some(studio));

        let _ = reopened.account_sync_active(None, None);
        assert!(reopened.studio_oauth_load().is_none());
    }

    #[test]
    fn sub_manager_whitelist_save_and_load_isolated_per_account() {
        let dir = TempDir::new("sub_whitelist");
        let store = Store::open(dir.path().to_path_buf()).unwrap();

        assert!(store.sub_manager_whitelist_load("acc_1").is_empty());

        let mut set_a = HashSet::new();
        set_a.insert("UC_B".to_string());
        set_a.insert("  UC_A  ".to_string());
        set_a.insert(String::new());
        store.sub_manager_whitelist_save("acc_1", &set_a);

        let mut set_b = HashSet::new();
        set_b.insert("UC_OTHER".to_string());
        store.sub_manager_whitelist_save("acc_2", &set_b);

        let loaded_a = store.sub_manager_whitelist_load("acc_1");
        assert_eq!(loaded_a.len(), 2);
        assert!(loaded_a.contains("UC_A"));
        assert!(loaded_a.contains("UC_B"));

        let loaded_b = store.sub_manager_whitelist_load("acc_2");
        assert_eq!(loaded_b.len(), 1);
        assert!(loaded_b.contains("UC_OTHER"));
        assert!(store.sub_manager_whitelist_load("acc_unknown").is_empty());
    }

    #[test]
    fn open_sets_wal_size_limit_and_checkpoint_wal_truncates() {
        let dir = TempDir::new("wal_checkpoint");
        let store = Store::open(dir.path().to_path_buf()).unwrap();
        let limit: i64 = store
            .db
            .lock()
            .query_row("PRAGMA journal_size_limit", [], |r| r.get(0))
            .unwrap();
        assert_eq!(limit, 1_048_576);

        let big_val = "x".repeat(64 * 1024);
        store.kv_set("wal_test_blob", &big_val);
        let wal_path = dir.path().join("app.db-wal");
        let before_len = std::fs::metadata(&wal_path).map(|m| m.len()).unwrap_or(0);
        assert!(before_len > 0, "expected non-empty WAL after write");

        store.checkpoint_wal();
        let after_len = std::fs::metadata(&wal_path).map(|m| m.len()).unwrap_or(0);
        assert_eq!(after_len, 0, "expected WAL to be truncated to 0 bytes");
        assert_eq!(store.kv_get("wal_test_blob").as_deref(), Some(big_val.as_str()));
    }
}
