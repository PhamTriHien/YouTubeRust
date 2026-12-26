use eframe::egui;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};
use yt_core::{
    AccountInfo, ChannelAccount, ChannelItem, HomeChip, Item, PlaylistItem, ResolvedUrl,
    SearchFilter, StreamInfo, StreamSource, VideoItem, WatchInfo, YtClient,
};
use yt_proxy::StreamProxy;
use yt_services::{
    InstalledAction, ReleaseInfo, RydVotes, ServicesClient, SponsorSegment, UpdateCheckOutcome,
    UpdateProgress,
};
use yt_store::downloads::{DownloadJobSnapshot, DownloadManager};
use yt_store::uploads::{UploadJobSnapshot, UploadManager};
use yt_store::{AccountsVault, SavedAccount, Settings, Store, settings_to_client_config};

pub const FEED_SNAPSHOT_TTL: Duration = Duration::from_secs(300);
pub const FEED_SNAPSHOT_MAX_ENTRIES: usize = 6;
pub const FEED_SNAPSHOT_MAX_ITEMS: usize = 120;
pub const NAV_HISTORY_MAX: usize = 50;
pub const AUTOPLAY_QUEUE_MAX: usize = 300;
pub const OFFLINE_MAP_MAX: usize = 256;
pub const TOAST_DURATION: Duration = Duration::from_millis(2600);

#[derive(Debug, Clone, PartialEq)]
pub enum Route {
    Home,
    Shorts {
        video_id: Option<String>,
    },
    Search {
        query: String,
        filter: SearchFilter,
    },
    Watch {
        video_id: String,
        playlist_id: Option<String>,
        start_secs: Option<f64>,
    },
    Channel {
        channel_id: String,
    },
    Playlist {
        playlist_id: String,
    },
    Subscriptions,
    Library {
        tab: String,
    },
    Downloads,
    Studio {
        tab: String,
    },
    Settings,
}

impl Route {
    pub fn watch(video_id: impl Into<String>, playlist_id: Option<String>) -> Self {
        Self::Watch {
            video_id: video_id.into(),
            playlist_id,
            start_secs: None,
        }
    }

    pub fn library_history() -> Self {
        Self::Library {
            tab: "history".into(),
        }
    }

