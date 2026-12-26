use dioxus::prelude::*;
use std::sync::Arc;
use yt_core::{
    AccountInfo, ChannelAccount, SearchFilter, StreamInfo, VideoItem, WatchInfo, YtClient,
};
use yt_proxy::StreamProxy;
use yt_services::{ReleaseInfo, RydVotes, ServicesClient, SponsorSegment, UpdateProgress};
use yt_store::downloads::DownloadManager;
use yt_store::uploads::UploadManager;
use yt_store::{AccountsVault, SavedAccount, Settings, Store, settings_to_client_config};

#[derive(Clone, Debug, PartialEq)]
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
}

#[derive(Clone, Debug)]
pub struct FeedSnapshot {
    pub auth_ver: u64,
    pub selected_tab: String,
    pub active_chip_title: Option<String>,
    pub selected_chip: Option<(Option<String>, Option<String>)>,
    pub home_chips: Vec<yt_core::HomeChip>,
    pub items: Vec<yt_core::Item>,
    pub continuation: Option<String>,
    pub updated_at: std::time::Instant,
}

#[derive(Clone, Debug)]
pub struct FeedSnapshotEntry {
    pub snap: FeedSnapshot,
    pub region: String,
    pub language: String,
}

#[derive(Clone)]
pub struct AppContext {
    pub store: Arc<Store>,
    pub yt: YtClient,
    pub proxy: Arc<StreamProxy>,
    pub services: ServicesClient,
    pub downloads: Arc<DownloadManager>,
    pub uploads: Arc<UploadManager>,
    pub rt: Arc<tokio::runtime::Runtime>,
    pub network_gen: Arc<tokio::sync::watch::Sender<u64>>,
    pub feed_snapshots:
        Arc<parking_lot::Mutex<std::collections::HashMap<String, FeedSnapshotEntry>>>,
    pub startup_warning: Arc<parking_lot::Mutex<Option<&'static str>>>,
}

const FEED_SNAPSHOT_TTL: std::time::Duration = std::time::Duration::from_secs(300);
const FEED_SNAPSHOT_MAX_ENTRIES: usize = 6;
const FEED_SNAPSHOT_MAX_ITEMS: usize = 120;
const NAV_HISTORY_MAX: usize = 50;
const AUTOPLAY_QUEUE_MAX: usize = 300;
const OFFLINE_MAP_MAX: usize = 256;

