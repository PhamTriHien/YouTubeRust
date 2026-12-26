use std::any::Any;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Color32, ComboBox, CornerRadius, CursorIcon, FontId, Id, Layout, Margin, Order,
    Rect, RichText, ScrollArea, Sense, Shape, Stroke, StrokeKind, TextEdit, Ui, Vec2, pos2, vec2,
};
use yt_core::innertube::default_thumb;
use yt_core::json::{compact_number, format_duration, is_valid_video_id};
use yt_core::{
    CaptionTrack, ChannelItem, ChannelNotificationPref, Chapter, ChatMessage, ChatRole, Item,
    PlaylistItem, PlaylistPrivacy, Transcript, VideoItem, WatchInfo, fmt_class,
};
use yt_store::downloads::{DownloadJobSnapshot, DownloadRequest, DownloadStatus};
use yt_store::is_filtered;

use crate::icons::{Icon, draw_icon, icon_button, icon_toggle_button};
use crate::state::{AppEvent, OfflineEntryMeta, Route};
use crate::theme::Palette;
use crate::ui::cards::CardsState;
use crate::ui::comments::CommentsState;
use crate::ui::shared::{self, RichSegment, RichTextAction, UiEnv};

const MAX_RELATED_ITEMS: usize = 120;
const CHAT_MAX_MESSAGES: usize = 300;
const CHAT_SEEN_PRUNE_THRESHOLD: usize = 600;
const TRANSCRIPT_PAGE_STEP: usize = 120;
const CHAPTERS_COLLAPSED_WINDOW: usize = 8;
const TRANSCRIPT_TLANG_OPTIONS: &[(&str, &str)] = &[
    ("en", "English"),
    ("vi", "Tiếng Việt"),
    ("ja", "日本語"),
    ("ko", "한국어"),
    ("zh-Hans", "中文 (简体)"),
    ("zh-Hant", "中文 (繁體)"),
    ("es", "Español"),
    ("fr", "Français"),
    ("de", "Deutsch"),
    ("pt", "Português"),
    ("ru", "Русский"),
    ("th", "ไทย"),
    ("id", "Indonesia"),
];

struct ActiveSnapshot {
    watch: Option<Arc<WatchInfo>>,
    stream: Option<Arc<yt_core::StreamInfo>>,
    ryd: Option<yt_services::RydVotes>,
    is_offline: bool,
    fallback_title: String,
    fallback_channel_id: Option<String>,
    fallback_channel_name: String,
    fallback_channel_avatar: Option<String>,
}

