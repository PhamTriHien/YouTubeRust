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
    pub feed_snapshots: Arc<parking_lot::Mutex<std::collections::HashMap<String, FeedSnapshot>>>,
}

impl AppContext {
    pub fn get_feed_snapshot(&self, key: &str, auth_ver: u64) -> Option<FeedSnapshot> {
        let guard = self.feed_snapshots.lock();
        let snap = guard.get(key)?;
        if snap.auth_ver == auth_ver
            && snap.updated_at.elapsed() < std::time::Duration::from_secs(300)
        {
            Some(snap.clone())
        } else {
            None
        }
    }

    pub fn put_feed_snapshot(&self, key: String, snap: FeedSnapshot) {
        let mut guard = self.feed_snapshots.lock();
        if !guard.contains_key(&key)
            && guard.len() >= 12
            && let Some(oldest_key) = guard
                .iter()
                .min_by_key(|(_, v)| v.updated_at)
                .map(|(k, _)| k.clone())
        {
            guard.remove(&oldest_key);
        }
        guard.insert(key, snap);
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
        self.network_gen.send_modify(|v| *v = v.wrapping_add(1));
    }

    pub fn apply_settings(&self, f: impl FnOnce(&mut Settings)) -> Settings {
        let updated = match self.store.update_settings(f) {
            Ok(s) => s,
            Err(err) => {
                tracing::warn!(error = %err, "failed to save settings");
                self.store.settings_snapshot()
            }
        };
        let cfg = settings_to_client_config(&updated);
        if let Err(err) = self.yt.update_config(cfg) {
            tracing::warn!(error = %err, "failed to update HTTP client configuration");
        } else {
            self.sync_http_clients();
        }
        (*updated).clone()
    }
}