fn insert_feed_snapshot_at(
    snapshots: &mut std::collections::HashMap<String, FeedSnapshotEntry>,
    key: String,
    mut snap: FeedSnapshot,
    region: String,
    language: String,
    now: std::time::Instant,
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

fn push_nav_history(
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

impl AppContext {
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
            std::time::Instant::now(),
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

    pub fn refresh_network_on_change(&self, system_proxy_override: Option<Option<String>>) {
        self.reset_network_state(system_proxy_override);
        self.clear_feed_snapshots();
        self.network_gen.send_modify(|v| *v = v.wrapping_add(1));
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
        (*updated).clone()
    }
}

#[derive(Clone, Copy)]
pub struct NavState {
    pub history: Signal<Vec<Route>>,
    pub history_ids: Signal<Vec<u64>>,
    pub next_nav_id: Signal<u64>,
    pub index: Signal<usize>,
    pub settings: Signal<Settings>,
    pub sidebar_collapsed: Signal<bool>,
    pub mobile_search_open: Signal<bool>,
    pub subs_ver: Signal<u64>,
    pub playlists_ver: Signal<u64>,
    pub home_refresh_tick: Signal<u64>,
    pub escape_tick: Signal<u64>,
    pub toast: Signal<Option<ToastMessage>>,
    pub toast_seq: Signal<u64>,
    pub nav_retrigger_tick: Signal<u64>,
}

impl NavState {
    pub fn show_toast(&mut self, text: impl Into<String>, is_error: bool) {
        let seq = self.toast_seq.peek().wrapping_add(1);
        self.toast_seq.set(seq);
        self.toast.set(Some(ToastMessage {
            seq,
            text: text.into(),
            is_error,
        }));
        let mut toast_sig = self.toast;
        spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(2400)).await;
            if toast_sig.peek().as_ref().is_some_and(|t| t.seq == seq) {
                toast_sig.set(None);
            }
        });
    }

    pub fn bump_subs(&mut self) {
        let next = *self.subs_ver.peek() + 1;
        self.subs_ver.set(next);
    }

    pub fn bump_playlists(&mut self) {
        let next = *self.playlists_ver.peek() + 1;
        self.playlists_ver.set(next);
    }

    pub fn bump_home_refresh(&mut self) {
        let next = *self.home_refresh_tick.peek() + 1;
        self.home_refresh_tick.set(next);
    }

    pub fn bump_escape(&mut self) {
        let next = *self.escape_tick.peek() + 1;
        self.escape_tick.set(next);
    }

    pub fn toggle_sidebar(&mut self) {
        let cur = *self.sidebar_collapsed.peek();
        self.sidebar_collapsed.set(!cur);
    }

    pub fn current(&self) -> Route {
        let idx = *self.index.read();
        let hist = self.history.read();
        hist.get(idx).cloned().unwrap_or(Route::Home)
    }

    pub fn current_nav_id(&self) -> u64 {
        let idx = *self.index.read();
        *self.history_ids.read().get(idx).unwrap_or(&0)
    }

    pub fn can_back(&self) -> bool {
        *self.index.read() > 0
    }

    pub fn can_forward(&self) -> bool {
        let idx = *self.index.read();
        let len = self.history.read().len();
        idx + 1 < len
    }

    pub fn navigate(&mut self, route: Route) {
        if self.current() == route {
            if matches!(route, Route::Watch { start_secs: Some(_), .. }) {
                let next = self.nav_retrigger_tick.peek().wrapping_add(1);
                self.nav_retrigger_tick.set(next);
            }
            return;
        }
        let idx = *self.index.read();
        let mut next_id = *self.next_nav_id.peek();
        let mut hist = self.history.write();
        let mut ids = self.history_ids.write();
        let next_idx = push_nav_history(
            &mut hist,
            &mut ids,
            &mut next_id,
            idx,
            route,
            NAV_HISTORY_MAX,
        );
        drop(ids);
        drop(hist);
        self.next_nav_id.set(next_id);
        self.index.set(next_idx);
    }

    pub fn back(&mut self) {
        let idx = *self.index.read();
        if idx > 0 {
            self.index.set(idx - 1);
        }
    }

    pub fn minimize_to_previous_or_home(&mut self) {
        let idx = *self.index.read();
        let target_idx = {
            let hist = self.history.read();
            hist.get(..idx)
                .and_then(|prefix| {
                    prefix
                        .iter()
                        .rposition(|r| !matches!(r, Route::Watch { .. } | Route::Shorts { .. }))
                })
        };
        if let Some(pos) = target_idx {
            self.index.set(pos);
        } else {
            self.navigate(Route::Home);
        }
    }

    pub fn forward(&mut self) {
        let idx = *self.index.read();
        let len = self.history.read().len();
        if idx + 1 < len {
            self.index.set(idx + 1);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum AuthModalMode {
    #[default]
    AddAccount,
    ConnectActive,
}

#[derive(Clone, Copy)]
pub struct AuthState {
    pub signed_in: Signal<bool>,
    pub has_web: Signal<bool>,
    pub has_tv: Signal<bool>,
    pub has_studio_oauth: Signal<bool>,
    pub active_uploads: Signal<usize>,
    pub account: Signal<Option<AccountInfo>>,
    pub channels: Signal<Vec<ChannelAccount>>,
    pub accounts: Signal<Vec<SavedAccount>>,
    pub active_account_id: Signal<Option<String>>,
    pub cloud_owned_playlists: Signal<Vec<yt_core::PlaylistItem>>,
    pub cloud_saved_playlists: Signal<Vec<yt_core::PlaylistItem>>,
    pub cloud_playlists_loading: Signal<bool>,
    pub cloud_playlists_error: Signal<Option<String>>,
    pub cloud_subscriptions: Signal<Vec<yt_core::ChannelItem>>,
    pub cloud_subscriptions_loading: Signal<bool>,
    pub cloud_subscriptions_error: Signal<Option<String>>,
    pub cloud_search_history: Signal<Vec<String>>,
    pub unseen_notifs: Signal<u64>,
    pub show_auth_modal: Signal<bool>,
    pub auth_modal_mode: Signal<AuthModalMode>,
    pub sync_status: Signal<Option<String>>,
    pub version: Signal<u64>,
}

impl AuthState {
    pub fn open_add_account(&mut self) {
        self.auth_modal_mode.set(AuthModalMode::AddAccount);
        self.show_auth_modal.set(true);
    }

    pub fn open_connect_method(&mut self) {
        if *self.signed_in.peek() {
            self.auth_modal_mode.set(AuthModalMode::ConnectActive);
        } else {
            self.auth_modal_mode.set(AuthModalMode::AddAccount);
        }
        self.show_auth_modal.set(true);
    }

    pub fn clear_cloud_playlists(&mut self) {
        self.cloud_owned_playlists.write().clear();
        self.cloud_saved_playlists.write().clear();
        self.cloud_playlists_loading.set(false);
        self.cloud_playlists_error.set(None);
    }

    pub fn clear_cloud_data(&mut self) {
        self.clear_cloud_playlists();
        self.cloud_subscriptions.write().clear();
        self.cloud_subscriptions_loading.set(false);
        self.cloud_subscriptions_error.set(None);
        self.cloud_search_history.write().clear();
    }

    pub fn is_channel_subscribed(&self, channel_id: &str) -> bool {
        !channel_id.is_empty() && self.cloud_subscriptions.read().iter().any(|c| c.id == channel_id)
    }

    pub fn set_channel_subscribed(&mut self, channel: yt_core::ChannelItem, subscribed: bool) {
        if channel.id.is_empty() {
            return;
        }
        let mut subs = self.cloud_subscriptions.write();
        if subscribed {
            if let Some(existing) = subs.iter_mut().find(|c| c.id == channel.id) {
                let prev_name = existing.name.clone();
                let prev_avatar = existing.avatar.clone();
                *existing = channel;
                if existing.name.trim().is_empty() && !prev_name.trim().is_empty() {
                    existing.name = prev_name;
                }
                if existing.avatar.is_none() && prev_avatar.is_some() {
                    existing.avatar = prev_avatar;
                }
            } else {
                subs.insert(0, channel);
            }
        } else {
            subs.retain(|c| c.id != channel.id);
        }
    }

    pub fn record_cloud_search_query(&mut self, query: &str) {
        if !*self.signed_in.peek() {
            return;
        }
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return;
        }
        let mut history = self.cloud_search_history.write();
        history.retain(|q| !q.eq_ignore_ascii_case(trimmed));
        history.insert(0, trimmed.to_string());
        history.truncate(20);
    }

    pub fn apply_vault(&mut self, vault: AccountsVault, yt: &YtClient) {
        let sess = yt.auth_session();
        let signed = yt.is_signed_in();
        let has_web = yt.has_web_auth();
        let has_studio = yt.has_studio_oauth();
        self.signed_in.set(signed);
        self.has_web.set(has_web);
        self.has_tv.set(yt.has_tv_auth());
        self.has_studio_oauth.set(has_studio);
        self.account.set(sess.account.clone());
        self.channels.set(sess.channels.clone());
        self.accounts.set(vault.accounts);
        self.active_account_id.set(vault.active_id);
        if !has_web {
            self.unseen_notifs.set(0);
        }
        let next_ver = *self.version.peek() + 1;
        self.version.set(next_ver);
    }

    pub fn refresh_from_client(&mut self, yt: &YtClient, store: &Store) {
        let sess = yt.auth_session();
        let signed = yt.is_signed_in();
        let studio = yt.studio_oauth();
        let vault = store.account_sync_active(if signed { Some(&sess) } else { None }, studio.as_ref());
        self.apply_vault(vault, yt);
    }
}

#[derive(Clone, Copy)]
pub struct UpdateState {
    pub checking: Signal<bool>,
    pub available: Signal<Option<ReleaseInfo>>,
    pub banner_dismissed: Signal<bool>,
    pub downloading: Signal<bool>,
    pub progress: Signal<Option<UpdateProgress>>,
    pub status_message: Signal<Option<String>>,
    pub error: Signal<Option<String>>,
    pub last_checked: Signal<Option<String>>,
    pub pending_force_banner: Signal<bool>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ActiveMedia {
    pub video: VideoItem,
    pub playlist_id: Option<String>,
    pub offline_playback: Option<(String, bool)>,
    pub offline_subtitle: Option<(String, String)>,
    pub stream: Option<StreamInfo>,
    pub watch: Option<WatchInfo>,
    pub segments: Vec<SponsorSegment>,
    pub ryd: Option<RydVotes>,
    pub loading: bool,
    pub error: Option<String>,
}

pub type OfflineEntryMeta = (String, bool, Option<(String, String)>);

#[derive(Clone, Copy)]
pub struct PlayerState {
    pub active: Signal<Option<ActiveMedia>>,
    pub theater: Signal<bool>,
    pub force_mini: Signal<bool>,
    pub keep_mini_once: Signal<bool>,
    pub loop_playback: Signal<bool>,
    pub muted: Signal<bool>,
    pub is_fullscreen: Signal<bool>,
    pub pip_window: Signal<bool>,
    pub audio_only: Signal<bool>,
    pub show_stats: Signal<bool>,
    pub show_shortcuts: Signal<bool>,
    pub sleep_timer_end: Signal<Option<i64>>,
    pub sleep_timer_end_of_video: Signal<bool>,
    pub queue: Signal<Vec<VideoItem>>,
    pub queue_index: Signal<usize>,
    pub shuffle: Signal<bool>,
    /// 0 = Off, 1 = Repeat All, 2 = Repeat One
    pub repeat_mode: Signal<u8>,
    pub show_queue: Signal<bool>,
    pub current_time: Signal<f64>,
    pub duration: Signal<f64>,
    pub playing: Signal<bool>,
    pub seek_request: Signal<Option<(u64, f64)>>,
    pub seek_seq: Signal<u64>,
    pub load_epoch: Signal<u64>,
    pub reload_tick: Signal<u64>,
    pub initial_seek: Signal<Option<f64>>,
    pub shuffle_order: Signal<Vec<usize>>,
    pub shuffle_pos: Signal<usize>,
    pub offline_map: Signal<std::collections::HashMap<String, OfflineEntryMeta>>,
    pub is_offline_session: Signal<bool>,
    /// Dispatches step delta (-1 / +1) to active Shorts view on keyboard navigation
    pub shorts_nav_req: Signal<(u64, i32)>,
    pub volume: Signal<f64>,
    pub playback_rate: Signal<f64>,
    pub queue_detached: Signal<bool>,
    pub queue_source_playlist_id: Signal<Option<String>>,
    pub queue_user_modified: Signal<bool>,
}

pub fn set_native_fullscreen(enabled: bool) {
    #[cfg(feature = "desktop")]
    {
        dioxus_desktop::window().set_fullscreen(enabled);
    }
    #[cfg(target_os = "android")]
    {
        crate::android::set_fullscreen(enabled);
    }
    #[cfg(not(any(feature = "desktop", target_os = "android")))]
    {
        let _ = enabled;
    }
}

pub fn set_pip_window(enabled: bool, restore_size: Option<(u32, u32)>) {
    #[cfg(feature = "desktop")]
    {
        let win = dioxus_desktop::window();
        if enabled {
            win.set_fullscreen(false);
            win.set_always_on_top(true);
            win.set_inner_size(dioxus_desktop::tao::dpi::LogicalSize::new(420.0, 260.0));
        } else {
            win.set_always_on_top(false);
            if let Some((w, h)) = restore_size {
                win.set_inner_size(dioxus_desktop::tao::dpi::LogicalSize::new(
                    w.max(640) as f64,
                    h.max(480) as f64,
                ));
            }
        }
    }
    #[cfg(target_os = "android")]
    {
        let _ = restore_size;
        if enabled {
            crate::android::enter_pip();
        }
    }
    #[cfg(target_os = "ios")]
    {
        let _ = restore_size;
        let mode = if enabled {
            "picture-in-picture"
        } else {
            "inline"
        };
        let _ = dioxus::prelude::document::eval(&format!(
            "(() => {{ const v = document.querySelector('video'); if (v && typeof v.webkitSetPresentationMode === 'function') {{ try {{ v.webkitSetPresentationMode('{mode}'); }} catch (_) {{}} }} }})();"
        ));
    }
    #[cfg(not(any(feature = "desktop", target_os = "android", target_os = "ios")))]
    {
        let _ = (enabled, restore_size);
    }
}

pub fn set_window_title(title: &str) {
    #[cfg(feature = "desktop")]
    {
        dioxus_desktop::window().set_title(title);
    }
    #[cfg(not(feature = "desktop"))]
    {
        let _ = title;
    }
}

fn build_shuffled_order(len: usize, current_idx: usize) -> Vec<usize> {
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
    let mut seed = yt_core::json::now_unix().unsigned_abs().max(1) ^ ((len as u64) << 19) ^ 0x9E37_79B9;
    for i in (1..order.len()).rev() {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let j = (seed as usize) % (i + 1);
        order.swap(i, j);
    }
    order
}

fn shuffle_insert_next(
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

fn shuffle_remove_at(order: &mut Vec<usize>, shuffle_pos: &mut usize, idx: usize) {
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

fn trim_autoplay_queue<T>(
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

fn shuffle_move_pos(order: &mut [usize], pos: &mut usize, from_spos: usize, to_spos: usize) {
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

impl PlayerState {
    pub fn active_video_id(&self) -> Option<String> {
        self.active.read().as_ref().map(|a| a.video.id.clone())
    }

    pub fn open_short(&mut self, video: VideoItem) {
        self.force_mini.set(false);
        self.is_offline_session.set(false);
        self.initial_seek.set(None);
        self.current_time.set(0.0);
        self.duration.set(video.duration_secs.unwrap_or(0) as f64);
        self.active.set(Some(ActiveMedia {
            video,
            playlist_id: None,
            offline_playback: None,
            offline_subtitle: None,
            stream: None,
            watch: None,
            segments: Vec::new(),
            ryd: None,
            loading: true,
            error: None,
        }));
        let next = *self.load_epoch.peek() + 1;
        self.load_epoch.set(next);
    }

    pub fn open_video_at(
        &mut self,
        video: VideoItem,
        playlist_id: Option<String>,
        start_secs: Option<f64>,
    ) {
        self.open_video(video, playlist_id);
        self.initial_seek
            .set(start_secs.filter(|s| s.is_finite() && *s >= 0.0));
    }

    fn activate_queue_target(&mut self, video: VideoItem, playlist_id: Option<String>, preserve_mini: bool) {
        self.queue_detached.set(false);
        if !preserve_mini {
            self.force_mini.set(false);
        }
        self.initial_seek.set(None);
        self.current_time.set(0.0);
        self.duration.set(video.duration_secs.unwrap_or(0) as f64);

        let (offline, offline_sub) = if *self.is_offline_session.peek() {
            match self.offline_map.peek().get(&video.id).cloned() {
                Some((p, h, sub)) => (Some((p, h)), sub),
                None => (None, None),
            }
        } else {
            (None, None)
        };
        let is_loading = offline.is_none();
        self.active.set(Some(ActiveMedia {
            video,
            playlist_id,
            offline_playback: offline,
            offline_subtitle: offline_sub,
            stream: None,
            watch: None,
            segments: Vec::new(),
            ryd: None,
            loading: is_loading,
            error: None,
        }));
        let next = *self.load_epoch.peek() + 1;
        self.load_epoch.set(next);
    }

    pub fn open_video(&mut self, video: VideoItem, playlist_id: Option<String>) {
        self.queue_detached.set(false);
        self.force_mini.set(false);
        self.is_offline_session.set(false);
        self.initial_seek.set(None);
        self.current_time.set(0.0);
        self.duration.set(video.duration_secs.unwrap_or(0) as f64);

        let q_len = {
            let mut q = self.queue.write();
            if let Some(pos) = q.iter().position(|v| v.id == video.id) {
                self.queue_index.set(pos);
            } else if q.is_empty() {
                q.push(video.clone());
                self.queue_index.set(0);
            } else {
                let insert_at = (*self.queue_index.peek() + 1).min(q.len());
                q.insert(insert_at, video.clone());
                self.queue_index.set(insert_at);
            }
            q.len()
        };
        if *self.shuffle.peek() {
            let cur = *self.queue_index.peek();
            let order = build_shuffled_order(q_len, cur);
            self.shuffle_order.set(order);
            self.shuffle_pos.set(0);
        }

        self.active.set(Some(ActiveMedia {
            video,
            playlist_id,
            offline_playback: None,
            offline_subtitle: None,
            stream: None,
            watch: None,
            segments: Vec::new(),
            ryd: None,
            loading: true,
            error: None,
        }));
        let next = *self.load_epoch.peek() + 1;
        self.load_epoch.set(next);
    }

    pub fn set_offline_queue(&mut self, entries: Vec<(VideoItem, OfflineEntryMeta)>, cur_idx: usize) {
        if entries.is_empty() {
            return;
        }
        let mut map = self.offline_map.write();
        let mut videos = Vec::with_capacity(entries.len());
        for (v, meta) in entries {
            map.insert(v.id.clone(), meta);
            videos.push(v);
        }
        drop(map);
        let clamped = cur_idx.min(videos.len() - 1);
        self.queue_source_playlist_id.set(None);
        self.queue_user_modified.set(false);
        self.queue.set(videos);
        self.queue_index.set(clamped);
        if *self.shuffle.peek() {
            let len = self.queue.read().len();
            self.shuffle_order.set(build_shuffled_order(len, clamped));
            self.shuffle_pos.set(0);
        }
    }

    pub fn open_offline(
        &mut self,
        video: VideoItem,
        path: String,
        is_hls_bundle: bool,
        subtitle: Option<(String, String)>,
    ) {
        self.open_offline_at(video, path, is_hls_bundle, subtitle, None);
    }

    pub fn open_offline_at(
        &mut self,
        video: VideoItem,
        path: String,
        is_hls_bundle: bool,
        subtitle: Option<(String, String)>,
        start_secs: Option<f64>,
    ) {
        self.queue_detached.set(false);
        self.force_mini.set(false);
        self.is_offline_session.set(true);
        self.initial_seek
            .set(start_secs.filter(|s| s.is_finite() && *s >= 0.0));
        self.current_time.set(0.0);
        self.duration.set(video.duration_secs.unwrap_or(0) as f64);
        self.offline_map
            .write()
            .insert(video.id.clone(), (path.clone(), is_hls_bundle, subtitle.clone()));
        let q_len = {
            let mut q = self.queue.write();
            if let Some(pos) = q.iter().position(|v| v.id == video.id) {
                self.queue_index.set(pos);
            } else if q.is_empty() {
                q.push(video.clone());
                self.queue_index.set(0);
            } else {
                let insert_at = (*self.queue_index.peek() + 1).min(q.len());
                q.insert(insert_at, video.clone());
                self.queue_index.set(insert_at);
            }
            q.len()
        };
        if *self.shuffle.peek() {
            let cur = *self.queue_index.peek();
            self.shuffle_order.set(build_shuffled_order(q_len, cur));
            self.shuffle_pos.set(0);
        }
        self.active.set(Some(ActiveMedia {
            video,
            playlist_id: None,
            offline_playback: Some((path, is_hls_bundle)),
            offline_subtitle: subtitle,
            stream: None,
            watch: None,
            segments: Vec::new(),
            ryd: None,
            loading: false,
            error: None,
        }));
        let next = *self.load_epoch.peek() + 1;
        self.load_epoch.set(next);
    }

    pub fn ensure_active_in_watch_queue(&mut self) {
        let active_video = {
            let mut active = self.active.write();
            let Some(a) = active.as_mut() else {
                return;
            };
            a.video.is_short = false;
            a.video.clone()
        };
        self.queue_detached.set(false);
        let (target_idx, inserted_new, old_len) = {
            let mut q = self.queue.write();
            let prev_len = q.len();
            if let Some(pos) = q.iter().position(|v| v.id == active_video.id) {
                self.queue_index.set(pos);
                (pos, false, prev_len)
            } else if q.is_empty() {
                q.push(active_video);
                self.queue_index.set(0);
                (0, true, prev_len)
            } else {
                let insert_at = (*self.queue_index.peek() + 1).min(q.len());
                q.insert(insert_at, active_video);
                self.queue_index.set(insert_at);
                (insert_at, true, prev_len)
            }
        };
        if *self.shuffle.peek() {
            let q_len = self.queue.read().len();
            if inserted_new && self.shuffle_order.peek().len() == old_len {
                let mut order = self.shuffle_order.write();
                let mut pos = *self.shuffle_pos.peek();
                shuffle_insert_next(&mut order, &mut pos, None, target_idx, false);
                if let Some(new_pos) = order.iter().position(|&x| x == target_idx) {
                    pos = new_pos;
                }
                drop(order);
                self.shuffle_pos.set(pos);
            } else if let Some(pos) = self.shuffle_order.read().iter().position(|&x| x == target_idx) {
                self.shuffle_pos.set(pos);
            } else {
                self.shuffle_order.set(build_shuffled_order(q_len, target_idx));
                self.shuffle_pos.set(0);
            }
        }
    }

    pub fn sync_playlist_queue(&mut self, videos: Vec<VideoItem>, active_id: &str) {
        if videos.is_empty() {
            return;
        }
        self.queue_detached.set(false);
        let pos = videos.iter().position(|v| v.id == active_id).unwrap_or(0);
        let q_len = videos.len();
        self.queue.set(videos);
        self.queue_index.set(pos);
        if *self.shuffle.peek() {
            self.shuffle_order.set(build_shuffled_order(q_len, pos));
            self.shuffle_pos.set(0);
        }
    }

    pub fn append_unseen_playlist_items(&mut self, videos: Vec<VideoItem>) {
        if videos.is_empty() {
            return;
        }
        let added_indices = {
            let mut q = self.queue.write();
            let mut added = Vec::new();
            for v in videos {
                if !q.iter().any(|existing| existing.id == v.id) {
                    q.push(v);
                    added.push(q.len() - 1);
                }
            }
            added
        };
        if !added_indices.is_empty() && *self.shuffle.peek() {
            let mut order = self.shuffle_order.write();
            for idx in added_indices {
                if !order.contains(&idx) {
                    order.push(idx);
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
        self.queue_detached.set(false);
        self.queue_source_playlist_id.set(playlist_id.clone());
        self.queue_user_modified.set(false);
        self.queue.set(videos);
        self.queue_index.set(start_idx);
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
        self.queue_detached.set(false);
        self.queue_source_playlist_id.set(playlist_id.clone());
        self.queue_user_modified.set(false);
        let order = build_random_order(videos.len());
        let first_idx = *order.first().unwrap_or(&0);
        let target = videos.get(first_idx)?.clone();
        self.shuffle.set(true);
        self.queue.set(videos);
        self.queue_index.set(first_idx);
        self.shuffle_order.set(order);
        self.shuffle_pos.set(0);
        self.is_offline_session.set(false);
        self.activate_queue_target(target.clone(), playlist_id, false);
        Some(target)
    }

    pub fn play_queue_index(&mut self, idx: usize) {
        let item = self.queue.read().get(idx).cloned();
        if let Some(video) = item {
            let pl = self.active.read().as_ref().and_then(|a| a.playlist_id.clone());
            self.queue_detached.set(false);
            self.queue_index.set(idx);
            if *self.shuffle.peek() {
                if let Some(pos) = self.shuffle_order.read().iter().position(|&x| x == idx) {
                    self.shuffle_pos.set(pos);
                } else {
                    let len = self.queue.read().len();
                    self.shuffle_order.set(build_shuffled_order(len, idx));
                    self.shuffle_pos.set(0);
                }
            }
            let preserve_mini = *self.force_mini.peek();
            self.activate_queue_target(video, pl, preserve_mini);
        }
    }

    pub fn enqueue_next(&mut self, v: VideoItem) {
        if self.active.peek().is_none() {
            self.open_video(v, None);
            return;
        }
        let detached = *self.queue_detached.peek();
        let (existing_idx, dst_idx, adj_cur, old_len, new_len) = {
            let mut q = self.queue.write();
            let old_len = q.len();
            let cur = *self.queue_index.peek();
            if let Some(existing) = q.iter().position(|x| x.id == v.id) {
                if existing == cur && !detached {
                    return;
                }
                let removed = q.remove(existing);
                let adj_cur = if existing < cur { cur - 1 } else { cur };
                self.queue_index.set(adj_cur);
                let dst = if detached {
                    adj_cur.min(q.len())
                } else {
                    (adj_cur + 1).min(q.len())
                };
                q.insert(dst, removed);
                (Some(existing), dst, adj_cur, old_len, q.len())
            } else {
                let dst = if detached {
                    cur.min(q.len())
                } else {
                    (cur + 1).min(q.len())
                };
                q.insert(dst, v);
                (None, dst, cur, old_len, q.len())
            }
        };
        self.queue_user_modified.set(true);
        if *self.shuffle.peek() {
            if self.shuffle_order.peek().len() == old_len {
                let mut order = self.shuffle_order.write();
                let mut pos = *self.shuffle_pos.peek();
                shuffle_insert_next(&mut order, &mut pos, existing_idx, dst_idx, detached);
                drop(order);
                self.shuffle_pos.set(pos);
            } else {
                let mut order = build_shuffled_order(new_len, adj_cur);
                if let Some(sp) = order.iter().position(|&x| x == dst_idx) {
                    order.remove(sp);
                    let ins = if detached { 0 } else { 1.min(order.len()) };
                    order.insert(ins, dst_idx);
                }
                self.shuffle_order.set(order);
                self.shuffle_pos.set(0);
            }
        }
    }

    pub fn enqueue_end(&mut self, v: VideoItem) {
        if self.active.peek().is_none() {
            self.open_video(v, None);
            return;
        }
        let inserted_idx = {
            let mut q = self.queue.write();
            if !q.iter().any(|x| x.id == v.id) {
                q.push(v);
                Some(q.len() - 1)
            } else {
                None
            }
        };
        if let Some(idx) = inserted_idx {
            self.queue_user_modified.set(true);
            if *self.shuffle.peek() {
                let mut order = self.shuffle_order.write();
                if !order.contains(&idx) {
                    order.push(idx);
                }
            }
        }
    }

    pub fn remove_queue_at(&mut self, idx: usize) {
        let has_active = self.active.peek().is_some();
        let (old_len, new_len) = {
            let mut q = self.queue.write();
            let old_len = q.len();
            let cur = *self.queue_index.peek();
            let detached = *self.queue_detached.peek();
            let Some((next_cur, next_detached)) =
                remove_queue_transition(old_len, cur, detached, has_active, idx)
            else {
                return;
            };
            q.remove(idx);
            self.queue_index.set(next_cur);
            self.queue_detached.set(next_detached);
            (old_len, q.len())
        };
        self.queue_user_modified.set(true);
        if *self.shuffle.peek() {
            if new_len == 0 {
                self.shuffle_order.set(Vec::new());
                self.shuffle_pos.set(0);
            } else if self.shuffle_order.peek().len() == old_len {
                let mut order = self.shuffle_order.write();
                let mut pos = *self.shuffle_pos.peek();
                shuffle_remove_at(&mut order, &mut pos, idx);
                drop(order);
                self.shuffle_pos.set(pos);
            } else {
                let cur = *self.queue_index.peek();
                self.shuffle_order.set(build_shuffled_order(new_len, cur));
                self.shuffle_pos.set(0);
            }
        }
    }

    pub fn move_queue(&mut self, idx: usize, delta: i64) {
        let dst = idx as i64 + delta;
        let dst = {
            let mut q = self.queue.write();
            if idx >= q.len() || dst < 0 || dst >= q.len() as i64 {
                return;
            }
            let dst = dst as usize;
            if idx == dst {
                return;
            }
            let item = q.remove(idx);
            q.insert(dst, item);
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
            let cur = *self.queue_index.peek();
            self.queue_index.set(remap(cur));
            dst
        };
        self.queue_user_modified.set(true);
        if *self.shuffle.peek() {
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
            let mut order = self.shuffle_order.write();
            for entry in order.iter_mut() {
                *entry = remap(*entry);
            }
        }
    }

    pub fn move_shuffle_pos(&mut self, from_spos: usize, to_spos: usize) {
        let q_len = self.queue.peek().len();
        if q_len == 0 || from_spos == to_spos {
            return;
        }
        let mut order = self.shuffle_order.write();
        if order.len() != q_len {
            let cur = *self.queue_index.peek();
            *order = build_shuffled_order(q_len, cur);
            self.shuffle_pos.set(0);
        }
        if from_spos >= order.len() || to_spos >= order.len() {
            return;
        }
        let mut pos = *self.shuffle_pos.peek();
        shuffle_move_pos(&mut order, &mut pos, from_spos, to_spos);
        drop(order);
        self.shuffle_pos.set(pos);
        self.queue_user_modified.set(true);
    }

    pub fn clear_queue(&mut self) {
        let active_id = self.active_video_id();
        let has_active = active_id.is_some();
        let retained_len = if let Some(cur_id) = active_id {
            let mut q = self.queue.write();
            q.retain(|v| v.id == cur_id);
            q.len()
        } else {
            self.queue.write().clear();
            0
        };
        let (next_cur, next_detached, next_order, next_pos) =
            clear_queue_transition(retained_len, has_active);
        self.queue_index.set(next_cur);
        self.queue_detached.set(next_detached);
        self.shuffle_order.set(next_order);
        self.shuffle_pos.set(next_pos);
        self.queue_source_playlist_id.set(None);
        self.queue_user_modified.set(true);
    }

    pub fn toggle_shuffle(&mut self) {
        let next = !*self.shuffle.peek();
        self.shuffle.set(next);
        if next {
            let len = self.queue.read().len();
            let cur = *self.queue_index.peek();
            self.shuffle_order.set(build_shuffled_order(len, cur));
            self.shuffle_pos.set(0);
        } else {
            self.shuffle_order.set(Vec::new());
            self.shuffle_pos.set(0);
        }
    }

    pub fn has_next_candidate(&self, allow_related: bool, hide_shorts: bool) -> bool {
        let q = self.queue.read();
        let cur = *self.queue_index.peek();
        let rep = *self.repeat_mode.peek();
        let shuf = *self.shuffle.peek();
        let detached = *self.queue_detached.peek();

        if !q.is_empty() {
            if shuf {
                let order = self.shuffle_order.read();
                let pos = *self.shuffle_pos.peek();
                if shuffle_next_slot(&order, pos, q.len(), cur, rep, detached).is_some() {
                    return true;
                }
            } else if (detached && cur < q.len()) || cur + 1 < q.len() || rep == 1 {
                return true;
            }
        }
        drop(q);

        if *self.is_offline_session.peek() {
            return false;
        }

        if allow_related
            && let Some(active) = self.active.read().as_ref()
            && let Some(watch) = &active.watch
        {
            if let Some(pl) = &watch.playlist
                && let Some(pos) = pl.items.iter().position(|v| v.id == active.video.id)
                && pl.items.get(pos + 1).is_some()
            {
                return true;
            }
            if watch.related.iter().any(|it| {
                matches!(it, yt_core::Item::Video(v) if v.id != active.video.id && !(hide_shorts && v.is_short))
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
        let q = self.queue.read();
        let cur = *self.queue_index.peek();
        let rep = *self.repeat_mode.peek();
        let shuf = *self.shuffle.peek();
        let detached = *self.queue_detached.peek();
        let cur_pl = self.active.read().as_ref().and_then(|a| a.playlist_id.clone());

        if !q.is_empty() {
            if shuf {
                let order = self.shuffle_order.read();
                let pos = *self.shuffle_pos.peek();
                if let Some((next_idx, next_spos)) =
                    shuffle_next_slot(&order, pos, q.len(), cur, rep, detached)
                {
                    return Some((next_idx, q[next_idx].clone(), cur_pl, true, next_spos));
                }
            } else {
                if detached && cur < q.len() {
                    return Some((cur, q[cur].clone(), cur_pl, true, None));
                }
                if cur + 1 < q.len() {
                    return Some((cur + 1, q[cur + 1].clone(), cur_pl, true, None));
                }
                if rep == 1 {
                    return Some((0, q[0].clone(), cur_pl, true, None));
                }
            }
        }
        drop(q);

        if *self.is_offline_session.peek() {
            return None;
        }

        if autoplay_related
            && let Some(active) = self.active.read().as_ref()
            && let Some(watch) = &active.watch
        {
            if let Some(pl) = &watch.playlist
                && let Some(pos) = pl.items.iter().position(|v| v.id == active.video.id)
                && let Some(next_v) = pl.items.get(pos + 1)
            {
                return Some((cur + 1, next_v.clone(), Some(pl.id.clone()), false, None));
            }
            for it in &watch.related {
                if let yt_core::Item::Video(v) = it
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
        let shuf = *self.shuffle.peek();
        if from_queue {
            self.queue_index.set(idx);
            if shuf {
                if let Some(spos) = target_spos {
                    self.shuffle_pos.set(spos);
                } else {
                    let q_len = self.queue.read().len();
                    self.shuffle_order.set(build_shuffled_order(q_len, idx));
                    self.shuffle_pos.set(0);
                }
            }
        } else {
            let mut q = self.queue.write();
            if let Some(existing) = q.iter().position(|x| x.id == vid.id) {
                self.queue_index.set(existing);
                if shuf {
                    let q_len = q.len();
                    let mut order = self.shuffle_order.write();
                    if order.len() != q_len {
                        *order = build_shuffled_order(q_len, existing);
                    }
                    let mut pos = *self.shuffle_pos.peek();
                    shuffle_place_at_end(&mut order, &mut pos, existing);
                    drop(order);
                    self.shuffle_pos.set(pos);
                }
            } else {
                q.push(vid.clone());
                let mut new_i = q.len() - 1;
                if shuf {
                    let mut order = self.shuffle_order.write();
                    let mut pos = *self.shuffle_pos.peek();
                    shuffle_place_at_end(&mut order, &mut pos, new_i);
                    trim_autoplay_queue(&mut q, &mut new_i, &mut order, &mut pos, AUTOPLAY_QUEUE_MAX);
                    drop(order);
                    self.shuffle_pos.set(pos);
                } else {
                    let mut empty_order = Vec::new();
                    let mut dummy_pos = 0;
                    trim_autoplay_queue(
                        &mut q,
                        &mut new_i,
                        &mut empty_order,
                        &mut dummy_pos,
                        AUTOPLAY_QUEUE_MAX,
                    );
                }
                self.queue_index.set(new_i);
            }
        }
        let preserve_mini = *self.force_mini.peek();
        self.activate_queue_target(vid.clone(), pl, preserve_mini);
        Some(vid)
    }

    pub fn has_prev_track(&self) -> bool {
        let q_len = self.queue.read().len();
        let rep = *self.repeat_mode.read();
        let queue_has_prev = if *self.shuffle.read() {
            let pos = *self.shuffle_pos.read();
            (pos > 0 && q_len > 1) || (rep == 1 && q_len > 0)
        } else {
            (*self.queue_index.read() > 0 && q_len > 0) || (rep == 1 && q_len > 0)
        };
        if queue_has_prev {
            return true;
        }
        self.active
            .read()
            .as_ref()
            .and_then(|a| {
                a.watch.as_ref().and_then(|w| w.playlist.as_ref()).and_then(|pl| {
                    pl.items
                        .iter()
                        .position(|v| v.id == a.video.id)
                        .map(|pos| pos > 0)
                })
            })
            .unwrap_or(false)
    }

    pub fn step_prev(&mut self) -> Option<VideoItem> {
        if *self.current_time.peek() > 3.0 {
            self.current_time.set(0.0);
            self.request_seek(0.0);
            return None;
        }
        let shuf = *self.shuffle.peek();
        let rep = *self.repeat_mode.peek();
        let pl = self.active.read().as_ref().and_then(|a| a.playlist_id.clone());
        let prev_idx = if shuf {
            let order = self.shuffle_order.read();
            let pos = *self.shuffle_pos.peek();
            if pos > 0 && pos <= order.len() {
                drop(order);
                self.shuffle_pos.set(pos - 1);
                Some(self.shuffle_order.read()[pos - 1])
            } else if rep == 1 && !order.is_empty() {
                let last = order.len() - 1;
                drop(order);
                self.shuffle_pos.set(last);
                Some(self.shuffle_order.read()[last])
            } else {
                None
            }
        } else {
            let cur = *self.queue_index.peek();
            let q_len = self.queue.read().len();
            if cur > 0 {
                Some(cur - 1)
            } else if rep == 1 && q_len > 0 {
                Some(q_len - 1)
            } else {
                None
            }
        };
        if let Some(prev_idx) = prev_idx {
            let vid = self.queue.read().get(prev_idx).cloned()?;
            self.queue_index.set(prev_idx);
            let preserve_mini = *self.force_mini.peek();
            self.activate_queue_target(vid.clone(), pl, preserve_mini);
            return Some(vid);
        }

        let playlist_prev = {
            let active_guard = self.active.read();
            active_guard.as_ref().and_then(|a| {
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
            })
        };
        if let Some((prev_v, pl_id)) = playlist_prev {
            let (inserted_at_zero, q_len) = {
                let mut q = self.queue.write();
                if let Some(existing) = q.iter().position(|x| x.id == prev_v.id) {
                    self.queue_index.set(existing);
                    (false, q.len())
                } else {
                    q.insert(0, prev_v.clone());
                    self.queue_index.set(0);
                    (true, q.len())
                }
            };
            if shuf {
                if inserted_at_zero {
                    self.shuffle_order.set(build_shuffled_order(q_len, 0));
                    self.shuffle_pos.set(0);
                } else {
                    let target_idx = *self.queue_index.peek();
                    if let Some(spos) = self.shuffle_order.read().iter().position(|&x| x == target_idx)
                    {
                        self.shuffle_pos.set(spos);
                    }
                }
            }
            let preserve_mini = *self.force_mini.peek();
            self.activate_queue_target(prev_v.clone(), Some(pl_id), preserve_mini);
            return Some(prev_v);
        }
        None
    }

    pub fn reload_current(&mut self) {
        if let Some(a) = self.active.write().as_mut() {
            a.loading = true;
            a.error = None;
        }
        let next = *self.reload_tick.peek() + 1;
        self.reload_tick.set(next);
    }

    pub fn request_seek(&mut self, secs: f64) {
        let next = *self.seek_seq.peek() + 1;
        self.seek_seq.set(next);
        self.seek_request.set(Some((next, secs.max(0.0))));
    }

    pub fn request_shorts_step(&mut self, delta: i32) {
        let cur_seq = self.shorts_nav_req.peek().0;
        self.shorts_nav_req.set((cur_seq + 1, delta));
    }

    pub fn close(&mut self) {
        let next = *self.load_epoch.peek() + 1;
        self.load_epoch.set(next);
        self.active.set(None);
        self.playing.set(false);
        self.current_time.set(0.0);
        self.duration.set(0.0);
        self.force_mini.set(false);
        self.keep_mini_once.set(false);
        self.sleep_timer_end.set(None);
        self.sleep_timer_end_of_video.set(false);
        self.queue_detached.set(false);
        self.queue_source_playlist_id.set(None);
        self.queue_user_modified.set(false);
        let clear_offline = {
            let map = self.offline_map.peek();
            !map.is_empty() && (!*self.is_offline_session.peek() || map.len() > OFFLINE_MAP_MAX)
        };
        if clear_offline {
            self.offline_map.write().clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shuffle_insert_next_new_item_plays_next_without_requeuing_played() {
        let mut order = vec![2, 0, 3, 1];
        let mut pos = 1;
        shuffle_insert_next(&mut order, &mut pos, None, 1, false);
        assert_eq!(pos, 1);
        assert_eq!(order, vec![3, 0, 1, 4, 2]);
        assert_eq!(shuffle_next_slot(&order, pos, 5, 0, 0, false), Some((1, Some(2))));
    }

    #[test]
    fn shuffle_insert_next_existing_played_item_moves_next_and_adjusts_pos() {
        let mut order = vec![0, 3, 1, 2];
        let mut pos = 1;
        shuffle_insert_next(&mut order, &mut pos, Some(0), 3, false);
        assert_eq!(pos, 0);
        assert_eq!(order, vec![2, 3, 0, 1]);
        assert_eq!(shuffle_next_slot(&order, pos, 4, 2, 0, false), Some((3, Some(1))));
    }

    #[test]
    fn shuffle_insert_next_existing_upcoming_item_moves_next() {
        let mut order = vec![0, 3, 1, 2];
        let mut pos = 1;
        shuffle_insert_next(&mut order, &mut pos, Some(2), 3, false);
        assert_eq!(pos, 1);
        assert_eq!(order, vec![0, 2, 3, 1]);
        assert_eq!(shuffle_next_slot(&order, pos, 4, 2, 0, false), Some((3, Some(2))));
    }

    #[test]
    fn shuffle_insert_next_when_detached_places_at_current_slot() {
        let mut order = vec![0, 1];
        let mut pos = 1;
        shuffle_insert_next(&mut order, &mut pos, None, 2, true);
        assert_eq!(pos, 1);
        assert_eq!(order, vec![0, 2, 1]);
        assert_eq!(shuffle_next_slot(&order, pos, 3, 1, 0, true), Some((2, Some(1))));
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
        assert_eq!(shuffle_next_slot(&order2, pos2, 2, 0, 0, true), Some((0, Some(1))));

        let mut order3 = vec![0, 1];
        let mut pos3 = 0;
        shuffle_remove_at(&mut order3, &mut pos3, 0);
        assert_eq!(order3, vec![0]);
        assert_eq!(pos3, 0);
        assert_eq!(shuffle_next_slot(&order3, pos3, 1, 0, 0, true), Some((0, Some(0))));
    }

    #[test]
    fn shuffle_place_at_end_avoids_repeat_all_wrap_on_autoplay() {
        let mut order = vec![2, 0, 1];
        let mut pos = 2;
        shuffle_place_at_end(&mut order, &mut pos, 2);
        assert_eq!(order, vec![0, 1, 2]);
        assert_eq!(pos, 2);
        assert_eq!(shuffle_next_slot(&order, pos, 3, 2, 0, false), None);
        assert_eq!(shuffle_next_slot(&order, pos, 3, 2, 1, false), Some((0, Some(0))));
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
        let mut map = std::collections::HashMap::new();
        let base = std::time::Instant::now();
        let now = base + std::time::Duration::from_secs(410);
        let make_snap = |item_count: usize, offset_secs: u64| FeedSnapshot {
            auth_ver: 0,
            selected_tab: String::new(),
            active_chip_title: None,
            selected_chip: None,
            home_chips: Vec::new(),
            items: (0..item_count)
                .map(|i| {
                    yt_core::Item::Video(VideoItem {
                        id: format!("v{i}"),
                        ..Default::default()
                    })
                })
                .collect(),
            continuation: Some(format!("cont-{item_count}")),
            updated_at: base + std::time::Duration::from_secs(offset_secs),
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
        assert!(map.values().all(|e| e.snap.items.len() == FEED_SNAPSHOT_MAX_ITEMS && e.snap.continuation.is_none()));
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
}