impl ActiveSnapshot {
    fn from_active(a: &crate::state::ActiveMedia) -> Self {
        let has_title = a.watch.as_ref().is_some_and(|w| !w.title.is_empty())
            || a.stream.as_ref().is_some_and(|s| !s.title.is_empty());
        let has_ch_id = a.watch.as_ref().is_some_and(|w| !w.channel.id.is_empty())
            || a.stream.as_ref().is_some_and(|s| !s.channel_id.is_empty());
        let has_ch_name = a.watch.as_ref().is_some_and(|w| !w.channel.name.is_empty())
            || a.stream.as_ref().is_some_and(|s| !s.author.is_empty());
        let has_ch_avatar = a.watch.as_ref().is_some_and(|w| w.channel.avatar.is_some());
        Self {
            watch: a.watch.as_ref().map(Arc::clone),
            stream: a.stream.as_ref().map(Arc::clone),
            ryd: a.ryd.clone(),
            is_offline: a.offline_playback.is_some(),
            fallback_title: if has_title {
                String::new()
            } else {
                a.video.title.clone()
            },
            fallback_channel_id: if has_ch_id {
                None
            } else {
                a.video.channel_id.clone()
            },
            fallback_channel_name: if has_ch_name {
                String::new()
            } else {
                a.video.channel_name.clone()
            },
            fallback_channel_avatar: if has_ch_avatar {
                None
            } else {
                a.video.channel_avatar.clone()
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum SideTab {
    #[default]
    Related,
    Transcript,
    Chat,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActivePopover {
    Notif,
    Share,
    Download,
    Playlist,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TranscriptKey {
    video_id: String,
    track_idx: usize,
    tlang: String,
    retry_tick: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ChatSessionKey {
    video_id: String,
    mode_all: bool,
    is_replay: bool,
    retry_tick: u64,
    auth_ver: u64,
}

struct ChatPlaybackClock {
    pos_ms: AtomicU64,
    playing: AtomicBool,
    rate_milli: AtomicU32,
}

impl ChatPlaybackClock {
    fn new() -> Self {
        Self {
            pos_ms: AtomicU64::new(0),
            playing: AtomicBool::new(false),
            rate_milli: AtomicU32::new(1000),
        }
    }

    fn update(&self, secs: f64, playing: bool, speed: f64) {
        let ms = if secs.is_finite() && secs > 0.0 {
            (secs * 1000.0) as u64
        } else {
            0
        };
        let rate = if speed.is_finite() {
            (speed.clamp(0.25, 4.0) * 1000.0).round() as u32
        } else {
            1000
        };
        self.pos_ms.store(ms, Ordering::Relaxed);
        self.playing.store(playing, Ordering::Relaxed);
        self.rate_milli.store(rate, Ordering::Relaxed);
    }

    fn snapshot(&self) -> (u64, bool, f64) {
        let ms = self.pos_ms.load(Ordering::Relaxed);
        let playing = self.playing.load(Ordering::Relaxed);
        let rate = f64::from(self.rate_milli.load(Ordering::Relaxed)) / 1000.0;
        (ms, playing, rate.clamp(0.25, 4.0))
    }
}

enum WatchEvent {
    WatchMetaRefreshed {
        video_id: String,
        playlist_id: Option<String>,
        epoch: u64,
        auth_ver: u64,
        res: Result<Arc<WatchInfo>, String>,
    },
    SubscribedDone {
        video_id: String,
        channel: ChannelItem,
        prev: bool,
        auth_ver: u64,
        res: Result<(), String>,
    },
    NotifPrefDone {
        video_id: String,
        prev: Option<ChannelNotificationPref>,
        auth_ver: u64,
        res: Result<(), String>,
    },
    RatingDone {
        video_id: String,
        prev: i8,
        auth_ver: u64,
        res: Result<(), String>,
    },
    WatchLaterDone {
        video_id: String,
        target_in: bool,
        auth_ver: u64,
        res: Result<(), String>,
    },
    MembershipsLoaded {
        video_id: String,
        auth_ver: u64,
        res: Result<Vec<(String, String, bool)>, String>,
    },
    OwnedPlaylistsLoaded {
        auth_ver: u64,
        res: Result<Vec<PlaylistItem>, String>,
    },
    PlaylistToggleDone {
        video_id: String,
        playlist_id: String,
        target_in: bool,
        auth_ver: u64,
        res: Result<(), String>,
    },
    PlaylistCreated {
        video_id: String,
        name: String,
        auth_ver: u64,
        res: Result<String, String>,
    },
    RelatedMoreLoaded {
        video_id: String,
        seq: u64,
        res: Result<yt_core::Page, String>,
    },
    TranscriptLoaded {
        key: TranscriptKey,
        res: Result<Transcript, String>,
    },
    ChatBatch {
        epoch: u64,
        messages: Vec<ChatMessage>,
        send_params: Option<String>,
        reset: bool,
    },
    ChatError {
        epoch: u64,
        err: Option<String>,
    },
    ChatEnded {
        epoch: u64,
        ended: bool,
    },
    ChatSent {
        video_id: String,
        res: Result<(), String>,
    },
}

pub struct WatchPageState {
    current_video_id: String,
    last_nav_id: u64,
    last_applied_start: Option<f64>,
    last_auth_ver: u64,
    synced_watch_for: Option<(String, u64)>,
    queue_source_playlist_id: Option<String>,

    show_desc: bool,
    cached_desc_key: (String, bool, usize),
    cached_desc_lines: Vec<Vec<RichSegment>>,
    chapters_expanded: bool,
    active_popover: Option<ActivePopover>,
    popover_anchor: Rect,
    popover_opened_this_frame: bool,
    show_dl_formats: bool,

    subscribed: bool,
    sub_busy: bool,
    notif_pref: Option<ChannelNotificationPref>,
    notif_busy: bool,
    base_rating: i8,
    rating: i8,
    rating_busy: bool,
    wl_remote_saved: Option<bool>,
    wl_busy: bool,
    action_status: Option<(bool, String)>,

    membership_loaded_for: Option<(String, u64)>,
    membership_loading: bool,
    membership_playlists: Vec<(String, String)>,
    remote_playlists: Option<Result<Vec<PlaylistItem>, String>>,
    remote_pl_loading: bool,
    remote_pl_auth_ver: u64,
    remote_added_ids: HashSet<String>,
    pl_busy: HashSet<String>,
    new_pl_name: String,
    creating_pl: bool,

    comments: CommentsState,

    side_tab: SideTab,
    related_items: Vec<Item>,
    related_cont: Option<String>,
    related_loading_more: bool,
    related_error: Option<String>,
    related_seq: u64,

    transcript_track_idx: usize,
    transcript_track_init_for: Option<String>,
    transcript_tlang: String,
    transcript_filter: String,
    transcript_data: Option<Transcript>,
    transcript_loading: bool,
    transcript_error: Option<String>,
    transcript_fetched_key: Option<TranscriptKey>,
    transcript_retry_tick: u64,
    transcript_auto_scroll: bool,
    transcript_last_scrolled_cue: Option<usize>,
    transcript_visible_limit: usize,
    transcript_limit_key: (String, usize, String, String),
    transcript_filtered_key: (String, usize, String, String, usize),
    transcript_filtered_indices: Vec<usize>,
    transcript_row_heights: Vec<f32>,
    transcript_row_heights_width: f32,

    chat_mode_all: bool,
    chat_messages: Vec<ChatMessage>,
    chat_row_heights: Vec<f32>,
    chat_heights_width: f32,
    chat_seen_ids: HashSet<String>,
    chat_error: Option<String>,
    chat_send_error: Option<String>,
    chat_ended: bool,
    chat_retry_tick: u64,
    chat_auto_scroll: bool,
    chat_force_scroll_bottom: bool,
    chat_last_scroll_y: f32,
    chat_active_key: Option<ChatSessionKey>,
    chat_draft: String,
    chat_sending: bool,
    chat_send_params: Option<String>,
    chat_epoch: Arc<AtomicU64>,
    chat_cancel: Arc<tokio::sync::Notify>,
    chat_clock: Arc<ChatPlaybackClock>,
}

impl Default for WatchPageState {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for WatchPageState {
    fn drop(&mut self) {
        self.chat_epoch.fetch_add(1, Ordering::SeqCst);
        self.chat_cancel.notify_waiters();
    }
}

impl WatchPageState {
    pub fn new() -> Self {
        Self {
            current_video_id: String::new(),
            last_nav_id: 0,
            last_applied_start: None,
            last_auth_ver: u64::MAX,
            synced_watch_for: None,
            queue_source_playlist_id: None,

            show_desc: false,
            cached_desc_key: (String::new(), false, 0),
            cached_desc_lines: Vec::new(),
            chapters_expanded: false,
            active_popover: None,
            popover_anchor: Rect::NOTHING,
            popover_opened_this_frame: false,
            show_dl_formats: false,

            subscribed: false,
            sub_busy: false,
            notif_pref: None,
            notif_busy: false,
            base_rating: 0,
            rating: 0,
            rating_busy: false,
            wl_remote_saved: None,
            wl_busy: false,
            action_status: None,

            membership_loaded_for: None,
            membership_loading: false,
            membership_playlists: Vec::new(),
            remote_playlists: None,
            remote_pl_loading: false,
            remote_pl_auth_ver: u64::MAX,
            remote_added_ids: HashSet::new(),
            pl_busy: HashSet::new(),
            new_pl_name: String::new(),
            creating_pl: false,

            comments: CommentsState::new(),

            side_tab: SideTab::Related,
            related_items: Vec::new(),
            related_cont: None,
            related_loading_more: false,
            related_error: None,
            related_seq: 0,

            transcript_track_idx: 0,
            transcript_track_init_for: None,
            transcript_tlang: String::new(),
            transcript_filter: String::new(),
            transcript_data: None,
            transcript_loading: false,
            transcript_error: None,
            transcript_fetched_key: None,
            transcript_retry_tick: 0,
            transcript_auto_scroll: true,
            transcript_last_scrolled_cue: None,
            transcript_visible_limit: TRANSCRIPT_PAGE_STEP,
            transcript_limit_key: (String::new(), 0, String::new(), String::new()),
            transcript_filtered_key: (String::new(), 0, String::new(), String::new(), 0),
            transcript_filtered_indices: Vec::new(),
            transcript_row_heights: Vec::new(),
            transcript_row_heights_width: 0.0,

            chat_mode_all: false,
            chat_messages: Vec::new(),
            chat_row_heights: Vec::new(),
            chat_heights_width: 0.0,
            chat_seen_ids: HashSet::new(),
            chat_error: None,
            chat_send_error: None,
            chat_ended: false,
            chat_retry_tick: 0,
            chat_auto_scroll: true,
            chat_force_scroll_bottom: false,
            chat_last_scroll_y: 0.0,
            chat_active_key: None,
            chat_draft: String::new(),
            chat_sending: false,
            chat_send_params: None,
            chat_epoch: Arc::new(AtomicU64::new(0)),
            chat_cancel: Arc::new(tokio::sync::Notify::new()),
            chat_clock: Arc::new(ChatPlaybackClock::new()),
        }
    }

    pub fn dismiss_popovers(&mut self) -> bool {
        let had = self.active_popover.is_some();
        self.active_popover = None;
        self.popover_opened_this_frame = false;
        had
    }

    fn toggle_popover(&mut self, kind: ActivePopover, anchor: Rect) {
        if self.active_popover == Some(kind) {
            self.active_popover = None;
            self.popover_opened_this_frame = false;
        } else {
            self.active_popover = Some(kind);
            self.popover_anchor = anchor;
            self.popover_opened_this_frame = true;
        }
    }

    fn stop_chat(&mut self) {
        if self.chat_active_key.is_some() {
            self.chat_active_key = None;
            self.chat_epoch.fetch_add(1, Ordering::SeqCst);
            self.chat_cancel.notify_waiters();
        }
    }

    fn reset_for_video(&mut self, video_id: &str) {
        self.stop_chat();
        self.current_video_id = video_id.to_string();
        self.synced_watch_for = None;

        self.show_desc = false;
        self.cached_desc_key = (String::new(), false, 0);
        self.cached_desc_lines.clear();
        self.chapters_expanded = false;
        self.active_popover = None;
        self.popover_opened_this_frame = false;
        self.show_dl_formats = false;

        self.subscribed = false;
        self.sub_busy = false;
        self.notif_pref = None;
        self.notif_busy = false;
        self.base_rating = 0;
        self.rating = 0;
        self.rating_busy = false;
        self.wl_remote_saved = None;
        self.wl_busy = false;
        self.action_status = None;

        self.membership_loaded_for = None;
        self.membership_loading = false;
        self.membership_playlists.clear();
        self.remote_added_ids.clear();
        self.pl_busy.clear();
        self.new_pl_name.clear();
        self.creating_pl = false;

        self.related_items.clear();
        self.related_cont = None;
        self.related_loading_more = false;
        self.related_error = None;
        self.related_seq = self.related_seq.wrapping_add(1);

        self.transcript_track_idx = 0;
        self.transcript_track_init_for = None;
        self.transcript_tlang.clear();
        self.transcript_filter.clear();
        self.transcript_data = None;
        self.transcript_loading = false;
        self.transcript_error = None;
        self.transcript_fetched_key = None;
        self.transcript_last_scrolled_cue = None;
        self.transcript_visible_limit = TRANSCRIPT_PAGE_STEP;
        self.transcript_filtered_key = (String::new(), 0, String::new(), String::new(), 0);
        self.transcript_filtered_indices.clear();
        self.transcript_row_heights.clear();

        self.chat_messages.clear();
        self.chat_row_heights.clear();
        self.chat_seen_ids.clear();
        self.chat_error = None;
        self.chat_send_error = None;
        self.chat_ended = false;
        self.chat_auto_scroll = true;
        self.chat_force_scroll_bottom = false;
        self.chat_last_scroll_y = 0.0;
        self.chat_draft.clear();
        self.chat_sending = false;
        self.chat_send_params = None;
    }

    pub fn handle_custom_event(&mut self, ev: &dyn Any, env: &mut UiEnv<'_>) -> bool {
        if self.comments.handle_custom_event(ev, env) {
            return true;
        }
        let Some(watch_ev) = ev.downcast_ref::<WatchEvent>() else {
            return false;
        };

        match watch_ev {
            WatchEvent::WatchMetaRefreshed {
                video_id,
                playlist_id,
                epoch,
                auth_ver,
                res,
            } => {
                if *epoch != env.queue.load_epoch || *auth_ver != env.auth.version {
                    return true;
                }
                if let Ok(fresh) = res {
                    if let Some(pl) = &fresh.playlist
                        && !pl.items.is_empty()
                        && !env.queue.queue_user_modified
                    {
                        if self.queue_source_playlist_id.as_deref() == Some(pl.id.as_str()) {
                            env.queue.append_unseen_playlist_items(pl.items.clone());
                        } else {
                            env.queue.sync_playlist_queue(pl.items.clone(), video_id);
                            self.queue_source_playlist_id = Some(pl.id.clone());
                        }
                    }
                    if let Some(active) = env.queue.active.as_mut()
                        && active.video.id == *video_id
                        && (playlist_id.is_none() || active.playlist_id == *playlist_id)
                    {
                        active.watch = Some(Arc::clone(fresh));
                        self.synced_watch_for = None;
                    }
                }
            }
            WatchEvent::SubscribedDone {
                video_id,
                channel,
                prev,
                auth_ver,
                res,
            } => {
                self.sub_busy = false;
                if *auth_ver != env.auth.version || self.current_video_id != *video_id {
                    return true;
                }
                if let Err(err) = res {
                    self.subscribed = *prev;
                    env.auth.set_channel_subscribed(channel.clone(), *prev);
                    env.nav.bump_subs();
                    self.action_status = Some((true, err.clone()));
                    env.toast_err(err.clone());
                }
            }
            WatchEvent::NotifPrefDone {
                video_id,
                prev,
                auth_ver,
                res,
            } => {
                self.notif_busy = false;
                if *auth_ver != env.auth.version || self.current_video_id != *video_id {
                    return true;
                }
                if let Err(err) = res {
                    self.notif_pref = *prev;
                    self.action_status = Some((true, err.clone()));
                    env.toast_err(err.clone());
                }
            }
            WatchEvent::RatingDone {
                video_id,
                prev,
                auth_ver,
                res,
            } => {
                self.rating_busy = false;
                if *auth_ver != env.auth.version || self.current_video_id != *video_id {
                    return true;
                }
                if let Err(err) = res {
                    self.rating = *prev;
                    self.action_status = Some((true, err.clone()));
                    env.toast_err(err.clone());
                }
            }
            WatchEvent::WatchLaterDone {
                video_id,
                target_in,
                auth_ver,
                res,
            } => {
                self.wl_busy = false;
                if *auth_ver != env.auth.version || self.current_video_id != *video_id {
                    return true;
                }
                match res {
                    Ok(()) => {
                        self.wl_remote_saved = Some(*target_in);
                        if *target_in {
                            self.remote_added_ids.insert("WL".to_string());
                            let msg = env.tr("Saved to Watch Later").to_string();
                            env.toast(msg);
                        } else {
                            self.remote_added_ids.remove("WL");
                            let msg = env.tr("Remove from Watch Later").to_string();
                            env.toast(msg);
                        }
                    }
                    Err(err) => {
                        env.toast_err(err.clone());
                    }
                }
            }
            WatchEvent::MembershipsLoaded {
                video_id,
                auth_ver,
                res,
            } => {
                if self.membership_loaded_for.as_ref() != Some(&(video_id.clone(), *auth_ver)) {
                    return true;
                }
                self.membership_loading = false;
                if let Ok(memberships) = res {
                    let mut wl_saved = false;
                    let mut added = HashSet::new();
                    let mut playlists = Vec::new();
                    let mut seen_pls = HashSet::new();
                    for (pid, title, selected) in memberships {
                        if *selected {
                            if pid == "WL" {
                                wl_saved = true;
                            }
                            added.insert(pid.clone());
                        }
                        if !pid.is_empty()
                            && pid != "WL"
                            && pid != "LL"
                            && seen_pls.insert(pid.clone())
                        {
                            playlists.push((pid.clone(), title.clone()));
                        }
                    }
                    self.wl_remote_saved = Some(wl_saved);
                    self.remote_added_ids = added;
                    self.membership_playlists = playlists;
                }
            }
            WatchEvent::OwnedPlaylistsLoaded { auth_ver, res } => {
                if self.remote_pl_auth_ver == *auth_ver {
                    self.remote_playlists = Some(res.clone());
                    self.remote_pl_loading = false;
                }
            }
            WatchEvent::PlaylistToggleDone {
                video_id,
                playlist_id,
                target_in,
                auth_ver,
                res,
            } => {
                self.pl_busy.remove(playlist_id);
                if *auth_ver != env.auth.version || self.current_video_id != *video_id {
                    return true;
                }
                match res {
                    Ok(()) => {
                        if *target_in {
                            self.remote_added_ids.insert(playlist_id.clone());
                            let msg = env.tr("Saved to YouTube playlist").to_string();
                            env.toast(msg);
                        } else {
                            self.remote_added_ids.remove(playlist_id);
                            let msg = env.tr("Removed from playlist").to_string();
                            env.toast(msg);
                        }
                    }
                    Err(err) => {
                        env.toast_err(err.clone());
                    }
                }
            }
            WatchEvent::PlaylistCreated {
                video_id,
                name,
                auth_ver,
                res,
            } => {
                self.creating_pl = false;
                if *auth_ver != env.auth.version || self.current_video_id != *video_id {
                    return true;
                }
                match res {
                    Ok(yt_id) => {
                        self.remote_added_ids.insert(yt_id.clone());
                        if !self.membership_playlists.iter().any(|(id, _)| id == yt_id) {
                            self.membership_playlists
                                .push((yt_id.clone(), name.clone()));
                        }
                        crate::actions::refresh_cloud_playlists(env.svc);
                        env.nav.bump_playlists();
                        let msg = env.tr("Playlist created").to_string();
                        env.toast(msg);
                    }
                    Err(err) => {
                        env.toast_err(err.clone());
                    }
                }
            }
            WatchEvent::RelatedMoreLoaded { video_id, seq, res } => {
                if self.current_video_id != *video_id || self.related_seq != *seq {
                    return true;
                }
                self.related_loading_more = false;
                match res {
                    Ok(page) => {
                        push_unique_related(&mut self.related_items, page.items.iter().cloned());
                        let hit_cap = self.related_items.len() >= MAX_RELATED_ITEMS;
                        self.related_cont = if hit_cap {
                            None
                        } else {
                            page.continuation.clone()
                        };
                        self.related_error = None;
                    }
                    Err(err) => {
                        self.related_error = Some(err.clone());
                    }
                }
            }
            WatchEvent::TranscriptLoaded { key, res } => {
                if self.transcript_fetched_key.as_ref() != Some(key) {
                    return true;
                }
                self.transcript_loading = false;
                match res {
                    Ok(tr) => {
                        self.transcript_data = Some(tr.clone());
                        self.transcript_filtered_key =
                            (String::new(), 0, String::new(), String::new(), 0);
                        self.transcript_filtered_indices.clear();
                        self.transcript_row_heights.clear();
                        self.transcript_error = None;
                    }
                    Err(err) => {
                        self.transcript_error = Some(err.clone());
                    }
                }
            }
            WatchEvent::ChatBatch {
                epoch,
                messages,
                send_params,
                reset,
            } => {
                if self.chat_epoch.load(Ordering::SeqCst) != *epoch {
                    return true;
                }
                if *reset {
                    self.chat_messages.clear();
                    self.chat_row_heights.clear();
                    self.chat_seen_ids.clear();
                    self.chat_ended = false;
                    self.chat_auto_scroll = true;
                    self.chat_force_scroll_bottom = true;
                }
                if send_params.is_some() {
                    self.chat_send_params = send_params.clone();
                }
                if self.chat_error.is_some() {
                    self.chat_error = None;
                }
                if self.chat_ended {
                    self.chat_ended = false;
                }
                for m in messages {
                    if m.id.is_empty() || self.chat_seen_ids.insert(m.id.clone()) {
                        self.chat_messages.push(m.clone());
                        self.chat_row_heights.push(0.0);
                    }
                }
                if self.chat_messages.len() > CHAT_MAX_MESSAGES {
                    let drop_n = self.chat_messages.len() - CHAT_MAX_MESSAGES;
                    self.chat_messages.drain(0..drop_n);
                    if self.chat_row_heights.len() >= drop_n {
                        self.chat_row_heights.drain(0..drop_n);
                    } else {
                        self.chat_row_heights.clear();
                    }
                }
                if self.chat_seen_ids.len() > CHAT_SEEN_PRUNE_THRESHOLD {
                    self.chat_seen_ids = self
                        .chat_messages
                        .iter()
                        .filter(|m| !m.id.is_empty())
                        .map(|m| m.id.clone())
                        .collect();
                }
            }
            WatchEvent::ChatError { epoch, err } => {
                if self.chat_epoch.load(Ordering::SeqCst) == *epoch {
                    self.chat_error = err.clone();
                }
            }
            WatchEvent::ChatEnded { epoch, ended } => {
                if self.chat_epoch.load(Ordering::SeqCst) == *epoch {
                    self.chat_ended = *ended;
                }
            }
            WatchEvent::ChatSent { video_id, res } => {
                self.chat_sending = false;
                if self.current_video_id != *video_id {
                    return true;
                }
                match res {
                    Ok(()) => {
                        self.chat_draft.clear();
                        self.chat_send_error = None;
                    }
                    Err(err) => {
                        self.chat_send_error = Some(err.clone());
                    }
                }
            }
        }
        true
    }

    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ui: &mut Ui,
        frame: &mut eframe::Frame,
        video_id: &str,
        playlist_id: Option<&str>,
        start_secs: Option<f64>,
        cards: &mut CardsState,
        env: &mut UiEnv<'_>,
    ) {
        self.sync_route_and_metadata(video_id, playlist_id, start_secs, env);

        self.chat_clock.update(
            env.player.current_time(),
            !env.player.is_paused(),
            env.player.selected_speed(),
        );

        if env.queue.is_fullscreen {
            self.stop_chat();
            let full_rect = ui.max_rect();
            env.player.paint_stage(
                ui,
                frame,
                full_rect,
                0.0,
                false,
                env.svc,
                env.settings,
                env.nav,
                env.auth,
                env.queue,
                env.images,
                env.palette,
            );
            return;
        }

        let active_media = env
            .queue
            .active
            .as_ref()
            .filter(|a| a.video.id == video_id)
            .map(ActiveSnapshot::from_active);
        let watch = active_media.as_ref().and_then(|a| a.watch.as_deref());
        let stream = active_media.as_ref().and_then(|a| a.stream.as_deref());
        let has_live_chat = watch.is_some_and(|w| w.live_chat.is_some());
        let captions: &[CaptionTrack] = stream.map(|s| s.captions.as_slice()).unwrap_or(&[]);
        let has_transcript = !captions.is_empty();

        let effective_tab = match self.side_tab {
            SideTab::Chat if has_live_chat => SideTab::Chat,
            SideTab::Transcript if has_transcript => SideTab::Transcript,
            _ => SideTab::Related,
        };

        self.sync_live_chat(video_id, effective_tab, watch, env);

        let viewport_h = ui.available_height().max(480.0);
        let theater = env.queue.theater;

        ScrollArea::vertical()
            .id_salt(("yt_watch_scroll", video_id))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let outer_pad = if theater { 0.0 } else { 16.0 };
                egui::Frame::new()
                    .inner_margin(Margin {
                        left: outer_pad as i8,
                        right: outer_pad as i8,
                        top: 12,
                        bottom: 24,
                    })
                    .show(ui, |ui| {
                        let avail_w = ui.available_width().max(320.0);

                        if theater {
                            let stage_h = (avail_w * 9.0 / 16.0)
                                .min(viewport_h * 0.72)
                                .max(240.0)
                                .round();
                            self.render_stage_slot(ui, frame, vec2(avail_w, stage_h), 0.0, env);
                            ui.add_space(16.0);

                            egui::Frame::new()
                                .inner_margin(Margin::symmetric(16, 0))
                                .show(ui, |ui| {
                                    let inner_w = ui.available_width().max(320.0);
                                    self.render_columns(
                                        ui,
                                        frame,
                                        inner_w,
                                        false,
                                        video_id,
                                        playlist_id,
                                        effective_tab,
                                        has_live_chat,
                                        has_transcript,
                                        captions,
                                        active_media.as_ref(),
                                        cards,
                                        env,
                                    );
                                });
                        } else {
                            self.render_columns(
                                ui,
                                frame,
                                avail_w,
                                true,
                                video_id,
                                playlist_id,
                                effective_tab,
                                has_live_chat,
                                has_transcript,
                                captions,
                                active_media.as_ref(),
                                cards,
                                env,
                            );
                        }
                    });
            });

        self.render_active_popover(ui.ctx(), video_id, active_media.as_ref(), env);
    }

    fn sync_route_and_metadata(
        &mut self,
        video_id: &str,
        playlist_id: Option<&str>,
        start_secs: Option<f64>,
        env: &mut UiEnv<'_>,
    ) {
        if self.current_video_id != video_id {
            env.queue.loop_playback = false;
            self.reset_for_video(video_id);
        }

        let active_info = env.queue.active.as_ref().map(|a| {
            (
                a.video.id == video_id,
                a.playlist_id.as_deref() == playlist_id,
                a.video.is_short,
                a.offline_playback.is_some(),
            )
        });
        let active_matches_vid = active_info.is_some_and(|(m, _, _, _)| m);

        if !active_matches_vid {
            env.queue.loop_playback = false;
            self.last_applied_start = start_secs;
            self.last_nav_id = env.nav.current_nav_id();

            let offline_hit = if env.queue.is_offline_session() {
                env.queue
                    .offline_map
                    .get(video_id)
                    .filter(|(p, _, _)| p.exists())
                    .cloned()
            } else {
                None
            };

            if let Some((path, is_hls_bundle, sub)) = offline_hit {
                let meta = env
                    .downloads
                    .iter()
                    .find(|j| j.video.id == video_id)
                    .map(|j| j.video.clone())
                    .or_else(|| env.queue.queue.iter().find(|v| v.id == video_id).cloned())
                    .unwrap_or_else(|| VideoItem {
                        id: video_id.to_string(),
                        thumbnail: default_thumb(video_id),
                        ..Default::default()
                    });
                env.queue
                    .open_offline_at(meta, path, is_hls_bundle, sub, start_secs);
            } else {
                env.queue.open_video_at(
                    VideoItem {
                        id: video_id.to_string(),
                        thumbnail: default_thumb(video_id),
                        ..Default::default()
                    },
                    playlist_id.map(str::to_string),
                    start_secs,
                );
            }
        } else if let Some((_, same_pl, was_short, is_offline)) = active_info {
            if was_short && !is_offline {
                env.queue.loop_playback = false;
                env.queue.ensure_active_in_watch_queue();
            }

            if playlist_id.is_some() && !is_offline && !same_pl {
                if let Some(a) = env.queue.active.as_mut()
                    && a.video.id == video_id
                {
                    a.playlist_id = playlist_id.map(str::to_string);
                }
                self.synced_watch_for = None;
                self.spawn_watch_meta_refresh(
                    video_id,
                    playlist_id.map(str::to_string),
                    env.queue.load_epoch,
                    env.auth.version,
                    env,
                );
            }

            let cur_nav_id = env.nav.current_nav_id();
            let start_changed = start_secs != self.last_applied_start;
            let retriggered = cur_nav_id != self.last_nav_id;
            if start_changed || retriggered {
                self.last_applied_start = start_secs;
                self.last_nav_id = cur_nav_id;
                if let Some(secs) = start_secs.filter(|s| s.is_finite() && *s >= 0.0) {
                    env.player.seek_to(secs, env.queue);
                }
            }
        }

        let auth_ver = env.auth.version;
        if self.last_auth_ver != auth_ver {
            let had_prev_auth = self.last_auth_ver != u64::MAX;
            self.last_auth_ver = auth_ver;
            self.synced_watch_for = None;
            self.remote_pl_auth_ver = auth_ver;
            self.remote_playlists = None;
            self.remote_pl_loading = false;
            self.membership_loaded_for = None;
            self.membership_loading = false;
            self.membership_playlists.clear();
            self.wl_remote_saved = None;
            self.remote_added_ids.clear();
            self.pl_busy.clear();

            if !env.auth.signed_in {
                self.subscribed = false;
                self.notif_pref = None;
                self.base_rating = 0;
                self.rating = 0;
            }

            if had_prev_auth
                && let Some(active) = env.queue.active.as_ref()
                && active.video.id == video_id
                && active.offline_playback.is_none()
            {
                let pl = active
                    .playlist_id
                    .clone()
                    .or_else(|| playlist_id.map(str::to_string));
                self.spawn_watch_meta_refresh(video_id, pl, env.queue.load_epoch, auth_ver, env);
            }
        }

        if !env.auth.has_web {
            self.membership_loaded_for = None;
            self.membership_loading = false;
            self.wl_remote_saved = None;
            self.membership_playlists.clear();
            self.remote_added_ids.clear();
        }

        let (watch_arc, stream_arc) = match env
            .queue
            .active
            .as_ref()
            .filter(|a| a.video.id == video_id)
        {
            Some(a) => (
                a.watch.as_ref().map(Arc::clone),
                a.stream.as_ref().map(Arc::clone),
            ),
            None => return,
        };

        if let Some(stream) = &stream_arc
            && watch_arc.is_none()
            && !stream.channel_id.is_empty()
            && self.synced_watch_for.is_none()
        {
            self.subscribed =
                env.auth.signed_in && env.auth.is_channel_subscribed(&stream.channel_id);
        }

        let needs_watch_sync = self
            .synced_watch_for
            .as_ref()
            .is_none_or(|(vid, ver)| vid != video_id || *ver != auth_ver);
        if let Some(w) = &watch_arc
            && needs_watch_sync
        {
            let sync_key = (video_id.to_string(), auth_ver);
            self.synced_watch_for = Some(sync_key);
            if !w.channel.id.is_empty() {
                if env.auth.signed_in {
                    self.subscribed = w.is_subscribed;
                    env.auth
                        .set_channel_subscribed(w.channel.clone(), w.is_subscribed);
                } else {
                    self.subscribed = false;
                }
            }
            self.notif_pref = if env.auth.signed_in {
                w.notification_pref
            } else {
                None
            };
            if env.auth.signed_in {
                self.base_rating = w.like_status;
                self.rating = w.like_status;
            } else {
                self.base_rating = 0;
                self.rating = 0;
            }
            self.show_dl_formats = false;

            let mut deduped = Vec::new();
            push_unique_related(&mut deduped, w.related.iter().cloned());
            let hit_cap = deduped.len() >= MAX_RELATED_ITEMS;
            self.related_items = deduped;
            self.related_cont = if hit_cap {
                None
            } else {
                w.related_continuation.clone()
            };
            self.related_error = None;

            if let Some(pl) = &w.playlist
                && !pl.items.is_empty()
                && !env.queue.queue_user_modified
            {
                if self.queue_source_playlist_id.as_deref() == Some(pl.id.as_str()) {
                    env.queue.append_unseen_playlist_items(pl.items.clone());
                } else {
                    let same_source = !env.queue.queue.is_empty()
                        && env
                            .queue
                            .queue
                            .iter()
                            .all(|qv| pl.items.iter().any(|pv| pv.id == qv.id));
                    let has_custom_queue =
                        playlist_id.is_none() && env.queue.queue.len() > 1 && !same_source;
                    if !has_custom_queue {
                        env.queue.sync_playlist_queue(pl.items.clone(), video_id);
                        self.queue_source_playlist_id = Some(pl.id.clone());
                    }
                }
            }
        }
    }

    fn spawn_watch_meta_refresh(
        &self,
        video_id: &str,
        playlist_id: Option<String>,
        epoch: u64,
        auth_ver: u64,
        env: &UiEnv<'_>,
    ) {
        let svc = env.svc.clone();
        let vid = video_id.to_string();
        let pl = playlist_id;
        svc.rt.clone().spawn(async move {
            let res = svc
                .yt
                .watch_next(&vid, pl.as_deref())
                .await
                .map(Arc::new)
                .map_err(|e| e.to_string());
            svc.emit(AppEvent::Custom(Box::new(WatchEvent::WatchMetaRefreshed {
                video_id: vid,
                playlist_id: pl,
                epoch,
                auth_ver,
                res,
            })));
        });
    }

    fn render_stage_slot(
        &mut self,
        ui: &mut Ui,
        frame: &mut eframe::Frame,
        size: Vec2,
        corner_radius: f32,
        env: &mut UiEnv<'_>,
    ) {
        if env.queue.force_mini {
            let palette = env.palette;
            let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
            let radius = corner_radius.clamp(0.0, 255.0).round() as u8;
            ui.painter().rect(
                rect,
                CornerRadius::same(radius),
                palette.bg_surface,
                Stroke::new(1.0, palette.border),
                StrokeKind::Inside,
            );
            let inner = rect.shrink2(vec2(24.0, 24.0));
            ui.scope_builder(egui::UiBuilder::new().max_rect(inner), |ui| {
                ui.centered_and_justified(|ui| {
                    ui.vertical_centered(|ui| {
                        let (icon_rect, _) =
                            ui.allocate_exact_size(Vec2::splat(36.0), Sense::hover());
                        draw_icon(
                            ui.painter(),
                            icon_rect,
                            Icon::MiniPlayer,
                            palette.text_secondary,
                        );
                        ui.add_space(10.0);
                        ui.label(
                            RichText::new(env.tr("Playing in Mini-player"))
                                .size(15.0)
                                .strong()
                                .color(palette.text_primary),
                        );
                        ui.add_space(10.0);
                        if shared::primary_button(ui, env.tr("Restore"), palette).clicked() {
                            env.queue.force_mini = false;
                        }
                    });
                });
            });
            return;
        }

        let (stage_rect, _) = ui.allocate_exact_size(size, Sense::hover());
        let mut stage_ui = ui.new_child(egui::UiBuilder::new().max_rect(stage_rect));
        env.player.paint_stage(
            &mut stage_ui,
            frame,
            stage_rect,
            corner_radius,
            false,
            env.svc,
            env.settings,
            env.nav,
            env.auth,
            env.queue,
            env.images,
            env.palette,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn render_columns(
        &mut self,
        ui: &mut Ui,
        frame: &mut eframe::Frame,
        avail_w: f32,
        include_stage_in_left: bool,
        video_id: &str,
        playlist_id: Option<&str>,
        effective_tab: SideTab,
        has_live_chat: bool,
        has_transcript: bool,
        captions: &[CaptionTrack],
        active_media: Option<&ActiveSnapshot>,
        cards: &mut CardsState,
        env: &mut UiEnv<'_>,
    ) {
        let two_column = avail_w >= 860.0;

        if two_column {
            let gap = 20.0;
            let sidebar_w = (avail_w * 0.32).clamp(320.0, 420.0).round();
            let left_w = (avail_w - sidebar_w - gap).max(400.0);

            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = gap;

                ui.allocate_ui_with_layout(
                    vec2(left_w, 0.0),
                    Layout::top_down(Align::LEFT),
                    |ui| {
                        ui.set_width(left_w);
                        if include_stage_in_left {
                            let stage_h = (left_w * 9.0 / 16.0).round();
                            self.render_stage_slot(ui, frame, vec2(left_w, stage_h), 12.0, env);
                            ui.add_space(14.0);
                        }
                        self.render_left_column(ui, video_id, playlist_id, active_media, env);
                    },
                );

                ui.allocate_ui_with_layout(
                    vec2(sidebar_w, 0.0),
                    Layout::top_down(Align::LEFT),
                    |ui| {
                        ui.set_width(sidebar_w);
                        self.render_sidebar(
                            ui,
                            sidebar_w,
                            video_id,
                            effective_tab,
                            has_live_chat,
                            has_transcript,
                            captions,
                            active_media,
                            cards,
                            env,
                        );
                    },
                );
            });
        } else {
            if include_stage_in_left {
                let stage_h = (avail_w * 9.0 / 16.0).round();
                self.render_stage_slot(ui, frame, vec2(avail_w, stage_h), 12.0, env);
                ui.add_space(14.0);
            }
            self.render_left_column(ui, video_id, playlist_id, active_media, env);
            ui.add_space(16.0);
            self.render_sidebar(
                ui,
                avail_w,
                video_id,
                effective_tab,
                has_live_chat,
                has_transcript,
                captions,
                active_media,
                cards,
                env,
            );
        }
    }

    fn render_left_column(
        &mut self,
        ui: &mut Ui,
        video_id: &str,
        playlist_id: Option<&str>,
        active_media: Option<&ActiveSnapshot>,
        env: &mut UiEnv<'_>,
    ) {
        let palette = env.palette;
        let is_offline = active_media.is_some_and(|a| a.is_offline);
        let watch = active_media.and_then(|a| a.watch.as_deref());
        let stream = active_media.and_then(|a| a.stream.as_deref());
        let ryd = active_media.and_then(|a| a.ryd.as_ref());
        let active_error = env.player.playback_error.clone();
        let active_loading = env.player.loading;

        let is_invalid_id = !is_offline && !is_valid_video_id(video_id);
        let is_terminal_err = is_invalid_id
            || active_error
                .as_deref()
                .is_some_and(|e| is_terminal_video_error(video_id, e));
        let hide_unavailable_meta = is_invalid_id
            || (watch.is_none() && stream.is_none() && active_error.is_some() && !is_offline);

        let title = resolve_title(video_id, active_media);
        let channel_id = resolve_channel_id(active_media);
        let channel_name = resolve_channel_name(active_media);
        let channel_avatar = resolve_channel_avatar(active_media);
        let channel_subs = watch.and_then(|w| w.channel.subscribers_text.as_deref());
        let channel_verified = watch.is_some_and(|w| w.channel.is_verified);
        let is_live = watch.is_some_and(|w| w.is_live) || stream.is_some_and(|s| s.is_live);

        if env.queue.force_mini {
            if let Some(err) = active_error
                .as_deref()
                .filter(|_| stream.is_none() && !is_offline)
            {
                let translated = crate::i18n::tr_str(env.lang(), err).to_string();
                let retry_lbl = (!is_terminal_err).then(|| env.tr("Retry"));
                if shared::error_banner(ui, &translated, retry_lbl, palette) {
                    env.svc.yt.invalidate_stream(video_id);
                    env.queue.reload_current();
                }
                let offline_fallback = find_offline_fallback(
                    video_id,
                    env.downloads,
                    &env.queue.offline_map,
                    || {
                        build_current_video_item(
                            video_id,
                            title,
                            channel_id,
                            channel_name,
                            channel_avatar,
                            is_live,
                            watch,
                            stream,
                        )
                    },
                );
                if let Some((ov, opath, ohls, osub)) = offline_fallback {
                    ui.add_space(6.0);
                    if shared::icon_text_button(
                        ui,
                        Icon::Play,
                        env.tr("Play Offline"),
                        true,
                        palette,
                    )
                    .clicked()
                    {
                        let offline_entries = collect_offline_entries(env.downloads);
                        let idx = offline_entries
                            .iter()
                            .position(|(v, _)| v.id == ov.id)
                            .unwrap_or(0);
                        env.queue.set_offline_queue(offline_entries, idx);
                        env.queue.open_offline(ov, opath, ohls, osub);
                    }
                }
                ui.add_space(10.0);
            } else if active_loading && watch.is_none() && stream.is_none() && !is_offline {
                shared::loading_spinner(ui, env.tr("Loading..."), palette);
                ui.add_space(10.0);
            }
        }

        if !hide_unavailable_meta {
            ui.add(
                egui::Label::new(
                    RichText::new(title)
                        .size(20.0)
                        .strong()
                        .color(palette.text_primary),
                )
                .wrap(),
            );
            ui.add_space(10.0);

            self.render_channel_and_actions_bar(
                ui,
                video_id,
                playlist_id,
                title,
                channel_id,
                channel_name,
                channel_avatar,
                channel_subs,
                channel_verified,
                is_offline,
                is_live,
                watch,
                stream,
                ryd,
                env,
            );
            ui.add_space(10.0);
        }

        if let Some((is_err, msg)) = self.action_status.clone() {
            let mut dismiss = false;
            let tint = if is_err {
                palette.danger
            } else {
                palette.accent_blue
            };
            egui::Frame::new()
                .fill(tint.gamma_multiply(0.14))
                .stroke(Stroke::new(1.0, tint.gamma_multiply(0.45)))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(12, 8))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&msg).size(12.5).color(palette.text_primary));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if icon_button(
                                ui,
                                Icon::Close,
                                13.0,
                                palette.text_secondary,
                                env.tr("Close"),
                            )
                            .clicked()
                            {
                                dismiss = true;
                            }
                        });
                    });
                });
            if dismiss {
                self.action_status = None;
            }
            ui.add_space(8.0);
        }

        if let Some(w) = watch {
            self.render_description_box(ui, w, env);
            ui.add_space(12.0);

            if !w.chapters.is_empty() {
                self.render_chapters_panel(ui, &w.chapters, env);
                ui.add_space(12.0);
            }

            let dur = env.player.duration(env.queue);
            let max_dur = (dur > 0.0).then_some(dur);
            shared::surface_frame(palette).show(ui, |ui| {
                ui.set_width(ui.available_width());
                self.comments
                    .sync_source(video_id, w.comments_token.as_deref(), false, env);
                self.comments.show(ui, max_dur, env);
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_channel_and_actions_bar(
        &mut self,
        ui: &mut Ui,
        video_id: &str,
        playlist_id: Option<&str>,
        title: &str,
        channel_id: &str,
        channel_name: &str,
        channel_avatar: Option<&str>,
        channel_subs: Option<&str>,
        channel_verified: bool,
        is_offline: bool,
        is_live: bool,
        watch: Option<&WatchInfo>,
        stream: Option<&yt_core::StreamInfo>,
        ryd: Option<&yt_services::RydVotes>,
        env: &mut UiEnv<'_>,
    ) {
        let palette = env.palette;

        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(10.0, 8.0);

            if !channel_name.is_empty() || channel_avatar.is_some() {
                let av_resp = shared::draw_avatar(
                    ui,
                    channel_avatar,
                    if channel_name.is_empty() {
                        "?"
                    } else {
                        channel_name
                    },
                    40.0,
                    env.images,
                    palette,
                );
                if !channel_id.is_empty()
                    && av_resp.on_hover_cursor(CursorIcon::PointingHand).clicked()
                {
                    env.navigate(Route::Channel {
                        channel_id: channel_id.to_string(),
                    });
                }

                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 5.0;
                        let name_resp = ui.add(
                            egui::Label::new(
                                RichText::new(channel_name)
                                    .size(14.5)
                                    .strong()
                                    .color(palette.text_primary),
                            )
                            .sense(Sense::click()),
                        );
                        if !channel_id.is_empty()
                            && name_resp
                                .on_hover_cursor(CursorIcon::PointingHand)
                                .clicked()
                        {
                            env.navigate(Route::Channel {
                                channel_id: channel_id.to_string(),
                            });
                        }
                        if channel_verified {
                            let (vrect, vresp) =
                                ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
                            draw_icon(ui.painter(), vrect, Icon::Verified, palette.text_secondary);
                            vresp.on_hover_text(env.tr("Verified"));
                        }
                    });
                    if let Some(subs) = channel_subs.filter(|s| !s.is_empty()) {
                        ui.label(RichText::new(subs).size(12.0).color(palette.text_secondary));
                    }
                });
            }

            if !channel_id.is_empty() {
                let sub_btn = if self.subscribed {
                    shared::secondary_button(ui, env.tr("Subscribed"), palette)
                } else {
                    shared::primary_button(ui, env.tr("Subscribe"), palette)
                };
                if sub_btn.clicked() && !self.sub_busy {
                    if !env.auth.signed_in {
                        env.auth.open_add_account();
                    } else {
                        let prev = self.subscribed;
                        let next = !prev;
                        self.subscribed = next;
                        self.sub_busy = true;
                        self.action_status = None;
                        if !next && self.active_popover == Some(ActivePopover::Notif) {
                            self.active_popover = None;
                        }
                        let ch_item = ChannelItem {
                            id: channel_id.to_string(),
                            name: channel_name.to_string(),
                            avatar: channel_avatar.map(str::to_string),
                            ..Default::default()
                        };
                        env.auth.set_channel_subscribed(ch_item.clone(), next);
                        env.nav.bump_subs();

                        let svc = env.svc.clone();
                        let vid = video_id.to_string();
                        let cid = channel_id.to_string();
                        let auth_ver = env.auth.version;
                        svc.rt.clone().spawn(async move {
                            let res = svc
                                .yt
                                .set_subscribed(&cid, next)
                                .await
                                .map_err(|e| e.to_string());
                            svc.emit(AppEvent::Custom(Box::new(WatchEvent::SubscribedDone {
                                video_id: vid,
                                channel: ch_item,
                                prev,
                                auth_ver,
                                res,
                            })));
                        });
                    }
                }

                let has_notif_params = watch.is_some_and(|w| {
                    w.notification_pref_all_params.is_some()
                        || w.notification_pref_personalized_params.is_some()
                        || w.notification_pref_none_params.is_some()
                });
                if self.subscribed && env.auth.has_web && has_notif_params {
                    let pref_label = match self.notif_pref {
                        Some(ChannelNotificationPref::All) => env.tr("All"),
                        Some(ChannelNotificationPref::Personalized) => env.tr("Personalized"),
                        Some(ChannelNotificationPref::None) => env.tr("None"),
                        None => env.tr("Notifications"),
                    };
                    let notif_resp = ui
                        .add_enabled_ui(!self.notif_busy, |ui| {
                            shared::icon_text_button(
                                ui,
                                Icon::Bell,
                                pref_label,
                                self.active_popover == Some(ActivePopover::Notif),
                                palette,
                            )
                        })
                        .inner
                        .on_hover_text(env.tr("Notifications"));
                    if notif_resp.clicked() {
                        self.toggle_popover(ActivePopover::Notif, notif_resp.rect);
                    }
                }
            }
        });

        ui.add_space(6.0);

        let likes_str = format_likes_display(
            watch.and_then(|w| w.likes_text.as_deref()),
            ryd.map(|r| r.likes),
            self.base_rating,
            self.rating,
            env.tr("Like"),
        );
        let dislikes_str = if env.settings.ryd {
            ryd.map(|r| compact_number(r.dislikes)).unwrap_or_default()
        } else {
            String::new()
        };
        let in_watch_later = env.auth.has_web && self.wl_remote_saved == Some(true);

        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(8.0, 8.0);

            if shared::icon_text_button(ui, Icon::ThumbUp, &likes_str, self.rating == 1, palette)
                .clicked()
                && !self.rating_busy
            {
                self.trigger_rate(video_id, if self.rating == 1 { 0 } else { 1 }, env);
            }

            if shared::icon_text_button(
                ui,
                Icon::ThumbDown,
                &dislikes_str,
                self.rating == -1,
                palette,
            )
            .on_hover_text(env.tr("Dislike"))
            .clicked()
                && !self.rating_busy
            {
                self.trigger_rate(video_id, if self.rating == -1 { 0 } else { -1 }, env);
            }

            let wl_icon = if in_watch_later {
                Icon::Check
            } else {
                Icon::WatchLater
            };
            if ui
                .add_enabled_ui(!self.wl_busy, |ui| {
                    shared::icon_text_button(
                        ui,
                        wl_icon,
                        env.tr("Watch Later"),
                        in_watch_later,
                        palette,
                    )
                })
                .inner
                .clicked()
            {
                if !env.auth.has_web {
                    if env.auth.signed_in {
                        env.auth.open_connect_method();
                    } else {
                        env.auth.open_add_account();
                    }
                } else {
                    let target_in = !in_watch_later;
                    self.wl_busy = true;
                    let svc = env.svc.clone();
                    let vid = video_id.to_string();
                    let auth_ver = env.auth.version;
                    svc.rt.clone().spawn(async move {
                        let res = if target_in {
                            svc.yt.playlist_add_videos("WL", &[vid.as_str()]).await
                        } else {
                            svc.yt.playlist_remove_video_by_id("WL", &vid).await
                        }
                        .map_err(|e| e.to_string());
                        svc.emit(AppEvent::Custom(Box::new(WatchEvent::WatchLaterDone {
                            video_id: vid,
                            target_in,
                            auth_ver,
                            res,
                        })));
                    });
                }
            }

            let share_resp = shared::icon_text_button(
                ui,
                Icon::Share,
                env.tr("Share"),
                self.active_popover == Some(ActivePopover::Share),
                palette,
            );
            if share_resp.clicked() {
                self.toggle_popover(ActivePopover::Share, share_resp.rect);
            }

            if !is_offline && !is_live {
                let video_dl_job = find_video_download_job(video_id, env.downloads);
                let (dl_icon, dl_label, dl_active) = match video_dl_job {
                    Some(j) if j.status == DownloadStatus::Downloading => {
                        let pct = (j.progress * 100.0).clamp(0.0, 100.0);
                        (
                            Icon::Downloads,
                            format!("{} {pct:.0}%", env.tr("Downloading")),
                            true,
                        )
                    }
                    Some(j) if j.status == DownloadStatus::Queued => {
                        (Icon::Downloads, env.tr("Queued").to_string(), true)
                    }
                    Some(j) if j.status == DownloadStatus::Finalizing => {
                        (Icon::Downloads, env.tr("Finalizing").to_string(), true)
                    }
                    Some(j) if j.status == DownloadStatus::Paused => {
                        (Icon::Downloads, env.tr("Paused").to_string(), false)
                    }
                    Some(j) if j.status == DownloadStatus::Completed => {
                        (Icon::Check, env.tr("Completed").to_string(), true)
                    }
                    _ => (Icon::Downloads, env.tr("Download").to_string(), false),
                };
                let dl_resp = shared::icon_text_button(
                    ui,
                    dl_icon,
                    &dl_label,
                    dl_active || self.active_popover == Some(ActivePopover::Download),
                    palette,
                );
                if dl_resp.clicked() {
                    self.toggle_popover(ActivePopover::Download, dl_resp.rect);
                }
            } else if is_offline
                && shared::icon_text_button(ui, Icon::Play, env.tr("Watch Online"), true, palette)
                    .clicked()
            {
                let cur_t = env.player.current_time();
                self.synced_watch_for = None;
                let current_video_item = build_current_video_item(
                    video_id,
                    title,
                    channel_id,
                    channel_name,
                    channel_avatar,
                    is_live,
                    watch,
                    stream,
                );
                env.queue
                    .open_video(current_video_item, playlist_id.map(str::to_string));
                if cur_t > 0.5 {
                    env.queue.initial_seek = Some(cur_t);
                }
            }

            let save_resp = shared::icon_text_button(
                ui,
                Icon::Playlist,
                env.tr("Save"),
                self.active_popover == Some(ActivePopover::Playlist),
                palette,
            );
            if save_resp.clicked() {
                let will_open = self.active_popover != Some(ActivePopover::Playlist);
                self.toggle_popover(ActivePopover::Playlist, save_resp.rect);
                if will_open && env.auth.has_web {
                    self.ensure_playlist_popover_data(video_id, env);
                }
            }
        });
    }

    fn trigger_rate(&mut self, video_id: &str, target: i8, env: &mut UiEnv<'_>) {
        if !env.auth.signed_in {
            env.auth.open_add_account();
            return;
        }
        let prev = self.rating;
        self.rating = target;
        self.rating_busy = true;
        self.action_status = None;
        let svc = env.svc.clone();
        let vid = video_id.to_string();
        let auth_ver = env.auth.version;
        svc.rt.clone().spawn(async move {
            let res = svc
                .yt
                .rate_video(&vid, target)
                .await
                .map_err(|e| e.to_string());
            svc.emit(AppEvent::Custom(Box::new(WatchEvent::RatingDone {
                video_id: vid,
                prev,
                auth_ver,
                res,
            })));
        });
    }

    fn ensure_playlist_popover_data(&mut self, video_id: &str, env: &UiEnv<'_>) {
        let auth_ver = env.auth.version;
        let mem_key = (video_id.to_string(), auth_ver);
        if self.membership_loaded_for.as_ref() != Some(&mem_key) && !self.membership_loading {
            self.membership_loaded_for = Some(mem_key);
            self.membership_loading = true;
            let svc = env.svc.clone();
            let vid = video_id.to_string();
            svc.rt.clone().spawn(async move {
                let res = svc
                    .yt
                    .video_playlist_memberships(&vid)
                    .await
                    .map_err(|e| e.to_string());
                svc.emit(AppEvent::Custom(Box::new(WatchEvent::MembershipsLoaded {
                    video_id: vid,
                    auth_ver,
                    res,
                })));
            });
        }

        if (self.remote_playlists.is_none() || self.remote_pl_auth_ver != auth_ver)
            && !self.remote_pl_loading
        {
            self.fetch_owned_playlists(env);
        }
    }

    fn fetch_owned_playlists(&mut self, env: &UiEnv<'_>) {
        let auth_ver = env.auth.version;
        self.remote_pl_auth_ver = auth_ver;
        self.remote_pl_loading = true;
        let svc = env.svc.clone();
        svc.rt.clone().spawn(async move {
            let res = svc
                .yt
                .remote_playlists_detailed()
                .await
                .map(|snap| snap.owned)
                .map_err(|e| e.to_string());
            svc.emit(AppEvent::Custom(Box::new(
                WatchEvent::OwnedPlaylistsLoaded { auth_ver, res },
            )));
        });
    }

    fn render_description_box(&mut self, ui: &mut Ui, watch: &WatchInfo, env: &mut UiEnv<'_>) {
        let palette = env.palette;
        let dur = env.player.duration(env.queue);
        let max_dur = (dur > 0.0).then_some(dur);
        let long_desc = watch.description.chars().nth(180).is_some()
            || watch.description.lines().nth(3).is_some();
        let mut rich_actions: Vec<RichTextAction> = Vec::new();

        shared::card_frame(palette).show(ui, |ui| {
            ui.set_width(ui.available_width());

            ui.horizontal(|ui| {
                let header = match (!watch.views_text.is_empty(), !watch.date_text.is_empty()) {
                    (true, true) => format!("{} · {}", watch.views_text, watch.date_text),
                    (true, false) => watch.views_text.clone(),
                    (false, true) => watch.date_text.clone(),
                    (false, false) => String::new(),
                };
                if !header.is_empty() {
                    ui.label(
                        RichText::new(header)
                            .size(13.0)
                            .strong()
                            .color(palette.text_primary),
                    );
                }
                if long_desc {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let lbl = if self.show_desc {
                            env.tr("Show less")
                        } else {
                            env.tr("Show more")
                        };
                        if compact_pill_btn(ui, lbl, palette).clicked() {
                            self.show_desc = !self.show_desc;
                        }
                    });
                }
            });

            if !watch.description.is_empty() {
                ui.add_space(6.0);
                let expanded = self.show_desc || !long_desc;
                let desc_len = watch.description.len();
                if self.cached_desc_key.0 != self.current_video_id
                    || self.cached_desc_key.1 != expanded
                    || self.cached_desc_key.2 != desc_len
                {
                    self.cached_desc_key = (self.current_video_id.clone(), expanded, desc_len);
                    self.cached_desc_lines = if expanded {
                        shared::parse_rich_lines(&watch.description)
                    } else {
                        let preview = clamp_description_preview(&watch.description);
                        shared::parse_rich_lines(&preview)
                    };
                }
                shared::render_rich_lines(
                    ui,
                    &self.cached_desc_lines,
                    max_dur,
                    true,
                    palette,
                    &mut rich_actions,
                );
            }
        });

        for action in rich_actions {
            env.handle_rich_action(action);
        }
    }

    fn render_chapters_panel(&mut self, ui: &mut Ui, chapters: &[Chapter], env: &mut UiEnv<'_>) {
        let palette = env.palette;
        let now_secs = env.player.current_time();
        let active_idx = chapters
            .iter()
            .enumerate()
            .filter(|(_, c)| c.start <= now_secs + 0.5)
            .max_by(|(_, a), (_, b)| a.start.total_cmp(&b.start))
            .map(|(i, _)| i);

        let total = chapters.len();
        let show_all = self.chapters_expanded || total <= CHAPTERS_COLLAPSED_WINDOW;
        let (vis_start, vis_end) = if show_all {
            (0, total)
        } else if let Some(ai) = active_idx
            && ai >= CHAPTERS_COLLAPSED_WINDOW
        {
            let start = ai.saturating_sub(3).min(total - CHAPTERS_COLLAPSED_WINDOW);
            (start, start + CHAPTERS_COLLAPSED_WINDOW)
        } else {
            (0, CHAPTERS_COLLAPSED_WINDOW)
        };

        let mut seek_to: Option<f64> = None;

        shared::surface_frame(palette).show(ui, |ui| {
            ui.set_width(ui.available_width());

            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("{} ({total})", env.tr("Chapters")))
                        .size(14.0)
                        .strong()
                        .color(palette.text_primary),
                );
                if total > CHAPTERS_COLLAPSED_WINDOW {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let lbl = if self.chapters_expanded {
                            env.tr("Show less")
                        } else {
                            env.tr("Show more")
                        };
                        if compact_pill_btn(ui, lbl, palette).clicked() {
                            self.chapters_expanded = !self.chapters_expanded;
                        }
                    });
                }
            });

            ui.add_space(6.0);

            for (idx, ch) in chapters
                .iter()
                .enumerate()
                .skip(vis_start)
                .take(vis_end - vis_start)
            {
                let is_active = active_idx == Some(idx);
                let row_w = ui.available_width();
                let row_h = 44.0;
                let (rect, resp) = ui.allocate_exact_size(vec2(row_w, row_h), Sense::click());
                if ui.is_rect_visible(rect) {
                    let bg = if is_active {
                        palette.accent_blue.gamma_multiply(0.18)
                    } else if resp.hovered() {
                        palette.bg_card_hover
                    } else {
                        Color32::TRANSPARENT
                    };
                    let stroke = if is_active {
                        Stroke::new(1.0, palette.accent_blue.gamma_multiply(0.45))
                    } else {
                        Stroke::NONE
                    };
                    ui.painter()
                        .rect(rect, CornerRadius::same(8), bg, stroke, StrokeKind::Inside);

                    let mut text_left = rect.left() + 8.0;
                    if let Some(thumb) = ch.thumbnail.as_deref().filter(|t| !t.trim().is_empty()) {
                        let thumb_rect = Rect::from_min_size(
                            pos2(rect.left() + 6.0, rect.center().y - 18.0),
                            vec2(64.0, 36.0),
                        );
                        paint_thumb(ui, thumb_rect, Some(thumb), 4, env);
                        text_left = thumb_rect.right() + 10.0;
                    }

                    let ts = format_duration(ch.start.max(0.0) as u64);
                    let ts_galley = ui.painter().layout_no_wrap(
                        ts,
                        FontId::proportional(12.0),
                        if is_active {
                            palette.accent_blue
                        } else {
                            palette.text_muted
                        },
                    );
                    let ts_x = rect.right() - 10.0 - ts_galley.size().x;
                    ui.painter().galley(
                        pos2(ts_x, rect.center().y - ts_galley.size().y * 0.5),
                        ts_galley,
                        palette.text_muted,
                    );

                    let max_title_w = (ts_x - text_left - 10.0).max(40.0);
                    let title_color = if is_active {
                        palette.text_primary
                    } else {
                        palette.text_secondary
                    };
                    let title_galley =
                        layout_single_line(ui, &ch.title, 13.0, title_color, max_title_w);
                    ui.painter().galley(
                        pos2(text_left, rect.center().y - title_galley.size().y * 0.5),
                        title_galley,
                        title_color,
                    );
                }

                if resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                    seek_to = Some(ch.start);
                }
            }
        });

        if let Some(secs) = seek_to {
            env.player.seek_to(secs, env.queue);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_sidebar(
        &mut self,
        ui: &mut Ui,
        sidebar_w: f32,
        video_id: &str,
        effective_tab: SideTab,
        has_live_chat: bool,
        has_transcript: bool,
        captions: &[CaptionTrack],
        active_media: Option<&ActiveSnapshot>,
        cards: &mut CardsState,
        env: &mut UiEnv<'_>,
    ) {
        let palette = env.palette;

        if has_live_chat || has_transcript {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                if shared::pill_chip(
                    ui,
                    env.tr("Related"),
                    effective_tab == SideTab::Related,
                    palette,
                )
                .clicked()
                {
                    self.side_tab = SideTab::Related;
                }
                if has_live_chat
                    && shared::pill_chip(
                        ui,
                        env.tr("Live Chat"),
                        effective_tab == SideTab::Chat,
                        palette,
                    )
                    .clicked()
                {
                    self.side_tab = SideTab::Chat;
                }
                if has_transcript
                    && shared::pill_chip(
                        ui,
                        env.tr("Transcript"),
                        effective_tab == SideTab::Transcript,
                        palette,
                    )
                    .clicked()
                {
                    self.side_tab = SideTab::Transcript;
                }
            });
            ui.add_space(10.0);
        }

        match effective_tab {
            SideTab::Related => {
                self.render_related_tab(ui, sidebar_w, video_id, active_media, cards, env);
            }
            SideTab::Transcript => {
                self.render_transcript_tab(ui, video_id, captions, env);
            }
            SideTab::Chat => {
                self.render_live_chat_tab(ui, video_id, active_media, env);
            }
        }
    }

    fn render_related_tab(
        &mut self,
        ui: &mut Ui,
        sidebar_w: f32,
        video_id: &str,
        active_media: Option<&ActiveSnapshot>,
        cards: &mut CardsState,
        env: &mut UiEnv<'_>,
    ) {
        let palette = env.palette;

        ui.horizontal(|ui| {
            ui.label(
                RichText::new(env.tr("Up Next"))
                    .size(13.5)
                    .strong()
                    .color(palette.text_secondary),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let mut autoplay = env.settings.autoplay_next;
                if ui
                    .checkbox(&mut autoplay, env.tr("Autoplay next"))
                    .changed()
                {
                    env.apply_settings(|st| st.autoplay_next = autoplay);
                }
            });
        });
        ui.add_space(8.0);

        if let Some(pl) = active_media
            .and_then(|a| a.watch.as_deref())
            .and_then(|w| w.playlist.as_ref())
            .filter(|pl| !pl.items.is_empty())
        {
            self.render_active_playlist_card(ui, video_id, pl, env);
            ui.add_space(12.0);
        }

        for item in &self.related_items {
            match item {
                Item::Video(rv) if !is_filtered(rv, env.settings) => {
                    cards.video_row(ui, rv, env);
                    ui.add_space(6.0);
                }
                Item::Playlist(rp) => {
                    cards.playlist_card(ui, rp, sidebar_w.min(360.0), env);
                    ui.add_space(8.0);
                }
                _ => {}
            }
        }

        let mut load_more_tok: Option<String> = None;
        if let Some(err) = self.related_error.as_deref() {
            ui.add_space(6.0);
            let retry = self.related_cont.is_some().then(|| env.tr("Retry"));
            if shared::error_banner(ui, err, retry, palette)
                && let Some(tok) = &self.related_cont
            {
                load_more_tok = Some(tok.clone());
            }
        }

        if let Some(tok) = &self.related_cont {
            ui.add_space(8.0);
            ui.vertical_centered(|ui| {
                let lbl = if self.related_loading_more {
                    env.tr("Loading...")
                } else {
                    env.tr("Load more")
                };
                if ui
                    .add_enabled_ui(!self.related_loading_more, |ui| {
                        shared::secondary_button(ui, lbl, palette)
                    })
                    .inner
                    .clicked()
                {
                    load_more_tok = Some(tok.clone());
                }
            });
        }

        if let Some(tok) = load_more_tok {
            self.load_more_related(video_id, tok, env);
        }
    }

    fn load_more_related(&mut self, video_id: &str, token: String, env: &UiEnv<'_>) {
        if self.related_loading_more {
            return;
        }
        self.related_loading_more = true;
        self.related_error = None;
        let seq = self.related_seq;
        let svc = env.svc.clone();
        let vid = video_id.to_string();
        svc.rt.clone().spawn(async move {
            let res = svc
                .yt
                .related_continue(&token)
                .await
                .map_err(|e| e.to_string());
            svc.emit(AppEvent::Custom(Box::new(WatchEvent::RelatedMoreLoaded {
                video_id: vid,
                seq,
                res,
            })));
        });
    }

    fn render_active_playlist_card(
        &mut self,
        ui: &mut Ui,
        video_id: &str,
        pl: &yt_core::WatchPlaylist,
        env: &mut UiEnv<'_>,
    ) {
        let palette = env.palette;
        let cur_pos = pl
            .items
            .iter()
            .position(|v| v.id == video_id)
            .map(|i| i + 1)
            .unwrap_or(0);
        let total = pl.items.len();

        let mut play_idx: Option<usize> = None;
        let mut add_all = false;

        shared::surface_frame(palette).show(ui, |ui| {
            ui.set_width(ui.available_width());

            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    let max_w = (ui.available_width() - 135.0).max(90.0);
                    ui.add(
                        egui::Label::new(single_line_layout_job(
                            &pl.title,
                            13.5,
                            palette.text_primary,
                            max_w,
                        ))
                        .selectable(false),
                    )
                    .on_hover_text(&pl.title);
                    ui.label(
                        RichText::new(format!("{cur_pos} / {total}"))
                            .size(11.5)
                            .color(palette.text_secondary),
                    );
                });

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    if compact_pill_btn(ui, env.tr("Add all"), palette).clicked() {
                        add_all = true;
                    }

                    let repeat_mode = env.queue.repeat_mode;
                    let rep_icon = if repeat_mode == 2 {
                        Icon::RepeatOne
                    } else {
                        Icon::Repeat
                    };
                    let rep_tip = match repeat_mode {
                        1 => env.tr("Repeat All"),
                        2 => env.tr("Repeat One"),
                        _ => env.tr("Repeat"),
                    };
                    if icon_toggle_button(
                        ui,
                        rep_icon,
                        15.0,
                        repeat_mode != 0,
                        palette.accent_red,
                        palette.text_secondary,
                        rep_tip,
                    )
                    .clicked()
                    {
                        env.queue.cycle_repeat();
                    }

                    if icon_toggle_button(
                        ui,
                        Icon::Shuffle,
                        15.0,
                        env.queue.shuffle,
                        palette.accent_red,
                        palette.text_secondary,
                        env.tr("Shuffle"),
                    )
                    .clicked()
                    {
                        env.queue.toggle_shuffle();
                    }
                });
            });

            ui.add_space(6.0);
            ScrollArea::vertical()
                .id_salt(("watch_pl_scroll", &pl.id))
                .max_height(300.0)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    for (idx, pv) in pl.items.iter().enumerate() {
                        let is_cur = pv.id == video_id;
                        let row_w = ui.available_width();
                        let row_h = 54.0;
                        let (rect, resp) =
                            ui.allocate_exact_size(vec2(row_w, row_h), Sense::click());
                        if ui.is_rect_visible(rect) {
                            let bg = if is_cur {
                                palette.accent_blue.gamma_multiply(0.16)
                            } else if resp.hovered() {
                                palette.bg_card_hover
                            } else {
                                Color32::TRANSPARENT
                            };
                            ui.painter().rect_filled(rect, CornerRadius::same(8), bg);

                            let thumb_rect = Rect::from_min_size(
                                pos2(rect.left() + 4.0, rect.center().y - 22.0),
                                vec2(78.0, 44.0),
                            );
                            let thumb_url = if pv.thumbnail.is_empty() {
                                default_thumb(&pv.id)
                            } else {
                                pv.thumbnail.clone()
                            };
                            paint_thumb(ui, thumb_rect, Some(&thumb_url), 5, env);
                            if let Some(dur) = pv.duration_text.as_deref().filter(|d| !d.is_empty())
                            {
                                shared::draw_badge(
                                    ui.painter(),
                                    pos2(thumb_rect.right() - 3.0, thumb_rect.bottom() - 3.0),
                                    dur,
                                    Color32::from_black_alpha(200),
                                    Color32::WHITE,
                                );
                            }

                            let text_x = thumb_rect.right() + 8.0;
                            let text_w = (rect.right() - text_x - 6.0).max(50.0);
                            let t_galley = layout_single_line(
                                ui,
                                &pv.title,
                                12.5,
                                palette.text_primary,
                                text_w,
                            );
                            ui.painter().galley(
                                pos2(text_x, rect.top() + 8.0),
                                t_galley,
                                palette.text_primary,
                            );

                            if !pv.channel_name.is_empty() {
                                let c_galley = layout_single_line(
                                    ui,
                                    &pv.channel_name,
                                    11.5,
                                    palette.text_secondary,
                                    text_w,
                                );
                                ui.painter().galley(
                                    pos2(text_x, rect.top() + 28.0),
                                    c_galley,
                                    palette.text_secondary,
                                );
                            }
                        }

                        if resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                            play_idx = Some(idx);
                        }
                    }
                });
        });

        if add_all {
            for v in &pl.items {
                env.queue.enqueue_end(v.clone());
            }
            let msg = format!("{} {}", pl.items.len(), env.tr("videos added to queue"));
            self.action_status = Some((false, msg.clone()));
            env.toast(msg);
        }

        if let Some(idx) = play_idx
            && let Some(target) = pl.items.get(idx)
        {
            let vid = target.id.clone();
            let pid = pl.id.clone();
            env.queue
                .set_queue_and_play(pl.items.clone(), idx, Some(pid.clone()));
            self.queue_source_playlist_id = Some(pid.clone());
            env.navigate(Route::watch(vid, Some(pid)));
        }
    }

    fn render_transcript_tab(
        &mut self,
        ui: &mut Ui,
        video_id: &str,
        captions: &[CaptionTrack],
        env: &mut UiEnv<'_>,
    ) {
        if captions.is_empty() {
            return;
        }
        let palette = env.palette;

        if self.transcript_track_init_for.as_deref() != Some(video_id) {
            self.transcript_track_idx = pick_default_caption_track(
                captions,
                &env.settings.captions_lang,
                &env.settings.ui_language,
            );
            self.transcript_track_init_for = Some(video_id.to_string());
        }

        let cur_idx = self.transcript_track_idx.min(captions.len() - 1);
        self.transcript_track_idx = cur_idx;
        let cur_track = &captions[cur_idx];
        if !cur_track.is_translatable && !self.transcript_tlang.is_empty() {
            self.transcript_tlang.clear();
        }

        let fetched_matches = self.transcript_fetched_key.as_ref().is_some_and(|k| {
            k.video_id == video_id
                && k.track_idx == cur_idx
                && k.tlang == self.transcript_tlang
                && k.retry_tick == self.transcript_retry_tick
        });
        if !fetched_matches {
            let key = TranscriptKey {
                video_id: video_id.to_string(),
                track_idx: cur_idx,
                tlang: self.transcript_tlang.clone(),
                retry_tick: self.transcript_retry_tick,
            };
            self.transcript_fetched_key = Some(key.clone());
            self.transcript_loading = true;
            self.transcript_error = None;
            self.transcript_data = None;
            self.transcript_filtered_indices.clear();
            self.transcript_row_heights.clear();
            let svc = env.svc.clone();
            let track_clone = cur_track.clone();
            let tlang_clone = self.transcript_tlang.clone();
            svc.rt.clone().spawn(async move {
                let tlang_opt = (!tlang_clone.is_empty()).then_some(tlang_clone.as_str());
                let res = svc
                    .yt
                    .fetch_transcript(&track_clone, tlang_opt)
                    .await
                    .map_err(|e| e.to_string());
                svc.emit(AppEvent::Custom(Box::new(WatchEvent::TranscriptLoaded {
                    key,
                    res,
                })));
            });
        }

        if self.transcript_limit_key.0 != video_id
            || self.transcript_limit_key.1 != cur_idx
            || self.transcript_limit_key.2 != self.transcript_tlang
            || self.transcript_limit_key.3 != self.transcript_filter
        {
            self.transcript_limit_key = (
                video_id.to_string(),
                cur_idx,
                self.transcript_tlang.clone(),
                self.transcript_filter.clone(),
            );
            self.transcript_visible_limit = TRANSCRIPT_PAGE_STEP;
        }

        let mut seek_to: Option<f64> = None;

        shared::surface_frame(palette).show(ui, |ui| {
            ui.set_width(ui.available_width());

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);

                ComboBox::from_id_salt(("watch_tr_track", video_id))
                    .width(140.0)
                    .selected_text(&captions[cur_idx].name)
                    .show_ui(ui, |ui| {
                        for (i, track) in captions.iter().enumerate() {
                            if ui.selectable_label(i == cur_idx, &track.name).clicked() {
                                self.transcript_track_idx = i;
                            }
                        }
                    });

                if cur_track.is_translatable {
                    let custom_lang = (!env.settings.language.is_empty()
                        && !TRANSCRIPT_TLANG_OPTIONS
                            .iter()
                            .any(|(code, _)| *code == env.settings.language))
                    .then_some(env.settings.language.as_str());
                    let selected_label = if self.transcript_tlang.is_empty() {
                        env.tr("Original")
                    } else {
                        TRANSCRIPT_TLANG_OPTIONS
                            .iter()
                            .find(|(code, _)| *code == self.transcript_tlang)
                            .map(|(_, lbl)| *lbl)
                            .or_else(|| custom_lang.filter(|&c| c == self.transcript_tlang))
                            .unwrap_or_else(|| env.tr("Original"))
                    };
                    ComboBox::from_id_salt(("watch_tr_tlang", video_id))
                        .width(126.0)
                        .selected_text(selected_label)
                        .show_ui(ui, |ui| {
                            if ui
                                .selectable_label(
                                    self.transcript_tlang.is_empty(),
                                    env.tr("Original"),
                                )
                                .clicked()
                            {
                                self.transcript_tlang.clear();
                            }
                            for &(code, lbl) in TRANSCRIPT_TLANG_OPTIONS {
                                if ui
                                    .selectable_label(self.transcript_tlang == code, lbl)
                                    .clicked()
                                {
                                    self.transcript_tlang = code.to_string();
                                }
                            }
                            if let Some(custom) = custom_lang
                                && ui
                                    .selectable_label(self.transcript_tlang == custom, custom)
                                    .clicked()
                            {
                                self.transcript_tlang = custom.to_string();
                            }
                        });
                }

                ui.checkbox(&mut self.transcript_auto_scroll, env.tr("Auto-scroll"));
            });

            if let Some(tr_data) = &self.transcript_data {
                let mut export_status: Option<(bool, String)> = None;
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                    if compact_pill_btn(ui, env.tr("Copy All"), palette).clicked() {
                        ui.ctx().copy_text(tr_data.to_plain_text());
                        let msg = env.tr("Copied").to_string();
                        env.toast(msg);
                    }
                    if compact_pill_btn(ui, env.tr("Export VTT"), palette).clicked() {
                        let lang = if tr_data.lang.is_empty() {
                            "sub"
                        } else {
                            tr_data.lang.as_str()
                        };
                        let fname = format!("{video_id}_{lang}.vtt");
                        match env
                            .svc
                            .store
                            .export_to_file(&fname, tr_data.to_vtt().as_bytes())
                        {
                            Ok(path) => {
                                let msg = format!("{} {}", env.tr("Saved"), path.display());
                                export_status = Some((false, msg.clone()));
                                env.toast(msg);
                            }
                            Err(err) => {
                                export_status = Some((true, err.clone()));
                                env.toast_err(err);
                            }
                        }
                    }
                    if compact_pill_btn(ui, env.tr("Export SRT"), palette).clicked() {
                        let lang = if tr_data.lang.is_empty() {
                            "sub"
                        } else {
                            tr_data.lang.as_str()
                        };
                        let fname = format!("{video_id}_{lang}.srt");
                        match env
                            .svc
                            .store
                            .export_to_file(&fname, tr_data.to_srt().as_bytes())
                        {
                            Ok(path) => {
                                let msg = format!("{} {}", env.tr("Saved"), path.display());
                                export_status = Some((false, msg.clone()));
                                env.toast(msg);
                            }
                            Err(err) => {
                                export_status = Some((true, err.clone()));
                                env.toast_err(err);
                            }
                        }
                    }
                });
                if let Some(st) = export_status {
                    self.action_status = Some(st);
                }
            }

            ui.add_space(8.0);
            let total_cues = self.transcript_data.as_ref().map_or(0, |t| t.cues.len());
            let filter_key_matches = self.transcript_filtered_key.0 == video_id
                && self.transcript_filtered_key.1 == cur_idx
                && self.transcript_filtered_key.2 == self.transcript_tlang
                && self.transcript_filtered_key.3 == self.transcript_filter
                && self.transcript_filtered_key.4 == total_cues;
            if !filter_key_matches {
                self.transcript_filtered_key = (
                    video_id.to_string(),
                    cur_idx,
                    self.transcript_tlang.clone(),
                    self.transcript_filter.clone(),
                    total_cues,
                );
                self.transcript_filtered_indices.clear();
                if let Some(tr_data) = &self.transcript_data {
                    let q_trimmed = self.transcript_filter.trim().to_lowercase();
                    if q_trimmed.is_empty() {
                        self.transcript_filtered_indices
                            .extend(0..tr_data.cues.len());
                    } else {
                        self.transcript_filtered_indices.extend(
                            tr_data
                                .cues
                                .iter()
                                .enumerate()
                                .filter(|(_, c)| c.text.to_lowercase().contains(&q_trimmed))
                                .map(|(i, _)| i),
                        );
                    }
                }
            }

            let has_filter = !self.transcript_filter.trim().is_empty();
            let match_count = self.transcript_filtered_indices.len();
            ui.horizontal(|ui| {
                let clear_reserve = if has_filter { 126.0 } else { 0.0 };
                let input_w = (ui.available_width() - clear_reserve).max(100.0);
                ui.add(
                    TextEdit::singleline(&mut self.transcript_filter)
                        .hint_text(env.tr("Filter transcript..."))
                        .desired_width(input_w),
                );
                if has_filter {
                    let count_str = if match_count == 1 {
                        "1 match".to_string()
                    } else {
                        format!("{match_count} matches")
                    };
                    ui.label(
                        RichText::new(count_str)
                            .size(11.5)
                            .color(palette.text_secondary),
                    );
                    if compact_pill_btn(ui, env.tr("Clear"), palette).clicked() {
                        self.transcript_filter.clear();
                    }
                }
            });

            ui.add_space(8.0);

            if self.transcript_loading {
                shared::loading_spinner(ui, env.tr("Loading..."), palette);
                return;
            }

            if let Some(err) = self.transcript_error.as_deref() {
                if shared::error_banner(ui, err, Some(env.tr("Retry")), palette) {
                    self.transcript_error = None;
                    self.transcript_retry_tick = self.transcript_retry_tick.wrapping_add(1);
                }
                return;
            }

            let Some(tr_data) = &self.transcript_data else {
                return;
            };

            if total_cues == 0 {
                ui.label(
                    RichText::new(env.tr("No items found."))
                        .size(12.5)
                        .color(palette.text_secondary),
                );
                return;
            }

            if self.transcript_filtered_indices.is_empty() {
                ui.label(
                    RichText::new(env.tr("No matching results."))
                        .size(12.5)
                        .color(palette.text_secondary),
                );
                return;
            }

            let now_ms = (env.player.current_time().max(0.0) * 1000.0) as u64;
            let active_cue = find_active_cue_idx(&tr_data.cues, now_ms);
            if let Some(active_i) = active_cue
                && let Some(pos) = self
                    .transcript_filtered_indices
                    .iter()
                    .position(|&i| i == active_i)
                && pos >= self.transcript_visible_limit
            {
                self.transcript_visible_limit = (pos + 40).max(self.transcript_visible_limit);
            }

            let should_scroll_cue =
                if self.transcript_auto_scroll && active_cue != self.transcript_last_scrolled_cue {
                    self.transcript_last_scrolled_cue = active_cue;
                    active_cue
                } else {
                    None
                };

            let tr_cues = &tr_data.cues;
            let filtered = &self.transcript_filtered_indices;
            let row_heights = &mut self.transcript_row_heights;
            let heights_w = &mut self.transcript_row_heights_width;
            let visible_limit = &mut self.transcript_visible_limit;
            let shown = (*visible_limit).min(filtered.len());

            ScrollArea::vertical()
                .id_salt(("watch_tr_cues", video_id))
                .max_height(500.0)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    let row_avail_w = ui.available_width().max(1.0);
                    if (row_avail_w - *heights_w).abs() > 2.0 {
                        row_heights.clear();
                        *heights_w = row_avail_w;
                    }
                    if row_heights.len() != tr_cues.len() {
                        row_heights.resize(tr_cues.len(), 0.0);
                    }
                    let clip_y = ui.clip_rect().y_range();
                    let vis_min = clip_y.min - 80.0;
                    let vis_max = clip_y.max + 80.0;

                    for &cue_i in &filtered[..shown] {
                        let cached_h = row_heights[cue_i];
                        let cursor_y = ui.cursor().top();
                        if cached_h > 0.0 && (cursor_y + cached_h < vis_min || cursor_y > vis_max) {
                            let (_, resp) = ui.allocate_exact_size(
                                vec2(row_avail_w, cached_h),
                                Sense::hover(),
                            );
                            if should_scroll_cue == Some(cue_i) {
                                resp.scroll_to_me(Some(Align::Center));
                            }
                            continue;
                        }

                        let cue = &tr_cues[cue_i];
                        let is_active = active_cue == Some(cue_i);
                        let ts = format_duration(cue.start_ms / 1000);

                        let fill = if is_active {
                            palette.accent_blue.gamma_multiply(0.18)
                        } else {
                            Color32::TRANSPARENT
                        };
                        let stroke = if is_active {
                            Stroke::new(1.0, palette.accent_blue.gamma_multiply(0.45))
                        } else {
                            Stroke::NONE
                        };

                        let frame_resp = egui::Frame::new()
                            .fill(fill)
                            .stroke(stroke)
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::symmetric(8, 5))
                            .show(ui, |ui| {
                                ui.set_width((row_avail_w - 4.0).max(80.0));
                                ui.horizontal_top(|ui| {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(&ts)
                                                .size(11.5)
                                                .monospace()
                                                .color(palette.accent_blue),
                                        )
                                        .selectable(false),
                                    );
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(&cue.text).size(12.5).color(
                                                if is_active {
                                                    palette.text_primary
                                                } else {
                                                    palette.text_secondary
                                                },
                                            ),
                                        )
                                        .wrap()
                                        .selectable(false),
                                    );
                                });
                            })
                            .response;
                        row_heights[cue_i] = frame_resp.rect.height().max(1.0);
                        let resp = frame_resp
                            .interact(Sense::click())
                            .on_hover_cursor(CursorIcon::PointingHand);

                        if should_scroll_cue == Some(cue_i) {
                            resp.scroll_to_me(Some(Align::Center));
                        }
                        if resp.clicked() {
                            seek_to = Some(cue.start_ms as f64 / 1000.0);
                        }
                    }

                    if filtered.len() > shown {
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            if compact_pill_btn(ui, env.tr("Show more"), palette).clicked() {
                                *visible_limit =
                                    visible_limit.saturating_add(TRANSCRIPT_PAGE_STEP);
                            }
                            if compact_pill_btn(ui, env.tr("Show all"), palette).clicked() {
                                *visible_limit = filtered.len();
                            }
                        });
                    }
                });
        });

        if let Some(secs) = seek_to {
            env.player.seek_to(secs, env.queue);
        }
    }

    fn sync_live_chat(
        &mut self,
        video_id: &str,
        effective_tab: SideTab,
        watch: Option<&WatchInfo>,
        env: &UiEnv<'_>,
    ) {
        if effective_tab != SideTab::Chat {
            self.stop_chat();
            return;
        }
        let Some(w) = watch else {
            self.stop_chat();
            return;
        };
        let Some((top_tok, all_tok)) = w.live_chat.as_ref() else {
            self.stop_chat();
            return;
        };
        let is_replay = w.live_chat_is_replay;

        let key_matches = self.chat_active_key.as_ref().is_some_and(|k| {
            k.video_id == video_id
                && k.mode_all == self.chat_mode_all
                && k.is_replay == is_replay
                && k.retry_tick == self.chat_retry_tick
                && k.auth_ver == env.auth.version
        });
        if key_matches {
            return;
        }

        self.chat_active_key = Some(ChatSessionKey {
            video_id: video_id.to_string(),
            mode_all: self.chat_mode_all,
            is_replay,
            retry_tick: self.chat_retry_tick,
            auth_ver: env.auth.version,
        });
        let epoch = self.chat_epoch.fetch_add(1, Ordering::SeqCst) + 1;
        self.chat_cancel.notify_waiters();

        self.chat_messages.clear();
        self.chat_row_heights.clear();
        self.chat_seen_ids.clear();
        self.chat_error = None;
        self.chat_send_error = None;
        self.chat_ended = false;
        self.chat_send_params = None;
        self.chat_auto_scroll = true;
        self.chat_force_scroll_bottom = true;
        self.chat_last_scroll_y = 0.0;

        let initial_tok = if self.chat_mode_all {
            all_tok.clone()
        } else {
            top_tok.clone()
        };
        let svc = env.svc.clone();
        let cancel = Arc::clone(&self.chat_cancel);
        let epoch_arc = Arc::clone(&self.chat_epoch);
        let clock = Arc::clone(&self.chat_clock);
        let mut net_rx = svc.network_gen.subscribe();
        let _ = net_rx.borrow_and_update();

        svc.rt.clone().spawn(async move {
            let mut tok = initial_tok.clone();
            let mut err_retries = 0u32;
            let mut first_poll = true;
            let mut force_resync = false;
            let mut last_replay_sync: Option<(u64, Instant)> = None;

            loop {
                if epoch_arc.load(Ordering::SeqCst) != epoch {
                    break;
                }
                let (cur_ms, is_playing, rate) = clock.snapshot();
                let expected_ms = last_replay_sync.map(|(prev_ms, prev_at)| {
                    if is_playing {
                        prev_ms.saturating_add(
                            (prev_at.elapsed().as_secs_f64() * rate * 1000.0) as u64,
                        )
                    } else {
                        prev_ms
                    }
                });
                let seeked = is_replay
                    && (force_resync
                        || expected_ms.is_some_and(|exp| cur_ms.abs_diff(exp) > 8_000));
                force_resync = false;

                if is_replay && !first_poll && !seeked && !is_playing {
                    last_replay_sync = Some((cur_ms, Instant::now()));
                    tokio::select! {
                        _ = cancel.notified() => break,
                        _ = tokio::time::sleep(Duration::from_millis(500)) => continue,
                    }
                }

                let offset_ms = if is_replay && (first_poll || seeked) {
                    if seeked {
                        tok = initial_tok.clone();
                    }
                    if seeked || cur_ms > 500 {
                        Some(cur_ms)
                    } else {
                        None
                    }
                } else {
                    None
                };
                let reset_batch = seeked;
                first_poll = false;

                let batch_res = tokio::select! {
                    _ = cancel.notified() => break,
                    res = svc.yt.live_chat_at(&tok, is_replay, offset_ms) => res,
                };

                if epoch_arc.load(Ordering::SeqCst) != epoch {
                    break;
                }

                match batch_res {
                    Ok(batch) => {
                        err_retries = 0;
                        if is_replay {
                            let (after_ms, _, _) = clock.snapshot();
                            last_replay_sync = Some((after_ms, Instant::now()));
                        }
                        svc.emit(AppEvent::Custom(Box::new(WatchEvent::ChatBatch {
                            epoch,
                            messages: batch.messages,
                            send_params: batch.send_params,
                            reset: reset_batch,
                        })));

                        let Some(next_tok) = batch.next else {
                            svc.emit(AppEvent::Custom(Box::new(WatchEvent::ChatEnded {
                                epoch,
                                ended: true,
                            })));
                            if !is_replay {
                                break;
                            }
                            loop {
                                tokio::select! {
                                    _ = cancel.notified() => break,
                                    _ = tokio::time::sleep(Duration::from_millis(500)) => {}
                                }
                                if epoch_arc.load(Ordering::SeqCst) != epoch {
                                    break;
                                }
                                let (now_ms, _, _) = clock.snapshot();
                                if last_replay_sync
                                    .is_some_and(|(prev_ms, _)| now_ms.abs_diff(prev_ms) > 8_000)
                                {
                                    svc.emit(AppEvent::Custom(Box::new(WatchEvent::ChatEnded {
                                        epoch,
                                        ended: false,
                                    })));
                                    force_resync = true;
                                    break;
                                }
                            }
                            if epoch_arc.load(Ordering::SeqCst) != epoch {
                                break;
                            }
                            continue;
                        };

                        tok = next_tok;
                        let wait_ms = batch.timeout_ms.max(1500);
                        if is_replay {
                            let mut remaining_ms = wait_ms;
                            while remaining_ms > 0 {
                                let step_ms = remaining_ms.min(500);
                                tokio::select! {
                                    _ = cancel.notified() => break,
                                    _ = tokio::time::sleep(Duration::from_millis(step_ms)) => {}
                                }
                                if epoch_arc.load(Ordering::SeqCst) != epoch {
                                    break;
                                }
                                let (step_cur_ms, step_playing, step_rate) = clock.snapshot();
                                let step_exp = last_replay_sync.map(|(prev_ms, prev_at)| {
                                    if step_playing {
                                        prev_ms.saturating_add(
                                            (prev_at.elapsed().as_secs_f64() * step_rate * 1000.0)
                                                as u64,
                                        )
                                    } else {
                                        prev_ms
                                    }
                                });
                                if step_exp.is_some_and(|exp| step_cur_ms.abs_diff(exp) > 8_000) {
                                    force_resync = true;
                                    break;
                                }
                                last_replay_sync = Some((step_cur_ms, Instant::now()));
                                if step_playing {
                                    remaining_ms = remaining_ms.saturating_sub(step_ms);
                                }
                            }
                        } else {
                            tokio::select! {
                                _ = cancel.notified() => break,
                                _ = tokio::time::sleep(Duration::from_millis(wait_ms)) => {}
                            }
                        }
                    }
                    Err(e) => {
                        if epoch_arc.load(Ordering::SeqCst) != epoch {
                            break;
                        }
                        if err_retries < 6 {
                            err_retries += 1;
                            let delay_secs = (2u64 << (err_retries - 1)).min(60);
                            tokio::select! {
                                _ = cancel.notified() => break,
                                _ = tokio::time::sleep(Duration::from_secs(delay_secs)) => {}
                                res = net_rx.changed() => {
                                    if res.is_ok() {
                                        err_retries = 0;
                                    }
                                }
                            }
                            continue;
                        }
                        svc.emit(AppEvent::Custom(Box::new(WatchEvent::ChatError {
                            epoch,
                            err: Some(e.to_string()),
                        })));
                        let reconnected = tokio::select! {
                            _ = cancel.notified() => false,
                            res = net_rx.changed() => res.is_ok(),
                        };
                        if !reconnected || epoch_arc.load(Ordering::SeqCst) != epoch {
                            break;
                        }
                        svc.emit(AppEvent::Custom(Box::new(WatchEvent::ChatError {
                            epoch,
                            err: None,
                        })));
                        err_retries = 0;
                        tok = initial_tok.clone();
                        if is_replay {
                            force_resync = true;
                        }
                    }
                }
            }
        });
    }

    fn render_live_chat_tab(
        &mut self,
        ui: &mut Ui,
        video_id: &str,
        active_media: Option<&ActiveSnapshot>,
        env: &mut UiEnv<'_>,
    ) {
        let palette = env.palette;
        let is_replay = active_media
            .and_then(|a| a.watch.as_deref())
            .is_some_and(|w| w.live_chat_is_replay);
        let channel_id = resolve_channel_id(active_media);

        shared::surface_frame(palette).show(ui, |ui| {
            ui.set_width(ui.available_width());

            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(env.tr("Live Chat"))
                        .size(14.0)
                        .strong()
                        .color(palette.text_primary),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    if shared::pill_chip(ui, env.tr("Live Chat"), self.chat_mode_all, palette)
                        .clicked()
                    {
                        self.chat_mode_all = true;
                    }
                    if shared::pill_chip(ui, env.tr("Top Chat"), !self.chat_mode_all, palette)
                        .clicked()
                    {
                        self.chat_mode_all = false;
                    }
                });
            });

            ui.add_space(6.0);

            if let Some(err) = self.chat_error.clone() {
                if shared::error_banner(ui, &err, Some(env.tr("Retry")), palette) {
                    self.chat_error = None;
                    self.chat_ended = false;
                    self.stop_chat();
                    self.chat_retry_tick = self.chat_retry_tick.wrapping_add(1);
                }
                ui.add_space(6.0);
            }

            let scroll_up_delta = ui.ctx().input(|i| i.smooth_scroll_delta.y > 1.0);
            let stick = self.chat_auto_scroll || self.chat_force_scroll_bottom;
            let scroll_out = ScrollArea::vertical()
                .id_salt(("watch_chat_scroll", video_id))
                .max_height(460.0)
                .stick_to_bottom(stick)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    if self.chat_messages.is_empty()
                        && self.chat_error.is_none()
                        && !self.chat_ended
                    {
                        ui.label(
                            RichText::new(env.tr("Waiting for chat messages..."))
                                .size(12.5)
                                .color(palette.text_secondary),
                        );
                        return;
                    }

                    let avail_w = ui.available_width().max(1.0);
                    if (avail_w - self.chat_heights_width).abs() > 2.0 {
                        self.chat_row_heights.clear();
                        self.chat_heights_width = avail_w;
                    }
                    if self.chat_row_heights.len() != self.chat_messages.len() {
                        self.chat_row_heights.resize(self.chat_messages.len(), 0.0);
                    }
                    let clip_y = ui.clip_rect().y_range();
                    let vis_min = clip_y.min - 80.0;
                    let vis_max = clip_y.max + 80.0;

                    for (idx, m) in self.chat_messages.iter().enumerate() {
                        let cached_h = self.chat_row_heights[idx];
                        let cursor_y = ui.cursor().top();
                        if cached_h > 0.0 && (cursor_y + cached_h < vis_min || cursor_y > vis_max) {
                            ui.allocate_exact_size(vec2(avail_w, cached_h), Sense::hover());
                        } else {
                            let frame_resp = render_chat_message(ui, m, env);
                            self.chat_row_heights[idx] = frame_resp.rect.height().max(1.0);
                        }
                        ui.add_space(4.0);
                    }
                });

            if self.chat_force_scroll_bottom {
                self.chat_force_scroll_bottom = false;
                self.chat_last_scroll_y = scroll_out.state.clamped_offset().y;
            } else {
                let max_offset =
                    (scroll_out.content_size.y - scroll_out.inner_rect.height()).max(0.0);
                let dist_from_bottom = (max_offset - scroll_out.state.clamped_offset().y).max(0.0);
                let pointer_in_chat = ui.rect_contains_pointer(scroll_out.inner_rect);
                let dragged_up =
                    scroll_out.state.clamped_offset().y + 1.0 < self.chat_last_scroll_y;
                if ((pointer_in_chat && scroll_up_delta) || dragged_up) && dist_from_bottom > 16.0 {
                    self.chat_auto_scroll = false;
                } else if dist_from_bottom <= 36.0 {
                    self.chat_auto_scroll = true;
                }
                self.chat_last_scroll_y = scroll_out.state.clamped_offset().y;
            }

            if self.chat_ended && self.chat_error.is_none() {
                ui.add_space(6.0);
                egui::Frame::new()
                    .fill(palette.bg_card)
                    .stroke(Stroke::new(1.0, palette.border))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::symmetric(10, 6))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("Live chat ended")
                                    .size(12.0)
                                    .color(palette.text_secondary),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if compact_pill_btn(ui, "Reconnect", palette).clicked() {
                                    self.chat_ended = false;
                                    self.chat_error = None;
                                    self.stop_chat();
                                    self.chat_retry_tick = self.chat_retry_tick.wrapping_add(1);
                                }
                            });
                        });
                    });
            }

            if !self.chat_auto_scroll {
                ui.add_space(6.0);
                ui.vertical_centered(|ui| {
                    if compact_pill_btn(ui, env.tr("Jump to latest"), palette).clicked() {
                        self.chat_auto_scroll = true;
                        self.chat_force_scroll_bottom = true;
                    }
                });
            }

            if !is_replay {
                ui.add_space(8.0);
                if let Some(err) = self.chat_send_error.clone() {
                    let mut clear_err = false;
                    egui::Frame::new()
                        .fill(palette.danger.gamma_multiply(0.14))
                        .stroke(Stroke::new(1.0, palette.danger.gamma_multiply(0.45)))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::symmetric(8, 5))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(&err).size(11.5).color(palette.text_primary),
                                );
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if icon_button(
                                        ui,
                                        Icon::Close,
                                        12.0,
                                        palette.text_secondary,
                                        env.tr("Close"),
                                    )
                                    .clicked()
                                    {
                                        clear_err = true;
                                    }
                                });
                            });
                        });
                    if clear_err {
                        self.chat_send_error = None;
                    }
                    ui.add_space(4.0);
                }

                if env.auth.signed_in {
                    let mut submit = false;
                    ui.horizontal(|ui| {
                        let btn_w = 78.0;
                        let input_w = (ui.available_width() - btn_w - 8.0).max(100.0);
                        let resp = ui.add(
                            TextEdit::singleline(&mut self.chat_draft)
                                .hint_text(env.tr("Say something..."))
                                .desired_width(input_w),
                        );
                        if resp.changed() {
                            self.chat_send_error = None;
                        }
                        if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                            submit = true;
                        }
                        let can_send = !self.chat_sending && !self.chat_draft.trim().is_empty();
                        if ui
                            .add_enabled_ui(can_send, |ui| {
                                shared::primary_button(ui, env.tr("Submit"), palette)
                            })
                            .inner
                            .clicked()
                        {
                            submit = true;
                        }
                    });
                    if submit {
                        let msg = self.chat_draft.trim().to_string();
                        if !msg.is_empty() && !self.chat_sending {
                            self.chat_sending = true;
                            self.chat_send_error = None;
                            let svc = env.svc.clone();
                            let vid = video_id.to_string();
                            let cid = (!channel_id.is_empty()).then(|| channel_id.to_string());
                            let srv_params = self.chat_send_params.clone();
                            svc.rt.clone().spawn(async move {
                                let res = svc
                                    .yt
                                    .send_live_chat(
                                        &vid,
                                        cid.as_deref(),
                                        &msg,
                                        srv_params.as_deref(),
                                    )
                                    .await
                                    .map_err(|e| e.to_string());
                                svc.emit(AppEvent::Custom(Box::new(WatchEvent::ChatSent {
                                    video_id: vid,
                                    res,
                                })));
                            });
                        }
                    }
                } else if ui
                    .add_sized(
                        vec2(ui.available_width(), 32.0),
                        egui::Button::new(
                            RichText::new(env.tr("Sign in"))
                                .size(13.0)
                                .color(palette.text_primary),
                        )
                        .fill(palette.bg_card)
                        .stroke(Stroke::new(1.0, palette.border))
                        .corner_radius(CornerRadius::same(16)),
                    )
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .clicked()
                {
                    env.auth.open_add_account();
                }
            }
        });
    }

    fn render_active_popover(
        &mut self,
        ctx: &egui::Context,
        video_id: &str,
        active_media: Option<&ActiveSnapshot>,
        env: &mut UiEnv<'_>,
    ) {
        let Some(kind) = self.active_popover else {
            return;
        };

        let palette = env.palette;
        let screen = ctx.content_rect();
        let pop_w = match kind {
            ActivePopover::Notif => 196.0,
            ActivePopover::Share => 224.0,
            ActivePopover::Download => 256.0,
            ActivePopover::Playlist => 286.0,
        };
        let x = self
            .popover_anchor
            .left()
            .min(screen.right() - pop_w - 12.0)
            .max(screen.left() + 12.0);
        let y = (self.popover_anchor.bottom() + 6.0)
            .min(screen.bottom() - 180.0)
            .max(screen.top() + 12.0);

        let mut close_now = false;
        let area_id = match kind {
            ActivePopover::Notif => Id::unique("watch_notif_popover"),
            ActivePopover::Share => Id::unique("watch_share_popover"),
            ActivePopover::Download => Id::unique("watch_download_popover"),
            ActivePopover::Playlist => Id::unique("watch_playlist_popover"),
        };

        let area_resp = egui::Area::new(area_id)
            .order(Order::Foreground)
            .movable(false)
            .fixed_pos(pos2(x, y))
            .constrain(true)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(palette.bg_elevated)
                    .stroke(Stroke::new(1.0, palette.border))
                    .corner_radius(CornerRadius::same(12))
                    .inner_margin(Margin::same(8))
                    .shadow(ui.style().visuals.popup_shadow)
                    .show(ui, |ui| {
                        ui.set_width(pop_w - 16.0);
                        ui.spacing_mut().item_spacing.y = 4.0;
                        match kind {
                            ActivePopover::Notif => {
                                close_now =
                                    self.render_notif_popover(ui, video_id, active_media, env);
                            }
                            ActivePopover::Share => {
                                close_now = self.render_share_popover(ui, ctx, video_id, env);
                            }
                            ActivePopover::Download => {
                                close_now =
                                    self.render_download_popover(ui, video_id, active_media, env);
                            }
                            ActivePopover::Playlist => {
                                close_now = self.render_playlist_popover(ui, video_id, env);
                            }
                        }
                    });
            });

        let esc = ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        let clicked_outside = !self.popover_opened_this_frame
            && ctx.input(|i| i.pointer.primary_clicked() || i.pointer.secondary_clicked())
            && ctx
                .pointer_interact_pos()
                .is_none_or(|p| !area_resp.response.rect.contains(p));

        if close_now || esc || clicked_outside {
            self.dismiss_popovers();
        } else {
            self.popover_opened_this_frame = false;
        }
    }

    fn render_notif_popover(
        &mut self,
        ui: &mut Ui,
        video_id: &str,
        active_media: Option<&ActiveSnapshot>,
        env: &mut UiEnv<'_>,
    ) -> bool {
        let Some(watch) = active_media.and_then(|a| a.watch.as_deref()) else {
            return true;
        };
        let palette = env.palette;
        let opts = [
            (
                ChannelNotificationPref::All,
                "All",
                watch.notification_pref_all_params.as_deref(),
            ),
            (
                ChannelNotificationPref::Personalized,
                "Personalized",
                watch.notification_pref_personalized_params.as_deref(),
            ),
            (
                ChannelNotificationPref::None,
                "None",
                watch.notification_pref_none_params.as_deref(),
            ),
        ];

        for (pref, label_key, params_opt) in opts {
            let Some(params) = params_opt else {
                continue;
            };
            let is_cur = self.notif_pref == Some(pref);
            let trailing = is_cur.then_some(Icon::Check);
            if popover_row(ui, env.tr(label_key), trailing, !self.notif_busy, palette) {
                let prev = self.notif_pref;
                self.notif_pref = Some(pref);
                self.notif_busy = true;
                self.action_status = None;
                let svc = env.svc.clone();
                let vid = video_id.to_string();
                let params_owned = params.to_string();
                let auth_ver = env.auth.version;
                svc.rt.clone().spawn(async move {
                    let res = svc
                        .yt
                        .set_channel_notification_pref(&params_owned)
                        .await
                        .map_err(|e| e.to_string());
                    svc.emit(AppEvent::Custom(Box::new(WatchEvent::NotifPrefDone {
                        video_id: vid,
                        prev,
                        auth_ver,
                        res,
                    })));
                });
                return true;
            }
        }
        false
    }

    fn render_share_popover(
        &mut self,
        ui: &mut Ui,
        ctx: &egui::Context,
        video_id: &str,
        env: &mut UiEnv<'_>,
    ) -> bool {
        let palette = env.palette;
        let cur_secs = env.player.current_time().max(0.0) as u64;
        let cur_ts = format_duration(cur_secs);

        if popover_row(ui, env.tr("Copy link"), Some(Icon::Copy), true, palette) {
            ctx.copy_text(format!("https://www.youtube.com/watch?v={video_id}"));
            let msg = env.tr("Link copied").to_string();
            env.toast(msg);
            return true;
        }

        let copy_at_label = format!("{} {cur_ts}", env.tr("Copy at"));
        if popover_row(ui, &copy_at_label, Some(Icon::WatchLater), true, palette) {
            ctx.copy_text(format!(
                "https://www.youtube.com/watch?v={video_id}&t={cur_secs}"
            ));
            let msg = env.tr("Link copied").to_string();
            env.toast(msg);
            return true;
        }

        if popover_row(ui, env.tr("Copy embed"), Some(Icon::Copy), true, palette) {
            ctx.copy_text(format!(
                r#"<iframe width="560" height="315" src="https://www.youtube.com/embed/{video_id}" frameborder="0" allowfullscreen></iframe>"#
            ));
            let msg = env.tr("Embed copied").to_string();
            env.toast(msg);
            return true;
        }

        if popover_row(
            ui,
            env.tr("Open in browser"),
            Some(Icon::ExternalLink),
            true,
            palette,
        ) {
            crate::platform::open_external_url(&format!(
                "https://www.youtube.com/watch?v={video_id}"
            ));
            return true;
        }

        false
    }

    fn render_download_popover(
        &mut self,
        ui: &mut Ui,
        video_id: &str,
        active_media: Option<&ActiveSnapshot>,
        env: &mut UiEnv<'_>,
    ) -> bool {
        let palette = env.palette;
        let watch = active_media.and_then(|a| a.watch.as_deref());
        let stream = active_media.and_then(|a| a.stream.as_deref());
        let title = resolve_title(video_id, active_media);
        let channel_id = resolve_channel_id(active_media);
        let channel_name = resolve_channel_name(active_media);
        let channel_avatar = resolve_channel_avatar(active_media);
        let is_live = watch.is_some_and(|w| w.is_live) || stream.is_some_and(|s| s.is_live);

        let video_dl_job = find_video_download_job(video_id, env.downloads);
        let job_is_active = video_dl_job.is_some_and(|j| {
            matches!(
                j.status,
                DownloadStatus::Queued
                    | DownloadStatus::Downloading
                    | DownloadStatus::Paused
                    | DownloadStatus::Finalizing
            )
        });
        let dl_is_done = video_dl_job.is_some_and(|j| j.status == DownloadStatus::Completed);

        if let Some(job) = video_dl_job {
            if job.status == DownloadStatus::Completed {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(env.tr("Completed"))
                            .size(11.5)
                            .color(palette.text_secondary),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(
                            RichText::new(&job.quality_label)
                                .size(11.5)
                                .color(palette.text_muted),
                        );
                    });
                });
                ui.separator();

                if let Some(path) = job.path.as_deref().filter(|p| !p.is_empty())
                    && popover_row(ui, env.tr("Play Offline"), Some(Icon::Play), true, palette)
                {
                    if !Path::new(path).exists() {
                        let msg =
                            format!("{}: {path}", env.tr("Downloaded file is missing on disk"));
                        self.action_status = Some((true, msg.clone()));
                        env.toast_err(msg);
                        return true;
                    }
                    let entries = collect_offline_entries(env.downloads);
                    let idx = entries
                        .iter()
                        .position(|(v, _)| v.id == job.video.id)
                        .unwrap_or(0);
                    let sub = job
                        .subtitle_path
                        .as_deref()
                        .filter(|sp| !sp.is_empty())
                        .map(|sp| {
                            (
                                PathBuf::from(sp),
                                job.subtitle_lang
                                    .clone()
                                    .unwrap_or_else(|| "en".to_string()),
                            )
                        });
                    env.queue.set_offline_queue(entries, idx);
                    env.queue.open_offline(
                        job.video.clone(),
                        PathBuf::from(path),
                        job.is_hls_bundle,
                        sub,
                    );
                    return true;
                }

                if popover_row(
                    ui,
                    "Download another quality",
                    Some(Icon::Downloads),
                    true,
                    palette,
                ) {
                    self.show_dl_formats = !self.show_dl_formats;
                }

                if popover_row(
                    ui,
                    env.tr("Open Downloads"),
                    Some(Icon::ExternalLink),
                    true,
                    palette,
                ) {
                    env.navigate(Route::Downloads);
                    return true;
                }
            } else if job_is_active {
                let pct = (job.progress * 100.0).clamp(0.0, 100.0);
                let status_txt = match job.status {
                    DownloadStatus::Queued => env.tr("Queued"),
                    DownloadStatus::Downloading => env.tr("Downloading"),
                    DownloadStatus::Paused => env.tr("Paused"),
                    DownloadStatus::Finalizing => env.tr("Finalizing"),
                    _ => env.tr("Download"),
                };
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("{status_txt} · {}", job.quality_label))
                            .size(11.5)
                            .color(palette.text_secondary),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(
                            RichText::new(format!("{pct:.0}%"))
                                .size(11.5)
                                .color(palette.text_primary),
                        );
                    });
                });
                let bar_w = ui.available_width();
                let (bar_rect, _) = ui.allocate_exact_size(vec2(bar_w, 5.0), Sense::hover());
                ui.painter()
                    .rect_filled(bar_rect, CornerRadius::same(3), palette.bg_card);
                let fill_rect = Rect::from_min_size(
                    bar_rect.min,
                    vec2((bar_w * (pct / 100.0)).max(0.0), bar_rect.height()),
                );
                ui.painter()
                    .rect_filled(fill_rect, CornerRadius::same(3), palette.accent_red);
                ui.add_space(4.0);

                let is_paused = job.status == DownloadStatus::Paused;
                let can_pause_resume = matches!(
                    job.status,
                    DownloadStatus::Queued | DownloadStatus::Downloading | DownloadStatus::Paused
                );
                if can_pause_resume {
                    let (lbl, ic) = if is_paused {
                        (env.tr("Resume"), Icon::Play)
                    } else {
                        (env.tr("Pause"), Icon::Pause)
                    };
                    if popover_row(ui, lbl, Some(ic), true, palette) {
                        if is_paused {
                            env.svc.downloads.resume(&job.id);
                        } else {
                            env.svc.downloads.pause(&job.id);
                        }
                    }
                }
                if popover_row(ui, env.tr("Cancel"), Some(Icon::Close), true, palette) {
                    env.svc.downloads.cancel(&job.id);
                    return true;
                }
                if popover_row(
                    ui,
                    env.tr("Open Downloads"),
                    Some(Icon::ExternalLink),
                    true,
                    palette,
                ) {
                    env.navigate(Route::Downloads);
                    return true;
                }
            }
        }

        if !job_is_active && (!dl_is_done || self.show_dl_formats) {
            if dl_is_done {
                ui.separator();
            }
            let avail_heights: HashSet<u32> = stream
                .map(|s| {
                    s.video
                        .iter()
                        .chain(s.muxed.iter())
                        .map(fmt_class)
                        .filter(|h| *h > 0)
                        .collect()
                })
                .unwrap_or_default();

            let mut dl_options: Vec<(String, bool, u32)> =
                vec![(env.tr("Download Best").to_string(), false, 0)];
            let std_heights = [4320u32, 2160, 1440, 1080, 720, 480, 360, 240, 144];
            let mut added = 0usize;
            for h in std_heights {
                if avail_heights.contains(&h) {
                    dl_options.push((format!("{h}p"), false, h));
                    added += 1;
                }
            }
            if added == 0 {
                for h in [1080u32, 720, 480, 360] {
                    dl_options.push((format!("{h}p"), false, h));
                }
            }
            dl_options.push((env.tr("Audio Only").to_string(), true, 0));

            for (label, audio_only, max_height) in dl_options {
                if popover_row(ui, &label, Some(Icon::Downloads), true, palette) {
                    let audio_lang = (!env.settings.original_audio
                        && !env.settings.language.is_empty())
                    .then(|| env.settings.language.clone());
                    let current_video_item = build_current_video_item(
                        video_id,
                        title,
                        channel_id,
                        channel_name,
                        channel_avatar,
                        is_live,
                        watch,
                        stream,
                    );
                    let queued = env.svc.downloads.enqueue(DownloadRequest {
                        video: current_video_item,
                        audio_only,
                        max_height,
                        audio_lang,
                        codec_pref: env.settings.codec_pref.clone(),
                    });
                    self.show_dl_formats = false;
                    let msg = if queued {
                        env.tr("Queued").to_string()
                    } else {
                        env.tr("Already queued or downloaded").to_string()
                    };
                    self.action_status = Some((false, msg.clone()));
                    env.toast(msg);
                    return true;
                }
            }
        }

        false
    }

    fn render_playlist_popover(
        &mut self,
        ui: &mut Ui,
        video_id: &str,
        env: &mut UiEnv<'_>,
    ) -> bool {
        let palette = env.palette;

        if !env.auth.has_web {
            let prompt = if env.auth.signed_in {
                env.tr("Connect Browser or Cookies to manage playlists")
            } else {
                env.tr("Sign in to sync your YouTube playlists")
            };
            ui.add(
                egui::Label::new(
                    RichText::new(prompt)
                        .size(12.5)
                        .color(palette.text_secondary),
                )
                .wrap(),
            );
            ui.add_space(6.0);
            let btn_lbl = if env.auth.signed_in {
                env.tr("Connect another method")
            } else {
                env.tr("Sign in")
            };
            if shared::primary_button(ui, btn_lbl, palette).clicked() {
                if env.auth.signed_in {
                    env.auth.open_connect_method();
                } else {
                    env.auth.open_add_account();
                }
                return true;
            }
            return false;
        }

        ui.label(
            RichText::new(env.tr("YouTube Playlists"))
                .size(12.5)
                .strong()
                .color(palette.text_secondary),
        );

        let mut owned_playlists: Vec<(String, String)> = Vec::new();
        let mut seen_ids: HashSet<String> = HashSet::new();
        for (pid, ptitle) in &self.membership_playlists {
            let id = pid.trim();
            if !id.is_empty() && id != "WL" && id != "LL" && seen_ids.insert(id.to_string()) {
                owned_playlists.push((id.to_string(), ptitle.clone()));
            }
        }
        for pl in &env.auth.cloud_owned_playlists {
            let id = pl.id.trim();
            if !id.is_empty() && id != "WL" && id != "LL" && seen_ids.insert(id.to_string()) {
                owned_playlists.push((id.to_string(), pl.title.clone()));
            }
        }
        if let Some(Ok(rpls)) = &self.remote_playlists {
            for pl in rpls {
                let id = pl.id.trim();
                if !id.is_empty() && id != "WL" && id != "LL" && seen_ids.insert(id.to_string()) {
                    owned_playlists.push((id.to_string(), pl.title.clone()));
                }
            }
        }

        let mut toggle_pl: Option<(String, bool)> = None;

        ScrollArea::vertical()
            .id_salt(("watch_pl_menu_scroll", video_id))
            .max_height(210.0)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                for (rid, rtitle) in &owned_playlists {
                    let mut checked = self.remote_added_ids.contains(rid);
                    let busy = self.pl_busy.contains(rid);
                    if ui
                        .add_enabled_ui(!busy, |ui| ui.checkbox(&mut checked, rtitle))
                        .inner
                        .changed()
                    {
                        toggle_pl = Some((rid.clone(), checked));
                    }
                }

                if self.remote_pl_loading || self.membership_loading {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(
                            RichText::new(env.tr("Loading..."))
                                .size(12.0)
                                .color(palette.text_secondary),
                        );
                    });
                } else if let Some(Err(err)) = self.remote_playlists.clone() {
                    if shared::error_banner(ui, &err, Some(env.tr("Retry")), palette) {
                        self.fetch_owned_playlists(env);
                    }
                } else if owned_playlists.is_empty() {
                    ui.label(
                        RichText::new(env.tr("No YouTube playlists found."))
                            .size(12.0)
                            .color(palette.text_secondary),
                    );
                }
            });

        if let Some((rid, target_in)) = toggle_pl {
            self.pl_busy.insert(rid.clone());
            let svc = env.svc.clone();
            let vid = video_id.to_string();
            let auth_ver = env.auth.version;
            svc.rt.clone().spawn(async move {
                let res = if target_in {
                    svc.yt.playlist_add_videos(&rid, &[vid.as_str()]).await
                } else {
                    svc.yt.playlist_remove_video_by_id(&rid, &vid).await
                }
                .map_err(|e| e.to_string());
                svc.emit(AppEvent::Custom(Box::new(WatchEvent::PlaylistToggleDone {
                    video_id: vid,
                    playlist_id: rid,
                    target_in,
                    auth_ver,
                    res,
                })));
            });
        }

        ui.separator();

        let mut create_submit = false;
        ui.horizontal(|ui| {
            let input_w = (ui.available_width() - 78.0).max(90.0);
            let resp = ui.add(
                TextEdit::singleline(&mut self.new_pl_name)
                    .hint_text(env.tr("New playlist name"))
                    .desired_width(input_w),
            );
            if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                create_submit = true;
            }
            let can_create = !self.creating_pl && !self.new_pl_name.trim().is_empty();
            if ui
                .add_enabled_ui(can_create, |ui| {
                    shared::secondary_button(ui, env.tr("Create"), palette)
                })
                .inner
                .clicked()
            {
                create_submit = true;
            }
        });

        if create_submit && !self.creating_pl {
            let name = self.new_pl_name.trim().to_string();
            if !name.is_empty() {
                self.new_pl_name.clear();
                self.creating_pl = true;
                let svc = env.svc.clone();
                let vid = video_id.to_string();
                let auth_ver = env.auth.version;
                svc.rt.clone().spawn(async move {
                    let res = svc
                        .yt
                        .playlist_create(&name, PlaylistPrivacy::Private, &[vid.as_str()])
                        .await
                        .map_err(|e| e.to_string());
                    svc.emit(AppEvent::Custom(Box::new(WatchEvent::PlaylistCreated {
                        video_id: vid,
                        name,
                        auth_ver,
                        res,
                    })));
                });
            }
        }

        false
    }
}