    pub fn studio(tab: impl Into<String>) -> Self {
        Self::Studio { tab: tab.into() }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ToastMessage {
    pub seq: u64,
    pub text: String,
    pub is_error: bool,
    pub created_at: Instant,
}

#[derive(Clone, Debug)]
pub struct FeedSnapshot {
    pub auth_ver: u64,
    pub selected_tab: String,
    pub active_chip_title: Option<String>,
    pub selected_chip: Option<(Option<String>, Option<String>)>,
    pub home_chips: Vec<HomeChip>,
    pub items: Vec<Item>,
    pub continuation: Option<String>,
    pub updated_at: Instant,
}

#[derive(Clone, Debug)]
pub struct FeedSnapshotEntry {
    pub snap: FeedSnapshot,
    pub region: String,
    pub language: String,
}

pub enum AppEvent {
    Toast {
        text: String,
        is_error: bool,
    },
    Navigate(Route),
    AuthSwapped {
        account_id: Option<String>,
        clear_feed: bool,
    },
    AuthRefreshed,
    CloudSubscriptions(Vec<ChannelItem>),
    CloudPlaylists {
        owned: Vec<PlaylistItem>,
        saved: Vec<PlaylistItem>,
    },
    CloudSearchHistory(Vec<String>),
    UnseenNotifs(u64),
    ActiveUploads(usize),
    UpdateCheckResult(Result<UpdateCheckOutcome, String>),
    UpdateProgress(UpdateProgress),
    UpdateInstallDone(Result<InstalledAction, String>),
    DownloadsChanged(Vec<DownloadJobSnapshot>),
    UploadsChanged(Vec<UploadJobSnapshot>),
    SettingsChanged(Settings),
    StreamsLoaded {
        epoch: u64,
        tick: u64,
        res: Result<Box<StreamInfo>, String>,
    },
    WatchLoaded {
        epoch: u64,
        video_id: String,
        res: Result<Box<WatchInfo>, String>,
    },
    SponsorSegmentsLoaded {
        epoch: u64,
        segments: Vec<SponsorSegment>,
    },
    RydLoaded {
        epoch: u64,
        ryd: RydVotes,
    },
    FallbackStreamsLoaded {
        epoch: u64,
        source_excluded: StreamSource,
        res: Result<Box<StreamInfo>, String>,
    },
    Custom(Box<dyn std::any::Any + Send>),
}

#[derive(Clone)]
pub struct AppServices {
    pub store: Arc<Store>,
    pub yt: YtClient,
    pub proxy: Arc<StreamProxy>,
    pub services: ServicesClient,
    pub downloads: Arc<DownloadManager>,
    pub uploads: Arc<UploadManager>,
    pub rt: Arc<tokio::runtime::Runtime>,
    pub network_gen: Arc<tokio::sync::watch::Sender<u64>>,
    pub feed_snapshots: Arc<parking_lot::Mutex<HashMap<String, FeedSnapshotEntry>>>,
    pub tx: Sender<AppEvent>,
    pub egui_ctx: Arc<parking_lot::Mutex<egui::Context>>,
}

fn insert_feed_snapshot_at(
    snapshots: &mut HashMap<String, FeedSnapshotEntry>,
    key: String,
    mut snap: FeedSnapshot,
    region: String,
    language: String,
    now: Instant,
) {
    if snap.items.len() > FEED_SNAPSHOT_MAX_ITEMS {
        snap.items.truncate(FEED_SNAPSHOT_MAX_ITEMS);
        snap.continuation = None;
    }
    let entry = FeedSnapshotEntry {
        snap,
        region,
        language,
    };
    snapshots.retain(|_, v| now.saturating_duration_since(v.snap.updated_at) < FEED_SNAPSHOT_TTL);
    while !snapshots.contains_key(&key) && snapshots.len() >= FEED_SNAPSHOT_MAX_ENTRIES {
        let Some(oldest_key) = snapshots
            .iter()
            .min_by_key(|(_, v)| v.snap.updated_at)
            .map(|(k, _)| k.clone())
        else {
            break;
        };
        snapshots.remove(&oldest_key);
    }
    snapshots.insert(key, entry);
}

pub fn session_caption_cookie(yt: &YtClient) -> Option<String> {
    if !yt.has_web_auth() {
        return None;
    }
    let web = yt.auth_session().web?;
    if web.cookies.is_empty() {
        return None;
    }
    Some(
        web.cookies
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; "),
    )
}

impl AppServices {
    pub fn emit(&self, ev: AppEvent) {
        let _ = self.tx.send(ev);
        self.egui_ctx.lock().request_repaint();
    }

    pub fn get_feed_snapshot(&self, key: &str, auth_ver: u64) -> Option<FeedSnapshot> {
        let st = self.store.settings_snapshot();
        let guard = self.feed_snapshots.lock();
        let entry = guard.get(key)?;
        if entry.snap.auth_ver == auth_ver
            && entry.region == st.region
            && entry.language == st.language
            && entry.snap.updated_at.elapsed() < FEED_SNAPSHOT_TTL
        {
            Some(entry.snap.clone())
        } else {
            None
        }
    }

    pub fn put_feed_snapshot(&self, key: String, snap: FeedSnapshot) {
        let st = self.store.settings_snapshot();
        let mut guard = self.feed_snapshots.lock();
        insert_feed_snapshot_at(
            &mut guard,
            key,
            snap,
            st.region.clone(),
            st.language.clone(),
            Instant::now(),
        );
    }

    pub fn clear_feed_snapshots(&self) {
        self.feed_snapshots.lock().clear();
    }

    pub fn sync_http_clients(&self) {
        self.proxy
            .update_http_clients(self.yt.stream_http_clients());
        self.services.update_http_client(self.yt.http_client());
    }

    pub fn sync_caption_cookie(&self) {
        self.proxy.set_caption_cookie(session_caption_cookie(&self.yt));
    }

    pub fn reset_network_state(&self, system_proxy_override: Option<Option<String>>) {
        let mut rebuilt = false;
        if let Some(sp) = system_proxy_override {
            match self.yt.set_system_proxy(sp) {
                Ok(changed) => rebuilt = changed,
                Err(err) => {
                    tracing::warn!(error = %err, "failed to apply system proxy");
                }
            }
        }
        if !rebuilt
            && let Err(err) = self.yt.reset_network_state()
        {
            tracing::warn!(error = %err, "failed to reset network state");
        }
        self.sync_http_clients();
    }

    pub fn apply_settings(&self, f: impl FnOnce(&mut Settings)) -> Settings {
        let prev = self.store.settings_snapshot();
        let updated = match self.store.update_settings(f) {
            Ok(s) => s,
            Err(err) => {
                tracing::warn!(error = %err, "failed to save settings");
                self.store.settings_snapshot()
            }
        };
        let feed_invalidated = prev.region != updated.region
            || prev.language != updated.language
            || prev.hide_shorts != updated.hide_shorts
            || prev.proxy != updated.proxy;
        let cfg = settings_to_client_config(&updated);
        if let Err(err) = self.yt.update_config(cfg) {
            tracing::warn!(error = %err, "failed to update HTTP client configuration");
        } else {
            self.sync_http_clients();
        }
        if feed_invalidated {
            self.clear_feed_snapshots();
        }
        let out = (*updated).clone();
        self.emit(AppEvent::SettingsChanged(out.clone()));
        out
    }
}

pub fn push_nav_history(
    hist: &mut Vec<Route>,
    ids: &mut Vec<u64>,
    next_id: &mut u64,
    cur_idx: usize,
    route: Route,
    max_len: usize,
) -> usize {
    let keep = cur_idx.saturating_add(1);
    hist.truncate(keep);
    ids.truncate(keep);
    let id = *next_id;
    *next_id = next_id.saturating_add(1).max(1);
    hist.push(route);
    ids.push(id);
    if hist.len() > max_len {
        let excess = hist.len() - max_len;
        hist.drain(..excess);
        let id_excess = excess.min(ids.len());
        ids.drain(..id_excess);
    }
    hist.len().saturating_sub(1)
}

#[derive(Clone, Debug)]
pub struct NavState {
    pub history: Vec<Route>,
    pub history_ids: Vec<u64>,
    pub next_nav_id: u64,
    pub index: usize,
    pub sidebar_collapsed: bool,
    pub subs_ver: u64,
    pub playlists_ver: u64,
    pub home_refresh_tick: u64,
    pub search_input: String,
    pub search_focused: bool,
    pub toast: Option<ToastMessage>,
    pub toast_seq: u64,
}

impl Default for NavState {
    fn default() -> Self {
        Self::new()
    }
}

impl NavState {
    pub fn new() -> Self {
        Self {
            history: vec![Route::Home],
            history_ids: vec![1],
            next_nav_id: 2,
            index: 0,
            sidebar_collapsed: false,
            subs_ver: 0,
            playlists_ver: 0,
            home_refresh_tick: 0,
            search_input: String::new(),
            search_focused: false,
            toast: None,
            toast_seq: 0,
        }
    }

    pub fn current(&self) -> &Route {
        static HOME: Route = Route::Home;
        self.history.get(self.index).unwrap_or(&HOME)
    }

    pub fn current_nav_id(&self) -> u64 {
        *self.history_ids.get(self.index).unwrap_or(&0)
    }

    pub fn can_back(&self) -> bool {
        self.index > 0
    }

    pub fn can_forward(&self) -> bool {
        self.index + 1 < self.history.len()
    }

    pub fn navigate(&mut self, route: Route) {
        if *self.current() == route {
            if matches!(route, Route::Watch { start_secs: Some(_), .. }) {
                let id = self.next_nav_id;
                self.next_nav_id = self.next_nav_id.saturating_add(1).max(1);
                if let Some(slot) = self.history_ids.get_mut(self.index) {
                    *slot = id;
                }
            }
            return;
        }
        self.index = push_nav_history(
            &mut self.history,
            &mut self.history_ids,
            &mut self.next_nav_id,
            self.index,
            route,
            NAV_HISTORY_MAX,
        );
    }

    pub fn back(&mut self) {
        if self.index > 0 {
            self.index -= 1;
        }
    }

    pub fn forward(&mut self) {
        if self.index + 1 < self.history.len() {
            self.index += 1;
        }
    }

    pub fn minimize_to_previous_or_home(&mut self) {
        let target_idx = self.history.get(..self.index).and_then(|prefix| {
            prefix
                .iter()
                .rposition(|r| !matches!(r, Route::Watch { .. } | Route::Shorts { .. }))
        });
        if let Some(pos) = target_idx {
            self.index = pos;
        } else {
            self.navigate(Route::Home);
        }
    }

    pub fn show_toast(&mut self, text: impl Into<String>, is_error: bool) {
        let seq = self.toast_seq.wrapping_add(1);
        self.toast_seq = seq;
        self.toast = Some(ToastMessage {
            seq,
            text: text.into(),
            is_error,
            created_at: Instant::now(),
        });
    }

    pub fn tick_toast(&mut self) {
        if self
            .toast
            .as_ref()
            .is_some_and(|t| t.created_at.elapsed() >= TOAST_DURATION)
        {
            self.toast = None;
        }
    }

    pub fn bump_subs(&mut self) {
        self.subs_ver = self.subs_ver.wrapping_add(1);
    }

    pub fn bump_playlists(&mut self) {
        self.playlists_ver = self.playlists_ver.wrapping_add(1);
    }

    pub fn bump_home_refresh(&mut self) {
        self.home_refresh_tick = self.home_refresh_tick.wrapping_add(1);
    }

    pub fn toggle_sidebar(&mut self) {
        self.sidebar_collapsed = !self.sidebar_collapsed;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AuthModalMode {
    #[default]
    AddAccount,
    ConnectActive,
}

#[derive(Clone, Debug, Default)]
pub struct AuthState {
    pub signed_in: bool,
    pub has_web: bool,
    pub has_tv: bool,
    pub has_studio_oauth: bool,
    pub account: Option<AccountInfo>,
    pub channels: Vec<ChannelAccount>,
    pub accounts: Vec<SavedAccount>,
    pub active_account_id: Option<String>,
    pub active_page_id: Option<String>,
    pub version: u64,
    pub unseen_notifs: u64,
    pub active_uploads: usize,
    pub cloud_subscriptions: Vec<ChannelItem>,
    pub cloud_owned_playlists: Vec<PlaylistItem>,
    pub cloud_saved_playlists: Vec<PlaylistItem>,
    pub cloud_search_history: Vec<String>,
    pub show_modal: bool,
    pub modal_mode: AuthModalMode,
}

impl AuthState {
    pub fn from_client(yt: &YtClient, store: &Store, active_uploads: usize) -> Self {
        let sess = yt.auth_session();
        let vault = store.accounts_vault_load();
        Self {
            signed_in: yt.is_signed_in(),
            has_web: yt.has_web_auth(),
            has_tv: yt.has_tv_auth(),
            has_studio_oauth: yt.has_studio_oauth(),
            account: sess.account,
            channels: sess.channels,
            accounts: vault.accounts,
            active_account_id: vault.active_id,
            active_page_id: sess.active_page_id,
            version: 0,
            unseen_notifs: 0,
            active_uploads,
            cloud_subscriptions: Vec::new(),
            cloud_owned_playlists: Vec::new(),
            cloud_saved_playlists: Vec::new(),
            cloud_search_history: Vec::new(),
            show_modal: false,
            modal_mode: AuthModalMode::AddAccount,
        }
    }

    pub fn apply_vault(&mut self, vault: AccountsVault, yt: &YtClient) {
        let sess = yt.auth_session();
        let has_web = yt.has_web_auth();
        self.signed_in = yt.is_signed_in();
        self.has_web = has_web;
        self.has_tv = yt.has_tv_auth();
        self.has_studio_oauth = yt.has_studio_oauth();
        self.account = sess.account;
        self.channels = sess.channels;
        self.active_page_id = sess.active_page_id;
        self.accounts = vault.accounts;
        self.active_account_id = vault.active_id;
        if !has_web {
            self.unseen_notifs = 0;
        }
        self.version = self.version.wrapping_add(1);
    }

    pub fn sync_from_client(&mut self, yt: &YtClient, store: &Store) {
        let sess = yt.auth_session();
        let signed = yt.is_signed_in();
        let studio = yt.studio_oauth();
        let vault = store.account_sync_active(
            if signed { Some(&sess) } else { None },
            studio.as_ref(),
        );
        self.apply_vault(vault, yt);
    }

    pub fn clear_cloud_playlists(&mut self) {
        self.cloud_owned_playlists.clear();
        self.cloud_saved_playlists.clear();
    }

    pub fn clear_cloud_data(&mut self) {
        self.clear_cloud_playlists();
        self.cloud_subscriptions.clear();
        self.cloud_search_history.clear();
    }

    pub fn set_channel_subscribed(&mut self, ch: ChannelItem, subscribed: bool) {
        if ch.id.is_empty() {
            return;
        }
        if subscribed {
            if let Some(existing) = self.cloud_subscriptions.iter_mut().find(|c| c.id == ch.id) {
                let prev_name = existing.name.clone();
                let prev_avatar = existing.avatar.clone();
                *existing = ch;
                if existing.name.trim().is_empty() && !prev_name.trim().is_empty() {
                    existing.name = prev_name;
                }
                if existing.avatar.is_none() && prev_avatar.is_some() {
                    existing.avatar = prev_avatar;
                }
            } else {
                self.cloud_subscriptions.insert(0, ch);
            }
        } else {
            self.cloud_subscriptions.retain(|c| c.id != ch.id);
        }
    }

    pub fn is_channel_subscribed(&self, channel_id: &str) -> bool {
        !channel_id.is_empty() && self.cloud_subscriptions.iter().any(|c| c.id == channel_id)
    }

    pub fn record_cloud_search_query(&mut self, q: &str) {
        if !self.signed_in {
            return;
        }
        let trimmed = q.trim();
        if trimmed.is_empty() {
            return;
        }
        self.cloud_search_history
            .retain(|entry| !entry.eq_ignore_ascii_case(trimmed));
        self.cloud_search_history.insert(0, trimmed.to_string());
        self.cloud_search_history.truncate(20);
    }

    pub fn open_add_account(&mut self) {
        self.modal_mode = AuthModalMode::AddAccount;
        self.show_modal = true;
    }

    pub fn open_connect_method(&mut self) {
        self.modal_mode = if self.signed_in {
            AuthModalMode::ConnectActive
        } else {
            AuthModalMode::AddAccount
        };
        self.show_modal = true;
    }
}

#[derive(Clone, Debug, Default)]
pub struct UpdateState {
    pub available: Option<ReleaseInfo>,
    pub checking: bool,
    pub downloading: bool,
    pub progress: Option<UpdateProgress>,
    pub error: Option<String>,
    pub status: Option<String>,
    pub dismissed: bool,
    pub last_checked_unix: Option<i64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ActiveMedia {
    pub video: VideoItem,
    pub watch: Option<Arc<WatchInfo>>,
    pub stream: Option<Arc<StreamInfo>>,
    pub segments: Arc<[SponsorSegment]>,
    pub ryd: Option<RydVotes>,
    pub playlist_id: Option<String>,
    pub offline_playback: Option<(PathBuf, bool)>,
    pub offline_subtitle: Option<(PathBuf, String)>,
}

pub type OfflineEntryMeta = (PathBuf, bool, Option<(PathBuf, String)>);

#[derive(Clone, Debug, Default)]
pub struct QueueState {
    pub active: Option<ActiveMedia>,
    pub queue: Vec<VideoItem>,
    pub queue_index: usize,
    pub queue_user_modified: bool,
    pub shuffle: bool,
    pub shuffle_order: Vec<usize>,
    pub shuffle_pos: usize,
    pub repeat_mode: u8,
    pub show_queue: bool,
    pub force_mini: bool,
    pub theater: bool,
    pub is_fullscreen: bool,
    pub pip_window: bool,
    pub audio_only: bool,
    pub loop_playback: bool,
    pub load_epoch: u64,
    pub reload_tick: u64,
    pub initial_seek: Option<f64>,
    pub offline_map: HashMap<String, OfflineEntryMeta>,
}

pub fn build_shuffled_order(len: usize, current_idx: usize) -> Vec<usize> {
    let mut order: Vec<usize> = (0..len).filter(|&i| i != current_idx).collect();
    let mut seed = yt_core::json::now_unix().unsigned_abs().max(1) ^ ((len as u64) << 17);
    for i in (1..order.len()).rev() {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let j = (seed as usize) % (i + 1);
        order.swap(i, j);
    }
    let mut full = Vec::with_capacity(len);
    if current_idx < len {
        full.push(current_idx);
    }
    full.extend(order);
    full
}

fn build_random_order(len: usize) -> Vec<usize> {
    let mut order: Vec<usize> = (0..len).collect();
    let mut seed =
        yt_core::json::now_unix().unsigned_abs().max(1) ^ ((len as u64) << 19) ^ 0x9E37_79B9;
    for i in (1..order.len()).rev() {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let j = (seed as usize) % (i + 1);
        order.swap(i, j);
    }
    order
}

pub fn shuffle_insert_next(
    order: &mut Vec<usize>,
    shuffle_pos: &mut usize,
    existing_idx: Option<usize>,
    dst_idx: usize,
    queue_detached: bool,
) {
    if let Some(existing) = existing_idx {
        if let Some(old_spos) = order.iter().position(|&x| x == existing) {
            order.remove(old_spos);
            if old_spos < *shuffle_pos {
                *shuffle_pos = shuffle_pos.saturating_sub(1);
            }
        }
        for entry in order.iter_mut() {
            let after_rm = if *entry > existing {
                *entry - 1
            } else {
                *entry
            };
            *entry = if after_rm >= dst_idx {
                after_rm + 1
            } else {
                after_rm
            };
        }
    } else {
        for entry in order.iter_mut() {
            if *entry >= dst_idx {
                *entry += 1;
            }
        }
    }

    if order.is_empty() {
        order.push(dst_idx);
        *shuffle_pos = 0;
    } else {
        let insert_at = if queue_detached {
            (*shuffle_pos).min(order.len())
        } else {
            (*shuffle_pos + 1).min(order.len())
        };
        order.insert(insert_at, dst_idx);
    }
}

pub fn shuffle_remove_at(order: &mut Vec<usize>, shuffle_pos: &mut usize, idx: usize) {
    let removed_spos = order.iter().position(|&x| x == idx);
    if let Some(sp) = removed_spos {
        order.remove(sp);
        if order.is_empty() {
            *shuffle_pos = 0;
        } else if sp < *shuffle_pos {
            *shuffle_pos = shuffle_pos.saturating_sub(1);
        }
    }
    for entry in order.iter_mut() {
        if *entry > idx {
            *entry -= 1;
        }
    }
}

fn shuffle_place_at_end(order: &mut Vec<usize>, shuffle_pos: &mut usize, idx: usize) {
    order.retain(|&x| x != idx);
    order.push(idx);
    *shuffle_pos = order.len().saturating_sub(1);
}

pub fn trim_autoplay_queue<T>(
    queue: &mut Vec<T>,
    queue_index: &mut usize,
    shuffle_order: &mut Vec<usize>,
    shuffle_pos: &mut usize,
    max_len: usize,
) -> usize {
    if queue.len() <= max_len || *queue_index == 0 {
        return 0;
    }
    let trim = (queue.len() - max_len).min(*queue_index);
    if trim == 0 {
        return 0;
    }
    queue.drain(..trim);
    *queue_index -= trim;
    if !shuffle_order.is_empty() {
        let old_pos = *shuffle_pos;
        let mut removed_before = 0usize;
        let mut new_order = Vec::with_capacity(shuffle_order.len().saturating_sub(trim));
        for (spos, &q_idx) in shuffle_order.iter().enumerate() {
            if q_idx < trim {
                if spos < old_pos {
                    removed_before += 1;
                }
            } else {
                new_order.push(q_idx - trim);
            }
        }
        *shuffle_order = new_order;
        if shuffle_order.is_empty() {
            *shuffle_pos = 0;
        } else {
            *shuffle_pos = old_pos
                .saturating_sub(removed_before)
                .min(shuffle_order.len() - 1);
        }
    }
    trim
}

pub fn shuffle_move_pos(order: &mut [usize], pos: &mut usize, from_spos: usize, to_spos: usize) {
    if from_spos >= order.len() || to_spos >= order.len() || from_spos == to_spos {
        return;
    }
    if from_spos < to_spos {
        order[from_spos..=to_spos].rotate_left(1);
        if *pos == from_spos {
            *pos = to_spos;
        } else if *pos > from_spos && *pos <= to_spos {
            *pos -= 1;
        }
    } else {
        order[to_spos..=from_spos].rotate_right(1);
        if *pos == from_spos {
            *pos = to_spos;
        } else if *pos >= to_spos && *pos < from_spos {
            *pos += 1;
        }
    }
}

fn remove_queue_transition(
    old_len: usize,
    cur: usize,
    detached: bool,
    has_active: bool,
    idx: usize,
) -> Option<(usize, bool)> {
    if idx >= old_len {
        return None;
    }
    let new_len = old_len - 1;
    if new_len == 0 {
        Some((0, has_active))
    } else if idx < cur {
        Some((cur - 1, detached))
    } else if idx == cur {
        Some((cur.min(new_len - 1), true))
    } else {
        Some((cur, detached))
    }
}

fn clear_queue_transition(
    retained_len: usize,
    has_active: bool,
) -> (usize, bool, Vec<usize>, usize) {
    if retained_len == 0 {
        (0, has_active, Vec::new(), 0)
    } else {
        (0, false, (0..retained_len).collect(), 0)
    }
}

fn shuffle_next_slot(
    order: &[usize],
    pos: usize,
    q_len: usize,
    cur: usize,
    repeat_mode: u8,
    detached: bool,
) -> Option<(usize, Option<usize>)> {
    if q_len == 0 {
        return None;
    }
    if order.len() == q_len {
        if detached && pos < order.len() {
            return Some((order[pos], Some(pos)));
        }
        if !detached && pos + 1 < order.len() {
            return Some((order[pos + 1], Some(pos + 1)));
        }
        if repeat_mode == 1 && !order.is_empty() {
            return Some((order[0], Some(0)));
        }
        return None;
    }
    if detached && cur < q_len {
        return Some((cur, None));
    }
    if let Some(next_idx) = (0..q_len).find(|&i| i != cur) {
        return Some((next_idx, None));
    }
    if repeat_mode == 1 {
        return Some((0, None));
    }
    None
}

type NextCandidate = (usize, VideoItem, Option<String>, bool, Option<usize>);

impl QueueState {
    pub fn active_video_id(&self) -> Option<String> {
        self.active.as_ref().map(|a| a.video.id.clone())
    }

    pub fn is_offline_session(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|a| a.offline_playback.is_some())
    }

    pub fn is_queue_detached(&self) -> bool {
        let Some(active) = self.active.as_ref() else {
            return false;
        };
        match self.queue.get(self.queue_index) {
            Some(cur) => cur.id != active.video.id,
            None => true,
        }
    }

    fn activate_queue_target(
        &mut self,
        video: VideoItem,
        playlist_id: Option<String>,
        preserve_mini: bool,
        offline_session: bool,
    ) {
        if !preserve_mini {
            self.force_mini = false;
        }
        self.initial_seek = None;
        let (offline_playback, offline_subtitle) = if offline_session {
            match self.offline_map.get(&video.id).cloned() {
                Some((p, is_hls, sub)) => (Some((p, is_hls)), sub),
                None => (None, None),
            }
        } else {
            (None, None)
        };
        self.active = Some(ActiveMedia {
            video,
            watch: None,
            stream: None,
            segments: Arc::default(),
            ryd: None,
            playlist_id,
            offline_playback,
            offline_subtitle,
        });
        self.load_epoch = self.load_epoch.wrapping_add(1);
    }

    pub fn open_short(&mut self, video: VideoItem) {
        self.force_mini = false;
        self.initial_seek = None;
        self.active = Some(ActiveMedia {
            video,
            watch: None,
            stream: None,
            segments: Arc::default(),
            ryd: None,
            playlist_id: None,
            offline_playback: None,
            offline_subtitle: None,
        });
        self.load_epoch = self.load_epoch.wrapping_add(1);
    }

    pub fn open_video(&mut self, video: VideoItem, playlist_id: Option<String>) {
        self.force_mini = false;
        self.initial_seek = None;

        if let Some(pos) = self.queue.iter().position(|v| v.id == video.id) {
            self.queue_index = pos;
        } else if self.queue.is_empty() {
            self.queue.push(video.clone());
            self.queue_index = 0;
        } else {
            let insert_at = (self.queue_index + 1).min(self.queue.len());
            self.queue.insert(insert_at, video.clone());
            self.queue_index = insert_at;
        }
        if self.shuffle {
            self.shuffle_order = build_shuffled_order(self.queue.len(), self.queue_index);
            self.shuffle_pos = 0;
        }

        self.active = Some(ActiveMedia {
            video,
            watch: None,
            stream: None,
            segments: Arc::default(),
            ryd: None,
            playlist_id,
            offline_playback: None,
            offline_subtitle: None,
        });
        self.load_epoch = self.load_epoch.wrapping_add(1);
    }

    pub fn open_video_at(
        &mut self,
        video: VideoItem,
        playlist_id: Option<String>,
        start_secs: Option<f64>,
    ) {
        self.open_video(video, playlist_id);
        self.initial_seek = start_secs.filter(|s| s.is_finite() && *s >= 0.0);
    }

    pub fn set_offline_queue(
        &mut self,
        entries: Vec<(VideoItem, OfflineEntryMeta)>,
        cur_idx: usize,
    ) {
        if entries.is_empty() {
            return;
        }
        let mut videos = Vec::with_capacity(entries.len());
        for (v, meta) in entries {
            self.offline_map.insert(v.id.clone(), meta);
            videos.push(v);
        }
        let clamped = cur_idx.min(videos.len() - 1);
        self.queue_user_modified = false;
        self.queue = videos;
        self.queue_index = clamped;
        if self.shuffle {
            self.shuffle_order = build_shuffled_order(self.queue.len(), clamped);
            self.shuffle_pos = 0;
        }
    }

    pub fn open_offline(
        &mut self,
        video: VideoItem,
        path: PathBuf,
        is_hls_bundle: bool,
        subtitle: Option<(PathBuf, String)>,
    ) {
        self.open_offline_at(video, path, is_hls_bundle, subtitle, None);
    }

    pub fn open_offline_at(
        &mut self,
        video: VideoItem,
        path: PathBuf,
        is_hls_bundle: bool,
        subtitle: Option<(PathBuf, String)>,
        start_secs: Option<f64>,
    ) {
        self.force_mini = false;
        self.initial_seek = start_secs.filter(|s| s.is_finite() && *s >= 0.0);
        self.offline_map
            .insert(video.id.clone(), (path.clone(), is_hls_bundle, subtitle.clone()));
        if let Some(pos) = self.queue.iter().position(|v| v.id == video.id) {
            self.queue_index = pos;
        } else if self.queue.is_empty() {
            self.queue.push(video.clone());
            self.queue_index = 0;
        } else {
            let insert_at = (self.queue_index + 1).min(self.queue.len());
            self.queue.insert(insert_at, video.clone());
            self.queue_index = insert_at;
        }
        if self.shuffle {
            self.shuffle_order = build_shuffled_order(self.queue.len(), self.queue_index);
            self.shuffle_pos = 0;
        }
        self.active = Some(ActiveMedia {
            video,
            watch: None,
            stream: None,
            segments: Arc::default(),
            ryd: None,
            playlist_id: None,
            offline_playback: Some((path, is_hls_bundle)),
            offline_subtitle: subtitle,
        });
        self.load_epoch = self.load_epoch.wrapping_add(1);
    }

    pub fn ensure_active_in_watch_queue(&mut self) {
        let Some(active) = self.active.as_mut() else {
            return;
        };
        active.video.is_short = false;
        let active_video = active.video.clone();
        let old_len = self.queue.len();
        let (target_idx, inserted_new) =
            if let Some(pos) = self.queue.iter().position(|v| v.id == active_video.id) {
                self.queue_index = pos;
                (pos, false)
            } else if self.queue.is_empty() {
                self.queue.push(active_video);
                self.queue_index = 0;
                (0, true)
            } else {
                let insert_at = (self.queue_index + 1).min(self.queue.len());
                self.queue.insert(insert_at, active_video);
                self.queue_index = insert_at;
                (insert_at, true)
            };
        if self.shuffle {
            let q_len = self.queue.len();
            if inserted_new && self.shuffle_order.len() == old_len {
                shuffle_insert_next(
                    &mut self.shuffle_order,
                    &mut self.shuffle_pos,
                    None,
                    target_idx,
                    false,
                );
                if let Some(new_pos) = self.shuffle_order.iter().position(|&x| x == target_idx) {
                    self.shuffle_pos = new_pos;
                }
            } else if let Some(pos) = self.shuffle_order.iter().position(|&x| x == target_idx) {
                self.shuffle_pos = pos;
            } else {
                self.shuffle_order = build_shuffled_order(q_len, target_idx);
                self.shuffle_pos = 0;
            }
        }
    }

    pub fn sync_playlist_queue(&mut self, videos: Vec<VideoItem>, active_id: &str) {
        if videos.is_empty() {
            return;
        }
        let pos = videos.iter().position(|v| v.id == active_id).unwrap_or(0);
        let q_len = videos.len();
        self.queue = videos;
        self.queue_index = pos;
        if self.shuffle {
            self.shuffle_order = build_shuffled_order(q_len, pos);
            self.shuffle_pos = 0;
        }
    }

    pub fn append_unseen_playlist_items(&mut self, videos: Vec<VideoItem>) {
        if videos.is_empty() {
            return;
        }
        let mut added_indices = Vec::new();
        for v in videos {
            if !self.queue.iter().any(|existing| existing.id == v.id) {
                self.queue.push(v);
                added_indices.push(self.queue.len() - 1);
            }
        }
        if !added_indices.is_empty() && self.shuffle {
            for idx in added_indices {
                if !self.shuffle_order.contains(&idx) {
                    self.shuffle_order.push(idx);
                }
            }
        }
    }

    pub fn set_queue_and_play(
        &mut self,
        videos: Vec<VideoItem>,
        start_idx: usize,
        playlist_id: Option<String>,
    ) {
        let Some(target) = videos.get(start_idx).cloned() else {
            return;
        };
        self.queue_user_modified = false;
        self.queue = videos;
        self.queue_index = start_idx;
        self.open_video(target, playlist_id);
    }

    pub fn start_shuffled_queue(
        &mut self,
        videos: Vec<VideoItem>,
        playlist_id: Option<String>,
    ) -> Option<VideoItem> {
        if videos.is_empty() {
            return None;
        }
        self.queue_user_modified = false;
        let order = build_random_order(videos.len());
        let first_idx = *order.first().unwrap_or(&0);
        let target = videos.get(first_idx)?.clone();
        self.shuffle = true;
        self.queue = videos;
        self.queue_index = first_idx;
        self.shuffle_order = order;
        self.shuffle_pos = 0;
        self.activate_queue_target(target.clone(), playlist_id, false, false);
        Some(target)
    }

    pub fn play_queue_index(&mut self, idx: usize) -> Option<VideoItem> {
        let video = self.queue.get(idx).cloned()?;
        let pl = self.active.as_ref().and_then(|a| a.playlist_id.clone());
        let was_offline = self.is_offline_session();
        self.queue_index = idx;
        if self.shuffle {
            if let Some(pos) = self.shuffle_order.iter().position(|&x| x == idx) {
                self.shuffle_pos = pos;
            } else {
                self.shuffle_order = build_shuffled_order(self.queue.len(), idx);
                self.shuffle_pos = 0;
            }
        }
        let preserve_mini = self.force_mini;
        self.activate_queue_target(video.clone(), pl, preserve_mini, was_offline);
        Some(video)
    }

    pub fn enqueue_next(&mut self, v: VideoItem) {
        if self.active.is_none() {
            self.open_video(v, None);
            return;
        }
        let detached = self.is_queue_detached();
        let old_len = self.queue.len();
        let cur = self.queue_index;
        let (existing_idx, dst_idx, adj_cur) =
            if let Some(existing) = self.queue.iter().position(|x| x.id == v.id) {
                if existing == cur && !detached {
                    return;
                }
                let removed = self.queue.remove(existing);
                let adj_cur = if existing < cur { cur - 1 } else { cur };
                self.queue_index = adj_cur;
                let dst = if detached {
                    adj_cur.min(self.queue.len())
                } else {
                    (adj_cur + 1).min(self.queue.len())
                };
                self.queue.insert(dst, removed);
                (Some(existing), dst, adj_cur)
            } else {
                let dst = if detached {
                    cur.min(self.queue.len())
                } else {
                    (cur + 1).min(self.queue.len())
                };
                self.queue.insert(dst, v);
                (None, dst, cur)
            };
        let new_len = self.queue.len();
        self.queue_user_modified = true;
        if self.shuffle {
            if self.shuffle_order.len() == old_len {
                shuffle_insert_next(
                    &mut self.shuffle_order,
                    &mut self.shuffle_pos,
                    existing_idx,
                    dst_idx,
                    detached,
                );
            } else {
                let mut order = build_shuffled_order(new_len, adj_cur);
                if let Some(sp) = order.iter().position(|&x| x == dst_idx) {
                    order.remove(sp);
                    let ins = if detached { 0 } else { 1.min(order.len()) };
                    order.insert(ins, dst_idx);
                }
                self.shuffle_order = order;
                self.shuffle_pos = 0;
            }
        }
    }

    pub fn enqueue_end(&mut self, v: VideoItem) {
        if self.active.is_none() {
            self.open_video(v, None);
            return;
        }
        if !self.queue.iter().any(|x| x.id == v.id) {
            self.queue.push(v);
            let idx = self.queue.len() - 1;
            self.queue_user_modified = true;
            if self.shuffle && !self.shuffle_order.contains(&idx) {
                self.shuffle_order.push(idx);
            }
        }
    }

    pub fn remove_queue_at(&mut self, idx: usize) {
        let has_active = self.active.is_some();
        let old_len = self.queue.len();
        let cur = self.queue_index;
        let detached = self.is_queue_detached();
        let Some((next_cur, _next_detached)) =
            remove_queue_transition(old_len, cur, detached, has_active, idx)
        else {
            return;
        };
        self.queue.remove(idx);
        self.queue_index = next_cur;
        let new_len = self.queue.len();
        self.queue_user_modified = true;
        if self.shuffle {
            if new_len == 0 {
                self.shuffle_order.clear();
                self.shuffle_pos = 0;
            } else if self.shuffle_order.len() == old_len {
                shuffle_remove_at(&mut self.shuffle_order, &mut self.shuffle_pos, idx);
            } else {
                self.shuffle_order = build_shuffled_order(new_len, self.queue_index);
                self.shuffle_pos = 0;
            }
        }
    }

    pub fn move_queue(&mut self, idx: usize, delta: i64) {
        let dst = idx as i64 + delta;
        if idx >= self.queue.len() || dst < 0 || dst >= self.queue.len() as i64 {
            return;
        }
        let dst = dst as usize;
        if idx == dst {
            return;
        }
        let item = self.queue.remove(idx);
        self.queue.insert(dst, item);
        let remap = |i: usize| -> usize {
            if i == idx {
                dst
            } else if idx < dst {
                if i > idx && i <= dst { i - 1 } else { i }
            } else if i >= dst && i < idx {
                i + 1
            } else {
                i
            }
        };
        self.queue_index = remap(self.queue_index);
        self.queue_user_modified = true;
        if self.shuffle {
            for entry in self.shuffle_order.iter_mut() {
                *entry = remap(*entry);
            }
        }
    }

    pub fn move_shuffle_pos(&mut self, from_spos: usize, to_spos: usize) {
        let q_len = self.queue.len();
        if q_len == 0 || from_spos == to_spos {
            return;
        }
        if self.shuffle_order.len() != q_len {
            self.shuffle_order = build_shuffled_order(q_len, self.queue_index);
            self.shuffle_pos = 0;
        }
        if from_spos >= self.shuffle_order.len() || to_spos >= self.shuffle_order.len() {
            return;
        }
        shuffle_move_pos(
            &mut self.shuffle_order,
            &mut self.shuffle_pos,
            from_spos,
            to_spos,
        );
        self.queue_user_modified = true;
    }

    pub fn clear_queue(&mut self) {
        let active_id = self.active_video_id();
        let has_active = active_id.is_some();
        if let Some(cur_id) = active_id {
            self.queue.retain(|v| v.id == cur_id);
        } else {
            self.queue.clear();
        }
        let (next_cur, _next_detached, next_order, next_pos) =
            clear_queue_transition(self.queue.len(), has_active);
        self.queue_index = next_cur;
        self.shuffle_order = next_order;
        self.shuffle_pos = next_pos;
        self.queue_user_modified = true;
    }

    pub fn toggle_shuffle(&mut self) {
        self.shuffle = !self.shuffle;
        if self.shuffle {
            self.shuffle_order = build_shuffled_order(self.queue.len(), self.queue_index);
            self.shuffle_pos = 0;
        } else {
            self.shuffle_order.clear();
            self.shuffle_pos = 0;
        }
    }

    pub fn cycle_repeat(&mut self) {
        self.repeat_mode = (self.repeat_mode + 1) % 3;
    }

    pub fn has_next_candidate(&self, allow_related: bool, hide_shorts: bool) -> bool {
        let cur = self.queue_index;
        let rep = self.repeat_mode;
        let detached = self.is_queue_detached();

        if !self.queue.is_empty() {
            if self.shuffle {
                if shuffle_next_slot(
                    &self.shuffle_order,
                    self.shuffle_pos,
                    self.queue.len(),
                    cur,
                    rep,
                    detached,
                )
                .is_some()
                {
                    return true;
                }
            } else if (detached && cur < self.queue.len()) || cur + 1 < self.queue.len() || rep == 1
            {
                return true;
            }
        }

        if self.is_offline_session() {
            return false;
        }

        if allow_related
            && let Some(active) = self.active.as_ref()
            && let Some(watch) = &active.watch
        {
            if let Some(pl) = &watch.playlist
                && let Some(pos) = pl.items.iter().position(|v| v.id == active.video.id)
                && pl.items.get(pos + 1).is_some()
            {
                return true;
            }
            if watch.related.iter().any(|it| {
                matches!(
                    it,
                    Item::Video(v) if v.id != active.video.id && !(hide_shorts && v.is_short)
                )
            }) {
                return true;
            }
        }
        false
    }

    fn next_candidate_internal(
        &self,
        autoplay_related: bool,
        hide_shorts: bool,
    ) -> Option<NextCandidate> {
        let cur = self.queue_index;
        let rep = self.repeat_mode;
        let detached = self.is_queue_detached();
        let cur_pl = self.active.as_ref().and_then(|a| a.playlist_id.clone());

        if !self.queue.is_empty() {
            if self.shuffle {
                if let Some((next_idx, next_spos)) = shuffle_next_slot(
                    &self.shuffle_order,
                    self.shuffle_pos,
                    self.queue.len(),
                    cur,
                    rep,
                    detached,
                ) {
                    return Some((
                        next_idx,
                        self.queue[next_idx].clone(),
                        cur_pl,
                        true,
                        next_spos,
                    ));
                }
            } else {
                if detached && cur < self.queue.len() {
                    return Some((cur, self.queue[cur].clone(), cur_pl, true, None));
                }
                if cur + 1 < self.queue.len() {
                    return Some((cur + 1, self.queue[cur + 1].clone(), cur_pl, true, None));
                }
                if rep == 1 {
                    return Some((0, self.queue[0].clone(), cur_pl, true, None));
                }
            }
        }

        if self.is_offline_session() {
            return None;
        }

        if autoplay_related
            && let Some(active) = self.active.as_ref()
            && let Some(watch) = &active.watch
        {
            if let Some(pl) = &watch.playlist
                && let Some(pos) = pl.items.iter().position(|v| v.id == active.video.id)
                && let Some(next_v) = pl.items.get(pos + 1)
            {
                return Some((cur + 1, next_v.clone(), Some(pl.id.clone()), false, None));
            }
            for it in &watch.related {
                if let Item::Video(v) = it
                    && v.id != active.video.id
                    && !(hide_shorts && v.is_short)
                {
                    return Some((cur + 1, v.clone(), None, false, None));
                }
            }
        }
        None
    }

    pub fn next_candidate(
        &self,
        autoplay_related: bool,
        hide_shorts: bool,
    ) -> Option<(usize, VideoItem, Option<String>)> {
        self.next_candidate_internal(autoplay_related, hide_shorts)
            .map(|(idx, vid, pl, _, _)| (idx, vid, pl))
    }

    pub fn advance_next(&mut self, autoplay_related: bool, hide_shorts: bool) -> Option<VideoItem> {
        let (idx, vid, pl, from_queue, target_spos) =
            self.next_candidate_internal(autoplay_related, hide_shorts)?;
        let was_offline = self.is_offline_session();
        if from_queue {
            self.queue_index = idx;
            if self.shuffle {
                if let Some(spos) = target_spos {
                    self.shuffle_pos = spos;
                } else {
                    self.shuffle_order = build_shuffled_order(self.queue.len(), idx);
                    self.shuffle_pos = 0;
                }
            }
        } else if let Some(existing) = self.queue.iter().position(|x| x.id == vid.id) {
            self.queue_index = existing;
            if self.shuffle {
                let q_len = self.queue.len();
                if self.shuffle_order.len() != q_len {
                    self.shuffle_order = build_shuffled_order(q_len, existing);
                }
                shuffle_place_at_end(&mut self.shuffle_order, &mut self.shuffle_pos, existing);
            }
        } else {
            self.queue.push(vid.clone());
            let mut new_i = self.queue.len() - 1;
            if self.shuffle {
                shuffle_place_at_end(&mut self.shuffle_order, &mut self.shuffle_pos, new_i);
                trim_autoplay_queue(
                    &mut self.queue,
                    &mut new_i,
                    &mut self.shuffle_order,
                    &mut self.shuffle_pos,
                    AUTOPLAY_QUEUE_MAX,
                );
            } else {
                let mut empty_order = Vec::new();
                let mut dummy_pos = 0;
                trim_autoplay_queue(
                    &mut self.queue,
                    &mut new_i,
                    &mut empty_order,
                    &mut dummy_pos,
                    AUTOPLAY_QUEUE_MAX,
                );
            }
            self.queue_index = new_i;
        }
        let preserve_mini = self.force_mini;
        self.activate_queue_target(vid.clone(), pl, preserve_mini, was_offline);
        Some(vid)
    }

    pub fn has_prev_track(&self) -> bool {
        let q_len = self.queue.len();
        let rep = self.repeat_mode;
        let queue_has_prev = if self.shuffle {
            (self.shuffle_pos > 0 && q_len > 1) || (rep == 1 && q_len > 0)
        } else {
            (self.queue_index > 0 && q_len > 0) || (rep == 1 && q_len > 0)
        };
        if queue_has_prev {
            return true;
        }
        self.active
            .as_ref()
            .and_then(|a| {
                a.watch
                    .as_ref()
                    .and_then(|w| w.playlist.as_ref())
                    .and_then(|pl| {
                        pl.items
                            .iter()
                            .position(|v| v.id == a.video.id)
                            .map(|pos| pos > 0)
                    })
            })
            .unwrap_or(false)
    }

    pub fn step_prev(&mut self) -> Option<VideoItem> {
        let rep = self.repeat_mode;
        let pl = self.active.as_ref().and_then(|a| a.playlist_id.clone());
        let was_offline = self.is_offline_session();
        let prev_idx = if self.shuffle {
            if self.shuffle_pos > 0 && self.shuffle_pos <= self.shuffle_order.len() {
                self.shuffle_pos -= 1;
                Some(self.shuffle_order[self.shuffle_pos])
            } else if rep == 1 && !self.shuffle_order.is_empty() {
                let last = self.shuffle_order.len() - 1;
                self.shuffle_pos = last;
                Some(self.shuffle_order[last])
            } else {
                None
            }
        } else if self.queue_index > 0 {
            Some(self.queue_index - 1)
        } else if rep == 1 && !self.queue.is_empty() {
            Some(self.queue.len() - 1)
        } else {
            None
        };
        if let Some(prev_idx) = prev_idx {
            let vid = self.queue.get(prev_idx).cloned()?;
            self.queue_index = prev_idx;
            let preserve_mini = self.force_mini;
            self.activate_queue_target(vid.clone(), pl, preserve_mini, was_offline);
            return Some(vid);
        }

        let playlist_prev = self.active.as_ref().and_then(|a| {
            a.watch
                .as_ref()
                .and_then(|w| w.playlist.as_ref())
                .and_then(|pl_info| {
                    pl_info
                        .items
                        .iter()
                        .position(|v| v.id == a.video.id)
                        .and_then(|pos| {
                            if pos > 0 {
                                Some((pl_info.items[pos - 1].clone(), pl_info.id.clone()))
                            } else {
                                None
                            }
                        })
                })
        });
        if let Some((prev_v, pl_id)) = playlist_prev {
            let inserted_at_zero =
                if let Some(existing) = self.queue.iter().position(|x| x.id == prev_v.id) {
                    self.queue_index = existing;
                    false
                } else {
                    self.queue.insert(0, prev_v.clone());
                    self.queue_index = 0;
                    true
                };
            if self.shuffle {
                if inserted_at_zero {
                    self.shuffle_order = build_shuffled_order(self.queue.len(), 0);
                    self.shuffle_pos = 0;
                } else if let Some(spos) = self
                    .shuffle_order
                    .iter()
                    .position(|&x| x == self.queue_index)
                {
                    self.shuffle_pos = spos;
                }
            }
            let preserve_mini = self.force_mini;
            self.activate_queue_target(prev_v.clone(), Some(pl_id), preserve_mini, was_offline);
            return Some(prev_v);
        }
        None
    }

    pub fn reload_current(&mut self) {
        self.reload_tick = self.reload_tick.wrapping_add(1);
    }

    pub fn close(&mut self) {
        let was_offline = self.is_offline_session();
        self.load_epoch = self.load_epoch.wrapping_add(1);
        self.active = None;
        self.force_mini = false;
        self.initial_seek = None;
        self.queue_user_modified = false;
        if !self.offline_map.is_empty() && (!was_offline || self.offline_map.len() > OFFLINE_MAP_MAX)
        {
            self.offline_map.clear();
        }
    }
}

pub fn is_youtube_host(host: &str) -> bool {
    let h = host.to_ascii_lowercase();
    h == "youtube.com"
        || h == "youtu.be"
        || h == "youtube-nocookie.com"
        || h.ends_with(".youtube.com")
        || h.ends_with(".youtube-nocookie.com")
}

fn extract_http_host(raw: &str) -> Option<&str> {
    let after_scheme = if raw
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
    {
        raw.get(7..)?
    } else if raw
        .get(..8)
        .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
    {
        raw.get(8..)?
    } else {
        return None;
    };
    let authority = after_scheme.split(['/', '?', '#']).next()?;
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    let host = host_port
        .split(':')
        .next()
        .unwrap_or(host_port)
        .trim_end_matches('.');
    (!host.is_empty() && !host.contains(char::is_whitespace)).then_some(host)
}

fn is_schemeless_yt_domain(trimmed: &str) -> bool {
    if trimmed.contains(char::is_whitespace) {
        return false;
    }
    let authority = trimmed.split(['/', '?', '#']).next().unwrap_or("");
    if authority.contains('@') {
        return false;
    }
    let host = authority
        .split(':')
        .next()
        .unwrap_or(authority)
        .trim_end_matches('.');
    is_youtube_host(host)
}

pub fn normalize_youtube_input(trimmed: &str) -> Option<String> {
    if trimmed.contains(char::is_whitespace) {
        return None;
    }
    if let Some(host) = extract_http_host(trimmed) {
        return is_youtube_host(host).then(|| trimmed.to_string());
    }
    if is_schemeless_yt_domain(trimmed) {
        return Some(format!("https://{trimmed}"));
    }
    if trimmed.starts_with('@') && trimmed.len() > 1 {
        return Some(format!("https://www.youtube.com/{trimmed}"));
    }
    None
}

pub fn should_suppress_suggestions(trimmed: &str) -> bool {
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("http://")
        || lower.starts_with("https://")
        || is_schemeless_yt_domain(trimmed)
        || (trimmed.starts_with('@') && !trimmed.contains(char::is_whitespace))
}

pub fn resolved_url_to_route(resolved: ResolvedUrl) -> Route {
    match resolved {
        ResolvedUrl::Video(video_id) => Route::watch(video_id, None),
        ResolvedUrl::Short(id) => Route::Shorts {
            video_id: Some(id),
        },
        ResolvedUrl::VideoAt {
            video_id,
            playlist_id,
            start_secs,
        } => Route::Watch {
            video_id,
            playlist_id,
            start_secs: start_secs.map(|s| s as f64),
        },
        ResolvedUrl::Channel(channel_id) => Route::Channel { channel_id },
        ResolvedUrl::Playlist(playlist_id) => Route::Playlist { playlist_id },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn video(id: &str) -> VideoItem {
        VideoItem {
            id: id.to_string(),
            title: format!("Title {id}"),
            ..Default::default()
        }
    }

    #[test]
    fn shuffle_insert_next_new_item_plays_next_without_requeuing_played() {
        let mut order = vec![2, 0, 3, 1];
        let mut pos = 1;
        shuffle_insert_next(&mut order, &mut pos, None, 1, false);
        assert_eq!(pos, 1);
        assert_eq!(order, vec![3, 0, 1, 4, 2]);
        assert_eq!(
            shuffle_next_slot(&order, pos, 5, 0, 0, false),
            Some((1, Some(2)))
        );
    }

    #[test]
    fn shuffle_insert_next_existing_played_item_moves_next_and_adjusts_pos() {
        let mut order = vec![0, 3, 1, 2];
        let mut pos = 1;
        shuffle_insert_next(&mut order, &mut pos, Some(0), 3, false);
        assert_eq!(pos, 0);
        assert_eq!(order, vec![2, 3, 0, 1]);
        assert_eq!(
            shuffle_next_slot(&order, pos, 4, 2, 0, false),
            Some((3, Some(1)))
        );
    }

    #[test]
    fn shuffle_insert_next_existing_upcoming_item_moves_next() {
        let mut order = vec![0, 3, 1, 2];
        let mut pos = 1;
        shuffle_insert_next(&mut order, &mut pos, Some(2), 3, false);
        assert_eq!(pos, 1);
        assert_eq!(order, vec![0, 2, 3, 1]);
        assert_eq!(
            shuffle_next_slot(&order, pos, 4, 2, 0, false),
            Some((3, Some(2)))
        );
    }

    #[test]
    fn shuffle_insert_next_when_detached_places_at_current_slot() {
        let mut order = vec![0, 1];
        let mut pos = 1;
        shuffle_insert_next(&mut order, &mut pos, None, 2, true);
        assert_eq!(pos, 1);
        assert_eq!(order, vec![0, 2, 1]);
        assert_eq!(
            shuffle_next_slot(&order, pos, 3, 1, 0, true),
            Some((2, Some(1)))
        );
    }

    #[test]
    fn shuffle_remove_at_before_and_at_pos_preserves_order_and_detached_next() {
        let mut order = vec![2, 0, 1];
        let mut pos = 1;
        shuffle_remove_at(&mut order, &mut pos, 2);
        assert_eq!(order, vec![0, 1]);
        assert_eq!(pos, 0);

        let mut order2 = vec![2, 0, 1];
        let mut pos2 = 1;
        shuffle_remove_at(&mut order2, &mut pos2, 0);
        assert_eq!(order2, vec![1, 0]);
        assert_eq!(pos2, 1);
        assert_eq!(
            shuffle_next_slot(&order2, pos2, 2, 0, 0, true),
            Some((0, Some(1)))
        );

        let mut order3 = vec![0, 1];
        let mut pos3 = 0;
        shuffle_remove_at(&mut order3, &mut pos3, 0);
        assert_eq!(order3, vec![0]);
        assert_eq!(pos3, 0);
        assert_eq!(
            shuffle_next_slot(&order3, pos3, 1, 0, 0, true),
            Some((0, Some(0)))
        );
    }

    #[test]
    fn shuffle_place_at_end_avoids_repeat_all_wrap_on_autoplay() {
        let mut order = vec![2, 0, 1];
        let mut pos = 2;
        shuffle_place_at_end(&mut order, &mut pos, 2);
        assert_eq!(order, vec![0, 1, 2]);
        assert_eq!(pos, 2);
        assert_eq!(shuffle_next_slot(&order, pos, 3, 2, 0, false), None);
        assert_eq!(
            shuffle_next_slot(&order, pos, 3, 2, 1, false),
            Some((0, Some(0)))
        );
    }

    #[test]
    fn shuffle_move_pos_updates_order_and_tracks_pos() {
        let mut order = vec![10, 20, 30, 40];
        let mut pos = 1;
        shuffle_move_pos(&mut order, &mut pos, 1, 3);
        assert_eq!(order, vec![10, 30, 40, 20]);
        assert_eq!(pos, 3);

        shuffle_move_pos(&mut order, &mut pos, 3, 0);
        assert_eq!(order, vec![20, 10, 30, 40]);
        assert_eq!(pos, 0);

        shuffle_move_pos(&mut order, &mut pos, 2, 0);
        assert_eq!(order, vec![30, 20, 10, 40]);
        assert_eq!(pos, 1);

        shuffle_move_pos(&mut order, &mut pos, 0, 2);
        assert_eq!(order, vec![20, 10, 30, 40]);
        assert_eq!(pos, 0);

        shuffle_move_pos(&mut order, &mut pos, 0, 99);
        assert_eq!(order, vec![20, 10, 30, 40]);
        assert_eq!(pos, 0);
    }

    #[test]
    fn remove_last_item_with_active_stays_detached_for_next_enqueue() {
        let (next_cur, next_detached) = remove_queue_transition(1, 0, false, true, 0).unwrap();
        assert_eq!(next_cur, 0);
        assert!(next_detached);

        let (no_active_cur, no_active_detached) =
            remove_queue_transition(1, 0, false, false, 0).unwrap();
        assert_eq!(no_active_cur, 0);
        assert!(!no_active_detached);

        let mut order = Vec::new();
        let mut pos = 0;
        shuffle_insert_next(&mut order, &mut pos, None, 0, next_detached);
        assert_eq!(order, vec![0]);
        assert_eq!(pos, 0);
        assert_eq!(
            shuffle_next_slot(&order, pos, 1, next_cur, 0, next_detached),
            Some((0, Some(0)))
        );
    }

    #[test]
    fn clear_queue_invariants_match_retained_length_and_active_state() {
        assert_eq!(clear_queue_transition(1, true), (0, false, vec![0], 0));
        assert_eq!(clear_queue_transition(0, true), (0, true, Vec::new(), 0));
        assert_eq!(clear_queue_transition(0, false), (0, false, Vec::new(), 0));
    }

    #[test]
    fn feed_snapshot_bounds_entries_items_and_prunes_expired() {
        let mut map = HashMap::new();
        let base = Instant::now();
        let now = base + Duration::from_secs(410);
        let make_snap = |item_count: usize, offset_secs: u64| FeedSnapshot {
            auth_ver: 0,
            selected_tab: String::new(),
            active_chip_title: None,
            selected_chip: None,
            home_chips: Vec::new(),
            items: (0..item_count)
                .map(|i| Item::Video(video(&format!("v{i}"))))
                .collect(),
            continuation: Some(format!("cont-{item_count}")),
            updated_at: base + Duration::from_secs(offset_secs),
        };

        insert_feed_snapshot_at(
            &mut map,
            "expired".into(),
            make_snap(10, 0),
            "US".into(),
            "en".into(),
            base,
        );
        for i in 0..8 {
            insert_feed_snapshot_at(
                &mut map,
                format!("k{i}"),
                make_snap(200, 400 + i),
                "US".into(),
                "en".into(),
                now,
            );
        }
        assert!(!map.contains_key("expired"));
        assert_eq!(map.len(), FEED_SNAPSHOT_MAX_ENTRIES);
        assert!(
            map.values()
                .all(|e| e.snap.items.len() == FEED_SNAPSHOT_MAX_ITEMS
                    && e.snap.continuation.is_none())
        );
        assert!(!map.contains_key("k0"));
        assert!(!map.contains_key("k1"));
        assert!(map.contains_key("k7"));

        insert_feed_snapshot_at(
            &mut map,
            "exact".into(),
            make_snap(FEED_SNAPSHOT_MAX_ITEMS, 409),
            "US".into(),
            "en".into(),
            now,
        );
        assert_eq!(
            map.get("exact").and_then(|e| e.snap.continuation.as_deref()),
            Some("cont-120")
        );
    }

    #[test]
    fn nav_history_caps_entries_and_tracks_index() {
        let mut hist = vec![Route::Home];
        let mut ids = vec![1u64];
        let mut next_id = 2u64;
        let mut idx = 0usize;
        for i in 0..70 {
            idx = push_nav_history(
                &mut hist,
                &mut ids,
                &mut next_id,
                idx,
                Route::watch(format!("vid{i}"), None),
                NAV_HISTORY_MAX,
            );
        }
        assert_eq!(hist.len(), NAV_HISTORY_MAX);
        assert_eq!(ids.len(), NAV_HISTORY_MAX);
        assert_eq!(idx, NAV_HISTORY_MAX - 1);
        assert_eq!(hist[idx], Route::watch("vid69", None));
        assert_eq!(hist[0], Route::watch("vid20", None));
        assert_eq!(ids[idx], 71);
        assert_eq!(ids[0], 22);
    }

    #[test]
    fn nav_history_ids_stay_unique_past_cap_and_preserve_on_back() {
        let mut hist = vec![Route::Home];
        let mut ids = vec![1u64];
        let mut next_id = 2u64;
        let mut idx = 0usize;
        let mut seen = std::collections::HashSet::from([ids[0]]);
        let mut pushed_ids = Vec::with_capacity(55);
        for i in 0..55 {
            idx = push_nav_history(
                &mut hist,
                &mut ids,
                &mut next_id,
                idx,
                Route::watch(format!("v{i}"), None),
                NAV_HISTORY_MAX,
            );
            let cur_id = ids[idx];
            assert!(seen.insert(cur_id));
            pushed_ids.push(cur_id);
        }
        assert_eq!(hist.len(), NAV_HISTORY_MAX);
        assert_eq!(ids.len(), NAV_HISTORY_MAX);
        assert_eq!(idx, NAV_HISTORY_MAX - 1);
        assert_eq!(ids[idx], pushed_ids[54]);
        assert_eq!(ids[idx - 1], pushed_ids[53]);
        assert_eq!(ids[idx - 10], pushed_ids[44]);
        assert_eq!(ids[0], pushed_ids[5]);

        let back_idx = idx - 5;
        let kept_back_id = ids[back_idx];
        let branch_idx = push_nav_history(
            &mut hist,
            &mut ids,
            &mut next_id,
            back_idx,
            Route::watch("branch", None),
            NAV_HISTORY_MAX,
        );
        assert_eq!(branch_idx, back_idx + 1);
        assert_eq!(ids[back_idx], kept_back_id);
        assert!(seen.insert(ids[branch_idx]));
        assert_eq!(hist.len(), ids.len());
    }

    #[test]
    fn trim_autoplay_queue_caps_linear_and_shuffle_state() {
        let mut q: Vec<usize> = (0..10).collect();
        let mut qi = 9usize;
        let mut empty_order = Vec::new();
        let mut empty_pos = 0usize;
        let trimmed = trim_autoplay_queue(&mut q, &mut qi, &mut empty_order, &mut empty_pos, 6);
        assert_eq!(trimmed, 4);
        assert_eq!(q, vec![4, 5, 6, 7, 8, 9]);
        assert_eq!(qi, 5);

        let mut sq = vec!["a", "b", "c", "d"];
        let mut sqi = 3usize;
        let mut order = vec![2, 0, 1, 3];
        let mut spos = 3usize;
        let strimmed = trim_autoplay_queue(&mut sq, &mut sqi, &mut order, &mut spos, 3);
        assert_eq!(strimmed, 1);
        assert_eq!(sq, vec!["b", "c", "d"]);
        assert_eq!(sqi, 2);
        assert_eq!(order, vec![1, 0, 2]);
        assert_eq!(spos, 2);
        assert_eq!(order[spos], sqi);
    }

    #[test]
    fn nav_state_navigation_minimize_and_toast() {
        let mut nav = NavState::new();
        assert_eq!(nav.current(), &Route::Home);
        assert!(!nav.can_back());
        assert!(!nav.can_forward());

        nav.navigate(Route::Subscriptions);
        nav.navigate(Route::watch("abc123", None));
        nav.navigate(Route::Shorts {
            video_id: Some("sh1".into()),
        });
        assert!(nav.can_back());
        nav.minimize_to_previous_or_home();
        assert_eq!(nav.current(), &Route::Subscriptions);
        assert!(nav.can_forward());
        nav.forward();
        assert_eq!(nav.current(), &Route::watch("abc123", None));
        nav.back();
        assert_eq!(nav.current(), &Route::Subscriptions);

        nav.show_toast("Saved", false);
        assert!(nav.toast.is_some());
        nav.tick_toast();
        assert!(nav.toast.is_some());
        if let Some(past) = Instant::now().checked_sub(Duration::from_secs(3)) {
            if let Some(t) = nav.toast.as_mut() {
                t.created_at = past;
            }
            nav.tick_toast();
            assert!(nav.toast.is_none());
        }
    }

    #[test]
    fn queue_state_linear_repeat_shuffle_and_offline() {
        let mut qs = QueueState::default();
        qs.set_queue_and_play(vec![video("a"), video("b"), video("c")], 0, None);
        assert_eq!(qs.active_video_id().as_deref(), Some("a"));
        assert_eq!(qs.next_candidate(false, false).map(|(_, v, _)| v.id), Some("b".into()));

        qs.enqueue_next(video("x"));
        assert_eq!(qs.queue.iter().map(|v| v.id.as_str()).collect::<Vec<_>>(), vec!["a", "x", "b", "c"]);
        qs.enqueue_end(video("z"));
        assert_eq!(qs.queue.last().map(|v| v.id.as_str()), Some("z"));

        qs.move_queue(1, 2);
        assert_eq!(qs.queue[3].id, "x");

        qs.cycle_repeat();
        assert_eq!(qs.repeat_mode, 1);
        qs.cycle_repeat();
        assert_eq!(qs.repeat_mode, 2);
        qs.cycle_repeat();
        assert_eq!(qs.repeat_mode, 0);

        let next = qs.advance_next(false, false).unwrap();
        assert_eq!(next.id, "b");
        let prev = qs.step_prev().unwrap();
        assert_eq!(prev.id, "a");

        qs.toggle_shuffle();
        assert!(qs.shuffle);
        assert_eq!(qs.shuffle_order.len(), qs.queue.len());
        assert_eq!(qs.shuffle_order[0], qs.queue_index);

        qs.remove_queue_at(qs.queue_index);
        assert!(qs.is_queue_detached());
        qs.clear_queue();
        assert!(qs.queue.is_empty());

        qs.open_offline(
            video("off1"),
            PathBuf::from("C:/videos/off1.mp4"),
            false,
            Some((PathBuf::from("C:/videos/off1.vtt"), "en".into())),
        );
        assert!(qs.is_offline_session());
        assert_eq!(qs.active_video_id().as_deref(), Some("off1"));
    }

    #[test]
    fn youtube_url_helpers_match_expected_inputs() {
        assert!(is_youtube_host("youtube.com"));
        assert!(is_youtube_host("www.YOUTUBE.com"));
        assert!(is_youtube_host("music.youtube.com"));
        assert!(is_youtube_host("youtu.be"));
        assert!(is_youtube_host("www.youtube-nocookie.com"));
        assert!(!is_youtube_host("notyoutube.com"));
        assert!(!is_youtube_host("example.com"));

        assert_eq!(
            normalize_youtube_input("https://youtu.be/dQw4w9WgXcQ"),
            Some("https://youtu.be/dQw4w9WgXcQ".into())
        );
        assert_eq!(
            normalize_youtube_input("youtube.com/watch?v=dQw4w9WgXcQ"),
            Some("https://youtube.com/watch?v=dQw4w9WgXcQ".into())
        );
        assert_eq!(
            normalize_youtube_input("@rustlang"),
            Some("https://www.youtube.com/@rustlang".into())
        );
        assert_eq!(normalize_youtube_input("rust tutorial"), None);
        assert_eq!(normalize_youtube_input("https://example.com/foo"), None);

        assert!(should_suppress_suggestions("https://example.com"));
        assert!(should_suppress_suggestions("youtu.be/abc"));
        assert!(should_suppress_suggestions("@channel"));
        assert!(!should_suppress_suggestions("@channel videos"));
        assert!(!should_suppress_suggestions("lofi beats"));
    }

    #[test]
    fn auth_state_subscriptions_and_search_history() {
        let mut auth = AuthState {
            signed_in: true,
            ..Default::default()
        };
        let ch = ChannelItem {
            id: "UC123".into(),
            name: "Rust".into(),
            avatar: Some("https://img/a.jpg".into()),
            ..Default::default()
        };
        auth.set_channel_subscribed(ch, true);
        assert!(auth.is_channel_subscribed("UC123"));
        auth.set_channel_subscribed(
            ChannelItem {
                id: "UC123".into(),
                ..Default::default()
            },
            false,
        );
        assert!(!auth.is_channel_subscribed("UC123"));

        auth.record_cloud_search_query("rust");
        auth.record_cloud_search_query("egui");
        auth.record_cloud_search_query("RUST");
        assert_eq!(auth.cloud_search_history, vec!["RUST", "egui"]);
    }
}