#[derive(Clone, Copy)]
pub struct NavState {
    pub history: Signal<Vec<Route>>,
    pub index: Signal<usize>,
    pub settings: Signal<Settings>,
    pub sidebar_collapsed: Signal<bool>,
    pub subs_ver: Signal<u64>,
    pub playlists_ver: Signal<u64>,
    pub home_refresh_tick: Signal<u64>,
    pub escape_tick: Signal<u64>,
    pub toast: Signal<Option<ToastMessage>>,
    pub toast_seq: Signal<u64>,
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
            return;
        }
        let idx = *self.index.read();
        let mut hist = self.history.write();
        hist.truncate(idx + 1);
        hist.push(route);
        let next_idx = hist.len() - 1;
        drop(hist);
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
        self.initial_seek.set(start_secs.filter(|s| *s > 0.5));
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
        self.queue_detached.set(false);
        self.force_mini.set(false);
        self.is_offline_session.set(true);
        self.initial_seek.set(None);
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
        let (dst_idx, adj_cur) = {
            let mut q = self.queue.write();
            let cur = *self.queue_index.peek();
            if let Some(existing) = q.iter().position(|x| x.id == v.id) {
                if existing == cur {
                    return;
                }
                let removed = q.remove(existing);
                let adj_cur = if existing < cur { cur - 1 } else { cur };
                self.queue_index.set(adj_cur);
                let dst = (adj_cur + 1).min(q.len());
                q.insert(dst, removed);
                (dst, adj_cur)
            } else {
                let dst = (cur + 1).min(q.len());
                q.insert(dst, v);
                (dst, cur)
            }
        };
        if *self.shuffle.peek() {
            let len = self.queue.read().len();
            self.shuffle_order.set(build_shuffled_order(len, adj_cur));
            self.shuffle_pos.set(0);
            let _ = dst_idx;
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
        if let Some(idx) = inserted_idx
            && *self.shuffle.peek()
        {
            let mut order = self.shuffle_order.write();
            if !order.contains(&idx) {
                order.push(idx);
            }
        }
    }

    pub fn remove_queue_at(&mut self, idx: usize) {
        let new_len = {
            let mut q = self.queue.write();
            if idx >= q.len() {
                return;
            }
            q.remove(idx);
            let cur = *self.queue_index.peek();
            if q.is_empty() {
                self.queue_index.set(0);
                self.queue_detached.set(false);
            } else if idx < cur {
                self.queue_index.set(cur - 1);
            } else if idx == cur {
                self.queue_index.set(cur.min(q.len() - 1));
                self.queue_detached.set(true);
            }
            q.len()
        };
        if *self.shuffle.peek() {
            let cur = *self.queue_index.peek();
            self.shuffle_order.set(build_shuffled_order(new_len, cur));
            self.shuffle_pos.set(0);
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

    pub fn clear_queue(&mut self) {
        self.queue_detached.set(false);
        if let Some(cur_id) = self.active_video_id() {
            let mut q = self.queue.write();
            q.retain(|v| v.id == cur_id);
            self.queue_index.set(0);
            self.shuffle_order.set(vec![0]);
            self.shuffle_pos.set(0);
        } else {
            self.queue.write().clear();
            self.queue_index.set(0);
            self.shuffle_order.set(Vec::new());
            self.shuffle_pos.set(0);
        }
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

        if !q.is_empty() {
            if shuf && q.len() > 1 {
                let order = self.shuffle_order.read();
                let pos = *self.shuffle_pos.peek();
                if order.len() == q.len() {
                    if pos + 1 < order.len() || (rep == 1 && !order.is_empty()) {
                        return true;
                    }
                } else if (0..q.len()).any(|i| i != cur) {
                    return true;
                }
            } else if (*self.queue_detached.peek() && !shuf && cur < q.len())
                || cur + 1 < q.len()
                || rep == 1
            {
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

    pub fn next_candidate(&self, autoplay_related: bool, hide_shorts: bool) -> Option<(usize, VideoItem, Option<String>)> {
        let q = self.queue.read();
        let cur = *self.queue_index.peek();
        let rep = *self.repeat_mode.peek();
        let shuf = *self.shuffle.peek();
        let cur_pl = self.active.read().as_ref().and_then(|a| a.playlist_id.clone());

        if !q.is_empty() {
            if shuf && q.len() > 1 {
                let order = self.shuffle_order.read();
                let pos = *self.shuffle_pos.peek();
                if order.len() == q.len() {
                    if pos + 1 < order.len() {
                        let next_idx = order[pos + 1];
                        return Some((next_idx, q[next_idx].clone(), cur_pl));
                    }
                    if rep == 1 && !order.is_empty() {
                        let next_idx = order[0];
                        return Some((next_idx, q[next_idx].clone(), cur_pl));
                    }
                } else {
                    let candidates: Vec<usize> = (0..q.len()).filter(|i| *i != cur).collect();
                    if let Some(&next_idx) = candidates.first() {
                        return Some((next_idx, q[next_idx].clone(), cur_pl));
                    }
                }
            } else {
                if *self.queue_detached.peek() && !shuf && cur < q.len() {
                    return Some((cur, q[cur].clone(), cur_pl));
                }
                if cur + 1 < q.len() {
                    return Some((cur + 1, q[cur + 1].clone(), cur_pl));
                }
                if rep == 1 {
                    return Some((0, q[0].clone(), cur_pl));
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
                return Some((cur + 1, next_v.clone(), Some(pl.id.clone())));
            }
            for it in &watch.related {
                if let yt_core::Item::Video(v) = it
                    && v.id != active.video.id
                    && !(hide_shorts && v.is_short)
                {
                    return Some((cur + 1, v.clone(), None));
                }
            }
        }
        None
    }

    pub fn advance_next(&mut self, autoplay_related: bool, hide_shorts: bool) -> Option<VideoItem> {
        let (idx, vid, pl) = self.next_candidate(autoplay_related, hide_shorts)?;
        let shuf = *self.shuffle.peek();
        if shuf {
            let order_len = self.shuffle_order.read().len();
            let q_len = self.queue.read().len();
            if order_len == q_len && order_len > 1 {
                let next_pos = (*self.shuffle_pos.peek() + 1) % order_len;
                self.shuffle_pos.set(next_pos);
            }
        }
        {
            let mut q = self.queue.write();
            if idx < q.len() && q[idx].id == vid.id {
                self.queue_index.set(idx);
            } else if let Some(existing) = q.iter().position(|x| x.id == vid.id) {
                self.queue_index.set(existing);
            } else if !q.iter().any(|x| x.id == vid.id) {
                q.push(vid.clone());
                self.queue_index.set(q.len() - 1);
                if shuf {
                    let mut order = self.shuffle_order.write();
                    let new_i = q.len() - 1;
                    if !order.contains(&new_i) {
                        order.push(new_i);
                    }
                    self.shuffle_pos.set(order.len().saturating_sub(1));
                }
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
            if pos > 0 && pos < order.len() {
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
        self.sleep_timer_end.set(None);
        self.sleep_timer_end_of_video.set(false);
        self.queue_detached.set(false);
    }
}