fn render_chat_message(ui: &mut Ui, m: &ChatMessage, env: &UiEnv<'_>) -> egui::Response {
    let palette = env.palette;
    let is_paid = m.paid.is_some();

    let (fill, stroke) = if is_paid {
        (
            palette.warning.gamma_multiply(0.18),
            Stroke::new(1.0, palette.warning.gamma_multiply(0.55)),
        )
    } else {
        (Color32::TRANSPARENT, Stroke::NONE)
    };

    egui::Frame::new()
        .fill(fill)
        .stroke(stroke)
        .corner_radius(CornerRadius::same(8))
        .inner_margin(if is_paid {
            Margin::symmetric(8, 6)
        } else {
            Margin::symmetric(4, 2)
        })
        .show(ui, |ui| {
            ui.set_width((ui.available_width() - 4.0).max(80.0));
            if let Some(paid) = m.paid.as_deref().filter(|s| !s.is_empty()) {
                ui.label(
                    RichText::new(paid)
                        .size(11.5)
                        .strong()
                        .color(palette.warning),
                );
            }

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                shared::draw_avatar(
                    ui,
                    m.author_photo.as_deref(),
                    &m.author,
                    18.0,
                    env.images,
                    palette,
                );

                let (author_color, author_bg) = match m.role {
                    ChatRole::Owner => (Color32::from_rgb(0x18, 0x18, 0x1D), Some(palette.warning)),
                    ChatRole::Moderator => (palette.accent_blue, None),
                    ChatRole::Member => (palette.success, None),
                    ChatRole::Viewer => (palette.text_secondary, None),
                };

                if let Some(bg) = author_bg {
                    egui::Frame::new()
                        .fill(bg)
                        .corner_radius(CornerRadius::same(4))
                        .inner_margin(Margin::symmetric(4, 1))
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new(&m.author)
                                    .size(12.0)
                                    .strong()
                                    .color(author_color),
                            );
                        });
                } else {
                    ui.label(
                        RichText::new(&m.author)
                            .size(12.0)
                            .strong()
                            .color(author_color),
                    );
                }

                if m.verified {
                    let (vrect, _) = ui.allocate_exact_size(Vec2::splat(12.0), Sense::hover());
                    draw_icon(ui.painter(), vrect, Icon::Verified, palette.text_muted);
                }

                if m.runs.is_empty() {
                    ui.label(
                        RichText::new(&m.text)
                            .size(12.5)
                            .color(palette.text_primary),
                    );
                } else {
                    for run in &m.runs {
                        if let Some(url) = run.emoji_url.as_deref().filter(|u| !u.is_empty()) {
                            let (erect, eresp) =
                                ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                            if let Some(tex) = env.images.get_or_load(ui.ctx(), url, 32) {
                                let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                                ui.painter().image(tex, erect, uv, Color32::WHITE);
                            } else if let Some(alt) = run.emoji_alt.as_deref() {
                                ui.label(
                                    RichText::new(alt).size(12.0).color(palette.text_secondary),
                                );
                            }
                            if let Some(alt) = run.emoji_alt.as_deref().filter(|a| !a.is_empty()) {
                                eresp.on_hover_text(alt);
                            }
                        } else if let Some(txt) = run.text.as_deref().filter(|t| !t.is_empty()) {
                            ui.label(RichText::new(txt).size(12.5).color(palette.text_primary));
                        }
                    }
                }
            });
        })
        .response
}

