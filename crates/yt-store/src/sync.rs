use crate::{
    AccountsVault, Result, SavedAccount, Settings, Store, StoreError, SubCleanupRules,
    Subscription, load_kv_json, merge_same_account_credentials, monotonic_now_ms,
    next_account_id, qr, save_kv_json, session_has_credentials, upsert_subscription_tx,
};
use rand::Rng;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::io::ErrorKind;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use url::Url;
use yt_core::types::{PlaylistItem, VideoItem};

const MAX_SYNC_BODY_BYTES: usize = 32 * 1024 * 1024;
const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_FAILED_PIN_ATTEMPTS: u32 = 5;
const HOST_AUTO_STOP_SECS: u64 = 600;
const CONN_IO_TIMEOUT_SECS: u64 = 15;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SyncHistoryEntry {
    pub video: VideoItem,
    pub watched_at: i64,
    pub progress: f64,
    pub duration: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SyncPlaylist {
    pub name: String,
    #[serde(default)]
    pub protected: bool,
    #[serde(default)]
    pub yt_id: Option<String>,
    #[serde(default)]
    pub videos: Vec<VideoItem>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncPayload {
    pub version: u32,
    pub subscriptions: Vec<Subscription>,
    pub history: Vec<SyncHistoryEntry>,
    pub playlists: Vec<SyncPlaylist>,
    pub saved_playlists: Vec<PlaylistItem>,
    pub search_history: Vec<(String, i64)>,
    pub sub_manager_whitelist: Vec<String>,
    pub sub_manager_rules: SubCleanupRules,
    pub ratings: BTreeMap<String, i8>,
    pub settings: Settings,
    pub auth_session: Option<yt_core::AuthSession>,
    #[serde(default)]
    pub accounts_vault: Option<AccountsVault>,
}

impl Default for SyncPayload {
    fn default() -> Self {
        Self {
            version: 1,
            subscriptions: Vec::new(),
            history: Vec::new(),
            playlists: Vec::new(),
            saved_playlists: Vec::new(),
            search_history: Vec::new(),
            sub_manager_whitelist: Vec::new(),
            sub_manager_rules: SubCleanupRules::default(),
            ratings: BTreeMap::new(),
            settings: Settings::default(),
            auth_session: None,
            accounts_vault: None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncMergeStats {
    pub subscriptions_added: usize,
    pub history_merged: usize,
    pub playlists_merged: usize,
    pub playlist_videos_added: usize,
    pub saved_playlists_added: usize,
    pub search_history_added: usize,
    pub ratings_merged: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LanSyncInfo {
    pub host: String,
    pub port: u16,
    pub pin: String,
    pub sync_uri: String,
    pub qr_svg: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedSyncTarget {
    pub base_url: String,
    pub pin: Option<String>,
}

fn sync_err(kind: ErrorKind, msg: impl Into<String>) -> StoreError {
    StoreError::Io(std::io::Error::new(kind, msg.into()))
}

pub fn parse_sync_uri(target: &str) -> Result<ParsedSyncTarget> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return Err(sync_err(ErrorKind::InvalidInput, "empty sync target"));
    }

    if let Some(rest) = trimmed.strip_prefix("yt-sync://") {
        let normalized = format!("http://{rest}");
        let url = Url::parse(&normalized)
            .map_err(|e| sync_err(ErrorKind::InvalidInput, format!("invalid sync URI: {e}")))?;
        let host = url
            .host_str()
            .filter(|h| !h.is_empty())
            .ok_or_else(|| sync_err(ErrorKind::InvalidInput, "missing host in sync URI"))?;
        let port = url
            .port()
            .ok_or_else(|| sync_err(ErrorKind::InvalidInput, "missing port in sync URI"))?;
        let pin = url
            .path_segments()
            .and_then(|mut segs| segs.find(|s| !s.is_empty()))
            .map(str::to_string);
        let base_host = if host.contains(':') && !host.starts_with('[') {
            format!("[{host}]")
        } else {
            host.to_string()
        };
        return Ok(ParsedSyncTarget {
            base_url: format!("http://{base_host}:{port}"),
            pin,
        });
    }

    let with_scheme = if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    };
    let url = Url::parse(&with_scheme)
        .map_err(|e| sync_err(ErrorKind::InvalidInput, format!("invalid sync target: {e}")))?;
    let host = url
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| sync_err(ErrorKind::InvalidInput, "missing host in sync target"))?;
    let port = url
        .port()
        .ok_or_else(|| sync_err(ErrorKind::InvalidInput, "missing port in sync target"))?;
    let base_host = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    let pin = url
        .path_segments()
        .and_then(|mut segs| segs.find(|s| !s.is_empty()))
        .map(str::to_string);

    Ok(ParsedSyncTarget {
        base_url: format!("{}://{base_host}:{port}", url.scheme()),
        pin,
    })
}

fn sanitize_positive_f64(v: f64) -> f64 {
    if v.is_finite() && v > 0.0 { v } else { 0.0 }
}

fn merge_sync_history_tx(tx: &Connection, entry: &SyncHistoryEntry) -> Result<bool> {
    if entry.video.id.trim().is_empty() {
        return Ok(false);
    }
    let inc_json = serde_json::to_string(&entry.video)?;
    let inc_progress = sanitize_positive_f64(entry.progress);
    let inc_duration = sanitize_positive_f64(entry.duration)
        .max(entry.video.duration_secs.unwrap_or(0) as f64);

    let existing: Option<(String, i64, f64, f64)> = tx
        .query_row(
            "SELECT json, watched_at, progress, duration FROM history WHERE video_id=?1",
            [&entry.video.id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;

    match existing {
        None => {
            tx.execute(
                "INSERT INTO history(video_id, json, watched_at, progress, duration)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    entry.video.id,
                    inc_json,
                    entry.watched_at,
                    inc_progress,
                    inc_duration
                ],
            )?;
            Ok(true)
        }
        Some((cur_json, cur_watched_at, cur_progress, cur_duration)) => {
            let cur_p = sanitize_positive_f64(cur_progress);
            let cur_d = sanitize_positive_f64(cur_duration);
            let next_watched_at = cur_watched_at.max(entry.watched_at);
            let next_duration = cur_d.max(inc_duration);
            let next_progress = cur_p.max(inc_progress);
            let next_json =
                if entry.watched_at >= cur_watched_at && inc_json.len() >= cur_json.len() {
                    inc_json
                } else {
                    cur_json
                };

            let changed = next_watched_at != cur_watched_at
                || (next_progress - cur_p).abs() > f64::EPSILON
                || (next_duration - cur_d).abs() > f64::EPSILON;

            tx.execute(
                "UPDATE history SET json=?2, watched_at=?3, progress=?4, duration=?5 WHERE video_id=?1",
                params![
                    entry.video.id,
                    next_json,
                    next_watched_at,
                    next_progress,
                    next_duration
                ],
            )?;
            Ok(changed)
        }
    }
}

fn find_or_create_sync_playlist_tx(
    tx: &Connection,
    pl: &SyncPlaylist,
    now: i64,
) -> Result<i64> {
    let clean_yt_id = pl
        .yt_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if let Some(yid) = clean_yt_id
        && let Some(id) = tx
            .query_row(
                "SELECT id FROM playlists WHERE yt_id=?1 LIMIT 1",
                [yid],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
    {
        return Ok(id);
    }

    let name = pl.name.trim();
    let effective_name = if name.is_empty() { "Synced" } else { name };
    let existing: Option<(i64, Option<String>)> = tx
        .query_row(
            "SELECT id, yt_id FROM playlists
             WHERE name=?1 OR (protected=1 AND lower(name)=lower(?1))
             ORDER BY protected DESC, id ASC
             LIMIT 1",
            [effective_name],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;

    if let Some((id, cur_yt_id)) = existing {
        if cur_yt_id.is_none()
            && let Some(yid) = clean_yt_id
        {
            tx.execute("UPDATE playlists SET yt_id=?2 WHERE id=?1", params![id, yid])?;
        }
        return Ok(id);
    }

    tx.execute(
        "INSERT INTO playlists(name, created_at, protected, yt_id) VALUES (?1, ?2, 0, ?3)",
        params![effective_name, now, clean_yt_id],
    )?;
    Ok(tx.last_insert_rowid())
}

fn merge_sync_auth(store: &Store, incoming: &SyncPayload) -> bool {
    if let Some(inc_vault) = incoming
        .accounts_vault
        .as_ref()
        .filter(|v| !v.accounts.is_empty())
    {
        let _guard = store.write_lock.lock();
        let mut vault = store.accounts_vault_load();
        let was_signed_in = vault.active_id.is_some();
        let mut auth_updated = false;
        let mut mapped_active_id: Option<String> = None;

        for inc_acc in &inc_vault.accounts {
            if inc_acc.id.trim().is_empty() || !session_has_credentials(&inc_acc.session) {
                continue;
            }
            let local_id = if let Some(pos) = vault
                .accounts
                .iter()
                .position(|a| Store::sessions_match_same_account(&a.session, &inc_acc.session))
            {
                let acc = &mut vault.accounts[pos];
                let prev = acc.clone();
                merge_same_account_credentials(
                    &mut acc.session,
                    &mut acc.studio_oauth,
                    inc_acc.session.clone(),
                    inc_acc.studio_oauth.clone(),
                );
                acc.last_used_at = acc.last_used_at.max(inc_acc.last_used_at);
                if *acc != prev {
                    auth_updated = true;
                }
                acc.id.clone()
            } else {
                let now_ms = monotonic_now_ms(&vault.accounts);
                let id = next_account_id(now_ms);
                vault.accounts.push(SavedAccount {
                    id: id.clone(),
                    session: inc_acc.session.clone(),
                    studio_oauth: inc_acc.studio_oauth.clone(),
                    added_at: inc_acc.added_at.max(1),
                    last_used_at: inc_acc.last_used_at.max(1),
                });
                auth_updated = true;
                id
            };
            if inc_vault.active_id.as_deref() == Some(inc_acc.id.as_str()) {
                mapped_active_id = Some(local_id);
            }
        }

        if !was_signed_in && let Some(new_active) = mapped_active_id {
            vault.active_id = Some(new_active);
            auth_updated = true;
        }
        if auth_updated {
            store.accounts_vault_save(&vault);
        }
        return auth_updated;
    }

    if let Some(inc_auth) = incoming
        .auth_session
        .as_ref()
        .filter(|s| session_has_credentials(s))
    {
        let _guard = store.write_lock.lock();
        let mut vault = store.accounts_vault_load();
        if let Some(pos) = vault
            .accounts
            .iter()
            .position(|a| Store::sessions_match_same_account(&a.session, inc_auth))
        {
            let acc = &mut vault.accounts[pos];
            let prev = acc.clone();
            merge_same_account_credentials(
                &mut acc.session,
                &mut acc.studio_oauth,
                inc_auth.clone(),
                None,
            );
            let mut changed = *acc != prev;
            let matched_id = acc.id.clone();
            if vault.active_id.is_none() {
                vault.active_id = Some(matched_id);
                changed = true;
            }
            if changed {
                store.accounts_vault_save(&vault);
            }
            return changed;
        }

        let now_ms = monotonic_now_ms(&vault.accounts);
        let id = next_account_id(now_ms);
        let should_activate = vault.active_id.is_none();
        vault.accounts.push(SavedAccount {
            id: id.clone(),
            session: inc_auth.clone(),
            studio_oauth: None,
            added_at: now_ms,
            last_used_at: now_ms,
        });
        if should_activate {
            vault.active_id = Some(id);
        }
        store.accounts_vault_save(&vault);
        return true;
    }

    false
}

impl Store {
    pub fn export_sync_payload(&self, include_auth: bool) -> SyncPayload {
        let subscriptions = self.subscriptions();
        let history = self
            .history_list("", usize::MAX)
            .into_iter()
            .map(|h| SyncHistoryEntry {
                video: h.video,
                watched_at: h.watched_at,
                progress: h.progress,
                duration: h.duration,
            })
            .collect();
        let playlists = self
            .playlists()
            .into_iter()
            .map(|p| SyncPlaylist {
                name: p.name,
                protected: p.protected,
                yt_id: p.yt_id,
                videos: self.playlist_items(p.id),
            })
            .collect();
        let saved_playlists = self.saved_playlists();
        let search_history = self.search_history_entries();
        let mut sub_manager_whitelist: Vec<String> =
            self.subscription_whitelist().into_iter().collect();
        sub_manager_whitelist.sort();
        let sub_manager_rules = self.sub_cleanup_rules();
        let ratings = self.all_ratings();
        let settings = (*self.settings_snapshot()).clone();
        let (accounts_vault, auth_session) = if include_auth {
            let vault = self.accounts_vault_load();
            let session = self.auth_session_load();
            (Some(vault), session)
        } else {
            (None, None)
        };

        SyncPayload {
            version: 1,
            subscriptions,
            history,
            playlists,
            saved_playlists,
            search_history,
            sub_manager_whitelist,
            sub_manager_rules,
            ratings,
            settings,
            auth_session,
            accounts_vault,
        }
    }

    pub fn merge_sync_payload(
        &self,
        incoming: &SyncPayload,
        accept_auth: bool,
    ) -> (SyncMergeStats, bool) {
        let mut stats = SyncMergeStats::default();
        let now = yt_core::json::now_unix();

        {
            let mut conn = self.db.lock();
            let Ok(tx) = conn.transaction() else {
                return (stats, false);
            };

            for sub in &incoming.subscriptions {
                if upsert_subscription_tx(
                    &tx,
                    &sub.channel_id,
                    &sub.name,
                    sub.avatar.as_deref(),
                    now,
                ) {
                    stats.subscriptions_added += 1;
                }
            }

            for entry in &incoming.history {
                if matches!(merge_sync_history_tx(&tx, entry), Ok(true)) {
                    stats.history_merged += 1;
                }
            }

            for pl in &incoming.playlists {
                let Ok(pid) = find_or_create_sync_playlist_tx(&tx, pl, now) else {
                    continue;
                };
                stats.playlists_merged += 1;
                let mut next_pos: i64 = tx
                    .query_row(
                        "SELECT COALESCE(MAX(position), -1) + 1 FROM playlist_items WHERE playlist_id=?1",
                        [pid],
                        |r| r.get(0),
                    )
                    .unwrap_or(0);
                for v in &pl.videos {
                    if v.id.trim().is_empty() {
                        continue;
                    }
                    let Ok(json) = serde_json::to_string(v) else {
                        continue;
                    };
                    if let Ok(n) = tx.execute(
                        "INSERT OR IGNORE INTO playlist_items(playlist_id, video_id, json, added_at, position)
                         VALUES (?1, ?2, ?3, ?4, ?5)",
                        params![pid, v.id, json, now, next_pos],
                    ) && n > 0
                    {
                        stats.playlist_videos_added += n;
                        next_pos += 1;
                    }
                }
            }

            for sp in &incoming.saved_playlists {
                if sp.id.trim().is_empty() {
                    continue;
                }
                let Ok(json) = serde_json::to_string(sp) else {
                    continue;
                };
                if let Ok(n) = tx.execute(
                    "INSERT OR IGNORE INTO saved_playlists(playlist_id, json, added_at)
                     VALUES (?1, ?2, ?3)",
                    params![sp.id, json, now],
                ) {
                    stats.saved_playlists_added += n;
                }
            }

            for (raw_q, at) in &incoming.search_history {
                let trimmed = raw_q.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let existed = tx
                    .query_row(
                        "SELECT 1 FROM search_history WHERE query=?1",
                        [trimmed],
                        |_| Ok(()),
                    )
                    .optional()
                    .ok()
                    .flatten()
                    .is_some();
                if tx
                    .execute(
                        "INSERT INTO search_history(query, at) VALUES (?1, ?2)
                         ON CONFLICT(query) DO UPDATE SET at = MAX(search_history.at, excluded.at)",
                        params![trimmed, at],
                    )
                    .is_ok()
                    && !existed
                {
                    stats.search_history_added += 1;
                }
            }

            if !incoming.sub_manager_whitelist.is_empty() {
                let mut merged: HashSet<String> =
                    load_kv_json::<Vec<String>>(&tx, "sub_manager_whitelist")
                        .unwrap_or_default()
                        .into_iter()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect();
                for id in &incoming.sub_manager_whitelist {
                    let trimmed = id.trim();
                    if !trimmed.is_empty() {
                        merged.insert(trimmed.to_string());
                    }
                }
                let mut list: Vec<String> = merged.into_iter().collect();
                list.sort();
                let _ = save_kv_json(&tx, "sub_manager_whitelist", &list);
            }

            let _ = save_kv_json(&tx, "sub_manager_rules", &incoming.sub_manager_rules);

            for (vid, &r) in &incoming.ratings {
                let trimmed = vid.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let key = format!("rating:{trimmed}");
                let existing: Option<i8> = load_kv_json::<String>(&tx, &key)
                    .and_then(|s| s.trim().parse::<i8>().ok());
                let should_write = match existing {
                    None => true,
                    Some(0) => r != 0,
                    Some(_) => false,
                };
                if should_write && save_kv_json(&tx, &key, &r.to_string()).is_ok() {
                    stats.ratings_merged += 1;
                }
            }

            if let Err(err) = tx.commit() {
                tracing::warn!(error = %err, "failed to commit sync payload merge");
                return (stats, false);
            }
        }

        if let Err(err) = self.update_settings(|cur| {
            let window_width = cur.window_width;
            let window_height = cur.window_height;
            let window_x = cur.window_x;
            let window_y = cur.window_y;
            let window_maximized = cur.window_maximized;
            let minimize_to_tray = cur.minimize_to_tray;
            *cur = incoming.settings.clone();
            cur.window_width = window_width;
            cur.window_height = window_height;
            cur.window_x = window_x;
            cur.window_y = window_y;
            cur.window_maximized = window_maximized;
            cur.minimize_to_tray = minimize_to_tray;
        }) {
            tracing::warn!(error = %err, "failed to persist synced settings");
        }

        let auth_updated = if accept_auth {
            merge_sync_auth(self, incoming)
        } else {
            false
        };

        (stats, auth_updated)
    }
}

pub struct LanSyncHost {
    info: LanSyncInfo,
    stop_tx: watch::Sender<bool>,
    task: Option<JoinHandle<()>>,
}

impl LanSyncHost {
    pub fn info(&self) -> &LanSyncInfo {
        &self.info
    }

    pub fn stop(&mut self) {
        let _ = self.stop_tx.send(true);
        if let Some(handle) = self.task.take() {
            handle.abort();
        }
    }

    pub async fn start(
        store: Arc<Store>,
        include_auth: bool,
        on_synced: Arc<dyn Fn(SyncMergeStats, bool) + Send + Sync>,
    ) -> Result<Self> {
        let listener = TcpListener::bind("0.0.0.0:0").await?;
        let port = listener.local_addr()?.port();
        let host = detect_lan_ipv4();
        let pin = format!("{:06}", rand::rng().random_range(100_000u32..=999_999u32));
        let sync_uri = format!("yt-sync://{host}:{port}/{pin}");
        let qr_svg = qr::render_svg(&sync_uri).unwrap_or_default();
        let info = LanSyncInfo {
            host,
            port,
            pin: pin.clone(),
            sync_uri,
            qr_svg,
        };

        let (stop_tx, mut stop_rx) = watch::channel(false);
        let failed_attempts = Arc::new(AtomicU32::new(0));

        let task = tokio::spawn(async move {
            let deadline = tokio::time::sleep(Duration::from_secs(HOST_AUTO_STOP_SECS));
            tokio::pin!(deadline);

            loop {
                tokio::select! {
                    _ = &mut deadline => break,
                    res = stop_rx.changed() => {
                        if res.is_err() || *stop_rx.borrow() {
                            break;
                        }
                    }
                    accepted = listener.accept() => {
                        let Ok((stream, _addr)) = accepted else {
                            break;
                        };
                        let store = Arc::clone(&store);
                        let pin = pin.clone();
                        let failed_attempts = Arc::clone(&failed_attempts);
                        let on_synced = Arc::clone(&on_synced);
                        tokio::spawn(async move {
                            let _ = handle_connection(
                                stream,
                                &store,
                                &pin,
                                include_auth,
                                &failed_attempts,
                                &*on_synced,
                            )
                            .await;
                        });
                    }
                }
            }
        });

        Ok(Self {
            info,
            stop_tx,
            task: Some(task),
        })
    }
}

impl Drop for LanSyncHost {
    fn drop(&mut self) {
        self.stop();
    }
}

fn detect_lan_ipv4() -> String {
    std::net::UdpSocket::bind("0.0.0.0:0")
        .and_then(|sock| {
            sock.connect("1.1.1.1:80")?;
            sock.local_addr()
        })
        .ok()
        .map(|addr| addr.ip())
        .filter(|ip| ip.is_ipv4() && !ip.is_loopback())
        .map(|ip| ip.to_string())
        .unwrap_or_else(|| "127.0.0.1".to_string())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let len_match = a.len() == b.len();
    let mut diff = 0u8;
    for i in 0..a.len().min(b.len()) {
        diff |= a[i] ^ b[i];
    }
    len_match && diff == 0
}

struct HttpRequest {
    method: String,
    path: String,
    pin_header: Option<String>,
    body: Vec<u8>,
}

enum ParseError {
    BadRequest,
    PayloadTooLarge,
}

async fn read_http_request(stream: &mut TcpStream) -> std::result::Result<HttpRequest, ParseError> {
    let mut buf = Vec::with_capacity(4096);
    let mut tmp = [0u8; 4096];

    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        if buf.len() >= MAX_HEADER_BYTES {
            return Err(ParseError::BadRequest);
        }
        let n = tokio::time::timeout(
            Duration::from_secs(CONN_IO_TIMEOUT_SECS),
            stream.read(&mut tmp),
        )
        .await
        .map_err(|_| ParseError::BadRequest)?
        .map_err(|_| ParseError::BadRequest)?;
        if n == 0 {
            return Err(ParseError::BadRequest);
        }
        buf.extend_from_slice(&tmp[..n]);
    };

    let header_str = std::str::from_utf8(&buf[..header_end]).map_err(|_| ParseError::BadRequest)?;
    let mut lines = header_str.split("\r\n");
    let request_line = lines.next().ok_or(ParseError::BadRequest)?;
    let mut req_parts = request_line.split_whitespace();
    let method = req_parts.next().ok_or(ParseError::BadRequest)?.to_string();
    let target = req_parts.next().ok_or(ParseError::BadRequest)?;
    let path = target.split('?').next().unwrap_or(target).to_string();

    let mut content_length = 0usize;
    let mut pin_header = None;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                content_length = value
                    .trim()
                    .parse::<usize>()
                    .map_err(|_| ParseError::BadRequest)?;
            } else if name.eq_ignore_ascii_case("x-sync-pin") {
                pin_header = Some(value.trim().to_string());
            }
        }
    }

    if content_length > MAX_SYNC_BODY_BYTES {
        return Err(ParseError::PayloadTooLarge);
    }

    let body_start = header_end + 4;
    let mut body = buf[body_start..].to_vec();
    while body.len() < content_length {
        let remaining = content_length - body.len();
        let to_read = remaining.min(tmp.len());
        let n = tokio::time::timeout(
            Duration::from_secs(CONN_IO_TIMEOUT_SECS),
            stream.read(&mut tmp[..to_read]),
        )
        .await
        .map_err(|_| ParseError::BadRequest)?
        .map_err(|_| ParseError::BadRequest)?;
        if n == 0 {
            return Err(ParseError::BadRequest);
        }
        body.extend_from_slice(&tmp[..n]);
    }
    body.truncate(content_length);

    Ok(HttpRequest {
        method,
        path,
        pin_header,
        body,
    })
}

async fn write_http_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    content_type: &str,
    body: &[u8],
) -> std::io::Result<()> {
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    tokio::time::timeout(Duration::from_secs(CONN_IO_TIMEOUT_SECS), async {
        stream.write_all(head.as_bytes()).await?;
        stream.write_all(body).await?;
        stream.flush().await
    })
    .await
    .map_err(|_| std::io::Error::new(ErrorKind::TimedOut, "sync response write timed out"))?
}

async fn handle_connection(
    mut stream: TcpStream,
    store: &Store,
    pin: &str,
    include_auth: bool,
    failed_attempts: &AtomicU32,
    on_synced: &(dyn Fn(SyncMergeStats, bool) + Send + Sync),
) -> std::io::Result<()> {
    let req = match read_http_request(&mut stream).await {
        Ok(r) => r,
        Err(ParseError::PayloadTooLarge) => {
            return write_http_response(
                &mut stream,
                413,
                "Payload Too Large",
                "application/json",
                br#"{"error":"payload too large"}"#,
            )
            .await;
        }
        Err(ParseError::BadRequest) => {
            return write_http_response(
                &mut stream,
                400,
                "Bad Request",
                "application/json",
                br#"{"error":"bad request"}"#,
            )
            .await;
        }
    };

    if req.method == "GET" && req.path == "/health" {
        return write_http_response(&mut stream, 200, "OK", "application/json", br#"{"ok":true}"#)
            .await;
    }

    if req.method != "POST" || req.path != "/sync/exchange" {
        return write_http_response(
            &mut stream,
            404,
            "Not Found",
            "application/json",
            br#"{"error":"not found"}"#,
        )
        .await;
    }

    if failed_attempts.load(Ordering::Acquire) >= MAX_FAILED_PIN_ATTEMPTS {
        return write_http_response(
            &mut stream,
            429,
            "Too Many Requests",
            "application/json",
            br#"{"error":"too many failed PIN attempts"}"#,
        )
        .await;
    }

    let provided_pin = req.pin_header.as_deref().unwrap_or("");
    if !constant_time_eq(provided_pin.as_bytes(), pin.as_bytes()) {
        failed_attempts.fetch_add(1, Ordering::AcqRel);
        return write_http_response(
            &mut stream,
            401,
            "Unauthorized",
            "application/json",
            br#"{"error":"invalid PIN"}"#,
        )
        .await;
    }

    let Ok(incoming) = serde_json::from_slice::<SyncPayload>(&req.body) else {
        return write_http_response(
            &mut stream,
            400,
            "Bad Request",
            "application/json",
            br#"{"error":"invalid sync payload"}"#,
        )
        .await;
    };

    let (stats, auth_updated) = store.merge_sync_payload(&incoming, include_auth);
    let response_payload = store.export_sync_payload(include_auth);
    let Ok(body) = serde_json::to_vec(&response_payload) else {
        return write_http_response(
            &mut stream,
            500,
            "Internal Server Error",
            "application/json",
            br#"{"error":"failed to serialize sync payload"}"#,
        )
        .await;
    };

    let res = write_http_response(&mut stream, 200, "OK", "application/json", &body).await;
    on_synced(stats, auth_updated);
    res
}

pub async fn lan_sync_exchange(
    http: &reqwest::Client,
    store: &Store,
    target: &str,
    pin_override: Option<&str>,
    include_auth: bool,
) -> Result<(SyncMergeStats, bool)> {
    let parsed = parse_sync_uri(target)?;
    let pin = pin_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or(parsed.pin)
        .ok_or_else(|| sync_err(ErrorKind::InvalidInput, "missing sync PIN"))?;

    let payload = store.export_sync_payload(include_auth);
    let url = format!("{}/sync/exchange", parsed.base_url);
    let resp = http
        .post(&url)
        .header("X-Sync-Pin", &pin)
        .json(&payload)
        .send()
        .await
        .map_err(|e| sync_err(ErrorKind::Other, format!("sync request failed: {e}")))?;

    let status = resp.status();
    if !status.is_success() {
        let code = status.as_u16();
        let body = resp.text().await.unwrap_or_default();
        let kind = match code {
            401 | 429 => ErrorKind::PermissionDenied,
            _ => ErrorKind::Other,
        };
        return Err(sync_err(
            kind,
            format!("sync host returned HTTP {code}: {}", body.trim()),
        ));
    }

    let remote = resp
        .json::<SyncPayload>()
        .await
        .map_err(|e| sync_err(ErrorKind::InvalidData, format!("invalid sync response: {e}")))?;

    Ok(store.merge_sync_payload(&remote, include_auth))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{TempDir, sample_video};
    use std::sync::Mutex as StdMutex;
    use yt_core::{AuthSession, TvOAuthTokens, WebCookieSession};

    #[test]
    fn parse_sync_uri_handles_all_formats() {
        let p1 = parse_sync_uri("yt-sync://192.168.1.50:54321/123456").unwrap();
        assert_eq!(p1.base_url, "http://192.168.1.50:54321");
        assert_eq!(p1.pin.as_deref(), Some("123456"));

        let p2 = parse_sync_uri("http://127.0.0.1:4000").unwrap();
        assert_eq!(p2.base_url, "http://127.0.0.1:4000");
        assert_eq!(p2.pin, None);

        let p3 = parse_sync_uri("10.0.0.8:9090").unwrap();
        assert_eq!(p3.base_url, "http://10.0.0.8:9090");
        assert_eq!(p3.pin, None);

        assert!(parse_sync_uri("").is_err());
        assert!(parse_sync_uri("yt-sync://192.168.1.1").is_err());
    }

    #[tokio::test]
    async fn lan_sync_roundtrip_merges_and_enforces_security() {
        let dir_host = TempDir::new("sync_host");
        let host_store = Store::open(dir_host.path().to_path_buf()).unwrap();
        let dir_client = TempDir::new("sync_client");
        let client_store = Store::open(dir_client.path().to_path_buf()).unwrap();

        // Host desktop geometry & preferences
        host_store
            .update_settings(|s| {
                s.window_width = 1600;
                s.window_height = 900;
                s.window_x = Some(40);
                s.window_y = Some(50);
                s.window_maximized = true;
                s.minimize_to_tray = true;
                s.theme = "dark".into();
            })
            .unwrap();
        let mut v1 = sample_video("v1", "Shared Video", false);
        v1.duration_secs = Some(200);
        host_store.import_history_entry(&v1, 1000, 25.0, 200.0);
        host_store.subscribe("UC_HOST", "Host Channel", None);
        host_store.set_subscription_whitelisted("UC_HOST", true);
        let h_pid = host_store.playlist_create("Mix");
        host_store.playlist_set_yt_id(h_pid, Some("PL_MIX"));
        host_store.playlist_add(h_pid, &v1);

        // Host has TV auth; client has Web auth
        host_store.auth_session_save(Some(&AuthSession {
            tv: Some(TvOAuthTokens {
                access_token: "host_tv_access".into(),
                refresh_token: "host_tv_refresh".into(),
                expires_at: 9_999_999_999,
            }),
            ..Default::default()
        }));

        // Client has newer resume progress, different preferences, and different window geometry
        client_store
            .update_settings(|s| {
                s.window_width = 800;
                s.window_height = 600;
                s.window_x = None;
                s.window_y = None;
                s.window_maximized = false;
                s.minimize_to_tray = false;
                s.hide_shorts = true;
                s.language = "vi".into();
            })
            .unwrap();
        let mut v2 = sample_video("v2", "Client Video", false);
        v2.duration_secs = Some(300);
        client_store.import_history_entry(&v1, 2000, 120.0, 200.0);
        client_store.import_history_entry(&v2, 2100, 60.0, 300.0);
        client_store.subscribe("UC_CLIENT", "Client Channel", None);
        client_store.set_subscription_whitelisted("UC_CLIENT", true);
        let custom_rules = SubCleanupRules {
            remove_banned: false,
            remove_low_interaction: true,
            inactive_watch_days: 60,
            min_watched_videos: 2,
            remove_inactive_uploads: true,
            inactive_upload_days: 120,
        };
        client_store.save_sub_cleanup_rules(&custom_rules);
        client_store.search_history_add("client search");
        client_store.set_rating("v2", 1);
        let c_pid = client_store.playlist_create("Mix");
        client_store.playlist_set_yt_id(c_pid, Some("PL_MIX"));
        client_store.playlist_add(c_pid, &v2);

        let mut cookies = BTreeMap::new();
        cookies.insert("SAPISID".into(), "client_sapisid".into());
        cookies.insert("SID".into(), "client_sid".into());
        client_store.auth_session_save(Some(&AuthSession {
            web: Some(WebCookieSession {
                cookies,
                user_session_id: Some("client_uid".into()),
                channel_syncid: None,
                session_index: 0,
            }),
            ..Default::default()
        }));

        let callback_log: Arc<StdMutex<Vec<(SyncMergeStats, bool)>>> =
            Arc::new(StdMutex::new(Vec::new()));
        let cb_clone = Arc::clone(&callback_log);

        // 1) Opt-out of auth sync (include_auth = false)
        let mut host = LanSyncHost::start(
            Arc::clone(&host_store),
            false,
            Arc::new(move |stats, auth_updated| {
                cb_clone.lock().unwrap().push((stats, auth_updated));
            }),
        )
        .await
        .unwrap();

        let info = host.info().clone();
        assert!(info.sync_uri.starts_with("yt-sync://"));
        assert!(info.qr_svg.starts_with("<svg "));

        let http = reqwest::Client::new();
        let target = format!("yt-sync://127.0.0.1:{}/{}", info.port, info.pin);
        let (client_stats, client_auth_updated) =
            lan_sync_exchange(&http, &client_store, &target, None, false)
                .await
                .unwrap();

        assert!(!client_auth_updated);
        assert_eq!(client_stats.subscriptions_added, 1);
        assert!(client_store.is_subscribed("UC_HOST"));
        assert!(host_store.is_subscribed("UC_CLIENT"));

        // Host must preserve its desktop window geometry while applying non-window prefs
        let host_snap = host_store.settings_snapshot();
        assert_eq!(host_snap.window_width, 1600);
        assert_eq!(host_snap.window_height, 900);
        assert_eq!(host_snap.window_x, Some(40));
        assert_eq!(host_snap.window_y, Some(50));
        assert!(host_snap.window_maximized);
        assert!(host_snap.minimize_to_tray);
        assert!(host_snap.hide_shorts);
        assert_eq!(host_snap.language, "vi");

        // History resume progress merged to furthest (120.0) on both sides
        assert_eq!(host_store.progress_map().get("v1"), Some(&(120.0, 200.0)));
        assert_eq!(host_store.progress_map().get("v2"), Some(&(60.0, 300.0)));
        assert_eq!(client_store.progress_map().get("v1"), Some(&(120.0, 200.0)));

        // Whitelist, rules, search history, ratings, playlists merged
        assert!(host_store.subscription_whitelist().contains("UC_CLIENT"));
        assert!(client_store.subscription_whitelist().contains("UC_HOST"));
        assert_eq!(host_store.sub_cleanup_rules(), custom_rules);
        assert_eq!(host_store.rating("v2"), 1);
        assert_eq!(
            host_store.playlist_items(h_pid).len(),
            2,
            "playlist Mix should union v1 and v2"
        );
        assert_eq!(
            client_store.playlist_items(c_pid).len(),
            2,
            "client Mix should union v1 and v2"
        );

        // Auth must NOT have crossed when include_auth = false
        assert!(host_store.auth_session_load().unwrap().web.is_none());
        assert!(client_store.auth_session_load().unwrap().tv.is_none());
        assert_eq!(callback_log.lock().unwrap().len(), 1);
        assert!(!callback_log.lock().unwrap()[0].1);

        host.stop();

        // 2) Opt-in auth sync (include_auth = true) + wrong PIN 401 + 5-failure lockout 429
        let mut auth_host = LanSyncHost::start(
            Arc::clone(&host_store),
            true,
            Arc::new(|_, _| {}),
        )
        .await
        .unwrap();
        let auth_info = auth_host.info().clone();
        let base_target = format!("127.0.0.1:{}", auth_info.port);

        let (_c_stats2, c_auth2) = lan_sync_exchange(
            &http,
            &client_store,
            &base_target,
            Some(&auth_info.pin),
            true,
        )
        .await
        .unwrap();
        assert!(c_auth2);

        let host_auth = host_store.auth_session_load().unwrap();
        assert!(host_auth.tv.is_some());
        assert!(host_auth.web.is_none());
        let host_vault = host_store.accounts_vault_load();
        assert_eq!(host_vault.accounts.len(), 2);
        assert!(host_vault.accounts.iter().any(|a| a.session.tv.is_some() && a.session.web.is_none()));
        assert!(host_vault.accounts.iter().any(|a| a.session.web.is_some() && a.session.tv.is_none()));

        let client_auth = client_store.auth_session_load().unwrap();
        assert!(client_auth.web.is_some());
        assert!(client_auth.tv.is_none());
        let client_vault = client_store.accounts_vault_load();
        assert_eq!(client_vault.accounts.len(), 2);
        assert!(client_vault.accounts.iter().any(|a| a.session.web.is_some() && a.session.tv.is_none()));
        assert!(client_vault.accounts.iter().any(|a| a.session.tv.is_some() && a.session.web.is_none()));

        // 5 wrong PIN attempts -> 401, then 6th attempt (even with right PIN) -> 429
        for _ in 0..5 {
            let err = lan_sync_exchange(
                &http,
                &client_store,
                &base_target,
                Some("000000"),
                false,
            )
            .await
            .unwrap_err();
            assert!(
                err.to_string().contains("401"),
                "expected 401 error, got {err}"
            );
        }
        let locked_err = lan_sync_exchange(
            &http,
            &client_store,
            &base_target,
            Some(&auth_info.pin),
            false,
        )
        .await
        .unwrap_err();
        assert!(
            locked_err.to_string().contains("429"),
            "expected 429 lockout error, got {locked_err}"
        );

        auth_host.stop();
    }

    #[tokio::test]
    async fn lan_sync_merges_matching_identity_and_handles_legacy_auth_payload() {
        let dir_host = TempDir::new("sync_id_host");
        let host_store = Store::open(dir_host.path().to_path_buf()).unwrap();
        let dir_client = TempDir::new("sync_id_client");
        let client_store = Store::open(dir_client.path().to_path_buf()).unwrap();

        let shared_tv = AuthSession {
            tv: Some(TvOAuthTokens {
                access_token: "tv_acc".into(),
                refresh_token: "tv_ref".into(),
                expires_at: 9_999_999_999,
            }),
            account: Some(yt_core::AccountInfo {
                name: "Shared".into(),
                email: Some("shared@example.com".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let studio_tok = yt_core::StudioOAuthTokens {
            client_id: "cid".into(),
            client_secret: "sec".into(),
            access_token: "acc".into(),
            refresh_token: "ref".into(),
            expires_at: 9_999_999_999,
            ..Default::default()
        };
        let (host_shared_id, _) =
            host_store.account_upsert_and_activate(shared_tv, Some(studio_tok.clone()), false);

        let mut cookies = BTreeMap::new();
        cookies.insert("SAPISID".into(), "shared_sapisid".into());
        let shared_web = AuthSession {
            web: Some(WebCookieSession {
                cookies,
                user_session_id: Some("shared_uid".into()),
                channel_syncid: None,
                session_index: 0,
            }),
            account: Some(yt_core::AccountInfo {
                name: "Shared".into(),
                email: Some("SHARED@EXAMPLE.COM".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let other_web = AuthSession {
            web: Some(WebCookieSession {
                user_session_id: Some("other_uid".into()),
                ..Default::default()
            }),
            account: Some(yt_core::AccountInfo {
                name: "Other".into(),
                email: Some("other@example.com".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let _ = client_store.account_upsert_and_activate(shared_web, None, false);
        let (client_other_id, _) = client_store.account_upsert_and_activate(other_web, None, false);

        let mut host = LanSyncHost::start(Arc::clone(&host_store), true, Arc::new(|_, _| {}))
            .await
            .unwrap();
        let info = host.info().clone();
        let http = reqwest::Client::new();
        let target = format!("yt-sync://127.0.0.1:{}/{}", info.port, info.pin);
        let (_stats, auth_updated) = lan_sync_exchange(&http, &client_store, &target, None, true)
            .await
            .unwrap();
        assert!(auth_updated);
        host.stop();

        // Host keeps its active_id, merges Shared's TV + Web + Studio OAuth, and keeps Other separate.
        let host_vault = host_store.accounts_vault_load();
        assert_eq!(host_vault.active_id.as_deref(), Some(host_shared_id.as_str()));
        assert_eq!(host_vault.accounts.len(), 2);
        let merged_shared = host_vault.accounts.iter().find(|a| a.id == host_shared_id).unwrap();
        assert!(merged_shared.session.tv.is_some());
        assert!(merged_shared.session.web.is_some());
        assert_eq!(merged_shared.studio_oauth, Some(studio_tok));

        // Client keeps its active_id (Other) and receives TV + Studio OAuth on its Shared entry.
        let client_vault = client_store.accounts_vault_load();
        assert_eq!(client_vault.active_id.as_deref(), Some(client_other_id.as_str()));
        assert_eq!(client_vault.accounts.len(), 2);
        let client_other = client_vault.accounts.iter().find(|a| a.id == client_other_id).unwrap();
        assert!(client_other.session.tv.is_none());

        // Legacy auth_session-only payload: activates when signed out, saves separately when signed in.
        let dir_legacy = TempDir::new("sync_legacy_auth");
        let legacy_dst = Store::open(dir_legacy.path().to_path_buf()).unwrap();
        let legacy_payload_a = SyncPayload {
            auth_session: Some(AuthSession {
                web: Some(WebCookieSession {
                    user_session_id: Some("legacy_a".into()),
                    ..Default::default()
                }),
                account: Some(yt_core::AccountInfo {
                    name: "Legacy A".into(),
                    email: Some("la@example.com".into()),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        };
        let (_s1, upd1) = legacy_dst.merge_sync_payload(&legacy_payload_a, true);
        assert!(upd1);
        let vault_1 = legacy_dst.accounts_vault_load();
        assert_eq!(vault_1.accounts.len(), 1);
        let first_active = vault_1.active_id.clone().unwrap();

        let legacy_payload_b = SyncPayload {
            auth_session: Some(AuthSession {
                tv: Some(TvOAuthTokens {
                    refresh_token: "legacy_b_rt".into(),
                    ..Default::default()
                }),
                account: Some(yt_core::AccountInfo {
                    name: "Legacy B".into(),
                    email: Some("lb@example.com".into()),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        };
        let (_s2, upd2) = legacy_dst.merge_sync_payload(&legacy_payload_b, true);
        assert!(upd2);
        let vault_2 = legacy_dst.accounts_vault_load();
        assert_eq!(vault_2.accounts.len(), 2);
        assert_eq!(vault_2.active_id.as_deref(), Some(first_active.as_str()));
        assert!(legacy_dst.auth_session_load().unwrap().tv.is_none());
    }
}