fn popover_row(
    ui: &mut Ui,
    label: &str,
    trailing: Option<Icon>,
    enabled: bool,
    palette: Palette,
) -> bool {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(
        vec2(w, 32.0),
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    if ui.is_rect_visible(rect) {
        if enabled && resp.hovered() {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(7), palette.bg_card_hover);
        }
        let fg = if enabled {
            palette.text_primary
        } else {
            palette.text_muted
        };
        let max_text_w = (w - if trailing.is_some() { 36.0 } else { 18.0 }).max(40.0);
        let galley = layout_single_line(ui, label, 12.5, fg, max_text_w);
        ui.painter().galley(
            pos2(rect.left() + 8.0, rect.center().y - galley.size().y * 0.5),
            galley,
            fg,
        );
        if let Some(ic) = trailing {
            let ic_rect = Rect::from_center_size(
                pos2(rect.right() - 14.0, rect.center().y),
                Vec2::splat(14.0),
            );
            draw_icon(ui.painter(), ic_rect, ic, palette.text_secondary);
        }
    }
    if enabled {
        resp.on_hover_cursor(CursorIcon::PointingHand).clicked()
    } else {
        false
    }
}

fn compact_pill_btn(ui: &mut Ui, label: &str, palette: Palette) -> egui::Response {
    let btn = egui::Button::new(RichText::new(label).size(11.5).color(palette.text_primary))
        .fill(palette.bg_card)
        .stroke(Stroke::new(1.0, palette.border))
        .corner_radius(CornerRadius::same(14))
        .min_size(vec2(0.0, 24.0));
    ui.add(btn).on_hover_cursor(CursorIcon::PointingHand)
}

fn paint_thumb(ui: &Ui, rect: Rect, url: Option<&str>, radius: u8, env: &UiEnv<'_>) {
    let palette = env.palette;
    if let Some(u) = url.filter(|s| !s.trim().is_empty()) {
        let px_w = (rect.width() * ui.ctx().pixels_per_point())
            .ceil()
            .max(64.0) as u32;
        if let Some(tex) = env.images.get_or_load(ui.ctx(), u, px_w) {
            let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
            ui.painter().add(Shape::Rect(
                egui::epaint::RectShape::filled(rect, CornerRadius::same(radius), Color32::WHITE)
                    .with_texture(tex, uv),
            ));
            return;
        }
    }
    ui.painter()
        .rect_filled(rect, CornerRadius::same(radius), palette.bg_card);
}

fn single_line_layout_job(
    text: &str,
    size: f32,
    color: Color32,
    max_w: f32,
) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::single_section(
        text.to_string(),
        egui::TextFormat {
            font_id: FontId::proportional(size),
            color,
            ..Default::default()
        },
    );
    job.wrap = egui::text::TextWrapping {
        max_width: max_w.max(1.0),
        max_rows: 1,
        break_anywhere: true,
        overflow_character: Some('…'),
    };
    job
}

fn layout_single_line(
    ui: &Ui,
    text: &str,
    size: f32,
    color: Color32,
    max_w: f32,
) -> Arc<egui::Galley> {
    ui.painter()
        .layout_job(single_line_layout_job(text, size, color, max_w))
}

fn clamp_description_preview(desc: &str) -> String {
    let mut out = String::new();
    let mut char_count = 0usize;
    let mut truncated = false;
    for (line_idx, line) in desc.lines().enumerate() {
        if line_idx >= 3 {
            truncated = true;
            break;
        }
        if line_idx > 0 {
            out.push('\n');
        }
        for ch in line.chars() {
            if char_count >= 180 {
                truncated = true;
                break;
            }
            out.push(ch);
            char_count += 1;
        }
        if truncated {
            break;
        }
    }
    if truncated {
        out.push('…');
    }
    out
}

fn format_likes_display(
    base_text: Option<&str>,
    ryd_likes: Option<u64>,
    base_rating: i8,
    cur_rating: i8,
    fallback: &str,
) -> String {
    let delta = i8::from(cur_rating == 1) - i8::from(base_rating == 1);
    let formatted = shared::format_optimistic_likes(base_text, ryd_likes, delta);
    if formatted.is_empty() || (formatted == "0" && cur_rating != 1) {
        if delta > 0 {
            "1".to_string()
        } else {
            fallback.to_string()
        }
    } else {
        formatted
    }
}

fn resolve_title<'a>(video_id: &'a str, active_media: Option<&'a ActiveSnapshot>) -> &'a str {
    active_media
        .and_then(|a| a.watch.as_deref())
        .map(|w| w.title.as_str())
        .filter(|t| !t.is_empty())
        .or_else(|| {
            active_media
                .and_then(|a| a.stream.as_deref())
                .map(|s| s.title.as_str())
                .filter(|t| !t.is_empty())
        })
        .or_else(|| {
            active_media
                .map(|a| a.fallback_title.as_str())
                .filter(|t| !t.is_empty())
        })
        .unwrap_or(video_id)
}

fn resolve_channel_id(active_media: Option<&ActiveSnapshot>) -> &str {
    active_media
        .and_then(|a| a.watch.as_deref())
        .map(|w| w.channel.id.as_str())
        .filter(|id| !id.is_empty())
        .or_else(|| {
            active_media
                .and_then(|a| a.stream.as_deref())
                .map(|s| s.channel_id.as_str())
                .filter(|id| !id.is_empty())
        })
        .or_else(|| active_media.and_then(|a| a.fallback_channel_id.as_deref()))
        .unwrap_or("")
}

fn resolve_channel_name(active_media: Option<&ActiveSnapshot>) -> &str {
    active_media
        .and_then(|a| a.watch.as_deref())
        .map(|w| w.channel.name.as_str())
        .filter(|n| !n.is_empty())
        .or_else(|| {
            active_media
                .and_then(|a| a.stream.as_deref())
                .map(|s| s.author.as_str())
                .filter(|n| !n.is_empty())
        })
        .or_else(|| {
            active_media
                .map(|a| a.fallback_channel_name.as_str())
                .filter(|n| !n.is_empty())
        })
        .unwrap_or("")
}

fn resolve_channel_avatar(active_media: Option<&ActiveSnapshot>) -> Option<&str> {
    active_media
        .and_then(|a| a.watch.as_deref())
        .and_then(|w| w.channel.avatar.as_deref())
        .or_else(|| active_media.and_then(|a| a.fallback_channel_avatar.as_deref()))
}

#[allow(clippy::too_many_arguments)]
fn build_current_video_item(
    video_id: &str,
    title: &str,
    channel_id: &str,
    channel_name: &str,
    channel_avatar: Option<&str>,
    is_live: bool,
    watch: Option<&WatchInfo>,
    stream: Option<&yt_core::StreamInfo>,
) -> VideoItem {
    VideoItem {
        id: video_id.to_string(),
        title: title.to_string(),
        channel_name: channel_name.to_string(),
        channel_id: (!channel_id.is_empty()).then(|| channel_id.to_string()),
        channel_avatar: channel_avatar.map(str::to_string),
        thumbnail: default_thumb(video_id),
        duration_secs: stream.map(|s| s.length_secs),
        duration_text: stream
            .filter(|s| s.length_secs > 0)
            .map(|s| format_duration(s.length_secs)),
        views_text: watch.map(|w| w.views_text.clone()),
        published_text: watch.map(|w| w.date_text.clone()),
        is_live,
        ..Default::default()
    }
}

fn find_video_download_job<'a>(
    video_id: &str,
    downloads: &'a [DownloadJobSnapshot],
) -> Option<&'a DownloadJobSnapshot> {
    downloads
        .iter()
        .filter(|j| j.video.id == video_id)
        .find(|j| {
            matches!(
                j.status,
                DownloadStatus::Downloading | DownloadStatus::Finalizing | DownloadStatus::Queued
            )
        })
        .or_else(|| {
            downloads
                .iter()
                .filter(|j| j.video.id == video_id)
                .find(|j| j.status == DownloadStatus::Paused)
        })
        .or_else(|| {
            downloads
                .iter()
                .filter(|j| j.video.id == video_id)
                .find(|j| {
                    j.status == DownloadStatus::Completed
                        && j.path.as_ref().is_some_and(|p| !p.is_empty())
                })
        })
}

fn collect_offline_entries(
    downloads: &[DownloadJobSnapshot],
) -> Vec<(VideoItem, OfflineEntryMeta)> {
    downloads
        .iter()
        .filter(|j| j.status == DownloadStatus::Completed)
        .filter_map(|j| {
            j.path.as_deref().filter(|p| !p.is_empty()).map(|p| {
                let sub = j
                    .subtitle_path
                    .as_deref()
                    .filter(|sp| !sp.is_empty())
                    .map(|sp| {
                        (
                            PathBuf::from(sp),
                            j.subtitle_lang.clone().unwrap_or_else(|| "en".to_string()),
                        )
                    });
                (j.video.clone(), (PathBuf::from(p), j.is_hls_bundle, sub))
            })
        })
        .collect()
}

type OfflinePlayable = (VideoItem, PathBuf, bool, Option<(PathBuf, String)>);

fn find_offline_fallback(
    video_id: &str,
    downloads: &[DownloadJobSnapshot],
    offline_map: &std::collections::HashMap<String, OfflineEntryMeta>,
    build_current: impl FnOnce() -> VideoItem,
) -> Option<OfflinePlayable> {
    downloads
        .iter()
        .find(|j| {
            j.video.id == video_id
                && j.status == DownloadStatus::Completed
                && j.path
                    .as_deref()
                    .is_some_and(|p| !p.is_empty() && Path::new(p).exists())
        })
        .and_then(|j| {
            j.path.as_deref().map(|p| {
                let sub = j
                    .subtitle_path
                    .as_deref()
                    .filter(|sp| !sp.is_empty())
                    .map(|sp| {
                        (
                            PathBuf::from(sp),
                            j.subtitle_lang.clone().unwrap_or_else(|| "en".to_string()),
                        )
                    });
                (j.video.clone(), PathBuf::from(p), j.is_hls_bundle, sub)
            })
        })
        .or_else(|| {
            offline_map
                .get(video_id)
                .filter(|(p, _, _)| p.exists())
                .cloned()
                .map(|(p, is_hls, sub)| (build_current(), p, is_hls, sub))
        })
}

fn related_dedup_key(it: &Item) -> Option<String> {
    match it {
        Item::Video(v) => Some(format!("v:{}", v.id)),
        Item::Playlist(p) => Some(format!("p:{}", p.id)),
        _ => None,
    }
}

fn push_unique_related(dst: &mut Vec<Item>, incoming: impl IntoIterator<Item = Item>) {
    if dst.len() >= MAX_RELATED_ITEMS {
        return;
    }
    let mut seen: HashSet<String> = dst.iter().filter_map(related_dedup_key).collect();
    for it in incoming {
        if dst.len() >= MAX_RELATED_ITEMS {
            break;
        }
        if let Some(k) = related_dedup_key(&it)
            && seen.insert(k)
        {
            dst.push(it);
        }
    }
}

fn is_terminal_video_error(video_id: &str, err: &str) -> bool {
    if !is_valid_video_id(video_id) {
        return true;
    }
    let low = err.trim().to_ascii_lowercase();
    low.contains("video is unavailable")
        || low.contains("video unavailable")
        || low.contains("private video")
        || low.contains("has been removed")
        || low.contains("invalid video id")
}

fn pick_default_caption_track(
    captions: &[CaptionTrack],
    captions_lang: &str,
    ui_lang: &str,
) -> usize {
    let match_lang = |pref: &str| -> Option<usize> {
        let p = pref.trim();
        if p.is_empty() {
            return None;
        }
        captions
            .iter()
            .position(|c| c.lang.eq_ignore_ascii_case(p))
            .or_else(|| {
                let base = p.split(['-', '_']).next().unwrap_or(p);
                captions.iter().position(|c| {
                    c.lang
                        .split(['-', '_'])
                        .next()
                        .is_some_and(|cl| cl.eq_ignore_ascii_case(base))
                })
            })
    };
    match_lang(captions_lang)
        .or_else(|| match_lang(ui_lang))
        .unwrap_or(0)
}

fn find_active_cue_idx(cues: &[yt_core::TranscriptCue], now_ms: u64) -> Option<usize> {
    if cues.is_empty() {
        return None;
    }
    let pos = cues.partition_point(|c| c.start_ms <= now_ms);
    if pos == 0 {
        return None;
    }
    let i = pos - 1;
    let c = &cues[i];
    let next_start = cues.get(i + 1).map(|n| n.start_ms);
    let eff_end = match (c.end_ms > c.start_ms, next_start) {
        (true, Some(ns)) => Some(c.end_ms.min(ns)),
        (true, None) => Some(c.end_ms),
        (false, Some(ns)) => Some(ns),
        (false, None) => None,
    };
    if eff_end.is_none_or(|end| now_ms < end) {
        Some(i)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yt_core::TranscriptCue;

    fn cue(start_ms: u64, end_ms: u64) -> TranscriptCue {
        TranscriptCue {
            start_ms,
            end_ms,
            text: String::new(),
        }
    }

    #[test]
    fn find_active_cue_clamps_overlapping_end_to_next_start() {
        let cues = vec![cue(0, 5000), cue(2500, 7500), cue(5000, 10000)];
        assert_eq!(find_active_cue_idx(&cues, 0), Some(0));
        assert_eq!(find_active_cue_idx(&cues, 2499), Some(0));
        assert_eq!(find_active_cue_idx(&cues, 2500), Some(1));
        assert_eq!(find_active_cue_idx(&cues, 4000), Some(1));
        assert_eq!(find_active_cue_idx(&cues, 5000), Some(2));
        assert_eq!(find_active_cue_idx(&cues, 9999), Some(2));
        assert_eq!(find_active_cue_idx(&cues, 10000), None);
    }

    #[test]
    fn find_active_cue_handles_gaps_and_point_cues() {
        let cues = vec![cue(1000, 2000), cue(5000, 0), cue(8000, 0)];
        assert_eq!(find_active_cue_idx(&cues, 500), None);
        assert_eq!(find_active_cue_idx(&cues, 1500), Some(0));
        assert_eq!(find_active_cue_idx(&cues, 3000), None);
        assert_eq!(find_active_cue_idx(&cues, 6000), Some(1));
        assert_eq!(find_active_cue_idx(&cues, 9500), Some(2));
    }

    #[test]
    fn pick_default_caption_track_prefers_caption_lang_then_ui_lang() {
        let tracks = vec![
            CaptionTrack {
                lang: "ja".into(),
                name: "Japanese".into(),
                ..Default::default()
            },
            CaptionTrack {
                lang: "en-US".into(),
                name: "English".into(),
                ..Default::default()
            },
            CaptionTrack {
                lang: "vi".into(),
                name: "Vietnamese".into(),
                ..Default::default()
            },
        ];
        assert_eq!(pick_default_caption_track(&tracks, "vi", "en"), 2);
        assert_eq!(pick_default_caption_track(&tracks, "", "en"), 1);
        assert_eq!(pick_default_caption_track(&tracks, "fr", "de"), 0);
    }

    #[test]
    fn push_unique_related_dedups_and_respects_cap() {
        let mut items = Vec::new();
        let batch = (0..150).map(|i| {
            Item::Video(VideoItem {
                id: format!("vid{:08}", i % 130),
                ..Default::default()
            })
        });
        push_unique_related(&mut items, batch);
        assert_eq!(items.len(), MAX_RELATED_ITEMS);
    }

    #[test]
    fn dismiss_popovers_reports_and_clears() {
        let mut state = WatchPageState::new();
        assert!(!state.dismiss_popovers());
        state.active_popover = Some(ActivePopover::Share);
        assert!(state.dismiss_popovers());
        assert!(!state.dismiss_popovers());
    }
}
